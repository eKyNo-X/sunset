//! Win32 functions larp main started calling from host code (12/12, larp 3ca241ca), answered for Linux:
//! a file move and a file lock for the bindings and play-time files, refusals for the TDR registry keys,
//! the minidump writer, the class word of a window and AMD's compiler module information.
use std::ffi::c_void;

use crate::win32;

win32! {
    /// A file moved (bindings.ini's atomic save): as `MoveFileExW` without flags.
    fn MoveFileW(from: *const u16, to: *const u16) -> i32 {
        crate::fs::MoveFileW(from, to)
    }

    /// The play-time file's lock: one process writes it here, so the lock is granted.
    fn LockFileEx(_file: *mut c_void, _flags: u32, _reserved: u32, _low: u32, _high: u32, _overlapped: *mut c_void) -> i32 {
        1
    }

    /// No Windows registry for the display driver's timeout: refused (ERROR_ACCESS_DENIED).
    fn RegSetKeyValueW(_key: isize, _sub: *const u16, _name: *const u16, _kind: u32, _data: *const c_void, _len: u32) -> u32 {
        5
    }

    /// See [`RegSetKeyValueW`].
    fn RegDeleteKeyValueW(_key: isize, _sub: *const u16, _name: *const u16) -> u32 {
        5
    }

    /// No minidump on Linux (the crash log keeps the state); FALSE.
    fn MiniDumpWriteDump(_process: *mut c_void, _pid: u32, _file: *mut c_void, _kind: u32, _exception: *const c_void, _stream: *const c_void, _callback: *const c_void) -> i32 {
        0
    }

    /// AMD's compiler module is not loaded here: FALSE.
    fn K32GetModuleInformation(_process: *mut c_void, _module: *mut c_void, _info: *mut c_void, _size: u32) -> i32 {
        0
    }

    /// A window class's word: none kept here (larp reads it for a debug line).
    fn GetClassLongPtrW(_hwnd: *mut c_void, _index: i32) -> usize {
        0
    }

    /// The cursor's clip is not read back here: FALSE (the caller then sets its clip again).
    fn GetClipCursor(_rect: *mut c_void) -> i32 {
        0
    }
}
