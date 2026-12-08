//! Message boxes and dialogs, kept minimal: a message box's text goes to the
//! log and its default button is the answer, as if Enter were pressed
//! (Sunset asks yes/no questions with it, `apps/sunset/src/play.rs`
//! `ask_reset`, and shows the title's errors, `sunset_hle`'s xgameui).
//!
//! Dialog templates (`DialogBoxIndirectParamW`) are not built: the call
//! fails (-1). `sunset_hle`'s xgameui module uses them for the title's text
//! entry and choice dialogs, and treats a failed dialog as cancelled (no
//! text typed, the cancel choice).

#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging::{self as wm, DLGPROC, DLGTEMPLATE, MESSAGEBOX_RESULT, MESSAGEBOX_STYLE};
use windows_sys::core::{BOOL, PCWSTR};

/// The buttons of a message box style, as (result, label), left to right.
fn buttons(style: u32) -> &'static [(MESSAGEBOX_RESULT, &'static str)] {
    match style & 0xf {
        1 => &[(wm::IDOK, "OK"), (wm::IDCANCEL, "Cancel")],
        2 => &[(wm::IDABORT, "Abort"), (wm::IDRETRY, "Retry"), (wm::IDIGNORE, "Ignore")],
        3 => &[(wm::IDYES, "Yes"), (wm::IDNO, "No"), (wm::IDCANCEL, "Cancel")],
        4 => &[(wm::IDYES, "Yes"), (wm::IDNO, "No")],
        5 => &[(wm::IDRETRY, "Retry"), (wm::IDCANCEL, "Cancel")],
        6 => &[(wm::IDCANCEL, "Cancel"), (wm::IDTRYAGAIN, "Try Again"), (wm::IDCONTINUE, "Continue")],
        _ => &[(wm::IDOK, "OK")],
    }
}

/// The default button's place (`MB_DEFBUTTON1..4`).
fn default_button(style: u32, count: usize) -> usize {
    (((style >> 8) & 0xf) as usize).min(count.saturating_sub(1))
}

#[unsafe(no_mangle)]
pub extern "system" fn MessageBoxW(_hwnd: HWND, text: PCWSTR, caption: PCWSTR, style: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    let text = String::from_utf16_lossy(&crate::window::wide(text));
    let caption = String::from_utf16_lossy(&crate::window::wide(caption));
    let list = buttons(style);
    let (answer, label) = list[default_button(style, list.len())];
    tracing::warn!(%caption, %text, answer = label, "message box (not shown: its default button answers)");
    answer
}

#[unsafe(no_mangle)]
pub extern "system" fn DialogBoxIndirectParamW(_instance: HINSTANCE, _template: *const DLGTEMPLATE, _parent: HWND, _procedure: DLGPROC, _param: LPARAM) -> isize {
    tracing::warn!("a dialog template was asked for: not built on Linux (the caller takes it as cancelled)");
    sunset_linux_core::set_last_error(sunset_linux_core::error::CALL_NOT_IMPLEMENTED);
    -1
}

#[unsafe(no_mangle)]
pub extern "system" fn EndDialog(_dialog: HWND, _result: isize) -> BOOL {
    0
}

#[unsafe(no_mangle)]
pub extern "system" fn GetDlgItem(_dialog: HWND, _id: i32) -> HWND {
    std::ptr::null_mut()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styles_give_windows_buttons_and_the_default_answers() {
        let yes_no = buttons(wm::MB_YESNO);
        assert_eq!(yes_no.iter().map(|b| b.0).collect::<Vec<_>>(), [wm::IDYES, wm::IDNO]);
        assert_eq!(default_button(wm::MB_YESNO | wm::MB_DEFBUTTON2, 2), 1);
        assert_eq!(default_button(wm::MB_OK | wm::MB_DEFBUTTON3, 1), 0, "past the last button");
        let text: Vec<u16> = "Reset?\0".encode_utf16().collect();
        assert_eq!(MessageBoxW(std::ptr::null_mut(), text.as_ptr(), text.as_ptr(), wm::MB_YESNO | wm::MB_DEFBUTTON2), wm::IDNO);
        assert_eq!(MessageBoxW(std::ptr::null_mut(), text.as_ptr(), std::ptr::null(), wm::MB_OK), wm::IDOK);
    }
}
