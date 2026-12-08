//! `IAudioClient` on the output, with `IAudioRenderClient` and
//! `IAudioClock` from `GetService`.
//!
//! The title activates a client only to read the mix format (and frees it
//! with `CoTaskMemFree`); a plain stream is served whole for whoever opens
//! one (Bink's movies play through XAudio2 today, `xaudio2/`). Shared mode
//! only, at 48 kHz, PCM or float, polled or event-driven: frames committed
//! with `ReleaseBuffer` wait in the stream's queue (its padding) and the
//! clock (`output.rs`) takes 480 of them every 10 ms. The answers follow
//! Windows' documented ones (`AUDCLNT_E_*`), with Windows' default period
//! as both the default and the minimum one (10 ms: the clock's), a latency
//! of one period, and a buffer of at least two periods.
//!
//! `IAudioClient2` and `IAudioClient3` are not served (`QueryInterface` says
//! so once in the log); neither are volume or session interfaces.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::{Arc, Mutex};

use windows_sys::core::GUID;

use super::output::{self, Running, Source};
use super::stats;
use super::{
    AUDCLNT_E_ALREADY_INITIALIZED, AUDCLNT_E_BUFFER_OPERATION_PENDING, AUDCLNT_E_BUFFER_TOO_LARGE,
    AUDCLNT_E_EVENTHANDLE_NOT_EXPECTED, AUDCLNT_E_EVENTHANDLE_NOT_SET, AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED,
    AUDCLNT_E_INVALID_SIZE, AUDCLNT_E_NOT_INITIALIZED, AUDCLNT_E_NOT_STOPPED, AUDCLNT_E_OUT_OF_ORDER,
    AUDCLNT_E_UNSUPPORTED_FORMAT, AUDCLNT_E_WRONG_ENDPOINT_TYPE, Class, E_INVALIDARG, E_NOINTERFACE, E_POINTER, Format,
    IID_IAUDIOCAPTURECLIENT, IID_IAUDIOCLIENT, IID_IAUDIOCLOCK, IID_IAUDIORENDERCLIENT, Object, PERIOD_FRAMES,
    PERIOD_HNS, RATE, S_FALSE, S_OK, Unknown, data, first_time, guid_at, hand_out, lock, refused,
};

// `AUDCLNT_SHAREMODE`, stream flags, buffer flags.
const SHARED: i32 = 0;
const EXCLUSIVE: i32 = 1;
const STREAMFLAGS_LOOPBACK: u32 = 0x0002_0000;
const STREAMFLAGS_EVENTCALLBACK: u32 = 0x0004_0000;
const STREAMFLAGS_AUTOCONVERTPCM: u32 = 0x8000_0000;
const BUFFERFLAGS_SILENT: u32 = 0x2;
/// `AUDIOCLOCK_CHARACTERISTIC_FIXED_FREQ`.
const CLOCK_FIXED_FREQUENCY: u32 = 1;
/// The longest buffer a shared stream gets: two seconds.
const MOST_FRAMES: u64 = 2 * RATE as u64;

/// A new client, as `IMMDevice::Activate` hands it out.
pub(super) fn new() -> *mut c_void {
    hand_out(&CLIENT, Client { shared: Arc::new(Shared { stream: Mutex::new(None) }), running: Mutex::new(None) })
}

struct Client {
    shared: Arc<Shared>,
    /// Set while started; dropping it stops the clock's pulls (and so with
    /// the client's last reference).
    running: Mutex<Option<Running>>,
}

/// What the client and its services share.
struct Shared {
    /// `None` until `Initialize`.
    stream: Mutex<Option<Stream>>,
}

struct Stream {
    format: Format,
    flags: u32,
    /// The buffer's size in frames.
    frames: u32,
    event: usize,
    /// Committed bytes the clock has not played yet: the padding.
    queue: VecDeque<u8>,
    /// What `GetBuffer` hands out, `frames` long, 16-byte aligned (callers
    /// write samples through it).
    staging: Box<[u128]>,
    /// Frames asked by a `GetBuffer` not released yet.
    pending: Option<u32>,
    /// Frames played since the start or the last `Reset`.
    played: u64,
}

