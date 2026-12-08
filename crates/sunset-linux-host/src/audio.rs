//! Where the sound goes: SDL3 audio, shared by XAudio2 (`xaudio2/mod.rs`,
//! Bink's voices) and WASAPI (`wasapi/device.rs`, the title's own engine),
//! or a silent clock when there is no device, behind one trait (the macOS
//! port's `coreaudio.rs` shape, its AudioQueue replaced by SDL3). It was
//! XAudio2's own `output.rs` until WASAPI needed the same device.
//!
//! SDL3 is opened with `dlopen` when the first output needs it, as the GPU
//! lot opens it (`sunset-linux-gfx/src/dl.rs`): the process's own copy if it has
//! one already (`RTLD_NOLOAD`: a second copy would be a second SDL), else
//! `SUNSET_SDL3` (a file or a folder), `SUNSET_LIB`, the executable's folder,
//! then the bare soname. `SDL_InitSubSystem(SDL_INIT_AUDIO)` (counted by SDL,
//! so each output may call it), then one `SDL_OpenAudioDeviceStream` on the
//! default playback device in 32-bit float at the caller's rate and
//! channels: SDL converts to the device's own. Its callback asks for bytes;
//! they are rendered in 10 ms passes and put in the stream. An [`Output`]
//! plays until it is dropped; then no pass runs any more.
//!
//! Two outputs at once are two streams on the default device: SDL3 opens a
//! logical device for each `SDL_OpenAudioDeviceStream` on the default id and
//! mixes the logical devices of one physical device itself. Bink (XAudio2)
//! and the title's engine (WASAPI) play at the same time that way, each on
//! its own pace, with no mixer of ours between them; checked by
//! `two_streams_play_silence_on_the_default_device`, which opens both.
//!
//! With no SDL3, or no device, XAudio2's silent clock ([`Silent`]) pulls the
//! same 10 ms passes in real time and drops them, so the title's voices still
//! play out and their buffer notices still come (a title waiting for a
//! buffer's end would otherwise wait for good). WASAPI keeps its own clock
//! either way.

use std::ffi::{CStr, CString, c_char, c_void};
use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

/// Fills a buffer of interleaved float frames or handles an output failure.
pub(crate) type Render = Box<dyn FnMut(io::Result<&mut [f32]>) + Send>;

/// An open output: it plays until it is dropped.
pub(crate) trait Output: Send {}

/// Opens an output of `channels` at `rate` that pulls frames from `render`.
pub(crate) type Opener = fn(rate: u32, channels: u32, render: Render) -> io::Result<Box<dyn Output>>;

/// 10 ms of frames: XAudio2's processing pass, WASAPI's period.
pub(crate) fn quantum_frames(rate: u32) -> usize {
    (rate / 100).max(1) as usize
}

