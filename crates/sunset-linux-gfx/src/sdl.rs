//! SDL3, loaded with `dlopen` (`SUNSET_SDL3`, see [`crate::dl`]), driven from
//! one thread of its own (`sunset-linux-sdl`).
//!
//! SDL's video functions are to be called on its "main thread", which on
//! Linux is the thread that called `SDL_Init(SDL_INIT_VIDEO)`
//! (`SDL_init.h`, `SDL_IsMainThread`, SDL 3.4.18). Sunset makes windows on
//! several threads (`sunset-window` in `sunset_gpu::host`, the title's own
//! thread through `sunset_hle`'s lifecycle module, the preload window), and
//! Win32 delivers a window's messages on the thread that made it. So the
//! Win32 side (`crate::window`) keeps Win32's model, threads owning windows
//! and message queues, while every SDL video call is run here: [`Sdl::call`]
//! (waits for the result) and [`Sdl::post`] (does not). This thread never
//! waits for another, so neither can deadlock on it.
//!
//! The thread waits on SDL's event queue; a user event ([`Sdl::post`])
//! wakes it for queued work. SDL events become Win32 messages in
//! `crate::window::events`.
//!
//! Layouts and constants below were checked against SDL 3.4.18's headers by
//! a C program printing `sizeof`/`offsetof` and the enum values
//! (2026-12-05); the `const` assertions keep them.

use std::collections::VecDeque;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::sync::{Mutex, OnceLock, RwLock};

use crate::dl::Library;

pub type Window = *mut c_void;

pub const INIT_VIDEO: u32 = 0x20;
pub const INIT_GAMEPAD: u32 = 0x2000;

pub const WINDOW_FULLSCREEN: u64 = 0x1;
pub const WINDOW_HIDDEN: u64 = 0x8;
pub const WINDOW_BORDERLESS: u64 = 0x10;
pub const WINDOW_RESIZABLE: u64 = 0x20;
pub const WINDOW_MINIMIZED: u64 = 0x40;
pub const WINDOW_MAXIMIZED: u64 = 0x80;
pub const WINDOW_INPUT_FOCUS: u64 = 0x200;
pub const WINDOW_VULKAN: u64 = 0x1000_0000;
pub const WINDOW_UTILITY: u64 = 0x2_0000;
pub const WINDOW_NOT_FOCUSABLE: u64 = 0x8000_0000;

pub const EVENT_QUIT: u32 = 0x100;
pub const EVENT_DISPLAY_FIRST: u32 = 0x151;
pub const EVENT_DISPLAY_LAST: u32 = 0x15f;
pub const EVENT_WINDOW_SHOWN: u32 = 0x202;
pub const EVENT_WINDOW_HIDDEN: u32 = 0x203;
pub const EVENT_WINDOW_EXPOSED: u32 = 0x204;
pub const EVENT_WINDOW_MOVED: u32 = 0x205;
pub const EVENT_WINDOW_RESIZED: u32 = 0x206;
pub const EVENT_WINDOW_PIXEL_SIZE_CHANGED: u32 = 0x207;
pub const EVENT_WINDOW_MINIMIZED: u32 = 0x209;
pub const EVENT_WINDOW_MAXIMIZED: u32 = 0x20a;
pub const EVENT_WINDOW_RESTORED: u32 = 0x20b;
pub const EVENT_WINDOW_MOUSE_ENTER: u32 = 0x20c;
pub const EVENT_WINDOW_MOUSE_LEAVE: u32 = 0x20d;
pub const EVENT_WINDOW_FOCUS_GAINED: u32 = 0x20e;
pub const EVENT_WINDOW_FOCUS_LOST: u32 = 0x20f;
pub const EVENT_WINDOW_CLOSE_REQUESTED: u32 = 0x210;
pub const EVENT_WINDOW_DISPLAY_CHANGED: u32 = 0x213;
pub const EVENT_WINDOW_ENTER_FULLSCREEN: u32 = 0x217;
pub const EVENT_WINDOW_LEAVE_FULLSCREEN: u32 = 0x218;
pub const EVENT_KEY_DOWN: u32 = 0x300;
pub const EVENT_KEY_UP: u32 = 0x301;
pub const EVENT_KEYMAP_CHANGED: u32 = 0x304;
pub const EVENT_MOUSE_MOTION: u32 = 0x400;
pub const EVENT_MOUSE_BUTTON_DOWN: u32 = 0x401;
pub const EVENT_MOUSE_BUTTON_UP: u32 = 0x402;
pub const EVENT_MOUSE_WHEEL: u32 = 0x403;
pub const EVENT_GAMEPAD_ADDED: u32 = 0x653;
pub const EVENT_GAMEPAD_REMOVED: u32 = 0x654;