impl Stream {
    fn padding(&self) -> u32 {
        (self.queue.len() / self.format.block()) as u32
    }
}

/// The first `bytes` of a staging buffer.
fn staged(staging: &[u128], bytes: usize) -> &[u8] {
    assert!(bytes <= size_of_val(staging));
    // SAFETY: within the buffer, read as bytes.
    unsafe { std::slice::from_raw_parts(staging.as_ptr().cast::<u8>(), bytes) }
}

impl Source for Shared {
    fn period(&self, mix: &mut [f32]) -> usize {
        let mut stream = lock(&self.stream);
        let Some(stream) = stream.as_mut() else { return 0 };
        let block = stream.format.block();
        let bytes = (stream.queue.len() / block).min(PERIOD_FRAMES) * block;
        output::add_frames(&stream.format, &stream.queue.make_contiguous()[..bytes], mix);
        stream.queue.drain(..bytes);
        stream.played += (bytes / block) as u64;
        stream.event
    }
}

impl Class for Client {
    const NAME: &'static str = "IAudioClient";
    const IIDS: &'static [u128] = &[IID_IAUDIOCLIENT];
}

#[repr(C)]
struct ClientMethods {
    unknown: Unknown<Client>,
    initialize: unsafe extern "win64" fn(*mut Object<Client>, i32, u32, i64, i64, *const c_void, *const GUID) -> i32,
    get_buffer_size: unsafe extern "win64" fn(*mut Object<Client>, *mut u32) -> i32,
    get_stream_latency: unsafe extern "win64" fn(*mut Object<Client>, *mut i64) -> i32,
    get_current_padding: unsafe extern "win64" fn(*mut Object<Client>, *mut u32) -> i32,
    is_format_supported: unsafe extern "win64" fn(*mut Object<Client>, i32, *const c_void, *mut *mut c_void) -> i32,
    get_mix_format: unsafe extern "win64" fn(*mut Object<Client>, *mut *mut c_void) -> i32,
    get_device_period: unsafe extern "win64" fn(*mut Object<Client>, *mut i64, *mut i64) -> i32,
    start: unsafe extern "win64" fn(*mut Object<Client>) -> i32,
    stop: unsafe extern "win64" fn(*mut Object<Client>) -> i32,
    reset: unsafe extern "win64" fn(*mut Object<Client>) -> i32,
    set_event_handle: unsafe extern "win64" fn(*mut Object<Client>, *mut c_void) -> i32,
    get_service: unsafe extern "win64" fn(*mut Object<Client>, *const GUID, *mut *mut c_void) -> i32,
}

static CLIENT: ClientMethods = ClientMethods {
    unknown: Unknown::METHODS,
    initialize,
    get_buffer_size,
    get_stream_latency,
    get_current_padding,
    is_format_supported,
    get_mix_format,
    get_device_period,
    start,
    stop,
    reset,
    set_event_handle,
    get_service,
};

/// Whether a shared stream can be had in `format`: what the output mixes.
fn playable(format: &Format) -> bool {
    format.rate == RATE
}

/// Runs `f` on the initialized stream, `AUDCLNT_E_NOT_INITIALIZED` before.
fn with_stream(shared: &Shared, f: impl FnOnce(&mut Stream) -> i32) -> i32 {
    lock(&shared.stream).as_mut().map_or(AUDCLNT_E_NOT_INITIALIZED, f)
}