/// Real time, no device: passes pulled on a clock and dropped (XAudio2's;
/// WASAPI's clock is its own, `wasapi/output.rs`).
pub(crate) struct Silent {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Output for Silent {}

impl Silent {
    pub(crate) fn open(rate: u32, channels: u32, mut render: Render) -> Silent {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let chunk = quantum_frames(rate);
        let period = Duration::from_secs_f64(chunk as f64 / f64::from(rate.max(1)));
        let thread = std::thread::Builder::new()
            .name("xaudio2-clock".into())
            .spawn(move || {
                let mut buffer = vec![0.0f32; chunk * channels as usize];
                let mut next = Instant::now();
                while !flag.load(Ordering::Acquire) {
                    render(Ok(&mut buffer));
                    next += period;
                    std::thread::sleep(next.saturating_duration_since(Instant::now()));
                }
            })
            .ok();
        Silent { stop, thread }
    }
}

impl Drop for Silent {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

// SDL3.

const RTLD_NOW: i32 = 2;
const RTLD_NOLOAD: i32 = 4;
const SDL_INIT_AUDIO: u32 = 0x0000_0010;
const SDL_AUDIO_DEVICE_DEFAULT_PLAYBACK: u32 = 0xFFFF_FFFF;
const SDL_AUDIO_F32LE: u32 = 0x8120;
const SONAME: &CStr = c"libSDL3.so.0";

unsafe extern "C" {
    fn dlopen(filename: *const c_char, flags: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

#[repr(C)]
struct AudioSpec {
    format: u32,
    channels: i32,
    freq: i32,
}

type StreamCallback = unsafe extern "C" fn(userdata: *mut c_void, stream: *mut c_void, additional: i32, total: i32);

/// The SDL3 audio functions used here.
struct Api {
    init_subsystem: unsafe extern "C" fn(u32) -> bool,
    open_device_stream: unsafe extern "C" fn(u32, *const AudioSpec, Option<StreamCallback>, *mut c_void) -> *mut c_void,
    resume_device: unsafe extern "C" fn(*mut c_void) -> bool,
    put_data: unsafe extern "C" fn(*mut c_void, *const c_void, i32) -> bool,
    destroy_stream: unsafe extern "C" fn(*mut c_void),
    get_error: unsafe extern "C" fn() -> *const c_char,
    current_driver: unsafe extern "C" fn() -> *const c_char,
}

// SAFETY: function pointers into a library that is never closed.
unsafe impl Send for Api {}
// SAFETY: as above; SDL's audio functions are thread-safe.
unsafe impl Sync for Api {}

impl Api {
    fn error(&self) -> String {
        // SAFETY: SDL_GetError returns a NUL-terminated string (possibly empty).
        text(unsafe { (self.get_error)() })
    }

    /// The audio driver SDL runs (`pipewire`, `pulseaudio`, `alsa`,
    /// `dummy`…), empty before the audio subsystem starts.
    fn driver(&self) -> String {
        // SAFETY: SDL_GetCurrentAudioDriver returns a static string or null.
        text(unsafe { (self.current_driver)() })
    }
}

/// An SDL string, empty for null.
fn text(p: *const c_char) -> String {
    if p.is_null() {
        return String::new();
    }
    // SAFETY: SDL's NUL-terminated strings.
    unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
}

/// Where SDL3 is looked for (after the process's own copy).
fn candidates() -> Vec<PathBuf> {
    let file = SONAME.to_str().unwrap_or("libSDL3.so.0");
    let mut out = Vec::new();
    if let Some(v) = std::env::var_os("SUNSET_SDL3").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(v);
        out.push(if p.is_dir() { p.join(file) } else { p });
    }
    if let Some(dir) = std::env::var_os("SUNSET_LIB").filter(|v| !v.is_empty()) {
        out.push(PathBuf::from(dir).join(file));
    }
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(PathBuf::from)) {
        out.push(dir.join(file));
    }
    out.push(PathBuf::from(file));
    out
}

fn load() -> Result<&'static Api, String> {
    static API: OnceLock<Result<Api, String>> = OnceLock::new();
    API.get_or_init(|| {
        // SAFETY: a NUL-terminated soname; RTLD_NOLOAD loads nothing.
        let mut handle = unsafe { dlopen(SONAME.as_ptr(), RTLD_NOW | RTLD_NOLOAD) };
        let mut tried = Vec::new();
        if handle.is_null() {
            for path in candidates() {
                let Ok(c) = CString::new(path.as_os_str().as_encoded_bytes()) else { continue };
                // SAFETY: a NUL-terminated path; the library's constructors run here.
                handle = unsafe { dlopen(c.as_ptr(), RTLD_NOW) };
                if !handle.is_null() {
                    break;
                }
                tried.push(path.display().to_string());
            }
        }
        if handle.is_null() {
            return Err(format!("SDL3 not found (tried {})", tried.join(", ")));
        }
        let sym = |name: &CStr| -> Result<*mut c_void, String> {
            // SAFETY: a live handle and a NUL-terminated name.
            let p = unsafe { dlsym(handle, name.as_ptr()) };
            if p.is_null() { Err(format!("SDL3 lacks {}", name.to_string_lossy())) } else { Ok(p) }
        };
        // SAFETY: each symbol has the SDL3 signature its field names.
        unsafe {
            Ok(Api {
                init_subsystem: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(u32) -> bool>(sym(c"SDL_InitSubSystem")?),
                open_device_stream: std::mem::transmute::<
                    *mut c_void,
                    unsafe extern "C" fn(u32, *const AudioSpec, Option<StreamCallback>, *mut c_void) -> *mut c_void,
                >(sym(c"SDL_OpenAudioDeviceStream")?),
                resume_device: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void) -> bool>(sym(c"SDL_ResumeAudioStreamDevice")?),
                put_data: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void, *const c_void, i32) -> bool>(sym(c"SDL_PutAudioStreamData")?),
                destroy_stream: std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void)>(sym(c"SDL_DestroyAudioStream")?),
                get_error: std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> *const c_char>(sym(c"SDL_GetError")?),
                current_driver: std::mem::transmute::<*mut c_void, unsafe extern "C" fn() -> *const c_char>(sym(c"SDL_GetCurrentAudioDriver")?),
            })
        }
    })
    .as_ref()
    .map_err(Clone::clone)
}