pub const BUTTON_LEFT: u8 = 1;
pub const BUTTON_MIDDLE: u8 = 2;
pub const BUTTON_RIGHT: u8 = 3;
pub const BUTTON_X1: u8 = 4;
pub const BUTTON_X2: u8 = 5;

pub const KMOD_SHIFT: u16 = 0x1 | 0x2;
pub const KMOD_CTRL: u16 = 0x40 | 0x80;
pub const KMOD_ALT: u16 = 0x100 | 0x200;


#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct DisplayMode {
    pub display: u32,
    pub format: u32,
    pub w: i32,
    pub h: i32,
    pub pixel_density: f32,
    pub refresh_rate: f32,
    pub refresh_numerator: i32,
    pub refresh_denominator: i32,
    internal: *mut c_void,
}
const _: () = assert!(size_of::<DisplayMode>() == 40);

#[repr(C)]
#[derive(Clone, Copy)]
pub struct CommonEvent {
    pub kind: u32,
    reserved: u32,
    pub timestamp: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct WindowEvent {
    pub common: CommonEvent,
    pub window: u32,
    pub data1: i32,
    pub data2: i32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct KeyboardEvent {
    pub common: CommonEvent,
    pub window: u32,
    pub which: u32,
    pub scancode: u32,
    pub key: u32,
    pub modifiers: u16,
    pub raw: u16,
    pub down: bool,
    pub repeat: bool,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MouseMotionEvent {
    pub common: CommonEvent,
    pub window: u32,
    pub which: u32,
    pub state: u32,
    pub x: f32,
    pub y: f32,
    pub xrel: f32,
    pub yrel: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MouseButtonEvent {
    pub common: CommonEvent,
    pub window: u32,
    pub which: u32,
    pub button: u8,
    pub down: bool,
    pub clicks: u8,
    padding: u8,
    pub x: f32,
    pub y: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MouseWheelEvent {
    pub common: CommonEvent,
    pub window: u32,
    pub which: u32,
    pub x: f32,
    pub y: f32,
    pub direction: u32,
    pub mouse_x: f32,
    pub mouse_y: f32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct GamepadDeviceEvent {
    pub common: CommonEvent,
    pub which: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub union Event {
    pub kind: u32,
    pub common: CommonEvent,
    pub window: WindowEvent,
    pub key: KeyboardEvent,
    pub motion: MouseMotionEvent,
    pub button: MouseButtonEvent,
    pub wheel: MouseWheelEvent,
    pub gamepad: GamepadDeviceEvent,
    padding: [u8; 128],
}
const _: () = {
    assert!(size_of::<Event>() == 128);
    assert!(size_of::<WindowEvent>() == 32);
    assert!(size_of::<KeyboardEvent>() == 40);
    assert!(std::mem::offset_of!(KeyboardEvent, scancode) == 24);
    assert!(std::mem::offset_of!(KeyboardEvent, modifiers) == 32);
    assert!(std::mem::offset_of!(KeyboardEvent, down) == 36);
    assert!(std::mem::offset_of!(KeyboardEvent, repeat) == 37);
    assert!(size_of::<MouseMotionEvent>() == 48);
    assert!(std::mem::offset_of!(MouseMotionEvent, xrel) == 36);
    assert!(size_of::<MouseButtonEvent>() == 40);
    assert!(std::mem::offset_of!(MouseButtonEvent, x) == 28);
    assert!(std::mem::offset_of!(MouseWheelEvent, direction) == 32);
    assert!(std::mem::offset_of!(MouseWheelEvent, mouse_y) == 40);
    assert!(std::mem::offset_of!(GamepadDeviceEvent, which) == 16);
};

impl Event {
    pub fn zeroed() -> Event {
        Event { padding: [0; 128] }
    }
}

macro_rules! api {
    ($($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)*) => {
        /// The SDL3 functions used here, resolved once.
        #[allow(non_snake_case)]
        pub struct Api {
            $(pub $name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)*
        }

        impl Api {
            fn load(library: &Library) -> Result<Api, String> {
                Ok(Api {
                    $($name: {
                        let name = concat!(stringify!($name), "\0");
                        let name = CStr::from_bytes_with_nul(name.as_bytes()).map_err(|e| e.to_string())?;
                        // SAFETY: the type is the function's prototype in SDL 3.4's headers.
                        unsafe { library.func(name) }.ok_or_else(|| format!("{} has no {}", library.path.display(), stringify!($name)))?
                    },)*
                })
            }
        }
    };
}

api! {
    SDL_Init: fn(u32) -> bool;
    SDL_SetHint: fn(*const c_char, *const c_char) -> bool;
    SDL_GetError: fn() -> *const c_char;
    SDL_RegisterEvents: fn(c_int) -> u32;
    SDL_PushEvent: fn(*mut Event) -> bool;
    SDL_WaitEventTimeout: fn(*mut Event, i32) -> bool;
    SDL_PollEvent: fn(*mut Event) -> bool;
    SDL_free: fn(*mut c_void);
    SDL_CreateWindow: fn(*const c_char, c_int, c_int, u64) -> Window;
    SDL_DestroyWindow: fn(Window);
    SDL_GetWindowID: fn(Window) -> u32;
    SDL_ShowWindow: fn(Window) -> bool;
    SDL_HideWindow: fn(Window) -> bool;
    SDL_SetWindowTitle: fn(Window, *const c_char) -> bool;
    SDL_SetWindowPosition: fn(Window, c_int, c_int) -> bool;
    SDL_SetWindowSize: fn(Window, c_int, c_int) -> bool;
    SDL_GetWindowPosition: fn(Window, *mut c_int, *mut c_int) -> bool;
    SDL_GetWindowSizeInPixels: fn(Window, *mut c_int, *mut c_int) -> bool;
    SDL_SetWindowFullscreen: fn(Window, bool) -> bool;
    SDL_SetWindowBordered: fn(Window, bool) -> bool;
    SDL_SetWindowResizable: fn(Window, bool) -> bool;
    SDL_RaiseWindow: fn(Window) -> bool;
    SDL_MinimizeWindow: fn(Window) -> bool;
    SDL_MaximizeWindow: fn(Window) -> bool;
    SDL_RestoreWindow: fn(Window) -> bool;
    SDL_GetWindowFlags: fn(Window) -> u64;
    SDL_GetDisplayForWindow: fn(Window) -> u32;
    SDL_Vulkan_CreateSurface: fn(Window, *mut c_void, *const c_void, *mut u64) -> bool;
    SDL_GetDisplays: fn(*mut c_int) -> *mut u32;
    SDL_GetPrimaryDisplay: fn() -> u32;
    SDL_GetDisplayBounds: fn(u32, *mut Rect) -> bool;
    SDL_GetDisplayUsableBounds: fn(u32, *mut Rect) -> bool;
    SDL_GetCurrentDisplayMode: fn(u32) -> *const DisplayMode;
    SDL_GetDisplayName: fn(u32) -> *const c_char;
    SDL_GetDisplayContentScale: fn(u32) -> f32;
    SDL_ShowCursor: fn() -> bool;
    SDL_HideCursor: fn() -> bool;
    SDL_WarpMouseInWindow: fn(Window, f32, f32);
    SDL_SetWindowRelativeMouseMode: fn(Window, bool) -> bool;
    SDL_SetWindowMouseGrab: fn(Window, bool) -> bool;
    SDL_SetWindowMouseRect: fn(Window, *const Rect) -> bool;
    SDL_OpenGamepad: fn(u32) -> *mut c_void;
    SDL_CloseGamepad: fn(*mut c_void);
    SDL_GetGamepadButton: fn(*mut c_void, c_int) -> bool;
    SDL_GetGamepadAxis: fn(*mut c_void, c_int) -> i16;
    SDL_RumbleGamepad: fn(*mut c_void, u16, u16, u32) -> bool;
    SDL_GetKeyFromScancode: fn(u32, u16, bool) -> u32;
}

impl Api {
    /// SDL's last error, for logs.
    pub fn error(&self) -> String {
        // SAFETY: SDL_GetError returns a NUL-terminated string (maybe empty).
        unsafe {
            let text = (self.SDL_GetError)();
            if text.is_null() { String::new() } else { CStr::from_ptr(text).to_string_lossy().into_owned() }
        }
    }
}

type Job = Box<dyn FnOnce(&Api) + Send>;

/// SDL, loaded and initialised, with its thread running.
pub struct Sdl {
    pub api: Api,
    wake: u32,
    jobs: Mutex<VecDeque<Job>>,
}

thread_local! {
    static ON_SDL_THREAD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// One display, as SDL reports it (in SDL's global coordinates, which are
/// Win32's screen coordinates here).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Display {
    pub id: u32,
    pub name: String,
    pub bounds: Rect,
    pub usable: Rect,
    /// The current mode, in pixels.
    pub width: i32,
    pub height: i32,
    pub refresh_hz: f32,
    pub scale: f32,
    pub primary: bool,
}

static DISPLAYS: RwLock<Vec<Display>> = RwLock::new(Vec::new());

/// The displays, primary first (empty without SDL).
pub fn displays() -> Vec<Display> {
    if get().is_none() {
        return Vec::new();
    }
    DISPLAYS.read().unwrap_or_else(|e| e.into_inner()).clone()
}

fn refresh_displays(api: &Api) {
    let mut list = Vec::new();
    // SAFETY: SDL video is initialised on this thread; the array SDL returns
    // is freed with SDL_free after it is read.
    unsafe {
        let primary = (api.SDL_GetPrimaryDisplay)();
        let mut count = 0;
        let ids = (api.SDL_GetDisplays)(&mut count);
        if !ids.is_null() {
            for &id in std::slice::from_raw_parts(ids, count.max(0) as usize) {
                let mut d = Display { id, primary: id == primary, scale: 1.0, ..Default::default() };
                let name = (api.SDL_GetDisplayName)(id);
                if !name.is_null() {
                    d.name = CStr::from_ptr(name).to_string_lossy().into_owned();
                }
                (api.SDL_GetDisplayBounds)(id, &mut d.bounds);
                if !(api.SDL_GetDisplayUsableBounds)(id, &mut d.usable) {
                    d.usable = d.bounds;
                }
                let mode = (api.SDL_GetCurrentDisplayMode)(id);
                if let Some(mode) = mode.as_ref() {
                    d.width = mode.w;
                    d.height = mode.h;
                    d.refresh_hz = mode.refresh_rate;
                    let density = if mode.pixel_density > 0.0 { mode.pixel_density } else { 1.0 };
                    d.width = (mode.w as f32 * density).round() as i32;
                    d.height = (mode.h as f32 * density).round() as i32;
                }
                let scale = (api.SDL_GetDisplayContentScale)(id);
                if scale > 0.0 {
                    d.scale = scale;
                }
                list.push(d);
            }
            (api.SDL_free)(ids.cast());
        }
    }
    list.sort_by_key(|d| !d.primary);
    tracing::debug!(displays = ?list, "SDL displays");
    *DISPLAYS.write().unwrap_or_else(|e| e.into_inner()) = list;
}

static SDL: OnceLock<Option<&'static Sdl>> = OnceLock::new();

/// SDL, started on first use (its thread made, video and gamepads
/// initialised); `None`, said once, if SDL3 cannot be loaded or started.
pub fn get() -> Option<&'static Sdl> {
    *SDL.get_or_init(|| match start() {
        Ok(sdl) => Some(sdl),
        Err(e) => {
            tracing::error!("SDL3 is not available, so there are no windows: {e} (SUNSET_SDL3 names libSDL3.so.0 or its folder)");
            None
        }
    })
}

fn start() -> Result<&'static Sdl, String> {
    let (sender, receiver) = std::sync::mpsc::channel::<Result<&'static Sdl, String>>();
    std::thread::Builder::new()
        .name("sunset-linux-sdl".into())
        .spawn(move || {
            let sdl = match init() {
                Ok(sdl) => sdl,
                Err(e) => {
                    let _ = sender.send(Err(e));
                    return;
                }
            };
            ON_SDL_THREAD.set(true);
            let _ = sender.send(Ok(sdl));
            run(sdl);
        })
        .map_err(|e| e.to_string())?;
    receiver.recv().map_err(|e| e.to_string())?
}

fn init() -> Result<&'static Sdl, String> {
    let library = crate::dl::find("SUNSET_SDL3", &["libSDL3.so.0", "libSDL3.so"])?;
    let api = Api::load(&library)?;
    std::mem::forget(library);
    let hint = |name: &CStr, value: &CStr| {
        // SAFETY: NUL-terminated strings; SDL copies them.
        unsafe { (api.SDL_SetHint)(name.as_ptr(), value.as_ptr()) };
    };
    // Window class (X11) and app_id (Wayland): compositor rules match it.
    hint(c"SDL_APP_ID", c"sunset");
    // Signals belong to the runtime (sunset-linux-rt), not to SDL.
    hint(c"SDL_NO_SIGNAL_HANDLERS", c"1");
    hint(c"SDL_QUIT_ON_LAST_WINDOW_CLOSE", c"0");
    // SAFETY: first SDL call on this thread, which becomes SDL's main thread.
    if !unsafe { (api.SDL_Init)(INIT_VIDEO | INIT_GAMEPAD) } {
        return Err(format!("SDL_Init: {}", api.error()));
    }
    // SAFETY: plain call after SDL_Init.
    let wake = unsafe { (api.SDL_RegisterEvents)(1) };
    if wake == 0 || wake == u32::MAX {
        return Err(format!("SDL_RegisterEvents: {}", api.error()));
    }
    refresh_displays(&api);
    crate::window::keys::refresh(&api);
    tracing::info!(sdl = %library_path_hint(), displays = DISPLAYS.read().unwrap_or_else(|e| e.into_inner()).len(), "SDL3 video started");
    Ok(Box::leak(Box::new(Sdl { api, wake, jobs: Mutex::new(VecDeque::new()) })))
}

fn library_path_hint() -> String {
    std::env::var("SUNSET_SDL3").unwrap_or_else(|_| "libSDL3.so.0".to_owned())
}

fn run(sdl: &'static Sdl) {
    let api = &sdl.api;
    let mut event = Event::zeroed();
    loop {
        // SAFETY: an event of SDL's size, on SDL's thread.
        let got = unsafe { (api.SDL_WaitEventTimeout)(&mut event, 250) };
        sdl.run_jobs();
        if got {
            sdl.handle(&event);
            // SAFETY: as above.
            while unsafe { (api.SDL_PollEvent)(&mut event) } {
                sdl.handle(&event);
            }
        }
        sdl.run_jobs();
    }
}

impl Sdl {
    fn run_jobs(&self) {
        loop {
            let job = self.jobs.lock().unwrap_or_else(|e| e.into_inner()).pop_front();
            let Some(job) = job else { break };
            job(&self.api);
        }
    }

    fn handle(&self, event: &Event) {
        // SAFETY: every event starts with its type.
        let kind = unsafe { event.kind };
        if kind == self.wake {
            return;
        }
        if (EVENT_DISPLAY_FIRST..=EVENT_DISPLAY_LAST).contains(&kind) {
            refresh_displays(&self.api);
            return;
        }
        if kind == EVENT_GAMEPAD_ADDED || kind == EVENT_GAMEPAD_REMOVED {
            // SAFETY: a gamepad device event, by its type.
            crate::input::gamepad_event(&self.api, kind, unsafe { event.gamepad.which });
            return;
        }
        crate::window::events::translate(&self.api, event);
    }

    /// Runs `job` on SDL's thread, without waiting for it.
    pub fn post(&self, job: impl FnOnce(&Api) + Send + 'static) {
        if ON_SDL_THREAD.get() {
            job(&self.api);
            return;
        }
        self.jobs.lock().unwrap_or_else(|e| e.into_inner()).push_back(Box::new(job));
        let mut wake = Event::zeroed();
        wake.kind = self.wake;
        // SAFETY: SDL_PushEvent may be called from any thread (SDL_events.h).
        unsafe { (self.api.SDL_PushEvent)(&mut wake) };
    }

    /// Runs `job` on SDL's thread and returns what it returned.
    pub fn call<R: Send + 'static>(&self, job: impl FnOnce(&Api) -> R + Send + 'static) -> R {
        if ON_SDL_THREAD.get() {
            return job(&self.api);
        }
        let (sender, receiver) = std::sync::mpsc::sync_channel(1);
        self.post(move |api| {
            let _ = sender.send(job(api));
        });
        // The SDL thread runs every job it is given and never stops.
        receiver.recv().expect("the SDL thread ended")
    }
}

/// A NUL-terminated UTF-8 copy of UTF-16 `text` (lossy), for SDL.
pub fn c_string(text: &[u16]) -> CString {
    let text = String::from_utf16_lossy(text);
    CString::new(text.replace('\0', "")).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_become_c_strings_without_inner_nuls() {
        let wide: Vec<u16> = "Sunset\0x é".encode_utf16().collect();
        assert_eq!(c_string(&wide).as_bytes(), "Sunsetx é".as_bytes());
    }
}
