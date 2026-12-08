//! Mouse and keyboard as Win32 shows them: cursor position, visibility,
//! clipping and capture; `GetAsyncKeyState`; keyboard layouts; raw mouse
//! input (`RegisterRawInputDevices`, `WM_INPUT`, `GetRawInputData`), which
//! `sunset_hle`'s gameinput module reads for the title's mouse look.
//!
//! The cursor is SDL's. Hiding it while it is clipped to a window locks
//! the pointer (SDL's relative mode): under Wayland a client may neither
//! read nor move the pointer outside its windows, and a locked pointer
//! still reports motion, which `WM_INPUT` carries as raw deltas.

#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, AtomicU32, AtomicUsize, Ordering};

use windows_sys::Win32::Foundation::{HANDLE, HINSTANCE, HWND, POINT, RECT};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{ACTIVATE_KEYBOARD_LAYOUT_FLAGS, HKL, MAP_VIRTUAL_KEY_TYPE};
use windows_sys::Win32::UI::Input::{
    HRAWINPUT, RAW_INPUT_DATA_COMMAND_FLAGS, RAWINPUT, RAWINPUT_0, RAWINPUTDEVICE, RAWINPUTHEADER, RAWMOUSE, RAWMOUSE_0,
    RAWMOUSE_0_0,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{self as wm, CURSORINFO, GDI_IMAGE_TYPE, HCURSOR, HICON, IMAGE_FLAGS};
use windows_sys::core::{BOOL, PCWSTR};

use super::{FOREGROUND, find, keys, queue};
use crate::sdl;

static CAPTURE: AtomicUsize = AtomicUsize::new(0);
static SHOW_COUNT: AtomicI32 = AtomicI32::new(0);
static CURRENT_CURSOR: AtomicUsize = AtomicUsize::new(ARROW);
/// Whether the cursor is clipped to a window (its hwnd, 0: not clipped).
static CLIPPED: AtomicUsize = AtomicUsize::new(0);

/// `LoadCursorW(NULL, IDC_ARROW)`'s handle; system cursors and icons are
/// these small tagged values.
const ARROW: usize = 0x00c0_0000 + 32512;

/// The window holding the mouse capture, 0 if none.
pub fn capture() -> usize {
    CAPTURE.load(Ordering::Relaxed)
}

/// Forgets a destroyed window here.
pub fn window_gone(hwnd: usize) {
    let _ = CAPTURE.compare_exchange(hwnd, 0, Ordering::Relaxed, Ordering::Relaxed);
    let _ = CLIPPED.compare_exchange(hwnd, 0, Ordering::Relaxed, Ordering::Relaxed);
    let _ = RAW_TARGET.compare_exchange(hwnd, 0, Ordering::Relaxed, Ordering::Relaxed);
}

/// The window input without a window goes to: the one with the keyboard,
/// else the newest top-level one with an SDL window.
fn input_window() -> usize {
    match FOREGROUND.load(Ordering::Relaxed) {
        0 => super::top_levels().into_iter().find(|w| w.lock().sdl != 0).map_or(0, |w| w.hwnd),
        h => h,
    }
}

/// Shows or hides SDL's cursor and locks the pointer when it is hidden
/// over a clipped window.
fn apply_cursor() {
    let visible = SHOW_COUNT.load(Ordering::Relaxed) >= 0 && CURRENT_CURSOR.load(Ordering::Relaxed) != 0;
    let clipped = CLIPPED.load(Ordering::Relaxed);
    let locked = !visible && clipped != 0;
    let target = if clipped != 0 { clipped } else { input_window() };
    let sdl_window = super::sdl_window(target).unwrap_or(0);
    let Some(sdl) = sdl::get() else { return };
    sdl.post(move |api| {
        // SAFETY: SDL's thread; a window of ours or none.
        unsafe {
            if visible {
                (api.SDL_ShowCursor)();
            } else {
                (api.SDL_HideCursor)();
            }
            if sdl_window != 0 {
                (api.SDL_SetWindowRelativeMouseMode)(sdl_window as sdl::Window, locked);
            }
        }
    });
}

#[unsafe(no_mangle)]
pub extern "system" fn GetCursorPos(point: *mut POINT) -> BOOL {
    let (x, y) = super::cursor_position();
    // SAFETY: the caller's point.
    match unsafe { point.as_mut() } {
        Some(p) => {
            *p = POINT { x, y };
            1
        }
        None => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn SetCursorPos(x: i32, y: i32) -> BOOL {
    super::set_cursor_position(x, y);
    let target = input_window();
    let Some(w) = find(target) else { return 1 };
    let (rect, sdl_window) = {
        let state = w.lock();
        (state.rect, state.sdl)
    };
    if sdl_window != 0
        && let Some(sdl) = sdl::get()
    {
        let (wx, wy) = ((x - rect.left) as f32, (y - rect.top) as f32);
        sdl.post(move |api| {
            // SAFETY: SDL's thread; our live window.
            unsafe { (api.SDL_WarpMouseInWindow)(sdl_window as sdl::Window, wx, wy) };
        });
    }
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn ClipCursor(rect: *const RECT) -> BOOL {
    // SAFETY: the caller's rectangle, or null.
    let rect = unsafe { rect.as_ref() }.copied();
    let target = match rect {
        Some(_) => input_window(),
        None => 0,
    };
    let previous = CLIPPED.swap(target, Ordering::Relaxed);
    let window = if target != 0 { target } else { previous };
    let Some(w) = find(window) else {
        apply_cursor();
        return 1;
    };
    let (wrect, sdl_window) = {
        let state = w.lock();
        (state.rect, state.sdl)
    };
    if sdl_window != 0
        && let Some(sdl) = sdl::get()
    {
        let area = rect.map(|r| {
            let left = (r.left - wrect.left).max(0);
            let top = (r.top - wrect.top).max(0);
            sdl::Rect { x: left, y: top, w: (r.right - r.left).max(1), h: (r.bottom - r.top).max(1) }
        });
        sdl.post(move |api| {
            let p = sdl_window as sdl::Window;
            // SAFETY: SDL's thread; our live window; a rectangle or null.
            unsafe {
                match area {
                    Some(area) => {
                        (api.SDL_SetWindowMouseRect)(p, &area);
                        (api.SDL_SetWindowMouseGrab)(p, true);
                    }
                    None => {
                        (api.SDL_SetWindowMouseRect)(p, std::ptr::null());
                        (api.SDL_SetWindowMouseGrab)(p, false);
                    }
                }
            }
        });
    }
    apply_cursor();
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn ShowCursor(show: BOOL) -> i32 {
    let count = if show != 0 { SHOW_COUNT.fetch_add(1, Ordering::Relaxed) + 1 } else { SHOW_COUNT.fetch_sub(1, Ordering::Relaxed) - 1 };
    if count == 0 || count == -1 {
        apply_cursor();
    }
    count
}

#[unsafe(no_mangle)]
pub extern "system" fn SetCursor(cursor: HCURSOR) -> HCURSOR {
    let old = CURRENT_CURSOR.swap(cursor as usize, Ordering::Relaxed);
    if (old == 0) != cursor.is_null() {
        apply_cursor();
    }
    old as HCURSOR
}

#[unsafe(no_mangle)]
pub extern "system" fn GetCursorInfo(info: *mut CURSORINFO) -> BOOL {
    // SAFETY: the caller's structure.
    let Some(info) = (unsafe { info.as_mut() }) else { return 0 };
    let (x, y) = super::cursor_position();
    let visible = SHOW_COUNT.load(Ordering::Relaxed) >= 0 && CURRENT_CURSOR.load(Ordering::Relaxed) != 0;
    info.flags = if visible { wm::CURSOR_SHOWING } else { 0 };
    info.hCursor = CURRENT_CURSOR.load(Ordering::Relaxed) as HCURSOR;
    info.ptScreenPos = POINT { x, y };
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn LoadCursorW(_instance: HINSTANCE, name: PCWSTR) -> HCURSOR {
    if (name as usize) < 0x1_0000 { (0x00c0_0000 + name as usize) as HCURSOR } else { ARROW as HCURSOR }
}

#[unsafe(no_mangle)]
pub extern "system" fn LoadIconW(_instance: HINSTANCE, name: PCWSTR) -> HICON {
    if (name as usize) < 0x1_0000 { (0x00c1_0000 + name as usize) as HICON } else { std::ptr::null_mut() }
}

/// Images from files or resources: none here (the window's icon is the
/// compositor's business); the callers keep their default.
#[unsafe(no_mangle)]
pub extern "system" fn LoadImageW(_instance: HINSTANCE, name: PCWSTR, kind: GDI_IMAGE_TYPE, _cx: i32, _cy: i32, _flags: IMAGE_FLAGS) -> HANDLE {
    if (name as usize) < 0x1_0000 {
        return match kind {
            wm::IMAGE_CURSOR => LoadCursorW(std::ptr::null_mut(), name),
            wm::IMAGE_ICON => LoadIconW(std::ptr::null_mut(), name),
            _ => std::ptr::null_mut(),
        };
    }
    sunset_linux_core::set_last_error(sunset_linux_core::error::FILE_NOT_FOUND);
    std::ptr::null_mut()
}

#[unsafe(no_mangle)]
pub extern "system" fn GetCapture() -> HWND {
    CAPTURE.load(Ordering::Relaxed) as HWND
}

#[unsafe(no_mangle)]
pub extern "system" fn SetCapture(hwnd: HWND) -> HWND {
    // Window-level capture only: the pointer is implicitly grabbed while a
    // button is held (Wayland), and messages go to the capturing window.
    CAPTURE.swap(hwnd as usize, Ordering::Relaxed) as HWND
}

#[unsafe(no_mangle)]
pub extern "system" fn ReleaseCapture() -> BOOL {
    let old = CAPTURE.swap(0, Ordering::Relaxed);
    if old != 0 {
        super::tell(old, wm::WM_CAPTURECHANGED, 0, 0);
    }
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn GetAsyncKeyState(vk: i32) -> i16 {
    if (0..256).contains(&vk) && keys::is_down(vk as u8) { i16::MIN } else { 0 }
}

#[unsafe(no_mangle)]
pub extern "system" fn MapVirtualKeyW(code: u32, kind: MAP_VIRTUAL_KEY_TYPE) -> u32 {
    keys::map(code, kind)
}

#[unsafe(no_mangle)]
pub extern "system" fn MapVirtualKeyExW(code: u32, kind: MAP_VIRTUAL_KEY_TYPE, _layout: HKL) -> u32 {
    keys::map(code, kind)
}

#[unsafe(no_mangle)]
pub extern "system" fn GetKeyboardLayout(_thread: u32) -> HKL {
    keys::current().hkl() as HKL
}

#[unsafe(no_mangle)]
pub extern "system" fn GetKeyboardLayoutList(count: i32, list: *mut HKL) -> i32 {
    // The user's layout, and en-US beside it when that is another one.
    let loaded = keys::loaded();
    if count <= 0 || list.is_null() {
        return loaded.len() as i32;
    }
    let n = loaded.len().min(count as usize);
    for (i, &hkl) in loaded.iter().take(n).enumerate() {
        // SAFETY: the caller's array holds `count` entries, `n` at most that.
        unsafe { *list.add(i) = hkl as HKL };
    }
    n as i32
}

#[unsafe(no_mangle)]
pub extern "system" fn ActivateKeyboardLayout(layout: HKL, _flags: ACTIVATE_KEYBOARD_LAYOUT_FLAGS) -> HKL {
    // A listed layout becomes the one in use (one table for the process, not
    // per thread); the previous handle, or 0 for a layout not listed.
    keys::activate(layout as usize) as HKL
}

/// `imm32!ImmAssociateContextEx`: a window has no input method here (keys arrive as SDL
/// gives them), so there is none to take away or to give back: done for a window there is.
#[unsafe(no_mangle)]
pub extern "system" fn ImmAssociateContextEx(hwnd: windows_sys::Win32::Foundation::HWND, _context: *mut core::ffi::c_void, _flags: u32) -> windows_sys::core::BOOL {
    windows_sys::core::BOOL::from(crate::window::find(hwnd as usize).is_some())
}

/// The window raw mouse input goes to (`RegisterRawInputDevices`), 0: none.
static RAW_TARGET: AtomicUsize = AtomicUsize::new(0);
static NEXT_RAW: AtomicU32 = AtomicU32::new(1);
/// Recent raw input records by handle (a `WM_INPUT`'s `lParam`).
static RAW: Mutex<VecDeque<(usize, Raw)>> = Mutex::new(VecDeque::new());

/// A raw input record (its device handle is null here).
#[derive(Clone, Copy)]
struct Raw(RAWINPUT);
// SAFETY: the only pointer in it, the device handle, is null.
unsafe impl Send for Raw {}
const RAW_KEPT: usize = 512;
const RIM_TYPEMOUSE: u32 = 0;
const RID_INPUT: u32 = 0x1000_0003;
const RID_HEADER: u32 = 0x1000_0005;
const RIDEV_REMOVE: u32 = 0x1;

#[unsafe(no_mangle)]
pub extern "system" fn RegisterRawInputDevices(devices: *const RAWINPUTDEVICE, count: u32, size: u32) -> BOOL {
    if devices.is_null() || size as usize != size_of::<RAWINPUTDEVICE>() {
        sunset_linux_core::set_last_error(sunset_linux_core::error::INVALID_PARAMETER);
        return 0;
    }
    // SAFETY: the caller's array of `count` entries.
    let devices = unsafe { std::slice::from_raw_parts(devices, count as usize) };
    for d in devices {
        if d.usUsagePage == 1 && d.usUsage == 2 {
            if d.dwFlags & RIDEV_REMOVE != 0 {
                RAW_TARGET.store(0, Ordering::Relaxed);
            } else {
                let target = if d.hwndTarget.is_null() { input_window() } else { d.hwndTarget as usize };
                RAW_TARGET.store(target, Ordering::Relaxed);
                if let Some(w) = find(target) {
                    w.lock().raw_mouse = true;
                }
                tracing::debug!(hwnd = format_args!("{target:#x}"), "raw mouse input registered");
            }
        }
    }
    1
}

/// Posts a raw mouse record (motion `dx`/`dy`, button flags, wheel data)
/// as `WM_INPUT` to the registered window, if there is one.
pub fn raw_mouse(dx: i32, dy: i32, buttons: u16, data: u16) {
    let target = RAW_TARGET.load(Ordering::Relaxed);
    if target == 0 {
        return;
    }
    let handle = NEXT_RAW.fetch_add(1, Ordering::Relaxed) as usize;
    let record = RAWINPUT {
        header: RAWINPUTHEADER { dwType: RIM_TYPEMOUSE, dwSize: size_of::<RAWINPUT>() as u32, hDevice: std::ptr::null_mut(), wParam: 0 },
        data: RAWINPUT_0 {
            mouse: RAWMOUSE {
                usFlags: 0, // MOUSE_MOVE_RELATIVE
                Anonymous: RAWMOUSE_0 { Anonymous: RAWMOUSE_0_0 { usButtonFlags: buttons, usButtonData: data } },
                ulRawButtons: 0,
                lLastX: dx,
                lLastY: dy,
                ulExtraInformation: 0,
            },
        },
    };
    {
        let mut kept = RAW.lock().unwrap_or_else(|e| e.into_inner());
        if kept.len() >= RAW_KEPT {
            kept.pop_front();
        }
        kept.push_back((handle, Raw(record)));
    }
    super::post(target, wm::WM_INPUT, 0, handle as isize); // RIM_INPUT
}

#[unsafe(no_mangle)]
pub extern "system" fn GetRawInputData(handle: HRAWINPUT, command: RAW_INPUT_DATA_COMMAND_FLAGS, data: *mut c_void, size: *mut u32, header_size: u32) -> u32 {
    if size.is_null() || header_size as usize != size_of::<RAWINPUTHEADER>() {
        return u32::MAX;
    }
    let record = {
        let kept = RAW.lock().unwrap_or_else(|e| e.into_inner());
        kept.iter().rev().find(|(h, _)| *h == handle as usize).map(|(_, r)| r.0)
    };
    let Some(record) = record else {
        sunset_linux_core::set_last_error(sunset_linux_core::error::INVALID_HANDLE);
        return u32::MAX;
    };
    let wanted = match command {
        RID_INPUT => size_of::<RAWINPUT>(),
        RID_HEADER => size_of::<RAWINPUTHEADER>(),
        _ => return u32::MAX,
    };
    // SAFETY: the caller's size, and its buffer of that many bytes when given.
    unsafe {
        if data.is_null() {
            *size = wanted as u32;
            return 0;
        }
        if (*size as usize) < wanted {
            *size = wanted as u32;
            sunset_linux_core::set_last_error(sunset_linux_core::error::INSUFFICIENT_BUFFER);
            return u32::MAX;
        }
        std::ptr::copy_nonoverlapping((&raw const record).cast::<u8>(), data.cast::<u8>(), wanted);
    }
    wanted as u32
}

/// The cursor message queue's view of input: whether this thread has input
/// waiting (the title's `GetQueueStatus`-like calls).
pub fn input_waiting() -> bool {
    queue::current().has_input()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A raw record reads back by its handle, in two calls as Sunset makes
    /// them (size, then data).
    #[test]
    fn raw_records_read_back_by_handle() {
        RAW_TARGET.store(0x1234_5670, Ordering::Relaxed);
        raw_mouse(5, -3, 0, 0);
        RAW_TARGET.store(0, Ordering::Relaxed);
        let handle = RAW.lock().unwrap().back().unwrap().0;
        let mut size = 0u32;
        let header = size_of::<RAWINPUTHEADER>() as u32;
        assert_eq!(GetRawInputData(handle as HRAWINPUT, RID_INPUT, std::ptr::null_mut(), &mut size, header), 0);
        assert_eq!(size as usize, size_of::<RAWINPUT>());
        let mut buffer = [0u64; 8];
        assert_eq!(GetRawInputData(handle as HRAWINPUT, RID_INPUT, buffer.as_mut_ptr().cast(), &mut size, header) as usize, size_of::<RAWINPUT>());
        // SAFETY: filled with a RAWINPUT above.
        let raw = unsafe { &*buffer.as_ptr().cast::<RAWINPUT>() };
        assert_eq!(raw.header.dwType, RIM_TYPEMOUSE);
        // SAFETY: a mouse record.
        assert_eq!(unsafe { (raw.data.mouse.lLastX, raw.data.mouse.lLastY) }, (5, -3));
    }

    #[test]
    fn keys_out_of_range_are_up_and_the_layout_is_the_one_in_use() {
        assert_eq!(GetAsyncKeyState(-1), 0);
        assert_eq!(GetAsyncKeyState(0x1_0000), 0);
        let mut layout: HKL = std::ptr::null_mut();
        assert_eq!(GetKeyboardLayoutList(1, &mut layout), 1);
        assert_eq!(layout as usize, keys::current().hkl());
    }
}