/// What the stream's callback renders with.
struct Feed {
    render: Mutex<Render>,
    channels: usize,
    quantum: usize,
}

/// SDL asks for `additional` bytes: whole 10 ms passes rendered and put.
unsafe extern "C" fn feed_stream(userdata: *mut c_void, stream: *mut c_void, additional: i32, _total: i32) {
    // SAFETY: the `Feed` the stream was opened with, alive until the stream is destroyed.
    let feed = unsafe { &*userdata.cast::<Feed>() };
    let Ok(api) = load() else { return };
    let frames_wanted = (additional.max(0) as usize).div_ceil(4 * feed.channels);
    let mut render = feed.render.lock().unwrap_or_else(|e| e.into_inner());
    let mut buffer = vec![0.0f32; feed.quantum * feed.channels];
    let mut done = 0;
    while done < frames_wanted {
        render(Ok(&mut buffer));
        // SAFETY: our stream and a buffer of that many bytes.
        unsafe { (api.put_data)(stream, buffer.as_ptr().cast(), (buffer.len() * 4) as i32) };
        done += feed.quantum;
    }
}

/// An SDL3 audio stream on the default playback device.
pub(crate) struct Sdl {
    stream: *mut c_void,
    feed: *mut Feed,
    driver: String,
}

// SAFETY: the stream is SDL's thread-safe object; the feed is only freed on drop.
unsafe impl Send for Sdl {}

impl Output for Sdl {}

impl Sdl {
    /// Opens a stream on the default playback device; `who` names the
    /// caller in the log (`XAudio2`, `WASAPI`). On failure the render
    /// closure comes back with the reason.
    pub(crate) fn open(who: &'static str, rate: u32, channels: u32, render: Render) -> Result<Sdl, (io::Error, Render)> {
        let api = match load() {
            Ok(api) => api,
            Err(e) => return Err((io::Error::other(e), render)),
        };
        // SAFETY: a plain SDL call.
        if !unsafe { (api.init_subsystem)(SDL_INIT_AUDIO) } {
            return Err((io::Error::other(format!("SDL_InitSubSystem(audio): {}", api.error())), render));
        }
        let feed = Box::into_raw(Box::new(Feed { render: Mutex::new(render), channels: channels as usize, quantum: quantum_frames(rate) }));
        let spec = AudioSpec { format: SDL_AUDIO_F32LE, channels: channels as i32, freq: rate as i32 };
        // SAFETY: a spec and a callback whose userdata lives until the stream is destroyed.
        let stream = unsafe { (api.open_device_stream)(SDL_AUDIO_DEVICE_DEFAULT_PLAYBACK, &spec, Some(feed_stream), feed.cast()) };
        if stream.is_null() {
            let error = io::Error::other(format!("SDL_OpenAudioDeviceStream: {}", api.error()));
            // SAFETY: never handed to SDL: ours to take back.
            let feed = unsafe { Box::from_raw(feed) };
            let render = feed.render.into_inner().unwrap_or_else(|e| e.into_inner());
            return Err((error, render));
        }
        // SAFETY: our stream; device streams open paused.
        unsafe { (api.resume_device)(stream) };
        let driver = api.driver();
        tracing::info!(rate, channels, %driver, "{who}: output through SDL3");
        Ok(Sdl { stream, feed, driver })
    }

    /// The audio driver SDL opened the device with.
    pub(crate) fn driver(&self) -> &str {
        &self.driver
    }
}