unsafe extern "win64" fn initialize(
    this: *mut Object<Client>,
    mode: i32,
    flags: u32,
    duration: i64,
    _periodicity: i64,
    format: *const c_void,
    _session: *const GUID,
) -> i32 {
    // SAFETY: one of our clients; the caller's format (null is answered).
    let (client, asked) = unsafe { (data(this), Format::read(format)) };
    if format.is_null() {
        return E_POINTER;
    }
    let mut stream = lock(&client.shared.stream);
    if stream.is_some() {
        return AUDCLNT_E_ALREADY_INITIALIZED;
    }
    match mode {
        SHARED => {}
        EXCLUSIVE => return AUDCLNT_E_EXCLUSIVE_MODE_NOT_ALLOWED,
        _ => return E_INVALIDARG,
    }
    if flags & STREAMFLAGS_LOOPBACK != 0 {
        if first_time("loopback".into()) {
            tracing::info!("WASAPI: a loopback stream asked for and refused (no capture here)");
        }
        return E_INVALIDARG;
    }
    let Some(format) = asked.filter(playable) else {
        if first_time(format!("client format {asked:?}")) {
            tracing::info!(format = ?asked, autoconvert = flags & STREAMFLAGS_AUTOCONVERTPCM != 0, "WASAPI: a stream format refused (48 kHz PCM or float only)");
        }
        return AUDCLNT_E_UNSUPPORTED_FORMAT;
    };
    let asked_frames = (duration.max(0) as u128 * u128::from(RATE)).div_ceil(10_000_000) as u64;
    let frames = asked_frames.clamp(2 * PERIOD_FRAMES as u64, MOST_FRAMES) as u32;
    let bytes = frames as usize * format.block();
    tracing::info!(rate = format.rate, channels = format.channels, bits = format.bits, float = format.float, frames,
        events = flags & STREAMFLAGS_EVENTCALLBACK != 0, "WASAPI: a shared stream");
    *stream = Some(Stream {
        format,
        flags,
        frames,
        event: 0,
        queue: VecDeque::with_capacity(bytes),
        staging: vec![0; bytes.div_ceil(size_of::<u128>())].into_boxed_slice(),
        pending: None,
        played: 0,
    });
    S_OK
}

unsafe extern "win64" fn get_buffer_size(this: *mut Object<Client>, out: *mut u32) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: one of our clients; the caller's out pointer.
    with_stream(&unsafe { data(this) }.shared, |s| {
        unsafe { out.write(s.frames) };
        S_OK
    })
}

unsafe extern "win64" fn get_stream_latency(this: *mut Object<Client>, out: *mut i64) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: one of our clients; the caller's out pointer.
    with_stream(&unsafe { data(this) }.shared, |_| {
        unsafe { out.write(PERIOD_HNS) };
        S_OK
    })
}

unsafe extern "win64" fn get_current_padding(this: *mut Object<Client>, out: *mut u32) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: one of our clients; the caller's out pointer.
    with_stream(&unsafe { data(this) }.shared, |s| {
        unsafe { out.write(s.padding()) };
        S_OK
    })
}

/// `IsFormatSupported(mode, format, closest)`: `S_OK` for what a shared
/// stream takes, `S_FALSE` with the mix format as the closest match for
/// another rate, `AUDCLNT_E_UNSUPPORTED_FORMAT` for what is not PCM or float
/// and for exclusive mode.
unsafe extern "win64" fn is_format_supported(_this: *mut Object<Client>, mode: i32, format: *const c_void, closest: *mut *mut c_void) -> i32 {
    if format.is_null() || (mode == SHARED && closest.is_null()) {
        return E_POINTER;
    }
    if !closest.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { closest.write(std::ptr::null_mut()) };
    }
    match mode {
        SHARED => {}
        EXCLUSIVE => return AUDCLNT_E_UNSUPPORTED_FORMAT,
        _ => return E_INVALIDARG,
    }
    // SAFETY: the caller's format.
    match unsafe { Format::read(format) } {
        Some(f) if playable(&f) => S_OK,
        Some(_) => {
            // SAFETY: as above; the caller frees the match with CoTaskMemFree.
            unsafe { closest.write(Format::MIX.in_task_memory()) };
            S_FALSE
        }
        None => AUDCLNT_E_UNSUPPORTED_FORMAT,
    }
}

unsafe extern "win64" fn get_mix_format(_this: *mut Object<Client>, out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's out pointer; the caller frees the format with CoTaskMemFree.
    unsafe { out.write(Format::MIX.in_task_memory()) };
    S_OK
}

unsafe extern "win64" fn get_device_period(_this: *mut Object<Client>, default: *mut i64, minimum: *mut i64) -> i32 {
    if default.is_null() && minimum.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's out pointers, each null or writable.
    unsafe {
        crate::put(default, PERIOD_HNS);
        crate::put(minimum, PERIOD_HNS);
    }
    S_OK
}

