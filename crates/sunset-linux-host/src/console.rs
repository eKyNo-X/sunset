//! The console: standard handles, the terminal's size and input, and the
//! questions `sunset play` asks about its window (`apps/sunset/src/play.rs`).
//!
//! The standard handles are descriptors 0, 1 and 2 (a closed one is no
//! handle, as on Windows for a process started without them). A console is
//! a terminal: `FlushConsoleInputBuffer` drops typed input not read yet
//! (`tcflush`), `GetConsoleProcessList` counts the processes whose
//! controlling terminal is ours (`/proc/<pid>/stat`, `tty_nr`), so a
//! terminal opened for `sunset` alone counts one and a shell someone typed
//! in counts two or more, which is the distinction `console_is_ours` draws.
//! There is no console window: `GetConsoleWindow` is null, which Sunset
//! reads as "no window to minimise".

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Console::*;

use crate::{Handle, INVALID, KERNEL, exports, fail, put, set_error, win32};

/// This process's controlling terminal (`tty_nr` of `/proc/<pid>/stat`), 0 for none.
fn terminal_of(pid: &str) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // pid (comm) state ppid pgrp session tty_nr ...: comm may hold spaces, so after the last ')'.
    let rest = &stat[stat.rfind(')')? + 2..];
    rest.split(' ').nth(4)?.parse().ok()
}

win32! {
    fn GetStdHandle(which: u32) -> Handle {
        let fd = match which {
            STD_INPUT_HANDLE => 0,
            STD_OUTPUT_HANDLE => 1,
            STD_ERROR_HANDLE => 2,
            _ => return fail(ERROR_INVALID_HANDLE, INVALID),
        };
        // SAFETY: a query of one of our standard descriptors.
        if unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0 {
            return std::ptr::null_mut();
        }
        sunset_linux_core::fd_handle(fd) as Handle
    }

    fn FlushConsoleInputBuffer(input: Handle) -> i32 {
        let Some(fd) = sunset_linux_core::handle_fd(input as usize) else {
            return fail(ERROR_INVALID_HANDLE, 0);
        };
        // SAFETY: plain terminal calls on a descriptor the caller holds.
        unsafe {
            if libc::isatty(fd) == 0 {
                return fail(ERROR_INVALID_HANDLE, 0);
            }
            libc::tcflush(fd, libc::TCIFLUSH);
        }
        1
    }

    fn GetConsoleProcessList(list: *mut u32, count: u32) -> u32 {
        let Some(ours) = terminal_of("self").filter(|&t| t != 0) else {
            return fail(ERROR_INVALID_HANDLE, 0);
        };
        let mut pids = Vec::new();
        if let Ok(dir) = std::fs::read_dir("/proc") {
            for entry in dir.flatten() {
                let name = entry.file_name();
                let Some(name) = name.to_str().filter(|n| n.bytes().all(|b| b.is_ascii_digit())) else { continue };
                if terminal_of(name) == Some(ours) {
                    pids.push(name.parse::<u32>().unwrap_or(0));
                }
            }
        }
        let total = pids.len() as u32;
        if !list.is_null() && total <= count {
            // SAFETY: the caller's list of `count` ids.
            unsafe { std::ptr::copy_nonoverlapping(pids.as_ptr(), list, pids.len()) };
        }
        total
    }

    fn GetConsoleWindow() -> windows_sys::Win32::Foundation::HWND {
        std::ptr::null_mut()
    }

    /// shortcut: accepted and never called (larp main's pad code asks to hear Ctrl+C and the
    /// console's close): a terminal's Ctrl+C ends the process by its signal, as before.
    fn SetConsoleCtrlHandler(_handler: usize, _add: i32) -> i32 {
        1
    }
}

