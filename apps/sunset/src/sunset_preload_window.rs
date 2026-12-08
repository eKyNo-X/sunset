//! Sunset Linux: `sunset play`'s preload window on Linux, drawn with SDL3 over the title's splash screen.
//!
//! Why: the preload window of this engine (`super::window`, GDI on a window of its own) never
//! reaches the screen natively: GDI drawing on a window's device context goes nowhere
//! (`crates/sunset-linux-gfx/src/gdi.rs`, module doc) and the SDL window sunset-linux-gfx puts behind its
//! `HWND` is made for Vulkan and never presented, so the Wayland compositor never maps it. In the
//! native runs of this engine with `SUNSET_PRELOAD=1` (pm-04 to pm-13) nothing showed
//! during the preload: the first `sunset_linux` window `place-window.py` placed was the game's.
//!
//! What: the window of branch `sunset_linux` (`sunset_preload_window.rs` there, commits 58ba851 and
//! 5e4582d, after Sunset's `scripts/preload-window.ps1`): the splash cover-fitted, a dark band
//! with the steps, the step's title, a pink-to-orange bar (a sweep while the count is not known),
//! the counts, about how long is left and the time so far, the activity line, and Skip / Quit.
//! Skip (or Enter) plays now; Esc asks first, a second Esc confirms; Quit, or closing the
//! window, quits: [`super::CHOICE`] as this engine's own buttons set it. [`view`] is that
//! file's, unchanged (it knows nothing of the preload); the adapter here is this engine's: the
//! preload runs in this process (the layer's pipeline workers), so there is no process to start
//! or stop and no lines to read; the window reads [`super::update`]'s counts, in this engine's
//! own English words ([`super::lines`]' pieces).
//!
//! The splash: `SplashScreenImage` in `MicrosoftGame.config` beside the title's executable
//! (`SUNSET_MENU_EXE`, which `sunset play` sets), default `xbs_splash.png`;
//! `SUNSET_PRELOAD_SPLASH=<png>` names another. The window has the app id `sunset_linux`, so
//! `tools/linux/place-window.py sunset_linux` puts it on the test screen as it does the game's.
//!
//! - `SUNSET_PRELOAD_WINDOW=0`: this engine's own window (invisible here, see above).

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use super::{CHOICE, ENDED, Progress, STEPS, activity_line, clock, grouped, progress, time_left, update};

/// How long the window stays once every pipeline is made, saying so.
const END_SHOWN: Duration = Duration::from_millis(1200);
/// How often the window is looked at and drawn (when something changed).
const TICK: Duration = Duration::from_millis(50);

/// Shows the window until every listed pipeline is made or the player chooses ([`CHOICE`]).
/// False when no window could be made (or `SUNSET_PRELOAD_WINDOW=0`), before anything is
/// waited for: this engine's own path then runs. A window that fails while open (a panic in its
/// drawing) is closed and the preload's end is waited for, as without a window.
pub(super) fn show() -> bool {
    if std::env::var_os("SUNSET_PRELOAD_WINDOW").is_some_and(|v| v == "0") {
        return false;
    }
    let folder = std::env::var_os("SUNSET_MENU_EXE").map(PathBuf::from).and_then(|exe| exe.parent().map(Path::to_path_buf));
    let splash = folder.as_deref().and_then(splash_image);
    let title = format!("Sunset {}", sunset_hle::build::label());
    let opened = std::panic::catch_unwind(|| view::Window::open(&title, splash.as_deref()));
    let mut window = match opened.unwrap_or_else(|_| Err("it failed while opening".to_owned())) {
        Ok(window) => Some(window),
        Err(e) => {
            println!("(Sunset Linux: the preload window could not be made: {e}. The preload goes on without it.)");
            return false;
        }
    };
    let began = Instant::now();
    let mut ended: Option<Instant> = None;
    loop {
        let now = Instant::now();
        update();
        if ended.is_none() && ENDED.load(Ordering::Relaxed) {
            ended = Some(now);
        }
        let shown = shown(&progress(), now, began, ended.map(|at| at.duration_since(began)));
        let choice = match window.as_mut().map(|w| std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| w.frame(&shown)))) {
            Some(Ok(choice)) => choice,
            Some(Err(_)) => {
                println!("(Sunset Linux: the preload window failed and was closed; the preload goes on.)");
                window = None;
                None
            }
            None => None,
        };
        match choice {
            Some(view::Choice::PlayNow) if ended.is_none() => {
                CHOICE.store(1, Ordering::Relaxed);
                break;
            }
            Some(view::Choice::Quit) if ended.is_none() => {
                CHOICE.store(2, Ordering::Relaxed);
                break;
            }
            // Closed once it had ended: the start goes on.
            Some(_) => break,
            None => {}
        }
        if ended.is_some_and(|at| window.is_none() || now.duration_since(at) >= END_SHOWN) {
            break;
        }
        std::thread::sleep(if window.is_some() { TICK } else { Duration::from_millis(200) });
    }
    true
}

/// What the window shows for `p` at `now`; `end`: every pipeline is made, after how long.
fn shown(p: &Progress, now: Instant, began: Instant, end: Option<Duration>) -> view::Shown {
    let tabs = vec!["Pipeline list".to_owned(), "Pipelines".to_owned()];
    if let Some(after) = end {
        return view::Shown {
            eyebrow: "SHADERS READY".to_owned(),
            note: String::new(),
            step: tabs.len() + 1,
            tabs,
            title: "Starting the game".to_owned(),
            fraction: Some(1.0),
            stats: format!("Pipelines preloaded in {:.1} min.", after.as_secs_f64() / 60.0),
            detail: String::new(),
            skip: None,
            quit: None,
            confirm: String::new(),
            confirm_note: String::new(),
        };
    }
    let title = match p.step {
        0 => "Getting started",
        1 => STEPS[0],
        _ => STEPS[1],
    };
    let mut parts = Vec::new();
    match p.step {
        0 => parts.push("Reading what is already made".to_owned()),
        1 if p.total > 0 => parts.push(format!("{} of {} pipelines so far", grouped(p.done), grouped(p.total))),
        1 => parts.push("Counting".to_owned()),
        _ if p.total > 0 => parts.push(format!("{} of {} pipelines  ({} %)", grouped(p.done), grouped(p.total), p.done * 100 / p.total)),
        _ => parts.push("Counting".to_owned()),
    }
    if let Some(left) = time_left(p, now) {
        parts.push(left);
    }
    parts.push(format!("{} elapsed", clock(now.duration_since(began).as_secs())));
    view::Shown {
        eyebrow: "PRELOADING SHADERS".to_owned(),
        note: String::new(),
        tabs,
        step: p.step,
        title: title.to_owned(),
        // The list is still being read in step 1: its total is not known yet, the bar sweeps.
        fraction: (p.step >= 2 && p.total > 0).then(|| p.done.min(p.total) as f64 / p.total as f64),
        stats: parts.join("   \u{00b7}   "),
        detail: activity_line(p, now),
        skip: Some("Play now  \u{203a}".to_owned()),
        quit: Some("Quit".to_owned()),
        confirm: "Esc again: play now  \u{203a}".to_owned(),
        confirm_note: "Play now keeps what is built; the rest is made as the game needs it.".to_owned(),
    }
}

