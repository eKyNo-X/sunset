//! The two native calls of `ntdll.dll` this lot serves to the title's side:
//! `NtWriteFile` and `RtlNtStatusToDosError`, which Rust's standard library
//! on Windows writes and reads errors with (the loader lot's `load_probe`
//! DLL imports both). A write goes through `WriteFile` (`files.rs`), so it
//! reaches the same handles; it is done before the call returns (never
//! `STATUS_PENDING`), then the event, if any, is set. A Win32 failure comes
//! back as its NTSTATUS, or as `NTSTATUS_FROM_WIN32` (`0x8007xxxx`) when it
//! has none here, which `RtlNtStatusToDosError` turns back into the same
//! error.
//!
//! shortcut: an APC routine is not queued (the write is synchronous), and
//! the key is ignored.

use std::ffi::c_void;

use windows_sys::Win32::System::IO::OVERLAPPED;

use crate::{Handle, exports};

const STATUS_SUCCESS: i32 = 0;
const STATUS_ACCESS_VIOLATION: i32 = 0xC000_0005_u32 as i32;
/// What `RtlNtStatusToDosError` answers for a status it does not know.
const ERROR_MR_MID_NOT_FOUND: u32 = 317;

/// NTSTATUS to Win32 error, the common ones (as Windows maps them, after
/// Wine's table). The first entry of an error is the status it goes back to.
const STATUS_TO_ERROR: &[(u32, u32)] = &[
    (0xC000_0008, 6),    // STATUS_INVALID_HANDLE: ERROR_INVALID_HANDLE
    (0xC000_0022, 5),    // STATUS_ACCESS_DENIED: ERROR_ACCESS_DENIED
    (0xC000_000D, 87),   // STATUS_INVALID_PARAMETER: ERROR_INVALID_PARAMETER
    (0xC000_0017, 8),    // STATUS_NO_MEMORY: ERROR_NOT_ENOUGH_MEMORY
    (0xC000_007F, 112),  // STATUS_DISK_FULL: ERROR_DISK_FULL
    (0xC000_014B, 109),  // STATUS_PIPE_BROKEN: ERROR_BROKEN_PIPE
    (0xC000_0005, 998),  // STATUS_ACCESS_VIOLATION: ERROR_NOACCESS
    (0xC000_0034, 2),    // STATUS_OBJECT_NAME_NOT_FOUND: ERROR_FILE_NOT_FOUND
    (0xC000_003A, 3),    // STATUS_OBJECT_PATH_NOT_FOUND: ERROR_PATH_NOT_FOUND
    (0xC000_0043, 32),   // STATUS_SHARING_VIOLATION: ERROR_SHARING_VIOLATION
    (0xC000_0011, 38),   // STATUS_END_OF_FILE: ERROR_HANDLE_EOF
    (0xC000_0023, 122),  // STATUS_BUFFER_TOO_SMALL: ERROR_INSUFFICIENT_BUFFER
    (0xC000_00BB, 50),   // STATUS_NOT_SUPPORTED: ERROR_NOT_SUPPORTED
    (0xC000_0002, 1),    // STATUS_NOT_IMPLEMENTED: ERROR_INVALID_FUNCTION
    (0xC000_0001, 31),   // STATUS_UNSUCCESSFUL: ERROR_GEN_FAILURE
    (0xC000_0035, 183),  // STATUS_OBJECT_NAME_COLLISION: ERROR_ALREADY_EXISTS
    (0xC000_0120, 995),  // STATUS_CANCELLED: ERROR_OPERATION_ABORTED
    (0xC000_00B0, 233),  // STATUS_PIPE_DISCONNECTED: ERROR_PIPE_NOT_CONNECTED
    (0xC000_0101, 145),  // STATUS_DIRECTORY_NOT_EMPTY: ERROR_DIR_NOT_EMPTY
    (0xC000_0103, 267),  // STATUS_NOT_A_DIRECTORY: ERROR_DIRECTORY
    (0xC000_0225, 1168), // STATUS_NOT_FOUND: ERROR_NOT_FOUND
    (0xC000_009A, 1450), // STATUS_INSUFFICIENT_RESOURCES: ERROR_NO_SYSTEM_RESOURCES
    (0x0000_0103, 997),  // STATUS_PENDING: ERROR_IO_PENDING
    (0x8000_0005, 234),  // STATUS_BUFFER_OVERFLOW: ERROR_MORE_DATA
    (0x8000_0006, 18),   // STATUS_NO_MORE_FILES: ERROR_NO_MORE_FILES
    (0x8000_001A, 259),  // STATUS_NO_MORE_ENTRIES: ERROR_NO_MORE_ITEMS
    (0xC000_0003, 87),   // STATUS_INVALID_INFO_CLASS
    (0xC000_0004, 24),   // STATUS_INFO_LENGTH_MISMATCH: ERROR_BAD_LENGTH
    (0xC000_000E, 2),    // STATUS_NO_SUCH_DEVICE
    (0xC000_000F, 2),    // STATUS_NO_SUCH_FILE
    (0xC000_0010, 1),    // STATUS_INVALID_DEVICE_REQUEST
    (0xC000_0024, 6),    // STATUS_OBJECT_TYPE_MISMATCH
    (0xC000_0033, 123),  // STATUS_OBJECT_NAME_INVALID: ERROR_INVALID_NAME
    (0xC000_003B, 161),  // STATUS_OBJECT_PATH_SYNTAX_BAD: ERROR_BAD_PATHNAME
    (0xC000_0056, 5),    // STATUS_DELETE_PENDING
    (0xC000_00BA, 5),    // STATUS_FILE_IS_A_DIRECTORY
    (0xC000_0106, 206),  // STATUS_NAME_TOO_LONG: ERROR_FILENAME_EXCED_RANGE
    (0xC000_011F, 4),    // STATUS_TOO_MANY_OPENED_FILES: ERROR_TOO_MANY_OPEN_FILES
    (0xC000_0135, 126),  // STATUS_DLL_NOT_FOUND: ERROR_MOD_NOT_FOUND
    (0xC000_0139, 127),  // STATUS_ENTRYPOINT_NOT_FOUND: ERROR_PROC_NOT_FOUND
    (0xC000_007B, 193),  // STATUS_INVALID_IMAGE_FORMAT: ERROR_BAD_EXE_FORMAT
    (0xC000_00FD, 1001), // STATUS_STACK_OVERFLOW: ERROR_STACK_OVERFLOW
    (0xC000_0236, 1225), // STATUS_CONNECTION_REFUSED: ERROR_CONNECTION_REFUSED
    (0xC000_020D, 64),   // STATUS_CONNECTION_RESET: ERROR_NETNAME_DELETED
    (0xC000_0241, 1236), // STATUS_CONNECTION_ABORTED: ERROR_CONNECTION_ABORTED
    (0xC000_023C, 1231), // STATUS_NETWORK_UNREACHABLE: ERROR_NETWORK_UNREACHABLE
    (0xC000_023D, 1232), // STATUS_HOST_UNREACHABLE: ERROR_HOST_UNREACHABLE
    (0xC000_00B5, 121),  // STATUS_IO_TIMEOUT: ERROR_SEM_TIMEOUT
    (0xC000_0185, 1117), // STATUS_IO_DEVICE_ERROR: ERROR_IO_DEVICE
    (0xC000_0061, 1314), // STATUS_PRIVILEGE_NOT_HELD: ERROR_PRIVILEGE_NOT_HELD
    (0xC000_0054, 33),   // STATUS_FILE_LOCK_CONFLICT: ERROR_LOCK_VIOLATION
    (0xC000_0055, 33),   // STATUS_LOCK_NOT_GRANTED
    (0x4000_0000, 183),  // STATUS_OBJECT_NAME_EXISTS
];

