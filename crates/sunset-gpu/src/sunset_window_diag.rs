//! Sunset: which window the swap chain is made for, and the process's other visible windows,
//! said once at the swap chain's making. A Windows player saw the title's window stay white
//! (the game ran, sound and loading went on) when another program had the focus as the game
//! opened its window, and the borderless switch posted to that window never ran (2026-12-10):
//! the swap chain may have been made for another window of the process.
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, InternalGetWindowText,
    IsWindowVisible,
};

fn describe(hwnd: HWND) -> String {
    let mut class = [0u16; 128];
    let mut title = [0u16; 128];
    let mut r = RECT::default();
    // SAFETY: plain queries on a window handle; the buffers are ours.
    unsafe {
        let n = GetClassNameW(hwnd, &mut class).max(0) as usize;
        // not GetWindowTextW: for a window of this process on another thread it sends WM_GETTEXT and waits,
        // which hung the render thread when the title's window thread was busy (VM run A1, 11/12)
        let t = InternalGetWindowText(hwnd, &mut title).max(0) as usize;
        let _ = GetWindowRect(hwnd, &mut r);
        format!(
            "{:#x} class '{}' title '{}' rect ({}, {}, {}x{}) visible {}",
            hwnd.0 as usize,
            String::from_utf16_lossy(&class[..n]),
            String::from_utf16_lossy(&title[..t]),
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            IsWindowVisible(hwnd).as_bool()
        )
    }
}

/// Says the window chosen for the swap chain, the foreground window, and this process's
/// visible top-level windows in Z order.
pub(crate) fn chosen(hwnd: HWND) {
    extern "system" fn visit(hwnd: HWND, list: LPARAM) -> windows::core::BOOL {
        let mut process = 0;
        // SAFETY: a window from the enumeration; `list` is ours.
        unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut process));
            if process == windows::Win32::System::Threading::GetCurrentProcessId() && IsWindowVisible(hwnd).as_bool() {
                (*(list.0 as *mut Vec<HWND>)).push(hwnd);
            }
        }
        true.into()
    }
    let mut list: Vec<HWND> = Vec::new();
    // SAFETY: the callback only pushes into `list`, which outlives the call.
    let _ = unsafe { EnumWindows(Some(visit), LPARAM(&raw mut list as isize)) };
    // SAFETY: a plain query.
    let front = unsafe { GetForegroundWindow() };
    let mut process = 0;
    // SAFETY: a plain query.
    unsafe { GetWindowThreadProcessId(front, Some(&mut process)) };
    let ours = process == std::process::id();
    tracing::info!(
        chosen = %describe(hwnd),
        foreground_is_ours = ours,
        visible = %list.iter().map(|&h| describe(h)).collect::<Vec<_>>().join(" ; "),
        "swap chain: its window"
    );
}
