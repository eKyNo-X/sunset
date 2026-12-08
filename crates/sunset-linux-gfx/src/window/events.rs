//! SDL events as Win32 messages, on SDL's thread: input is posted to the
//! window's queue (`WM_KEYDOWN`, `WM_MOUSEMOVE`, `WM_INPUT`, ...), state
//! changes are sent to its procedure without waiting (`WM_SIZE`, `WM_MOVE`,
//! `WM_ACTIVATE`, `WM_SETFOCUS`, `WM_SYSCOMMAND(SC_CLOSE)`), as Win32 does.
//!
//! Positions: SDL gives window-relative points; screen coordinates are the
//! window rectangle's origin plus those (see `crate::window`).

use std::sync::Mutex;
use std::sync::atomic::Ordering;

use windows_sys::Win32::UI::WindowsAndMessaging as wm;

use super::{FOREGROUND, find, keys, makelong, post, tell};
use crate::sdl::{self, Api, Event};

const MK_LBUTTON: usize = 0x1;
const MK_RBUTTON: usize = 0x2;
const MK_SHIFT: usize = 0x4;
const MK_CONTROL: usize = 0x8;
const MK_MBUTTON: usize = 0x10;
const MK_XBUTTON1: usize = 0x20;
const MK_XBUTTON2: usize = 0x40;

pub fn translate(api: &Api, event: &Event) {
    // SAFETY: every event starts with its type; each arm reads the member
    // that type has.
    unsafe {
        match event.kind {
            sdl::EVENT_KEY_DOWN | sdl::EVENT_KEY_UP => key(&event.key),
            // The Wayland keymap can come after SDL_Init, or change.
            sdl::EVENT_KEYMAP_CHANGED => keys::refresh(api),
            sdl::EVENT_MOUSE_MOTION => motion(&event.motion),
            sdl::EVENT_MOUSE_BUTTON_DOWN | sdl::EVENT_MOUSE_BUTTON_UP => button(&event.button),
            sdl::EVENT_MOUSE_WHEEL => wheel(&event.wheel),
            kind if (sdl::EVENT_WINDOW_SHOWN..=0x2ff).contains(&kind) => window(api, &event.window),
            _ => {}
        }
    }
}

fn hwnd_of(sdl_window: u32) -> usize {
    super::by_sdl(sdl_window).map_or_else(|| FOREGROUND.load(Ordering::Relaxed), |w| w.hwnd)
}