/// The NTSTATUS a failed call's Win32 `error` stands for.
fn status_of(error: u32) -> i32 {
    match STATUS_TO_ERROR.iter().find(|&&(_, e)| e == error) {
        Some(&(status, _)) => status as i32,
        None => (0x8007_0000 | (error & 0xFFFF)) as i32,
    }
}

pub(crate) extern "win64" fn RtlNtStatusToDosError(status: i32) -> u32 {
    let mut status = status as u32;
    // Success, and customer codes, are their own errors.
    if status == 0 || status & 0x2000_0000 != 0 {
        return status;
    }
    // 0xD... is 0xC...
    if status >> 28 == 0xD {
        status &= !0x1000_0000;
    }
    // A Win32 error carried as a status (`NTSTATUS_FROM_WIN32`, `HRESULT_FROM_WIN32`).
    if status >> 16 == 0x8007 {
        return status & 0xFFFF;
    }
    STATUS_TO_ERROR.iter().find(|&&(s, _)| s == status).map_or(ERROR_MR_MID_NOT_FOUND, |&(_, e)| e)
}

/// `IO_STATUS_BLOCK`: the status (in a pointer-sized union), and the count.
#[repr(C)]
pub(crate) struct IoStatus {
    status: usize,
    information: usize,
}

/// `NtWriteFile`: at `*offset` when given (`-1`: at the end of the file;
/// `-2`: at the file pointer), else at the file pointer.
pub(crate) extern "win64" fn NtWriteFile(
    file: Handle,
    event: Handle,
    apc: *mut c_void,
    _context: *mut c_void,
    io: *mut IoStatus,
    buffer: *const u8,
    length: u32,
    offset: *const i64,
    _key: *const u32,
) -> i32 {
    if io.is_null() {
        return STATUS_ACCESS_VIOLATION;
    }
    if !apc.is_null() {
        tracing::debug!("NtWriteFile: an APC routine is not queued (synchronous write)");
    }
    // SAFETY: the caller's offset, when given.
    let at = (!offset.is_null()).then(|| unsafe { offset.read() }).filter(|&o| o != -2);
    // SAFETY: a zeroed OVERLAPPED is valid.
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    overlapped.hEvent = event;
    let request = match at {
        Some(at) => {
            overlapped.Anonymous.Anonymous.Offset = at as u32;
            overlapped.Anonymous.Anonymous.OffsetHigh = (at as u64 >> 32) as u32;
            &raw mut overlapped
        }
        None => std::ptr::null_mut(),
    };
    let mut written = 0u32;
    // SAFETY: the caller's buffer of `length` bytes; an overlapped structure of ours.
    let done = unsafe { crate::files::write_file(file, buffer, length, &mut written, request) } != 0;
    if done && at.is_none() {
        crate::files::signal(event);
    }
    let status = if done { STATUS_SUCCESS } else { status_of(sunset_linux_core::last_error()) };
    // SAFETY: the caller's status block.
    unsafe {
        io.cast::<i32>().write(status);
        (*io).information = if done { written as usize } else { 0 };
    }
    status
}

