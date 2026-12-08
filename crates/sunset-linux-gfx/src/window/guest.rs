//! The title's window functions (`extern "win64"`), from the API sets
//! `ext-ms-win-rtcore-ntuser-*`, which `sunset_hle`'s host policy passes to
//! the host's user32. The title's `CreateWindowEx{A,W}` is
//! `sunset_hle`'s lifecycle module's (it forwards to `crate::window`); what
//! remains is the class, the message pump and the window procedure's
//! helpers. The title imports `RegisterClassExA`, `DefWindowProcA`,
//! `ShowWindow`, `PeekMessageA`, `TranslateMessage` and `DispatchMessageA`
//! from them (the set the macOS port of VIctory serves the same title,
//! `host_posix/system.rs`); their W forms and a few neighbours are given too.
//!
//! Procedures the title registers or sets are `win64`: they are recorded
//! ([`super::guest_proc`]) so that dispatching and `CallWindowProcW` call
//! them with that ABI.

#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{self as wm, MSG, WNDCLASSEXA, WNDCLASSEXW};
use windows_sys::core::BOOL;

use super::{Abi, register_class};

extern "win64" fn RegisterClassExW(class: *const WNDCLASSEXW) -> u16 {
    // SAFETY: the title's class description.
    unsafe { class.as_ref() }.map_or(0, |c| register_class(c, Abi::Win64))
}

extern "win64" fn RegisterClassExA(class: *const WNDCLASSEXA) -> u16 {
    // SAFETY: the title's class description.
    let Some(a) = (unsafe { class.as_ref() }) else { return 0 };
    let name: Vec<u16> = if (a.lpszClassName as usize) < 0x1_0000 {
        return 0; // an atom names no new class
    } else {
        // SAFETY: a NUL-terminated name.
        String::from_utf8_lossy(unsafe { std::ffi::CStr::from_ptr(a.lpszClassName.cast()) }.to_bytes()).encode_utf16().chain([0]).collect()
    };
    let w = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: a.style,
        lpfnWndProc: a.lpfnWndProc,
        cbClsExtra: a.cbClsExtra,
        cbWndExtra: a.cbWndExtra,
        hInstance: a.hInstance,
        hIcon: a.hIcon,
        hCursor: a.hCursor,
        hbrBackground: a.hbrBackground,
        lpszMenuName: std::ptr::null(),
        lpszClassName: name.as_ptr(),
        hIconSm: a.hIconSm,
    };
    register_class(&w, Abi::Win64)
}

extern "win64" fn DefWindowProcW(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    super::DefWindowProcW(hwnd, message, wparam, lparam)
}

