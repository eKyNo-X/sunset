//! Borderless full screen, how the picture fills it, and full screen from
//! the start. Ported from Sunset's sunset-hle/src/modules/lifecycle.rs
//! (`SUNSET_FULLSCREEN`, `_RES`, `_BARS`).
//!
//! - `SUNSET_FULLSCREEN=1`: the title's window is made a borderless window
//!   over its monitor when it is made ([`at_start`]), the picture keeping
//!   its shape, with black bars where the screen is of another shape (a
//!   21:9 picture on a 16:9 screen, or 16:9 on an ultrawide).
//!   `SUNSET_FULLSCREEN=stretch`: the picture fills the screen whatever its
//!   shape. Unset: the window stays a window until Alt+Enter.
//! - Alt+Enter (`crate::host::alt_enter`) goes the same way: bars unless
//!   `SUNSET_FULLSCREEN=stretch`, or, with `SUNSET_FULLSCREEN` unset, stretched
//!   as before.
//! - `SUNSET_FULLSCREEN_RES=WIDTHxHEIGHT`: the area covered, from the
//!   monitor's top left corner, in place of the whole monitor (a screen
//!   run at a smaller desktop size than its own, a part of a large one).
//! - `SUNSET_FULLSCREEN_BARS=0`: no black window behind the bars (the desktop
//!   shows there).
//!
//! The swap chain is not touched: its buffers keep the picture's size and
//! the system scales them to the window.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::w;

/// How the picture fills a full screen.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Fill {
    /// The picture's shape kept, centred, bars where the screen is of
    /// another shape.
    Bars,
    /// The whole screen, whatever the picture's shape.
    Stretch,
}

/// `SUNSET_FULLSCREEN`: `Some` with full screen from the start.
fn asked() -> Option<Fill> {
    match std::env::var("SUNSET_FULLSCREEN").ok()?.trim() {
        "1" | "on" | "bars" => Some(Fill::Bars),
        "stretch" => Some(Fill::Stretch),
        _ => None,
    }
}

/// How Alt+Enter and the start fill the screen: as `SUNSET_FULLSCREEN`
/// asks, stretched without it (as Alt+Enter always did).
pub(crate) fn fill() -> Fill {
    asked().unwrap_or(Fill::Stretch)
}

/// The picture's size, width in the high half; 0 before the first present.
static PICTURE: AtomicU64 = AtomicU64::new(0);

/// The size of the picture the swap chain shows (at its making and at
/// every resize of its buffers).
pub(crate) fn picture(width: u32, height: u32) {
    PICTURE.store(u64::from(width) << 32 | u64::from(height), Ordering::Relaxed);
}

/// `SUNSET_FULLSCREEN_RES=WIDTHxHEIGHT`.
fn asked_area() -> Option<(i32, i32)> {
    let v = std::env::var("SUNSET_FULLSCREEN_RES").ok()?;
    let (w, h) = v.trim().split_once(['x', 'X'])?;
    let (w, h) = (w.trim().parse::<i32>().ok()?, h.trim().parse::<i32>().ok()?);
    ((320..=16384).contains(&w) && (200..=16384).contains(&h)).then_some((w, h))
}

/// The centred `(x, y, w, h)` box for `content_w` x `content_h` inside
/// `screen_w` x `screen_h`, keeping its proportions unless `stretch`.
/// Pure, for testing.
fn fit_box(screen_w: i32, screen_h: i32, content_w: i32, content_h: i32, stretch: bool) -> (i32, i32, i32, i32) {
    if stretch || content_w <= 0 || content_h <= 0 || screen_w <= 0 || screen_h <= 0 {
        return (0, 0, screen_w, screen_h);
    }
    let scale = f64::min(f64::from(screen_w) / f64::from(content_w), f64::from(screen_h) / f64::from(content_h));
    let w = ((f64::from(content_w) * scale).round() as i32).clamp(1, screen_w);
    let h = ((f64::from(content_h) * scale).round() as i32).clamp(1, screen_h);
    ((screen_w - w) / 2, (screen_h - h) / 2, w, h)
}

/// Where a full-screen `hwnd` goes on `monitor` (its whole rectangle):
/// the window's rectangle, and the rectangle a black backdrop covers
/// behind it, if bars show.
pub(crate) fn area(hwnd: HWND, monitor: RECT) -> (RECT, Option<RECT>) {
    let (sw, sh) = asked_area().unwrap_or((monitor.right - monitor.left, monitor.bottom - monitor.top));
    let screen = RECT { left: monitor.left, top: monitor.top, right: monitor.left + sw, bottom: monitor.top + sh };
    let (cw, ch) = match PICTURE.load(Ordering::Relaxed) {
        0 => {
            let mut client = RECT::default();
            // SAFETY: a plain query of a window of this process.
            match unsafe { GetClientRect(hwnd, &mut client) } {
                Ok(()) => (client.right - client.left, client.bottom - client.top),
                Err(_) => (0, 0),
            }
        }
        size => ((size >> 32) as i32, (size & 0xFFFF_FFFF) as i32),
    };
    let (x, y, w, h) = fit_box(sw, sh, cw, ch, fill() == Fill::Stretch);
    let placed = RECT { left: screen.left + x, top: screen.top + y, right: screen.left + x + w, bottom: screen.top + y + h };
    let bars = std::env::var_os("SUNSET_FULLSCREEN_BARS").is_none_or(|v| v != "0");
    let barred = bars && (w < sw || h < sh);
    tracing::info!(
        screen = ?(sw, sh),
        picture = ?(cw, ch),
        placed = ?(placed.left, placed.top, w, h),
        fill = ?fill(),
        "full screen: the window's place"
    );
    (placed, barred.then_some(screen))
}