/// The picture behind the window: `SUNSET_PRELOAD_SPLASH`, else the title's splash screen
/// (`SplashScreenImage` in `MicrosoftGame.config`, default `xbs_splash.png`), names matched
/// without regard to case (the dump has `MicrosoftGame.Config`). `None`: a plain window.
fn splash_image(folder: &Path) -> Option<PathBuf> {
    if let Some(file) = std::env::var_os("SUNSET_PRELOAD_SPLASH").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(file));
    }
    let config = find_named(folder, "MicrosoftGame.config").and_then(|p| std::fs::read(p).ok());
    let name = config
        .and_then(|bytes| attribute(&String::from_utf8_lossy(&bytes), "SplashScreenImage"))
        .unwrap_or_else(|| "xbs_splash.png".to_owned());
    let mut at = folder.to_path_buf();
    for part in name.split(['\\', '/']).filter(|p| !p.is_empty() && *p != ".") {
        at = find_named(&at, part)?;
    }
    at.is_file().then_some(at)
}

/// `folder/name`, or the entry of `folder` whose name is `name` in another case.
fn find_named(folder: &Path, name: &str) -> Option<PathBuf> {
    let exact = folder.join(name);
    if exact.exists() {
        return Some(exact);
    }
    std::fs::read_dir(folder)
        .ok()?
        .flatten()
        .find(|e| e.file_name().to_str().is_some_and(|n| n.eq_ignore_ascii_case(name)))
        .map(|e| e.path())
}

/// The value of `name="..."` in `text`.
fn attribute(text: &str, name: &str) -> Option<String> {
    let start = text.find(&format!("{name}=\""))? + name.len() + 2;
    let end = text[start..].find('"')?;
    Some(text[start..start + end].to_owned()).filter(|v| !v.is_empty())
}


pub(super) mod view {
    use std::ffi::{CStr, CString, c_char, c_int, c_void};
    use std::hash::{Hash, Hasher};
    use std::path::Path;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    use sunset_linux::sunset_linux_gfx::{dl, sdl, text};

    /// What the window shows, every string already in the player's language.
    #[derive(Clone, Debug, Default)]
    pub(crate) struct Shown {
        /// The small capitals above the title ("PRELOADING SHADERS"), and a note after it.
        pub eyebrow: String,
        pub note: String,
        /// The steps' short names, on the right of the eyebrow.
        pub tabs: Vec<String>,
        /// The step it is at, from 1 (0: none yet; past the last: all done).
        pub step: usize,
        pub title: String,
        /// How far the step is, 0 to 1; `None`: not known (the bar sweeps).
        pub fraction: Option<f64>,
        /// The counts and times under the bar, and the last line.
        pub stats: String,
        pub detail: String,
        /// The two buttons' labels; `None`: no button (it has ended).
        pub skip: Option<String>,
        pub quit: Option<String>,
        /// What Skip says after one Esc (a second confirms), and the line under it then.
        pub confirm: String,
        pub confirm_note: String,
    }