extern "win64" fn DefWindowProcA(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        // Text in and out of an ANSI procedure is narrow.
        wm::WM_SETTEXT | wm::WM_GETTEXT | wm::WM_GETTEXTLENGTH | wm::WM_NCCREATE => super::def_window_proc_a(hwnd, message, wparam, lparam),
        _ => super::DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

extern "win64" fn ShowWindow(hwnd: HWND, command: i32) -> BOOL {
    super::ShowWindow(hwnd, command)
}

extern "win64" fn UpdateWindow(hwnd: HWND) -> BOOL {
    BOOL::from(super::find(hwnd as usize).is_some())
}

extern "win64" fn PeekMessageW(msg: *mut MSG, hwnd: HWND, min: u32, max: u32, remove: u32) -> BOOL {
    super::peek_message(msg, hwnd, min, max, remove)
}

extern "win64" fn GetMessageW(msg: *mut MSG, hwnd: HWND, min: u32, max: u32) -> BOOL {
    super::GetMessageW(msg, hwnd, min, max)
}

extern "win64" fn TranslateMessage(msg: *const MSG) -> BOOL {
    super::TranslateMessage(msg)
}

extern "win64" fn DispatchMessageW(msg: *const MSG) -> LRESULT {
    super::DispatchMessageW(msg)
}

extern "win64" fn PostQuitMessage(code: i32) {
    super::PostQuitMessage(code)
}

extern "win64" fn PostMessageW(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> BOOL {
    super::PostMessageW(hwnd, message, wparam, lparam)
}

extern "win64" fn SendMessageW(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    super::SendMessageW(hwnd, message, wparam, lparam)
}

extern "win64" fn DestroyWindow(hwnd: HWND) -> BOOL {
    super::DestroyWindow(hwnd)
}

extern "win64" fn IsWindow(hwnd: HWND) -> BOOL {
    BOOL::from(super::find(hwnd as usize).is_some())
}

extern "win64" fn GetClientRect(hwnd: HWND, rect: *mut RECT) -> BOOL {
    super::GetClientRect(hwnd, rect)
}

extern "win64" fn GetWindowLongPtrW(hwnd: HWND, index: i32) -> isize {
    super::GetWindowLongPtrW(hwnd, index)
}

extern "win64" fn SetWindowLongPtrW(hwnd: HWND, index: i32, value: isize) -> isize {
    if index == wm::GWLP_WNDPROC {
        super::guest_proc(value as usize);
    }
    super::SetWindowLongPtrW(hwnd, index, value)
}

extern "win64" fn CallWindowProcW(previous: wm::WNDPROC, hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    super::CallWindowProcW(previous, hwnd, message, wparam, lparam)
}

/// `(dll pattern, name, address)` of every title-facing window function.
pub fn exports() -> Vec<(&'static str, &'static str, usize)> {
    let one: [(&'static str, usize); 17] = [
        ("RegisterClassExW", RegisterClassExW as *const () as usize),
        ("RegisterClassExA", RegisterClassExA as *const () as usize),
        ("DefWindowProcW", DefWindowProcW as *const () as usize),
        ("DefWindowProcA", DefWindowProcA as *const () as usize),
        ("ShowWindow", ShowWindow as *const () as usize),
        ("UpdateWindow", UpdateWindow as *const () as usize),
        ("PeekMessageW", PeekMessageW as *const () as usize),
        ("GetMessageW", GetMessageW as *const () as usize),
        ("TranslateMessage", TranslateMessage as *const () as usize),
        ("DispatchMessageW", DispatchMessageW as *const () as usize),
        ("PostQuitMessage", PostQuitMessage as *const () as usize),
        ("PostMessageW", PostMessageW as *const () as usize),
        ("SendMessageW", SendMessageW as *const () as usize),
        ("DestroyWindow", DestroyWindow as *const () as usize),
        ("IsWindow", IsWindow as *const () as usize),
        ("GetClientRect", GetClientRect as *const () as usize),
        ("CallWindowProcW", CallWindowProcW as *const () as usize),
    ];
    // The A forms whose arguments carry no text are the W ones.
    let same: [(&'static str, usize); 7] = [
        ("PeekMessageA", PeekMessageW as *const () as usize),
        ("GetMessageA", GetMessageW as *const () as usize),
        ("DispatchMessageA", DispatchMessageW as *const () as usize),
        ("PostMessageA", PostMessageW as *const () as usize),
        ("SendMessageA", SendMessageW as *const () as usize),
        ("GetWindowLongPtrA", GetWindowLongPtrW as *const () as usize),
        ("SetWindowLongPtrA", SetWindowLongPtrW as *const () as usize),
    ];
    let both: [(&'static str, usize); 2] =
        [("GetWindowLongPtrW", GetWindowLongPtrW as *const () as usize), ("SetWindowLongPtrW", SetWindowLongPtrW as *const () as usize)];
    // Only the API sets: sunset_hle's host policy passes those, and a title's
    // `LoadLibraryW("user32.dll")` must keep failing (the console has none;
    // `sunset_hle::modules::kernel`, `HOST_API_SETS`).
    one.iter().chain(&same).chain(&both).map(|&(name, address)| ("ext-ms-win-rtcore-ntuser-*", name, address)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    static SEEN: Mutex<Vec<(u32, String)>> = Mutex::new(Vec::new());

    /// The title's procedure, `win64`, reading its creation structure the A way.
    extern "win64" fn title_proc(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        let mut text = String::new();
        if message == wm::WM_CREATE {
            // SAFETY: an A window's WM_CREATE carries CREATESTRUCTA.
            let cs = unsafe { &*(lparam as *const wm::CREATESTRUCTA) };
            // SAFETY: a NUL-terminated narrow name.
            text = unsafe { std::ffi::CStr::from_ptr(cs.lpszName.cast()) }.to_string_lossy().into_owned();
        }
        SEEN.lock().unwrap().push((message, text));
        DefWindowProcA(hwnd, message, wparam, lparam)
    }

    /// A class the title registers (A form, win64 procedure), a window of it
    /// made the way `sunset_hle`'s lifecycle module makes it (the SysV
    /// `CreateWindowExA`), and the title's pump (PeekMessageA,
    /// DispatchMessageA): its procedure gets every message, with narrow strings.
    #[test]
    fn the_title_s_class_window_and_pump_work_together() {
        let name = c"SunsetLinuxTitleClass";
        let wc = WNDCLASSEXA {
            cbSize: size_of::<WNDCLASSEXA>() as u32,
            lpfnWndProc: Some(
                // SAFETY: the class holds the title's procedure, called as win64 (recorded below).
                unsafe { std::mem::transmute::<extern "win64" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT, unsafe extern "system" fn(HWND, u32, WPARAM, LPARAM) -> LRESULT>(title_proc) },
            ),
            lpszClassName: name.as_ptr().cast(),
            // SAFETY: an all-zero WNDCLASSEXA is valid for the other fields.
            ..unsafe { std::mem::zeroed() }
        };
        assert_ne!(RegisterClassExA(&wc), 0);
        let hwnd = super::super::CreateWindowExA(
            0,
            name.as_ptr().cast(),
            c"title".as_ptr().cast(),
            0,
            0,
            0,
            64,
            64,
            (usize::MAX - 2) as HWND, // HWND_MESSAGE: no SDL needed
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            std::ptr::null(),
        );
        assert!(!hwnd.is_null());
        assert!(SEEN.lock().unwrap().iter().any(|(m, t)| *m == wm::WM_CREATE && t == "title"));
        assert_eq!(PostMessageW(hwnd, wm::WM_USER + 9, 0, 0), 1);
        // SAFETY: an all-zero MSG is valid output storage.
        let mut msg: MSG = unsafe { std::mem::zeroed() };
        assert_eq!(PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, wm::PM_REMOVE), 1);
        DispatchMessageW(&msg);
        assert_eq!(SEEN.lock().unwrap().last().unwrap().0, wm::WM_USER + 9);
        let mut text = [0u8; 16];
        assert_eq!(super::super::SendMessageW(hwnd, wm::WM_GETTEXT, 16, text.as_mut_ptr() as isize), 5);
        assert_eq!(&text[..5], b"title");
        assert_eq!(DestroyWindow(hwnd), 1);
    }

    #[test]
    fn every_export_is_offered_for_the_api_sets_only() {
        let list = exports();
        assert!(list.iter().any(|e| e.0 == "ext-ms-win-rtcore-ntuser-*" && e.1 == "PeekMessageA"));
        assert!(list.iter().any(|e| e.1 == "RegisterClassExA"));
        assert!(list.iter().all(|e| e.0 != "user32.dll"), "the title gets no user32.dll");
        assert!(!list.iter().any(|e| e.1.starts_with("CreateWindowEx")), "sunset_hle's lifecycle module serves those");
    }
}