/// The black window behind a full-screen window with bars: its owner and
/// itself, as numbers.
static BACKDROP: Mutex<Option<(usize, usize)>> = Mutex::new(None);

/// Puts a black, disabled, never-active window over `screen`, right
/// behind `hwnd`. On `hwnd`'s thread, which then owns it.
pub(crate) fn backdrop(hwnd: HWND, screen: RECT) {
    remove_backdrop(hwnd);
    use windows::Win32::Graphics::Gdi::{BLACK_BRUSH, GetStockObject, HBRUSH};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    static CLASS: std::sync::Once = std::sync::Once::new();
    let class = w!("sunset-backdrop");
    // SAFETY: registers a plain class once and makes a window of it; plain
    // calls on windows of this thread.
    unsafe {
        let Ok(instance) = GetModuleHandleW(None) else { return };
        CLASS.call_once(|| {
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(backdrop_proc),
                hInstance: instance.into(),
                hbrBackground: HBRUSH(GetStockObject(BLACK_BRUSH).0),
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassExW(&wc);
        });
        let (w, h) = (screen.right - screen.left, screen.bottom - screen.top);
        let Ok(made) = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class,
            w!(""),
            WS_POPUP | WS_DISABLED,
            screen.left,
            screen.top,
            w,
            h,
            None,
            None,
            Some(instance.into()),
            None,
        ) else {
            tracing::warn!("full screen: no black window behind the bars");
            return;
        };
        let _ = SetWindowPos(made, Some(hwnd), screen.left, screen.top, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        *BACKDROP.lock().unwrap_or_else(|e| e.into_inner()) = Some((hwnd.0 as usize, made.0 as usize));
    }
}

/// The backdrop's procedure: the system's.
extern "system" fn backdrop_proc(
    hwnd: HWND,
    message: u32,
    wparam: windows::Win32::Foundation::WPARAM,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::LRESULT {
    // SAFETY: the default handling for our window.
    unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
}

/// Takes away the black window behind `hwnd`, if it has one. On `hwnd`'s
/// thread.
pub(crate) fn remove_backdrop(hwnd: HWND) {
    let taken = {
        let mut held = BACKDROP.lock().unwrap_or_else(|e| e.into_inner());
        match *held {
            Some((owner, made)) if owner == hwnd.0 as usize => {
                *held = None;
                Some(made)
            }
            _ => None,
        }
    };
    if let Some(made) = taken {
        // SAFETY: a window this thread made.
        let _ = unsafe { DestroyWindow(HWND(made as *mut _)) };
    }
}

/// A top-level window the title has just made: full screen at once with
/// `SUNSET_FULLSCREEN` (`sunset_hle`'s window hook, on the window's thread).
pub fn at_start(hwnd: *mut std::ffi::c_void) {
    if asked().is_none() || hwnd.is_null() {
        return;
    }
    // Not a small helper window the title makes first: the one it shows
    // its picture in has the picture's size.
    let mut client = RECT::default();
    // SAFETY: a plain query of a window of this process.
    let sized = unsafe { GetClientRect(HWND(hwnd), &mut client) }.is_ok();
    if !sized || client.right - client.left < 640 || client.bottom - client.top < 360 {
        return;
    }
    static ONCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if ONCE.swap(true, Ordering::Relaxed) {
        return;
    }
    crate::host::switch_borderless(HWND(hwnd));
}

#[cfg(test)]
mod tests {
    use super::fit_box;

    #[test]
    fn the_box_keeps_the_shape_on_ultrawide_and_tall_screens() {
        // 16:9 on 21:9: bars left and right.
        assert_eq!(fit_box(5120, 2160, 3840, 2160, false), (640, 0, 3840, 2160));
        assert_eq!(fit_box(5120, 2160, 2560, 1440, false), (640, 0, 3840, 2160));
        // 21:9 on 16:9: bars above and below.
        assert_eq!(fit_box(2560, 1440, 3440, 1440, false), (0, 184, 2560, 1072));
        // 16:9 on 16:10.
        assert_eq!(fit_box(2560, 1600, 2560, 1440, false), (0, 80, 2560, 1440));
        // Stretched, or no picture yet: the whole screen.
        assert_eq!(fit_box(5120, 2160, 3840, 2160, true), (0, 0, 5120, 2160));
        assert_eq!(fit_box(1920, 1080, 0, 0, false), (0, 0, 1920, 1080));
    }
}