unsafe extern "win64" fn start(this: *mut Object<Client>) -> i32 {
    // SAFETY: one of our clients.
    let client = unsafe { data(this) };
    let mut running = lock(&client.running);
    let event = {
        let stream = lock(&client.shared.stream);
        let Some(stream) = stream.as_ref() else { return AUDCLNT_E_NOT_INITIALIZED };
        if running.is_some() {
            return AUDCLNT_E_NOT_STOPPED;
        }
        if stream.flags & STREAMFLAGS_EVENTCALLBACK != 0 && stream.event == 0 {
            return AUDCLNT_E_EVENTHANDLE_NOT_SET;
        }
        stream.event
    };
    *running = Some(output::start(client.shared.clone(), event));
    S_OK
}

unsafe extern "win64" fn stop(this: *mut Object<Client>) -> i32 {
    // SAFETY: one of our clients.
    let client = unsafe { data(this) };
    let mut running = lock(&client.running);
    if lock(&client.shared.stream).is_none() {
        return AUDCLNT_E_NOT_INITIALIZED;
    }
    match running.take() {
        Some(r) => {
            drop(r);
            S_OK
        }
        None => S_FALSE,
    }
}

unsafe extern "win64" fn reset(this: *mut Object<Client>) -> i32 {
    // SAFETY: one of our clients.
    let client = unsafe { data(this) };
    stats::reset(false);
    let running = lock(&client.running);
    with_stream(&client.shared, |s| {
        if running.is_some() {
            return AUDCLNT_E_NOT_STOPPED;
        }
        if s.pending.is_some() {
            return AUDCLNT_E_BUFFER_OPERATION_PENDING;
        }
        s.queue.clear();
        s.played = 0;
        S_OK
    })
}

unsafe extern "win64" fn set_event_handle(this: *mut Object<Client>, event: *mut c_void) -> i32 {
    // SAFETY: one of our clients.
    with_stream(&unsafe { data(this) }.shared, |s| {
        if s.flags & STREAMFLAGS_EVENTCALLBACK == 0 {
            return AUDCLNT_E_EVENTHANDLE_NOT_EXPECTED;
        }
        if event.is_null() || event == crate::INVALID {
            return E_INVALIDARG;
        }
        s.event = event as usize;
        S_OK
    })
}

unsafe extern "win64" fn get_service(this: *mut Object<Client>, iid: *const GUID, out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: one of our clients; the caller's out pointer and interface id.
    let (client, asked) = unsafe {
        out.write(std::ptr::null_mut());
        (data(this), guid_at(iid.cast()))
    };
    if asked.is_none() {
        return E_POINTER;
    }
    if lock(&client.shared.stream).is_none() {
        return AUDCLNT_E_NOT_INITIALIZED;
    }
    let service = Service { shared: client.shared.clone() };
    let object = match asked {
        Some(IID_IAUDIORENDERCLIENT) => hand_out(&RENDER, Render(service)),
        Some(IID_IAUDIOCLOCK) => hand_out(&CLOCK, Clock(service)),
        Some(IID_IAUDIOCAPTURECLIENT) => return AUDCLNT_E_WRONG_ENDPOINT_TYPE,
        _ => {
            refused(Client::NAME, "GetService", asked);
            return E_NOINTERFACE;
        }
    };
    // SAFETY: as above.
    unsafe { out.write(object) };
    S_OK
}

// The services: they keep the stream's state alive, not the client.

struct Service {
    shared: Arc<Shared>,
}

struct Render(Service);
struct Clock(Service);

impl Class for Render {
    const NAME: &'static str = "IAudioRenderClient";
    const IIDS: &'static [u128] = &[IID_IAUDIORENDERCLIENT];
}

impl Class for Clock {
    const NAME: &'static str = "IAudioClock";
    const IIDS: &'static [u128] = &[IID_IAUDIOCLOCK];
}