fn window(api: &Api, e: &sdl::WindowEvent) {
    let Some(w) = super::by_sdl(e.window) else { return };
    let h = w.hwnd;
    match e.common.kind {
        sdl::EVENT_WINDOW_PIXEL_SIZE_CHANGED | sdl::EVENT_WINDOW_RESIZED => {
            let (width, height) = (e.data1, e.data2);
            let changed = {
                let mut state = w.lock();
                let r = state.rect;
                let changed = (r.right - r.left, r.bottom - r.top) != (width, height);
                state.rect.right = r.left + width;
                state.rect.bottom = r.top + height;
                changed
            };
            if changed && width > 0 && height > 0 {
                let kind = if w.lock().maximized { wm::SIZE_MAXIMIZED } else { wm::SIZE_RESTORED };
                tracing::debug!(hwnd = format_args!("{h:#x}"), width, height, "window resized");
                tell(h, wm::WM_SIZE, kind as usize, makelong(width, height));
            }
        }
        sdl::EVENT_WINDOW_MOVED => {
            let (x, y) = (e.data1, e.data2);
            {
                let mut state = w.lock();
                let r = state.rect;
                state.rect.left = x;
                state.rect.top = y;
                state.rect.right = x + (r.right - r.left);
                state.rect.bottom = y + (r.bottom - r.top);
            }
            tell(h, wm::WM_MOVE, 0, makelong(x, y));
        }
        sdl::EVENT_WINDOW_MINIMIZED => {
            w.lock().minimized = true;
            tell(h, wm::WM_SIZE, wm::SIZE_MINIMIZED as usize, 0);
        }
        sdl::EVENT_WINDOW_MAXIMIZED | sdl::EVENT_WINDOW_RESTORED => {
            let maximized = e.common.kind == sdl::EVENT_WINDOW_MAXIMIZED;
            let r = {
                let mut state = w.lock();
                state.minimized = false;
                state.maximized = maximized;
                state.rect
            };
            let kind = if maximized { wm::SIZE_MAXIMIZED } else { wm::SIZE_RESTORED };
            tell(h, wm::WM_SIZE, kind as usize, makelong(r.right - r.left, r.bottom - r.top));
        }
        sdl::EVENT_WINDOW_SHOWN | sdl::EVENT_WINDOW_HIDDEN => {
            let shown = e.common.kind == sdl::EVENT_WINDOW_SHOWN;
            let changed = {
                let mut state = w.lock();
                let was = state.style & wm::WS_VISIBLE != 0;
                if shown {
                    state.style |= wm::WS_VISIBLE;
                } else {
                    state.style &= !wm::WS_VISIBLE;
                }
                was != shown
            };
            if changed {
                tell(h, wm::WM_SHOWWINDOW, usize::from(shown), 0);
            }
        }
        sdl::EVENT_WINDOW_FOCUS_GAINED => {
            keys::refresh(api);
            let old = FOREGROUND.swap(h, Ordering::Relaxed);
            tell(h, wm::WM_ACTIVATEAPP, 1, 0);
            tell(h, wm::WM_ACTIVATE, wm::WA_ACTIVE as usize, old as isize);
            super::SetFocus(h as _);
        }
        sdl::EVENT_WINDOW_FOCUS_LOST => {
            let _ = FOREGROUND.compare_exchange(h, 0, Ordering::Relaxed, Ordering::Relaxed);
            keys::release_all();
            super::SetFocus(std::ptr::null_mut());
            tell(h, wm::WM_ACTIVATE, wm::WA_INACTIVE as usize, 0);
            tell(h, wm::WM_ACTIVATEAPP, 0, 0);
        }
        sdl::EVENT_WINDOW_CLOSE_REQUESTED => {
            tracing::info!(hwnd = format_args!("{h:#x}"), "the window was asked to close");
            tell(h, wm::WM_SYSCOMMAND, wm::SC_CLOSE as usize, 0);
        }
        sdl::EVENT_WINDOW_EXPOSED => {
            super::queue::of(w.tid).invalidate(h);
        }
        sdl::EVENT_WINDOW_ENTER_FULLSCREEN | sdl::EVENT_WINDOW_LEAVE_FULLSCREEN => {
            w.lock().fullscreen = e.common.kind == sdl::EVENT_WINDOW_ENTER_FULLSCREEN;
        }
        _ => {}
    }
}

fn key(e: &sdl::KeyboardEvent) {
    let Some((vk, scan, extended)) = keys::from_scancode(e.scancode) else { return };
    let was_down = keys::is_down(vk);
    keys::set(vk, e.down);
    let h = hwnd_of(e.window);
    if h == 0 {
        return;
    }
    let alt = keys::is_down(keys::VK_MENU);
    let ctrl = keys::is_down(keys::VK_CONTROL);
    let system = (alt && !ctrl) || vk == 0x79; // F10 is a system key
    let message = match (e.down, system) {
        (true, false) => wm::WM_KEYDOWN,
        (true, true) => wm::WM_SYSKEYDOWN,
        (false, false) => wm::WM_KEYUP,
        (false, true) => wm::WM_SYSKEYUP,
    };
    let previous = if e.down { e.repeat || was_down } else { true };
    let lparam = 1u32
        | (u32::from(scan) << 16)
        | (u32::from(extended) << 24)
        | (u32::from(alt) << 29)
        | (u32::from(previous) << 30)
        | (u32::from(!e.down) << 31);
    post(h, message, usize::from(keys::message_key(vk)), lparam as i32 as isize);
}

fn mouse_keys() -> usize {
    let mut flags = 0;
    for (vk, flag) in [
        (keys::VK_LBUTTON, MK_LBUTTON),
        (keys::VK_RBUTTON, MK_RBUTTON),
        (keys::VK_MBUTTON, MK_MBUTTON),
        (keys::VK_XBUTTON1, MK_XBUTTON1),
        (keys::VK_XBUTTON2, MK_XBUTTON2),
        (keys::VK_SHIFT, MK_SHIFT),
        (keys::VK_CONTROL, MK_CONTROL),
    ] {
        if keys::is_down(vk) {
            flags |= flag;
        }
    }
    flags
}