pub(crate) fn exports(out: &mut Vec<crate::GuestExport>) {
    exports!(out, &["ntdll.dll"]; NtWriteFile, RtlNtStatusToDosError);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Seek};
    use std::os::fd::AsRawFd;

    /// What a title DLL built with Rust binds (the loader's `load_probe`).
    #[test]
    fn the_title_side_finds_them() {
        let find = |dll: &str, name: &str| crate::guest_exports().iter().find(|e| e.0 == dll && e.1 == name).map(|e| e.2);
        assert_eq!(find("ntdll.dll", "NtWriteFile"), Some(NtWriteFile as *const () as usize));
        assert_eq!(find("ntdll.dll", "RtlNtStatusToDosError"), Some(RtlNtStatusToDosError as *const () as usize));
        assert!(crate::vcruntime_exports().iter().any(|e| e.0 == "vcruntime140.dll" && e.1 == "__std_type_info_destroy_list"));
    }

    #[test]
    fn statuses_become_win32_errors() {
        let error = |s: u32| RtlNtStatusToDosError(s as i32);
        assert_eq!(error(0), 0);
        assert_eq!(error(0xC000_0034), 2);
        assert_eq!(error(0xC000_0022), 5);
        assert_eq!(error(0xD000_0022), 5);
        assert_eq!(error(0x8007_0020), 32);
        assert_eq!(error(0xE000_1234), 0xE000_1234);
        assert_eq!(error(0xC0FF_EE00), ERROR_MR_MID_NOT_FOUND);
        // There and back.
        for code in [2, 5, 6, 87, 109, 112, 1234] {
            assert_eq!(error(status_of(code) as u32), code);
        }
    }

    #[test]
    fn writes_land_where_the_offset_says() {
        let mut file = tempfile::tempfile().unwrap();
        let handle = sunset_linux_core::fd_handle(file.as_raw_fd()) as Handle;
        let mut io = IoStatus { status: usize::MAX, information: 0 };
        let mut write = |text: &[u8], at: Option<i64>| {
            let at = at.as_ref().map_or(std::ptr::null(), |a| a as *const i64);
            let null = std::ptr::null_mut();
            let status = NtWriteFile(handle, null, null, null, &mut io, text.as_ptr(), text.len() as u32, at, std::ptr::null());
            (status, io.status as i32, io.information)
        };
        assert_eq!(write(b"hello", None), (STATUS_SUCCESS, STATUS_SUCCESS, 5));
        assert_eq!(write(b"XY", Some(1)), (STATUS_SUCCESS, STATUS_SUCCESS, 2));
        assert_eq!(write(b"!", Some(-1)).2, 1);
        assert_eq!(write(b"?", Some(-2)).2, 1);
        let mut text = String::new();
        file.rewind().unwrap();
        file.read_to_string(&mut text).unwrap();
        assert_eq!(text, "hXYlo!?");

        let bad = std::ptr::without_provenance_mut(0x7777);
        let null = std::ptr::null_mut();
        let status = NtWriteFile(bad, null, null, null, &mut io, b"x".as_ptr(), 1, std::ptr::null(), std::ptr::null());
        assert_eq!(RtlNtStatusToDosError(status), 6);
        assert_eq!(NtWriteFile(handle, null, null, null, std::ptr::null_mut(), b"x".as_ptr(), 1, std::ptr::null(), std::ptr::null()), STATUS_ACCESS_VIOLATION);
    }
}