    /// What the player chose.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) enum Choice {
        /// Skip, Enter, or Esc twice.
        PlayNow,
        /// Quit, or the window closed.
        Quit,
    }

    /// How long an Esc waits for its confirmation.
    const ARMED_FOR: Duration = Duration::from_secs(6);

    type Rgb = (u8, u8, u8);
    /// Sunset's colours (the launcher's, from the NixOS desktop): the band's dark green, the accent
    /// (names kept from the script this window comes from) and its light green.
    pub(super) const INK: Rgb = (16, 22, 16);
    const PINK: Rgb = (124, 182, 104);
    const ORANGE: Rgb = (166, 227, 161);
    const WHITE: Rgb = (255, 255, 255);
    /// White's opacity for the soft and the dim text.
    const SOFT: u32 = 205;
    const DIM: u32 = 115;

    const SDLK_RETURN: u32 = 0x0d;
    const SDLK_ESCAPE: u32 = 0x1b;
    const SDLK_KP_ENTER: u32 = 0x4000_0058;
    const PIXELFORMAT_XRGB8888: u32 = 0x1616_1804;
    const TEXTUREACCESS_STREAMING: c_int = 1;
    const SYSTEM_CURSOR_DEFAULT: c_int = 0;
    const SYSTEM_CURSOR_POINTER: c_int = 11;

    type Filter = unsafe extern "C" fn(*mut c_void, *mut sdl::Event) -> bool;

    /// The SDL3 functions sunset-linux-gfx's `sdl::Api` does not list, from the same library.
    #[derive(Clone, Copy)]
    struct Fns {
        create_renderer: unsafe extern "C" fn(sdl::Window, *const c_char) -> *mut c_void,
        destroy_renderer: unsafe extern "C" fn(*mut c_void),
        renderer_name: unsafe extern "C" fn(*mut c_void) -> *const c_char,
        set_vsync: unsafe extern "C" fn(*mut c_void, c_int) -> bool,
        output_size: unsafe extern "C" fn(*mut c_void, *mut c_int, *mut c_int) -> bool,
        create_texture: unsafe extern "C" fn(*mut c_void, u32, c_int, c_int, c_int) -> *mut c_void,
        destroy_texture: unsafe extern "C" fn(*mut c_void),
        update_texture: unsafe extern "C" fn(*mut c_void, *const c_void, *const c_void, c_int) -> bool,
        render_clear: unsafe extern "C" fn(*mut c_void) -> bool,
        render_texture: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_void, *const c_void) -> bool,
        render_present: unsafe extern "C" fn(*mut c_void) -> bool,
        window_size: unsafe extern "C" fn(sdl::Window, *mut c_int, *mut c_int) -> bool,
        add_watch: unsafe extern "C" fn(Filter, *mut c_void) -> bool,
        remove_watch: unsafe extern "C" fn(Filter, *mut c_void),
        system_cursor: unsafe extern "C" fn(c_int) -> *mut c_void,
        set_cursor: unsafe extern "C" fn(*mut c_void) -> bool,
        destroy_cursor: unsafe extern "C" fn(*mut c_void),
    }

    impl Fns {
        fn load() -> Result<Fns, String> {
            // The library sunset-linux-gfx opened (`sdl::get` has run): the same instance of SDL.
            let library = match dl::Library::loaded(c"libSDL3.so.0") {
                Some(library) => library,
                None => dl::find("SUNSET_SDL3", &["libSDL3.so.0", "libSDL3.so"])?,
            };
            macro_rules! f {
                ($name:expr) => {
                    // SAFETY: the field's type is the function's prototype in SDL 3.4's headers.
                    unsafe { library.func($name) }
                        .ok_or_else(|| format!("{} has no {}", library.path.display(), $name.to_string_lossy()))?
                };
            }
            Ok(Fns {
                create_renderer: f!(c"SDL_CreateRenderer"),
                destroy_renderer: f!(c"SDL_DestroyRenderer"),
                renderer_name: f!(c"SDL_GetRendererName"),
                set_vsync: f!(c"SDL_SetRenderVSync"),
                output_size: f!(c"SDL_GetRenderOutputSize"),
                create_texture: f!(c"SDL_CreateTexture"),
                destroy_texture: f!(c"SDL_DestroyTexture"),
                update_texture: f!(c"SDL_UpdateTexture"),
                render_clear: f!(c"SDL_RenderClear"),
                render_texture: f!(c"SDL_RenderTexture"),
                render_present: f!(c"SDL_RenderPresent"),
                window_size: f!(c"SDL_GetWindowSize"),
                add_watch: f!(c"SDL_AddEventWatch"),
                remove_watch: f!(c"SDL_RemoveEventWatch"),
                system_cursor: f!(c"SDL_CreateSystemCursor"),
                set_cursor: f!(c"SDL_SetCursor"),
                destroy_cursor: f!(c"SDL_DestroyCursor"),
            })
        }
    }

    /// Input for the window, from the event watch.
    #[derive(Clone, Copy, Debug)]
    enum Input {
        /// Pointer positions in window coordinates (SDL's points).
        Motion(f32, f32),
        Leave,
        Click(f32, f32),
        Key(u32),
        Close,
    }

    /// The window the watch listens for (0: none), and what it heard.
    static WATCHED: AtomicU32 = AtomicU32::new(0);
    static INPUT: Mutex<Vec<Input>> = Mutex::new(Vec::new());

    /// SDL's event watch: runs on whichever thread adds an event (SDL's, for input), so it only
    /// copies what concerns the window, and calls nothing of SDL's.
    unsafe extern "C" fn watch(_: *mut c_void, event: *mut sdl::Event) -> bool {
        let id = WATCHED.load(Ordering::Relaxed);
        // SAFETY: SDL passes an event; each arm reads the member its type has.
        let Some(e) = (unsafe { event.as_ref() }) else { return true };
        let input = unsafe {
            match e.kind {
                sdl::EVENT_MOUSE_MOTION if e.motion.window == id => Some(Input::Motion(e.motion.x, e.motion.y)),
                sdl::EVENT_MOUSE_BUTTON_UP if e.button.window == id && e.button.button == sdl::BUTTON_LEFT => {
                    Some(Input::Click(e.button.x, e.button.y))
                }
                sdl::EVENT_KEY_DOWN if e.key.window == id && !e.key.repeat => Some(Input::Key(e.key.key)),
                sdl::EVENT_WINDOW_MOUSE_LEAVE if e.window.window == id => Some(Input::Leave),
                sdl::EVENT_WINDOW_CLOSE_REQUESTED if e.window.window == id => Some(Input::Close),
                _ => None,
            }
        };
        if let Some(input) = input
            && id != 0
        {
            INPUT.lock().unwrap_or_else(|e| e.into_inner()).push(input);
        }
        true
    }

    /// The splash, 8-bit RGB.
    pub(super) struct Image {
        pub width: usize,
        pub height: usize,
        pub rgb: Vec<u8>,
    }

    /// A PNG file as RGB (alpha laid over [`INK`]).
    pub(super) fn decode(path: &Path) -> Result<Image, String> {
        let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
        let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
        decoder.set_transformations(png::Transformations::normalize_to_color8());
        let mut reader = decoder.read_info().map_err(|e| e.to_string())?;
        let mut buffer = vec![0; reader.output_buffer_size().ok_or("too large")?];
        let info = reader.next_frame(&mut buffer).map_err(|e| e.to_string())?;
        let (width, height) = (info.width as usize, info.height as usize);
        let channels = match info.color_type {
            png::ColorType::Grayscale => 1,
            png::ColorType::GrayscaleAlpha => 2,
            png::ColorType::Rgb => 3,
            png::ColorType::Rgba => 4,
            png::ColorType::Indexed => return Err("an indexed PNG was not expanded".into()),
        };
        let mut rgb = Vec::with_capacity(width * height * 3);
        for y in 0..height {
            let row = &buffer[y * info.line_size..][..width * channels];
            for px in row.chunks_exact(channels) {
                let (colour, alpha) = match channels {
                    1 => ((px[0], px[0], px[0]), 255),
                    2 => ((px[0], px[0], px[0]), px[1]),
                    3 => ((px[0], px[1], px[2]), 255),
                    _ => ((px[0], px[1], px[2]), px[3]),
                };
                let mix = |c: u8, ink: u8| ((u32::from(c) * u32::from(alpha) + u32::from(ink) * (255 - u32::from(alpha)) + 127) / 255) as u8;
                rgb.extend_from_slice(&[mix(colour.0, INK.0), mix(colour.1, INK.1), mix(colour.2, INK.2)]);
            }
        }
        Ok(Image { width, height, rgb })
    }

    /// A rectangle in pixels: left, top, width, height.
    type Area = (f32, f32, f32, f32);

    fn inside(area: Option<Area>, (x, y): (f32, f32)) -> bool {
        area.is_some_and(|(left, top, w, h)| x >= left && x < left + w && y >= top && y < top + h)
    }

    pub(crate) struct Window {
        sdl: &'static sdl::Sdl,
        fns: Fns,
        window: usize,
        renderer: usize,
        texture: usize,
        texture_size: (i32, i32),
        pointer: usize,
        arrow: usize,
        /// The cursor last set.
        cursor: usize,
        /// The renderer's output in pixels, and the window in points (input comes in points).
        out: (i32, i32),
        points: (i32, i32),
        image: Option<Image>,
        /// The splash with its band, for the size it was made for.
        back: Option<((i32, i32), Vec<u8>)>,
        frame: Vec<u8>,
        /// What the last frame drew, to draw only what changed.
        drawn: u64,
        /// The bar as shown, easing toward the step's fraction.
        bar: f64,
        mouse: Option<(f32, f32)>,
        /// 0 none, 1 Skip, 2 Quit.
        hover: u8,
        armed: Option<Instant>,
        skip_area: Option<Area>,
        quit_area: Option<Area>,
        opened: Instant,
    }

    impl Window {
        /// Makes the window (16:9, 1120 pixels wide or 62 % of the main screen's width) on SDL's
        /// thread, with SDL's renderer, and draws its first frame. `splash`: its picture.
        pub(crate) fn open(title: &str, splash: Option<&Path>) -> Result<Window, String> {
            let sdl = sdl::get().ok_or("SDL3 is not available (SUNSET_SDL3, SUNSET_LIB)")?;
            let fns = Fns::load()?;
            let image = splash.and_then(|path| match decode(path) {
                Ok(image) => Some(image),
                Err(e) => {
                    println!("(Sunset Linux: the splash {} could not be read: {e})", path.display());
                    None
                }
            });
            let usable = sdl::displays().first().map_or(0, |d| d.usable.w);
            let width = if usable > 0 { 1120.min(usable * 62 / 100) } else { 1120 };
            let height = width * 9 / 16;
            let title = CString::new(title.replace('\0', "")).unwrap_or_default();
            let made = sdl.call(move |api| {
                // SAFETY: SDL's thread; a NUL-terminated title; the renderer is the window's.
                unsafe {
                    let window = (api.SDL_CreateWindow)(title.as_ptr(), width, height, sdl::WINDOW_RESIZABLE);
                    if window.is_null() {
                        return Err(format!("SDL_CreateWindow: {}", api.error()));
                    }
                    let renderer = (fns.create_renderer)(window, std::ptr::null());
                    if renderer.is_null() {
                        let e = api.error();
                        (api.SDL_DestroyWindow)(window);
                        return Err(format!("SDL_CreateRenderer: {e}"));
                    }
                    (fns.set_vsync)(renderer, 1);
                    let name = (fns.renderer_name)(renderer);
                    let name = if name.is_null() { String::new() } else { CStr::from_ptr(name).to_string_lossy().into_owned() };
                    let (mut ow, mut oh, mut pw, mut ph) = (0, 0, 0, 0);
                    (fns.output_size)(renderer, &mut ow, &mut oh);
                    (fns.window_size)(window, &mut pw, &mut ph);
                    let pointer = (fns.system_cursor)(SYSTEM_CURSOR_POINTER) as usize;
                    let arrow = (fns.system_cursor)(SYSTEM_CURSOR_DEFAULT) as usize;
                    let id = (api.SDL_GetWindowID)(window);
                    Ok((window as usize, renderer as usize, id, name, (ow, oh), (pw, ph), pointer, arrow))
                }
            })?;
            let (window, renderer, id, name, out, points, pointer, arrow) = made;
            INPUT.lock().unwrap_or_else(|e| e.into_inner()).clear();
            WATCHED.store(id, Ordering::Relaxed);
            // SAFETY: SDL's thread; `watch` stays for the life of the process.
            sdl.call(move |_| unsafe { (fns.add_watch)(watch, std::ptr::null_mut()) });
            println!("(Sunset Linux: preload window {}x{}, SDL renderer {name})", out.0, out.1);
            let mut window = Window {
                sdl,
                fns,
                window,
                renderer,
                texture: 0,
                texture_size: (0, 0),
                pointer,
                arrow,
                cursor: 0,
                out,
                points,
                image,
                back: None,
                frame: Vec::new(),
                drawn: 0,
                bar: 0.0,
                mouse: None,
                hover: 0,
                armed: None,
                skip_area: None,
                quit_area: None,
                opened: Instant::now(),
            };
            // A Wayland window is shown once it has a frame.
            window.frame(&Shown::default());
            Ok(window)
        }

        /// Reads the input that came, draws `shown` if anything changed, and says what the
        /// player chose, if anything. Called every 50 ms or so.
        pub(crate) fn frame(&mut self, shown: &Shown) -> Option<Choice> {
            let now = Instant::now();
            let buttons = shown.skip.is_some();
            let mut choice = None;
            let inputs = std::mem::take(&mut *INPUT.lock().unwrap_or_else(|e| e.into_inner()));
            for input in inputs {
                match input {
                    Input::Motion(x, y) => self.mouse = Some(self.pixels(x, y)),
                    Input::Leave => self.mouse = None,
                    Input::Click(x, y) => {
                        let at = self.pixels(x, y);
                        if buttons && inside(self.skip_area, at) {
                            choice = Some(Choice::PlayNow);
                        } else if shown.quit.is_some() && inside(self.quit_area, at) {
                            choice = Some(Choice::Quit);
                        }
                    }
                    Input::Key(SDLK_ESCAPE) if buttons => {
                        if self.armed.is_some_and(|at| now.duration_since(at) < ARMED_FOR) {
                            choice = Some(Choice::PlayNow);
                        } else {
                            self.armed = Some(now);
                        }
                    }
                    Input::Key(SDLK_RETURN | SDLK_KP_ENTER) if buttons => choice = Some(Choice::PlayNow),
                    Input::Key(_) => self.armed = None,
                    Input::Close => choice = Some(Choice::Quit),
                }
            }
            if self.armed.is_some_and(|at| now.duration_since(at) >= ARMED_FOR) || !buttons {
                self.armed = None;
            }
            self.hover = match self.mouse {
                Some(at) if buttons && inside(self.skip_area, at) => 1,
                Some(at) if shown.quit.is_some() && inside(self.quit_area, at) => 2,
                _ => 0,
            };
            match shown.fraction {
                // A step that went back starts again from there; otherwise the bar eases toward it.
                Some(target) if target < self.bar - 0.05 => self.bar = target,
                // (Close enough is there: the percentage reaches 100.)
                Some(target) if (target - self.bar).abs() < 0.004 => self.bar = target,
                Some(target) => self.bar += (target - self.bar) * 0.15,
                None => self.bar = 0.0,
            }
            if self.out.0 > 0 && self.out.1 > 0 {
                let sweep = self.sweep(shown);
                let mut key = std::hash::DefaultHasher::new();
                (self.out, self.hover, self.armed.is_some(), sweep).hash(&mut key);
                ((self.bar * 10_000.0) as i64, format!("{shown:?}")).hash(&mut key);
                let key = key.finish();
                if key != self.drawn {
                    self.drawn = key;
                    self.render(shown, sweep);
                    self.present();
                }
            } else {
                self.present();
            }
            choice
        }

        /// A point of the window (SDL's points) in the frame's pixels.
        fn pixels(&self, x: f32, y: f32) -> (f32, f32) {
            let scale = |pixels: i32, points: i32| if points > 0 { pixels as f32 / points as f32 } else { 1.0 };
            (x * scale(self.out.0, self.points.0), y * scale(self.out.1, self.points.1))
        }

        /// Where the sweeping segment is, in thousandths of its course, while there is no fraction.
        fn sweep(&self, shown: &Shown) -> Option<u32> {
            (shown.fraction.is_none() && shown.skip.is_some())
                .then(|| ((self.opened.elapsed().as_secs_f64() / 1.6).fract() * 1000.0) as u32)
        }

        fn render(&mut self, shown: &Shown, sweep: Option<u32>) {
            let (w, h) = self.out;
            if self.back.as_ref().map(|b| b.0) != Some((w, h)) {
                self.back = Some(((w, h), background(w, h, self.image.as_ref())));
            }
            let back = self.back.as_ref().map(|b| b.1.as_slice()).unwrap_or_default();
            self.frame.clear();
            self.frame.extend_from_slice(back);
            let mut canvas = Canvas { w, h, px: &mut self.frame };
            let armed = self.armed.is_some();
            let (skip, quit) = draw(&mut canvas, shown, self.bar, sweep, self.hover, armed);
            self.skip_area = skip;
            self.quit_area = quit;
        }

        /// Puts the frame on the screen (when there is one of the window's size) and reads the
        /// window's size back.
        fn present(&mut self) {
            let size = self.out;
            let frame = std::mem::take(&mut self.frame);
            let (fns, window, renderer, texture, texture_size) = (self.fns, self.window, self.renderer, self.texture, self.texture_size);
            let cursor = if self.hover != 0 { self.pointer } else { self.arrow };
            let set_cursor = (cursor != self.cursor && cursor != 0).then_some(cursor);
            let (frame, texture, texture_size, out, points) = self.sdl.call(move |_| {
                // SAFETY: SDL's thread; the renderer and texture are this window's; the frame
                // holds `size` pixels of 4 bytes, rows packed.
                unsafe {
                    let renderer = renderer as *mut c_void;
                    let mut texture = texture as *mut c_void;
                    let mut texture_size = texture_size;
                    let whole = size.0 > 0 && size.1 > 0 && frame.len() == size.0 as usize * size.1 as usize * 4;
                    if whole && (texture.is_null() || texture_size != size) {
                        if !texture.is_null() {
                            (fns.destroy_texture)(texture);
                        }
                        texture = (fns.create_texture)(renderer, PIXELFORMAT_XRGB8888, TEXTUREACCESS_STREAMING, size.0, size.1);
                        texture_size = size;
                    }
                    if whole && !texture.is_null() {
                        (fns.update_texture)(texture, std::ptr::null(), frame.as_ptr().cast(), size.0 * 4);
                        (fns.render_clear)(renderer);
                        (fns.render_texture)(renderer, texture, std::ptr::null(), std::ptr::null());
                        (fns.render_present)(renderer);
                    }
                    if let Some(cursor) = set_cursor {
                        (fns.set_cursor)(cursor as *mut c_void);
                    }
                    let (mut ow, mut oh, mut pw, mut ph) = (0, 0, 0, 0);
                    (fns.output_size)(renderer, &mut ow, &mut oh);
                    (fns.window_size)(window as sdl::Window, &mut pw, &mut ph);
                    (frame, texture as usize, texture_size, (ow, oh), (pw, ph))
                }
            });
            self.frame = frame;
            self.texture = texture;
            self.texture_size = texture_size;
            if let Some(cursor) = set_cursor {
                self.cursor = cursor;
            }
            if out != self.out {
                // Drawn again at the new size on the next call.
                self.drawn = 0;
            }
            self.out = out;
            self.points = points;
        }
    }

    impl Drop for Window {
        fn drop(&mut self) {
            WATCHED.store(0, Ordering::Relaxed);
            let (fns, window, renderer, texture, pointer, arrow) = (self.fns, self.window, self.renderer, self.texture, self.pointer, self.arrow);
            self.sdl.call(move |api| {
                // SAFETY: SDL's thread; everything here is this window's, destroyed once.
                unsafe {
                    (fns.remove_watch)(watch, std::ptr::null_mut());
                    if arrow != 0 {
                        (fns.set_cursor)(arrow as *mut c_void);
                    }
                    if texture != 0 {
                        (fns.destroy_texture)(texture as *mut c_void);
                    }
                    (fns.destroy_renderer)(renderer as *mut c_void);
                    (api.SDL_DestroyWindow)(window as sdl::Window);
                    for cursor in [pointer, arrow] {
                        if cursor != 0 {
                            (fns.destroy_cursor)(cursor as *mut c_void);
                        }
                    }
                }
            });
            INPUT.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
    }

    /// A frame being drawn: 4 bytes a pixel, blue, green, red, unused (SDL's XRGB8888, and the
    /// order sunset-linux-gfx's text writes), rows packed, top first.
    pub(super) struct Canvas<'a> {
        pub w: i32,
        pub h: i32,
        pub px: &'a mut [u8],
    }

    impl Canvas<'_> {
        /// Lays `colour` over pixel (`x`, `y`) at opacity `alpha` (0 to 255).
        fn blend(&mut self, x: i32, y: i32, colour: Rgb, alpha: u32) {
            if alpha == 0 || x < 0 || y < 0 || x >= self.w || y >= self.h {
                return;
            }
            let at = (y as usize * self.w as usize + x as usize) * 4;
            let alpha = alpha.min(255);
            for (i, c) in [colour.2, colour.1, colour.0].into_iter().enumerate() {
                let old = u32::from(self.px[at + i]);
                self.px[at + i] = ((old * (255 - alpha) + u32::from(c) * alpha + 127) / 255) as u8;
            }
        }
    }

    /// How much of pixel (`px`, `py`) (its centre) a pill (a rectangle with round ends) covers, 0 to 1.
    pub(super) fn pill_cover(px: f32, py: f32, (x, y, w, h): Area) -> f32 {
        let r = h / 2.0;
        let w = w.max(h);
        // (`max`, not `clamp`: for a pill as short as it is high the ends meet, and rounding may
        // put the right one a hair left of the left one.)
        let (cx, cy) = ((px + 0.5).max(x + r).min((x + w - r).max(x + r)), y + r);
        let d = ((px + 0.5 - cx).powi(2) + (py + 0.5 - cy).powi(2)).sqrt();
        (r - d + 0.5).clamp(0.0, 1.0)
    }

    /// A pill filled with `colour(x)`, inside `clip` if given.
    fn pill(c: &mut Canvas, area: Area, clip: Option<Area>, alpha: u32, colour: impl Fn(f32) -> Rgb) {
        let (x, y, w, h) = (area.0, area.1, area.2.max(area.3), area.3);
        for py in y.floor() as i32..(y + h).ceil() as i32 {
            for px in x.floor() as i32..(x + w).ceil() as i32 {
                let mut cover = pill_cover(px as f32, py as f32, area);
                if let Some(clip) = clip {
                    cover *= pill_cover(px as f32, py as f32, clip);
                }
                if cover > 0.0 {
                    c.blend(px, py, colour(px as f32), (cover * alpha as f32).round() as u32);
                }
            }
        }
    }

    fn lerp(a: Rgb, b: Rgb, t: f32) -> Rgb {
        let t = t.clamp(0.0, 1.0);
        let mix = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
        (mix(a.0, b.0), mix(a.1, b.1), mix(a.2, b.2))
    }

    /// A font of sunset-linux-gfx's GDI text at `size` pixels (the em), Segoe UI's stand-in (or
    /// Consolas', `mono`). CJK characters come from its linked face.
    fn font(size: f32, weight: i32, mono: bool) -> Option<std::sync::Arc<text::Sized>> {
        text::sized(&text::Request {
            height: -(size.round() as i32).max(6),
            width: 0,
            weight,
            italic: false,
            charset: 0,
            face: if mono { "Consolas" } else { "Segoe UI" }.to_owned(),
        })
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    /// `s` cut to `max` pixels, an ellipsis ending what was cut.
    fn fit(font: &text::Sized, s: &str, max: f32) -> String {
        if font.width(&wide(s)) as f32 <= max {
            return s.to_owned();
        }
        let mut chars: Vec<char> = s.chars().collect();
        while !chars.is_empty() {
            chars.pop();
            let cut: String = chars.iter().collect::<String>().trim_end().to_owned() + "\u{2026}";
            if font.width(&wide(&cut)) as f32 <= max {
                return cut;
            }
        }
        String::new()
    }

    /// Draws `s` with the top of its cell at (`x`, `y`), in `colour` at `alpha`, with the
    /// script's shadow `shadow` pixels down and right; returns its width.
    #[allow(clippy::too_many_arguments)]
    fn write(c: &mut Canvas, font: &text::Sized, s: &str, x: f32, y: f32, colour: Rgb, alpha: u32, shadow: i32) -> f32 {
        let units = wide(s);
        let width = font.width(&units);
        if units.is_empty() || width <= 0 {
            return 0.0;
        }
        // The glyphs' coverage, drawn white on black, then laid on the frame.
        let (mx, my) = (font.height / 2 + 2, font.height / 3 + 2);
        let (mw, mh) = (width + 2 * mx, font.height + 2 * my);
        let mut mask = vec![0u8; mw as usize * mh as usize * 4];
        let mut target = text::Target { pixels: &mut mask, width: mw, height: mh, stride: mw as usize * 4, top_down: true };
        font.draw(&mut target, mx, my, &units, 0x00ff_ffff);
        let (x0, y0) = (x.round() as i32 - mx, y.round() as i32 - my);
        for (offset, colour, alpha) in [(shadow, (0, 0, 0), 150 * alpha / 255), (0, colour, alpha)] {
            for row in 0..mh {
                for column in 0..mw {
                    let cover = u32::from(mask[(row * mw + column) as usize * 4]);
                    if cover > 0 {
                        c.blend(x0 + column + offset, y0 + row + offset, colour, cover * alpha / 255);
                    }
                }
            }
        }
        width as f32
    }

    /// The splash cover-fitted to `w` x `h` (or [`INK`] alone), with the dark band the text sits on.
    pub(super) fn background(w: i32, h: i32, image: Option<&Image>) -> Vec<u8> {
        let (w, h) = (w.max(1) as usize, h.max(1) as usize);
        let mut px = Vec::with_capacity(w * h * 4);
        for _ in 0..w * h {
            px.extend_from_slice(&[INK.2, INK.1, INK.0, 255]);
        }
        if let Some(image) = image.filter(|i| i.width > 0 && i.height > 0) {
            // Cover-fitted, unless the window is much wider than the picture (a tiling compositor
            // stretches it over a 32:9 screen): then the picture fills the height, centred, and
            // the sides stay ink, the picture's edges fading into them.
            let wide = w as f32 / h as f32 > image.width as f32 / image.height as f32 * 1.25;
            let k = if wide { h as f32 / image.height as f32 } else { (w as f32 / image.width as f32).max(h as f32 / image.height as f32) };
            let span = (image.width as f32 * k).round() as usize;
            let x0 = if wide { (w - span.min(w)) / 2 } else { 0 };
            let x1 = if wide { x0 + span.min(w) } else { w };
            let fade = if wide { (span / 12).max(1) } else { 1 };
            let columns = taps(image.width, w, k, (w as f32 - image.width as f32 * k) / 2.0);
            let rows = taps(image.height, h, k, (h as f32 - image.height as f32 * k) / 2.0);
            // Across first (each source row to `w`), then down.
            let mut across = vec![0f32; image.height * w * 3];
            for y in 0..image.height {
                let src = &image.rgb[y * image.width * 3..][..image.width * 3];
                for (x, (first, weights)) in columns.iter().enumerate() {
                    let mut sum = [0f32; 3];
                    for (i, wt) in weights.iter().enumerate() {
                        let s = &src[(first + i) * 3..][..3];
                        for ch in 0..3 {
                            sum[ch] += f32::from(s[ch]) * wt;
                        }
                    }
                    across[(y * w + x) * 3..][..3].copy_from_slice(&sum);
                }
            }
            for (y, (first, weights)) in rows.iter().enumerate() {
                for x in x0..x1 {
                    let mut sum = [0f32; 3];
                    for (i, wt) in weights.iter().enumerate() {
                        let s = &across[((first + i) * w + x) * 3..][..3];
                        for ch in 0..3 {
                            sum[ch] += s[ch] * wt;
                        }
                    }
                    let at = (y * w + x) * 4;
                    // towards the sides of a picture narrower than the window, into the ink
                    let edge = (x - x0).min(x1 - 1 - x);
                    let t = if wide { (edge as f32 / fade as f32).min(1.0) } else { 1.0 };
                    let ink = [INK.0 as f32, INK.1 as f32, INK.2 as f32];
                    px[at] = (sum[2] * t + ink[2] * (1.0 - t)).round().clamp(0.0, 255.0) as u8;
                    px[at + 1] = (sum[1] * t + ink[1] * (1.0 - t)).round().clamp(0.0, 255.0) as u8;
                    px[at + 2] = (sum[0] * t + ink[0] * (1.0 - t)).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
        // The band: from 58 % of the height, ink from clear to 222 at 42 % of it, 246 at the bottom.
        let top = (h as f32 * 0.58) as usize;
        for y in top..h {
            let t = (y - top) as f32 / (h - top).max(1) as f32;
            let a = if t < 0.42 { 222.0 * t / 0.42 } else { 222.0 + 24.0 * (t - 0.42) / 0.58 };
            let a = a.round() as u32;
            for x in 0..w {
                let at = (y * w + x) * 4;
                for (i, ink) in [INK.2, INK.1, INK.0].into_iter().enumerate() {
                    px[at + i] = ((u32::from(px[at + i]) * (255 - a) + u32::from(ink) * a + 127) / 255) as u8;
                }
            }
        }
        px
    }

    /// For each of `out` pixels along an axis, the first source pixel and the weights of those
    /// from it: a triangle filter as wide as a source pixel when enlarging, as an output pixel
    /// when reducing. Output pixel `o` is at source position `(o + 0.5 - offset) / k`.
    pub(super) fn taps(source: usize, out: usize, k: f32, offset: f32) -> Vec<(usize, Vec<f32>)> {
        let support = (1.0 / k).max(1.0);
        (0..out)
            .map(|o| {
                let centre = (o as f32 + 0.5 - offset) / k;
                let first = ((centre - support).floor().max(0.0) as usize).min(source - 1);
                let last = ((centre + support).ceil().max(0.0) as usize).clamp(first + 1, source);
                let mut weights: Vec<f32> =
                    (first..last).map(|i| (1.0 - ((i as f32 + 0.5 - centre).abs() / support)).max(0.0)).collect();
                let sum: f32 = weights.iter().sum();
                if sum > 0.0 {
                    weights.iter_mut().for_each(|w| *w /= sum);
                } else {
                    // Past the picture's edge: its nearest pixel.
                    weights.iter_mut().for_each(|w| *w = 0.0);
                    weights[0] = 1.0;
                }
                (first, weights)
            })
            .collect()
    }

    /// Draws the band's contents for `shown` (the layout of the window script, from the bottom up,
    /// in units of 1/1120 of a 16:9 window); returns where Skip and Quit are.
    pub(super) fn draw(c: &mut Canvas, shown: &Shown, bar: f64, sweep: Option<u32>, hover: u8, armed: bool) -> (Option<Area>, Option<Area>) {
        let (w, h) = (c.w as f32, c.h as f32);
        let u = (w / 1120.0).min(h / 630.0);
        let pad = 40.0 * u;
        let span = w - 2.0 * pad;
        let bar_h = (6.0 * u).max(3.0);
        let y_detail = h - pad - 14.0 * u;
        let y_stats = y_detail - 34.0 * u;
        let y_bar = y_stats - 20.0 * u;
        let y_title = y_bar - 50.0 * u;
        let y_eyebrow = y_title - 20.0 * u;
        let shadow = (u.round() as i32).max(1);
        let (Some(eyebrow), Some(title), Some(percent), Some(stats), Some(button), Some(detail)) = (
            font(12.5 * u, 600, false),
            font(30.0 * u, 600, false),
            font(30.0 * u, 300, false),
            font(15.0 * u, 400, false),
            font(15.0 * u, 600, false),
            font(11.5 * u, 400, true),
        ) else {
            return (None, None);
        };
        // The eyebrow and its note; the steps on its right: done ones pink, this one white, the rest dim.
        let mut right = w - pad;
        for (i, name) in shown.tabs.iter().enumerate().rev() {
            let width = eyebrow.width(&wide(name)) as f32;
            right -= width;
            let (colour, alpha) = if i + 1 < shown.step {
                (PINK, 255)
            } else if i + 1 == shown.step {
                (WHITE, 255)
            } else {
                (WHITE, DIM)
            };
            write(c, &eyebrow, name, right, y_eyebrow, colour, alpha, shadow);
            right -= 22.0 * u;
        }
        let room = right - pad - 20.0 * u;
        let label = fit(&eyebrow, &shown.eyebrow, room);
        let used = write(c, &eyebrow, &label, pad, y_eyebrow, PINK, 255, shadow);
        if !shown.note.is_empty() && used + 30.0 * u < room {
            let note = fit(&eyebrow, &format!("\u{00b7}   {}", shown.note), room - used - 14.0 * u);
            write(c, &eyebrow, &note, pad + used + 14.0 * u, y_eyebrow, WHITE, SOFT, shadow);
        }
        // The title, and the step's percentage on its right.
        let mut title_room = span;
        if shown.fraction.is_some() {
            let text = format!("{}%", (bar.clamp(0.0, 1.0) * 100.0).floor() as u32);
            let full = percent.width(&wide("100%")) as f32;
            let width = percent.width(&wide(&text)) as f32;
            write(c, &percent, &text, w - pad - width, y_title, WHITE, 255, shadow);
            title_room -= full + 20.0 * u;
        }
        write(c, &title, &fit(&title, &shown.title, title_room), pad, y_title, WHITE, 255, shadow);
        // The bar: the step's part, or a sweep while that cannot be told.
        let track = (pad, y_bar, span, bar_h);
        pill(c, track, None, 48, |_| WHITE);
        let gradient = |x: f32| lerp(PINK, ORANGE, (x - pad) / span);
        if shown.fraction.is_some() {
            if bar > 0.002 {
                pill(c, (pad, y_bar, span * bar.min(1.0) as f32, bar_h), None, 255, gradient);
            }
        } else if let Some(at) = sweep {
            let segment = 0.22 * span;
            let x = pad - segment + at as f32 / 1000.0 * (span + segment);
            pill(c, (x, y_bar, segment, bar_h), Some(track), 255, gradient);
        }
        // Skip and Quit on the right of the counts while the preload runs.
        let mut room = span;
        let (mut skip_area, mut quit_area) = (None, None);
        if let Some(skip) = &shown.skip {
            let label = if armed { &shown.confirm } else { skip };
            let width = button.width(&wide(label)) as f32 + 4.0 * u;
            let colour = if hover == 1 || armed { ORANGE } else { PINK };
            write(c, &button, label, w - pad - width, y_stats, colour, 255, shadow);
            skip_area = Some((w - pad - width - 8.0 * u, y_stats - 6.0 * u, width + 16.0 * u, 32.0 * u));
            room -= width + 28.0 * u;
            if let Some(quit) = &shown.quit {
                let quit_width = button.width(&wide(quit)) as f32 + 4.0 * u;
                let x = pad + room - quit_width;
                write(c, &button, quit, x, y_stats, WHITE, if hover == 2 { 255 } else { DIM }, shadow);
                quit_area = Some((x - 8.0 * u, y_stats - 6.0 * u, quit_width + 16.0 * u, 32.0 * u));
                room -= quit_width + 28.0 * u;
            }
        }
        write(c, &stats, &fit(&stats, &shown.stats, room), pad, y_stats, WHITE, SOFT, shadow);
        let line = if armed { &shown.confirm_note } else { &shown.detail };
        write(c, &detail, &fit(&detail, line, span), pad, y_detail, WHITE, DIM, shadow);
        (skip_area, quit_area)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_window_says_the_step_counts_and_times() {
        let now = Instant::now();
        let began = now.checked_sub(Duration::from_secs(605)).unwrap();
        let mut p = Progress::NEW;
        let s = shown(&p, now, began, None);
        assert_eq!((s.title.as_str(), s.fraction, s.step), ("Getting started", None, 0));
        assert!(s.stats.starts_with("Reading what is already made"));
        (p.step, p.done, p.total) = (1, 1200, 1200);
        let s = shown(&p, now, began, None);
        assert_eq!((s.title.as_str(), s.fraction), ("Reading the list of pipelines", None));
        assert!(s.stats.starts_with("1,200 of 1,200 pipelines so far"));
        (p.step, p.done, p.total) = (2, 3000, 62500);
        p.since = now.checked_sub(Duration::from_secs(600));
        let s = shown(&p, now, began, None);
        assert_eq!((s.title.as_str(), s.step), ("Building pipelines", 2));
        assert_eq!(s.fraction, Some(3000.0 / 62500.0));
        assert_eq!(s.stats, "3,000 of 62,500 pipelines  (4 %)   \u{00b7}   about 198 min left   \u{00b7}   10:05 elapsed");
        assert!(s.skip.is_some() && s.quit.is_some());
        let s = shown(&p, now, began, Some(Duration::from_secs(252)));
        assert_eq!((s.eyebrow.as_str(), s.title.as_str()), ("SHADERS READY", "Starting the game"));
        assert_eq!((s.step, s.fraction, s.skip), (3, Some(1.0), None));
        assert_eq!(s.stats, "Pipelines preloaded in 4.2 min.");
    }
    #[test]
    fn the_splash_is_named_by_the_config_in_any_case() {
        assert_eq!(attribute(r#"<ShellVisuals SplashScreenImage="xbs_splash.png" Square150x150Logo="a.png"/>"#, "SplashScreenImage").as_deref(), Some("xbs_splash.png"));
        assert_eq!(attribute("<ShellVisuals/>", "SplashScreenImage"), None);
        let dir = std::env::temp_dir().join(format!("sunset-linux-preload-splash-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("Assets")).unwrap();
        std::fs::write(dir.join("MicrosoftGame.Config"), r#"<Game><ShellVisuals SplashScreenImage="assets\Splash.PNG"/></Game>"#).unwrap();
        std::fs::write(dir.join("Assets").join("splash.png"), b"x").unwrap();
        let found = splash_image(&dir);
        let _ = std::fs::remove_file(dir.join("Assets").join("splash.png"));
        let _ = std::fs::remove_file(dir.join("MicrosoftGame.Config"));
        let _ = std::fs::remove_dir(dir.join("Assets"));
        let _ = std::fs::remove_dir(&dir);
        assert_eq!(found, Some(dir.join("Assets").join("splash.png")));
    }

    #[test]
    fn the_splash_is_cover_fitted_and_the_band_darkens_the_bottom() {
        // 4 x 2, left half red, right half blue, into 8 x 8: cover takes the middle columns.
        let mut rgb = Vec::new();
        for _ in 0..2 {
            rgb.extend_from_slice(&[255, 0, 0, 255, 0, 0, 0, 0, 255, 0, 0, 255]);
        }
        let image = view::Image { width: 4, height: 2, rgb };
        let px = view::background(8, 8, Some(&image));
        let at = |x: usize, y: usize| (px[(y * 8 + x) * 4 + 2], px[(y * 8 + x) * 4 + 1], px[(y * 8 + x) * 4]);
        assert_eq!(at(0, 0), (255, 0, 0));
        assert_eq!(at(7, 0), (0, 0, 255));
        // The last row is nearly ink.
        let (r, g, b) = at(0, 7);
        assert!(r < 40 && g < 40 && b < 50, "{:?}", (r, g, b)); // Sunset's dark green ink
        // Taps sum to one.
        for (_, weights) in view::taps(1920, 1120, 1120.0 / 1920.0, 0.0) {
            assert!((weights.iter().sum::<f32>() - 1.0).abs() < 1e-4);
        }
        assert_eq!(view::pill_cover(5.0, 1.0, (0.0, 0.0, 20.0, 4.0)), 1.0);
        assert_eq!(view::pill_cover(5.0, 9.0, (0.0, 0.0, 20.0, 4.0)), 0.0);
        // A pill as short as it is high, where rounding put its ends the wrong way round (a
        // panic in `clamp`, the first look at the window, 2026-12-06).
        let u = 1920.0f32 / 1120.0;
        assert!(view::pill_cover(73.0, 900.0, (40.0 * u, 900.0, 6.0 * u * 0.9999, 6.0 * u)) >= 0.0);
    }

    #[test]
    fn the_frame_draws_at_any_size_and_any_point_of_the_bar() {
        let now = Instant::now();
        let mut p = Progress::NEW;
        (p.step, p.done, p.total) = (2, 3000, 62500);
        let running = shown(&p, now, now, None);
        let ended = shown(&p, now, now, Some(Duration::from_secs(9)));
        for (w, h) in [(1920, 1080), (1120, 630), (1366, 768), (300, 169), (40, 30), (1, 1)] {
            let mut px = view::background(w, h, None);
            for bar in [0.0, 0.0021, 0.003, 0.01, 0.5, 1.0, 1.2] {
                for (shown, sweep) in [(&running, None), (&running, Some(0)), (&running, Some(999)), (&ended, None)] {
                    let mut c = view::Canvas { w, h, px: &mut px };
                    view::draw(&mut c, shown, bar, sweep, 1, bar > 0.4);
                }
            }
        }
    }

    /// Sunset: a picture of the window, to look at its colours without a preload.
    /// `SUNSET_SPLASH_PREVIEW=<out.png> [SUNSET_PRELOAD_SPLASH=<splash.png>] dcargo test -p sunset -- --ignored splash_preview`
    #[test]
    #[ignore]
    fn splash_preview() {
        let Some(out) = std::env::var_os("SUNSET_SPLASH_PREVIEW") else { return };
        let image = std::env::var_os("SUNSET_PRELOAD_SPLASH").and_then(|p| view::decode(Path::new(&p)).ok());
        let now = Instant::now();
        let mut p = Progress::NEW;
        (p.step, p.done, p.total) = (2, 23000, 62500);
        let running = shown(&p, now, now, None);
        let (w, h) = match std::env::var("SUNSET_SPLASH_PREVIEW_SIZE").ok().and_then(|v| v.split_once('x').map(|(a, b)| (a.parse().ok(), b.parse().ok()))) {
            Some((Some(a), Some(b))) => (a, b),
            _ => (1280, 720),
        };
        let mut px = view::background(w, h, image.as_ref());
        let mut c = view::Canvas { w, h, px: &mut px };
        view::draw(&mut c, &running, 0.37, None, 0, false);
        // XRGB rows (b, g, r, x) to an RGB PNG
        let rgb: Vec<u8> = px.chunks(4).flat_map(|q| [q[2], q[1], q[0]]).collect();
        let file = std::fs::File::create(out).unwrap();
        let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
        enc.set_color(png::ColorType::Rgb);
        enc.write_header().unwrap().write_image_data(&rgb).unwrap();
    }
}