/// Where window-relative (`x`, `y`) of SDL window `id` is on the screen,
/// and the window (the capture's, if any) and its client position.
fn place(id: u32, x: f32, y: f32) -> (usize, i32, i32) {
    let h = hwnd_of(id);
    let origin = find(h).map_or((0, 0), |w| {
        let r = w.lock().rect;
        (r.left, r.top)
    });
    let (sx, sy) = (origin.0 + x.round() as i32, origin.1 + y.round() as i32);
    super::set_cursor_position(sx, sy);
    let target = match super::input::capture() {
        0 => h,
        captured => captured,
    };
    let client = find(target).map_or((sx, sy), |w| {
        let r = w.lock().rect;
        (sx - r.left, sy - r.top)
    });
    (target, client.0, client.1)
}

/// Sub-pixel motion SDL reports, kept until it makes whole counts.
static REMAINDER: Mutex<(f32, f32)> = Mutex::new((0.0, 0.0));

fn motion(e: &sdl::MouseMotionEvent) {
    let (target, x, y) = place(e.window, e.x, e.y);
    if target != 0 {
        post(target, wm::WM_MOUSEMOVE, mouse_keys(), makelong(x, y));
    }
    let (dx, dy) = {
        let mut rest = REMAINDER.lock().unwrap_or_else(|e| e.into_inner());
        let (fx, fy) = (rest.0 + e.xrel, rest.1 + e.yrel);
        let (dx, dy) = (fx.trunc(), fy.trunc());
        *rest = (fx - dx, fy - dy);
        (dx as i32, dy as i32)
    };
    if dx != 0 || dy != 0 {
        super::input::raw_mouse(dx, dy, 0, 0);
    }
}

fn button(e: &sdl::MouseButtonEvent) {
    let (vk, down_msg, up_msg, xbutton, raw_down, raw_up) = match e.button {
        sdl::BUTTON_LEFT => (keys::VK_LBUTTON, wm::WM_LBUTTONDOWN, wm::WM_LBUTTONUP, 0, 0x1, 0x2),
        sdl::BUTTON_RIGHT => (keys::VK_RBUTTON, wm::WM_RBUTTONDOWN, wm::WM_RBUTTONUP, 0, 0x4, 0x8),
        sdl::BUTTON_MIDDLE => (keys::VK_MBUTTON, wm::WM_MBUTTONDOWN, wm::WM_MBUTTONUP, 0, 0x10, 0x20),
        sdl::BUTTON_X1 => (keys::VK_XBUTTON1, wm::WM_XBUTTONDOWN, wm::WM_XBUTTONUP, 1, 0x40, 0x80),
        sdl::BUTTON_X2 => (keys::VK_XBUTTON2, wm::WM_XBUTTONDOWN, wm::WM_XBUTTONUP, 2, 0x100, 0x200),
        _ => return,
    };
    keys::set(vk, e.down);
    let (target, x, y) = place(e.window, e.x, e.y);
    if target != 0 {
        let message = if e.down { down_msg } else { up_msg };
        post(target, message, mouse_keys() | (xbutton << 16), makelong(x, y));
    }
    super::input::raw_mouse(0, 0, if e.down { raw_down } else { raw_up }, 0);
}

fn wheel(e: &sdl::MouseWheelEvent) {
    let flip = if e.direction == 1 { -1.0 } else { 1.0 };
    let h = hwnd_of(e.window);
    let target = match super::input::capture() {
        0 => h,
        captured => captured,
    };
    let (sx, sy) = super::cursor_position();
    for (amount, message) in [(e.y, wm::WM_MOUSEWHEEL), (e.x, wm::WM_MOUSEHWHEEL)] {
        let delta = (amount * flip * 120.0).round() as i32;
        if delta == 0 || target == 0 {
            continue;
        }
        post(target, message, mouse_keys() | ((delta as u16 as usize) << 16), makelong(sx, sy));
        if message == wm::WM_MOUSEWHEEL {
            super::input::raw_mouse(0, 0, 0x400, delta as i16 as u16);
        }
    }
}