impl Drop for Sdl {
    fn drop(&mut self) {
        if let Ok(api) = load() {
            // SAFETY: our stream; once destroyed, its callback is not called again.
            unsafe { (api.destroy_stream)(self.stream) };
        }
        // SAFETY: the feed the stream used, no longer referenced.
        drop(unsafe { Box::from_raw(self.feed) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn the_silent_clock_pulls_passes_in_real_time() {
        let pulled = Arc::new(AtomicUsize::new(0));
        let count = pulled.clone();
        let render: Render = Box::new(move |out| {
            count.fetch_add(out.unwrap().len() / 2, Ordering::Relaxed);
        });
        let clock = Silent::open(48_000, 2, render);
        std::thread::sleep(Duration::from_millis(60));
        drop(clock);
        let n = pulled.load(Ordering::Relaxed);
        assert!((480..=48_000).contains(&n), "{n} frames in 60 ms");
    }

    /// SDL3's dummy driver plays to nothing in real time: the stream's
    /// callback renders through ours. Skipped where SDL3 is not found.
    #[test]
    fn sdl3_pulls_frames_through_the_dummy_driver() {
        if load().is_err() {
            return;
        }
        // SAFETY: a test of its own process's audio driver choice, read when audio starts.
        unsafe { std::env::set_var("SDL_AUDIO_DRIVER", "dummy") };
        let pulled = Arc::new(AtomicUsize::new(0));
        let count = pulled.clone();
        let render: Render = Box::new(move |out| {
            let out = out.unwrap();
            out.fill(0.0);
            count.fetch_add(out.len() / 2, Ordering::Relaxed);
        });
        match Sdl::open("test", 48_000, 2, render) {
            Ok(output) => {
                let start = Instant::now();
                while pulled.load(Ordering::Relaxed) < 480 && start.elapsed() < Duration::from_secs(2) {
                    std::thread::sleep(Duration::from_millis(10));
                }
                drop(output);
                assert!(pulled.load(Ordering::Relaxed) >= 480);
            }
            Err((e, _)) => panic!("SDL3 found but no dummy device: {e}"),
        }
    }

    /// The user's real default device, through whatever SDL3 picks: two
    /// streams at once (XAudio2's and WASAPI's, as in a run), each pulling
    /// half a second of silence. Never a tone. It prints the driver; `dummy`
    /// counts as no device. Run alone, in a process of its own (the dummy
    /// test above sets `SDL_AUDIO_DRIVER` process-wide), and under the run's
    /// namespace to check the sound server is reachable there:
    /// `unshare --user --map-current-user --net env SUNSET_LIB=… <test binary>
    /// --ignored --exact audio::tests::two_streams_play_silence_on_the_default_device --nocapture`.
    #[test]
    #[ignore = "wants the user's sound server and a process of its own"]
    fn two_streams_play_silence_on_the_default_device() {
        let api = load().expect("SDL3");
        let wanted = 24_000;
        let counter = || {
            let pulled = Arc::new(AtomicUsize::new(0));
            let count = pulled.clone();
            let render: Render = Box::new(move |out| {
                let out = out.unwrap();
                out.fill(0.0);
                count.fetch_add(out.len() / 2, Ordering::Relaxed);
            });
            (pulled, render)
        };
        let (first_pulled, first) = counter();
        let (second_pulled, second) = counter();
        let first = Sdl::open("test", 48_000, 2, first).map_err(|(e, _)| e).expect("first stream");
        let second = Sdl::open("test", 48_000, 2, second).map_err(|(e, _)| e).expect("second stream");
        let start = Instant::now();
        while (first_pulled.load(Ordering::Relaxed) < wanted || second_pulled.load(Ordering::Relaxed) < wanted)
            && start.elapsed() < Duration::from_secs(3)
        {
            std::thread::sleep(Duration::from_millis(10));
        }
        let elapsed = start.elapsed();
        let driver = api.driver();
        drop((first, second));
        let (a, b) = (first_pulled.load(Ordering::Relaxed), second_pulled.load(Ordering::Relaxed));
        println!("SDL3 audio driver: {driver}; pulled {a} and {b} frames in {elapsed:?}");
        assert_ne!(driver, "dummy", "no real device");
        assert!(a >= wanted && b >= wanted, "pulled {a} and {b} frames");
    }
}