/// `WriteConsoleW`: the text as UTF-8 to the descriptor.
pub(crate) extern "win64" fn WriteConsoleW(out: Handle, text: *const u16, len: u32, written: *mut u32, _reserved: *const core::ffi::c_void) -> i32 {
    let Some(fd) = sunset_linux_core::handle_fd(out as usize) else {
        return fail(ERROR_INVALID_HANDLE, 0);
    };
    if text.is_null() && len > 0 {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    // SAFETY: the caller's `len` units.
    let units = if len == 0 { &[][..] } else { unsafe { std::slice::from_raw_parts(text, len as usize) } };
    let bytes = String::from_utf16_lossy(units).into_bytes();
    let mut done = 0;
    while done < bytes.len() {
        // SAFETY: a slice of our local buffer.
        let n = unsafe { libc::write(fd, bytes[done..].as_ptr().cast(), bytes.len() - done) };
        if n < 0 {
            if crate::errno() == libc::EINTR {
                continue;
            }
            return fail(crate::win32_from_errno(crate::errno()), 0);
        }
        done += n as usize;
    }
    // SAFETY: the caller's out pointer.
    unsafe { put(written, len) };
    1
}

pub(crate) extern "win64" fn WriteConsoleA(out: Handle, text: *const u8, len: u32, written: *mut u32, _reserved: *const core::ffi::c_void) -> i32 {
    let Some(fd) = sunset_linux_core::handle_fd(out as usize) else {
        return fail(ERROR_INVALID_HANDLE, 0);
    };
    let mut done = 0usize;
    while done < len as usize {
        // SAFETY: the caller's `len` bytes.
        let n = unsafe { libc::write(fd, text.add(done).cast(), len as usize - done) };
        if n < 0 {
            if crate::errno() == libc::EINTR {
                continue;
            }
            return fail(crate::win32_from_errno(crate::errno()), 0);
        }
        done += n as usize;
    }
    // SAFETY: the caller's out pointer.
    unsafe { put(written, len) };
    1
}

/// The terminal's size as a screen buffer the size of its window.
pub(crate) extern "win64" fn GetConsoleScreenBufferInfo(out: Handle, info: *mut CONSOLE_SCREEN_BUFFER_INFO) -> i32 {
    let Some(fd) = sunset_linux_core::handle_fd(out as usize) else {
        return fail(ERROR_INVALID_HANDLE, 0);
    };
    // SAFETY: a terminal query into a local.
    let size = unsafe {
        let mut ws: libc::winsize = std::mem::zeroed();
        if libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) != 0 {
            return fail(ERROR_INVALID_HANDLE, 0);
        }
        ws
    };
    let (w, h) = (size.ws_col.max(1) as i16, size.ws_row.max(1) as i16);
    let data = CONSOLE_SCREEN_BUFFER_INFO {
        dwSize: COORD { X: w, Y: h },
        dwCursorPosition: COORD { X: 0, Y: h - 1 },
        wAttributes: 7,
        srWindow: SMALL_RECT { Left: 0, Top: 0, Right: w - 1, Bottom: h - 1 },
        dwMaximumWindowSize: COORD { X: w, Y: h },
    };
    // SAFETY: the caller's structure.
    unsafe { put(info, data) };
    1
}

pub(crate) extern "win64" fn GetConsoleMode(console: Handle, mode: *mut u32) -> i32 {
    let Some(fd) = sunset_linux_core::handle_fd(console as usize) else {
        return fail(ERROR_INVALID_HANDLE, 0);
    };
    // SAFETY: a terminal query.
    if unsafe { libc::isatty(fd) } == 0 {
        return fail(ERROR_INVALID_HANDLE, 0);
    }
    let value = if fd == 0 { ENABLE_PROCESSED_INPUT | ENABLE_LINE_INPUT | ENABLE_ECHO_INPUT } else { ENABLE_PROCESSED_OUTPUT | ENABLE_WRAP_AT_EOL_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING };
    // SAFETY: the caller's out pointer.
    unsafe { put(mode, value) };
    1
}

/// shortcut: modes are accepted and not applied (a terminal is always in
/// the mode a console with virtual terminal processing has).
pub(crate) extern "win64" fn SetConsoleMode(console: Handle, _mode: u32) -> i32 {
    if sunset_linux_core::handle_fd(console as usize).is_none() {
        return fail(ERROR_INVALID_HANDLE, 0);
    }
    set_error(ERROR_SUCCESS);
    1
}

pub(crate) extern "win64" fn GetConsoleCP() -> u32 {
    65001
}

pub(crate) extern "win64" fn GetConsoleOutputCP() -> u32 {
    65001
}

pub(crate) fn exports(out: &mut Vec<crate::GuestExport>) {
    exports!(out, KERNEL;
        GetStdHandle::win64, FlushConsoleInputBuffer::win64, GetConsoleProcessList::win64, GetConsoleWindow::win64,
        WriteConsoleW, WriteConsoleA, GetConsoleScreenBufferInfo, GetConsoleMode, SetConsoleMode, GetConsoleCP, GetConsoleOutputCP,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standard_handles_are_descriptors() {
        // SAFETY: plain queries.
        unsafe {
            assert_eq!(sunset_linux_core::handle_fd(GetStdHandle(STD_ERROR_HANDLE) as usize), Some(2));
            assert_eq!(GetStdHandle(5), INVALID);
            assert!(GetConsoleWindow().is_null());
        }
    }

    #[test]
    fn our_terminal_is_read_from_proc() {
        // The test runner may or may not have a terminal; both parse.
        assert!(terminal_of("self").is_some());
    }
}