#[repr(C)]
struct RenderMethods {
    unknown: Unknown<Render>,
    get_buffer: unsafe extern "win64" fn(*mut Object<Render>, u32, *mut *mut u8) -> i32,
    release_buffer: unsafe extern "win64" fn(*mut Object<Render>, u32, u32) -> i32,
}

#[repr(C)]
struct ClockMethods {
    unknown: Unknown<Clock>,
    get_frequency: unsafe extern "win64" fn(*mut Object<Clock>, *mut u64) -> i32,
    get_position: unsafe extern "win64" fn(*mut Object<Clock>, *mut u64, *mut u64) -> i32,
    get_characteristics: unsafe extern "win64" fn(*mut Object<Clock>, *mut u32) -> i32,
}

static RENDER: RenderMethods = RenderMethods { unknown: Unknown::METHODS, get_buffer, release_buffer };
static CLOCK: ClockMethods = ClockMethods { unknown: Unknown::METHODS, get_frequency, get_position, get_characteristics };

/// `GetBuffer(frames, out)`: room for `frames` in the staging buffer, which
/// `ReleaseBuffer` commits to the queue.
unsafe extern "win64" fn get_buffer(this: *mut Object<Render>, frames: u32, out: *mut *mut u8) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: one of our render clients; the caller's out pointer.
    unsafe { out.write(std::ptr::null_mut()) };
    with_stream(&unsafe { data(this) }.0.shared, |s| {
        if s.pending.is_some() {
            return AUDCLNT_E_OUT_OF_ORDER;
        }
        if frames > s.frames - s.padding() {
            return AUDCLNT_E_BUFFER_TOO_LARGE;
        }
        if frames > 0 {
            s.pending = Some(frames);
            // SAFETY: as above; the staging buffer lives as long as the
            // stream, which the service keeps.
            unsafe { out.write(s.staging.as_mut_ptr().cast()) };
        }
        S_OK
    })
}

unsafe extern "win64" fn release_buffer(this: *mut Object<Render>, frames: u32, flags: u32) -> i32 {
    // SAFETY: one of our render clients.
    with_stream(&unsafe { data(this) }.0.shared, |s| {
        let Some(asked) = s.pending else {
            return if frames == 0 { S_OK } else { AUDCLNT_E_OUT_OF_ORDER };
        };
        if frames > asked {
            return AUDCLNT_E_INVALID_SIZE;
        }
        let bytes = frames as usize * s.format.block();
        if flags & BUFFERFLAGS_SILENT != 0 {
            s.queue.extend(std::iter::repeat_n(silence(&s.format), bytes));
        } else {
            s.queue.extend(staged(&s.staging, bytes));
        }
        s.pending = None;
        S_OK
    })
}

/// A byte of silence in `format`: 8-bit PCM is unsigned.
fn silence(format: &Format) -> u8 {
    if !format.float && format.bits == 8 { 0x80 } else { 0 }
}

/// The stream's byte rate, as Windows counts a shared stream's position.
unsafe extern "win64" fn get_frequency(this: *mut Object<Clock>, out: *mut u64) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: one of our clocks; the caller's out pointer.
    with_stream(&unsafe { data(this) }.0.shared, |s| {
        unsafe { out.write(u64::from(s.format.rate) * s.format.block() as u64) };
        S_OK
    })
}

/// The bytes played, and when: the performance counter in 100 ns units
/// (sunset-linux-rt's counter is the monotonic clock in those units).
unsafe extern "win64" fn get_position(this: *mut Object<Clock>, position: *mut u64, counter: *mut u64) -> i32 {
    if position.is_null() {
        return E_POINTER;
    }
    // SAFETY: one of our clocks; the caller's out pointers.
    with_stream(&unsafe { data(this) }.0.shared, |s| {
        let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // SAFETY: a clock read into a local.
        unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
        unsafe {
            position.write(s.played * s.format.block() as u64);
            crate::put(counter, now.tv_sec as u64 * 10_000_000 + now.tv_nsec as u64 / 100);
        }
        S_OK
    })
}

unsafe extern "win64" fn get_characteristics(_this: *mut Object<Clock>, out: *mut u32) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's out pointer.
    unsafe { out.write(CLOCK_FIXED_FREQUENCY) };
    S_OK
}
