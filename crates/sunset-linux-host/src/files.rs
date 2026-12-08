//! File handles: `CreateFile*`, `ReadFile`/`WriteFile` (overlapped too),
//! positions, sizes, times, named pipes, and the information calls on a
//! handle. A file handle is a Linux descriptor (`sunset_linux_core::fd_handle`),
//! so `File::from_raw_handle` takes it over and `CloseHandle` closes it.
//!
//! Dispositions and errors are Windows': `CREATE_NEW` on an existing file is
//! `ERROR_FILE_EXISTS`; `CREATE_ALWAYS` and `OPEN_ALWAYS` on one succeed
//! with `ERROR_ALREADY_EXISTS`; a missing file is `ERROR_FILE_NOT_FOUND`,
//! a missing folder on the way `ERROR_PATH_NOT_FOUND`; a directory opens only
//! with `FILE_FLAG_BACKUP_SEMANTICS`. Paths go through [`crate::path`]
//! (case-insensitive). Descriptors are close-on-exec, as Windows handles are
//! not inherited unless asked.
//!
//! Overlapped I/O, which DirectStorage's Win32 path uses (`dstorage.rs`,
//! `read_overlapped`): the read or write is done at the structure's offset
//! before the call returns, which Windows allows ("the operation completed
//! synchronously"). `Internal` and `InternalHigh` get the status and the
//! count, the event is set, `GetOverlappedResult` reads them back, and
//! nothing is ever pending (`CancelIoEx` finds nothing to cancel).
//! shortcut: correct first, fast later. `FILE_FLAG_NO_BUFFERING` is accepted
//! and the read goes through the page cache (`O_DIRECT` refuses tmpfs and
//! unaligned requests at the wrong layer); each overlapped request is one
//! `pread` on the calling thread (no queue depth: `io_uring` is the fast
//! version); share modes are not enforced (Linux has no sharing violations,
//! so what Windows would refuse succeeds). `FILE_FLAG_DELETE_ON_CLOSE`
//! removes the name once the file is open: the descriptor keeps the file,
//! and the name is gone sooner than on Windows (which also refuses new
//! opens once the delete is pending).
//!
//! Named pipes (`apps/sunset/src/warm/stderr.rs`): a pipe made with
//! `CreateNamedPipeW` waits under its name for one `CreateFileW` of
//! `\\.\pipe\<name>` in this process, which takes the other end. Inbound and
//! outbound pipes are Linux pipes, duplex ones a socket pair. `PIPE_NOWAIT`
//! makes the server's end non-blocking: an empty read is `ERROR_NO_DATA`, a
//! read with no writer left `ERROR_BROKEN_PIPE`, as on Windows.

use std::collections::HashMap;
use std::ffi::c_void;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::Mutex;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::IO::OVERLAPPED;

use crate::path::{self, Target};
use crate::{Handle, INVALID, KERNEL, exports, fail, put, set_error, win32, win32_from_errno};

const GENERIC_READ_: u32 = GENERIC_READ;
const MAXIMUM_ALLOWED: u32 = 0x0200_0000;
const GENERIC_WRITE_: u32 = GENERIC_WRITE;
const STATUS_SUCCESS_: usize = 0;
const STATUS_END_OF_FILE_: usize = 0xC000_0011;
const STATUS_PENDING_: usize = 0x103;
/// Seconds from 1601 (FILETIME's epoch) to 1970.
pub(crate) const EPOCH_SECONDS: i64 = 11_644_473_600;

/// The descriptor behind a handle.
pub(crate) fn fd_of(h: Handle) -> Option<i32> {
    sunset_linux_core::handle_fd(h as usize)
}

/// What a Linux descriptor reads and writes, from Windows access rights.
pub(crate) struct Access {
    pub(crate) read: bool,
    pub(crate) write: bool,
    pub(crate) append_only: bool,
}

pub(crate) fn access_of(access: u32) -> Access {
    let all = access & (GENERIC_ALL | MAXIMUM_ALLOWED) != 0;
    let read = all || access & (GENERIC_READ_ | FILE_READ_DATA | GENERIC_EXECUTE) != 0;
    let write_data = all || access & (GENERIC_WRITE_ | FILE_WRITE_DATA) != 0;
    let append = access & FILE_APPEND_DATA != 0;
    Access { read, write: write_data || append, append_only: append && !write_data }
}

/// The `open(2)` flags for an access.
fn open_mode(a: &Access) -> i32 {
    match (a.read, a.write) {
        (_, false) => libc::O_RDONLY,
        (false, true) => libc::O_WRONLY,
        (true, true) => libc::O_RDWR,
    }
}

/// `open(2)` of a path, close-on-exec, retried on `EINTR`.
pub(crate) fn open_path(p: &Path, flags: i32, mode: u32) -> Result<i32, i32> {
    let mut c = path::bytes(p).to_vec();
    c.push(0);
    loop {
        // SAFETY: a NUL-terminated path.
        let fd = unsafe { libc::open(c.as_ptr().cast(), flags | libc::O_CLOEXEC, mode) };
        if fd >= 0 {
            return Ok(fd);
        }
        let e = crate::errno();
        if e != libc::EINTR {
            return Err(e);
        }
    }
}

/// `fstat` of a descriptor.
pub(crate) fn fstat(fd: i32) -> Option<libc::stat> {
    // SAFETY: plain query into a local.
    unsafe {
        let mut st: libc::stat = std::mem::zeroed();
        (libc::fstat(fd, &mut st) == 0).then_some(st)
    }
}

fn is_stream(fd: i32) -> bool {
    fstat(fd).is_some_and(|st| matches!(st.st_mode & libc::S_IFMT, libc::S_IFIFO | libc::S_IFSOCK | libc::S_IFCHR))
}

/// Opens `target` as `CreateFileW` does; the handle or the Win32 error.
pub(crate) fn create(target: Target, access: u32, disposition: u32, flags: u32) -> Result<Handle, u32> {
    let a = access_of(access);
    let file = match target {
        Target::Pipe(name) => return pipes::connect(&name),
        Target::Null => Path::new("/dev/null").to_owned(),
        Target::Console(which) => {
            // SAFETY: duplicating one of this process's standard descriptors.
            let fd = unsafe { libc::fcntl(which, libc::F_DUPFD_CLOEXEC, 0) };
            return if fd < 0 { Err(win32_from_errno(crate::errno())) } else { Ok(sunset_linux_core::fd_handle(fd) as Handle) };
        }
        Target::File(p) => path::resolve(&p),
    };
    let mut mode_flags = open_mode(&a);
    if a.append_only {
        mode_flags |= libc::O_APPEND;
    }
    if flags & FILE_FLAG_WRITE_THROUGH != 0 {
        mode_flags |= libc::O_DSYNC;
    }
    let create_mode = if flags & FILE_ATTRIBUTE_READONLY != 0 { 0o444 } else { 0o666 };
    let meta = std::fs::metadata(&file).ok();
    if let Some(m) = &meta
        && m.is_dir()
    {
        if flags & FILE_FLAG_BACKUP_SEMANTICS == 0 {
            return Err(ERROR_ACCESS_DENIED);
        }
        if matches!(disposition, CREATE_NEW) {
            return Err(ERROR_FILE_EXISTS);
        }
        return match open_path(&file, libc::O_RDONLY | libc::O_DIRECTORY, 0) {
            Ok(fd) => {
                if disposition == OPEN_ALWAYS || disposition == CREATE_ALWAYS {
                    set_error(ERROR_ALREADY_EXISTS);
                }
                Ok(sunset_linux_core::fd_handle(fd) as Handle)
            }
            Err(e) => Err(win32_from_errno(e)),
        };
    }
    let mut existed = false;
    let opened = match disposition {
        CREATE_NEW => open_path(&file, mode_flags | libc::O_CREAT | libc::O_EXCL, create_mode).map_err(|e| {
            if e == libc::EEXIST { ERROR_FILE_EXISTS } else { error_for(&file, e) }
        }),
        CREATE_ALWAYS => match open_path(&file, mode_flags | libc::O_CREAT | libc::O_EXCL, create_mode) {
            Err(libc::EEXIST) => {
                existed = true;
                open_path(&file, mode_flags | libc::O_TRUNC, 0).map_err(|e| error_for(&file, e))
            }
            other => other.map_err(|e| error_for(&file, e)),
        },
        OPEN_EXISTING => open_path(&file, mode_flags, 0).map_err(|e| error_for(&file, e)),
        OPEN_ALWAYS => match open_path(&file, mode_flags, 0) {
            Ok(fd) => {
                existed = true;
                Ok(fd)
            }
            Err(libc::ENOENT) => open_path(&file, mode_flags | libc::O_CREAT, create_mode).map_err(|e| error_for(&file, e)),
            Err(e) => Err(error_for(&file, e)),
        },
        TRUNCATE_EXISTING => {
            if !a.write {
                return Err(ERROR_INVALID_PARAMETER);
            }
            open_path(&file, mode_flags | libc::O_TRUNC, 0).map_err(|e| error_for(&file, e))
        }
        _ => return Err(ERROR_INVALID_PARAMETER),
    };
    let fd = match opened {
        Ok(fd) => fd,
        // Rights to read attributes only (access 0, `FILE_READ_ATTRIBUTES`): a path descriptor.
        Err(ERROR_ACCESS_DENIED) if !a.read && !a.write && disposition == OPEN_EXISTING => {
            open_path(&file, libc::O_PATH, 0).map_err(|e| error_for(&file, e))?
        }
        Err(e) => return Err(e),
    };
    if flags & FILE_FLAG_DELETE_ON_CLOSE != 0 {
        let _ = std::fs::remove_file(&file);
    }
    let advice = if flags & FILE_FLAG_SEQUENTIAL_SCAN != 0 {
        libc::POSIX_FADV_SEQUENTIAL
    } else if flags & FILE_FLAG_RANDOM_ACCESS != 0 {
        libc::POSIX_FADV_RANDOM
    } else {
        libc::POSIX_FADV_NORMAL
    };
    if advice != libc::POSIX_FADV_NORMAL {
        // SAFETY: advice on our own descriptor.
        unsafe { libc::posix_fadvise(fd, 0, 0, advice) };
    }
    set_error(if existed { ERROR_ALREADY_EXISTS } else { ERROR_SUCCESS });
    Ok(sunset_linux_core::fd_handle(fd) as Handle)
}

/// The Win32 error for a failed open of `file`.
pub(crate) fn error_for(file: &Path, errno: i32) -> u32 {
    match errno {
        libc::ENOENT => path::not_found(file),
        libc::EEXIST => ERROR_FILE_EXISTS,
        e => win32_from_errno(e),
    }
}

fn create_result(result: Result<Handle, u32>) -> Handle {
    match result {
        Ok(h) => h,
        Err(e) => fail(e, INVALID),
    }
}

win32! {
    fn CreateFileW(
        name: *const u16,
        access: u32,
        _share: u32,
        _security: *const c_void,
        disposition: u32,
        flags: u32,
        _template: Handle,
    ) -> Handle {
        // SAFETY: the caller passes a NUL-terminated path or null.
        let Some(name) = (unsafe { crate::wide(name) }) else {
            return fail(ERROR_INVALID_PARAMETER, INVALID);
        };
        create_result(path::from_wide(name).and_then(|t| create(t, access, disposition, flags)))
    }

    fn ReOpenFile(original: Handle, access: u32, _share: u32, flags: u32) -> Handle {
        let Some(fd) = fd_of(original) else {
            return fail(ERROR_INVALID_HANDLE, INVALID);
        };
        // The same file through a new open file description (its own position).
        let mut mode = open_mode(&access_of(access));
        if flags & FILE_FLAG_WRITE_THROUGH != 0 {
            mode |= libc::O_DSYNC;
        }
        match open_path(Path::new(&format!("/proc/self/fd/{fd}")), mode, 0) {
            Ok(new) => sunset_linux_core::fd_handle(new) as Handle,
            Err(e) => fail(win32_from_errno(e), INVALID),
        }
    }

    fn ReadFile(file: Handle, buffer: *mut u8, len: u32, read: *mut u32, overlapped: *mut OVERLAPPED) -> i32 {
        // SAFETY: the caller's buffer of `len` bytes and its out pointers.
        unsafe { read_file(file, buffer, len, read, overlapped) }
    }

    fn WriteFile(file: Handle, buffer: *const u8, len: u32, written: *mut u32, overlapped: *mut OVERLAPPED) -> i32 {
        // SAFETY: as above.
        unsafe { write_file(file, buffer, len, written, overlapped) }
    }

    fn GetOverlappedResult(file: Handle, overlapped: *const OVERLAPPED, transferred: *mut u32, _wait: i32) -> i32 {
        // SAFETY: the caller's structure, filled by our ReadFile or WriteFile.
        unsafe { overlapped_result(file, overlapped, transferred) }
    }

    fn GetOverlappedResultEx(file: Handle, overlapped: *const OVERLAPPED, transferred: *mut u32, _ms: u32, _alertable: i32) -> i32 {
        // SAFETY: as above.
        unsafe { overlapped_result(file, overlapped, transferred) }
    }

    fn CancelIoEx(file: Handle, _overlapped: *const OVERLAPPED) -> i32 {
        if fd_of(file).is_none() {
            return fail(ERROR_INVALID_HANDLE, 0);
        }
        // Every request completed before its call returned.
        fail(ERROR_NOT_FOUND, 0)
    }

    fn DeviceIoControl(
        device: Handle,
        code: u32,
        _input: *const c_void,
        _input_len: u32,
        _output: *mut c_void,
        _output_len: u32,
        returned: *mut u32,
        overlapped: *mut OVERLAPPED,
    ) -> i32 {
        const FSCTL_SET_SPARSE: u32 = 0x0009_00C4;
        if fd_of(device).is_none() {
            return fail(ERROR_INVALID_HANDLE, 0);
        }
        // SAFETY: the caller's out pointer.
        unsafe { put(returned, 0) };
        match code {
            // Linux files are sparse as written: holes stay holes.
            FSCTL_SET_SPARSE => {
                // SAFETY: the caller's structure, when given.
                unsafe { complete(overlapped, STATUS_SUCCESS_, 0) };
                set_error(ERROR_SUCCESS);
                1
            }
            _ => {
                tracing::debug!(code = format_args!("{code:#x}"), "DeviceIoControl: control code not supported");
                fail(ERROR_INVALID_FUNCTION, 0)
            }
        }
    }

    fn CreateNamedPipeW(
        name: *const u16,
        open_mode: u32,
        pipe_mode: u32,
        _instances: u32,
        _out_size: u32,
        _in_size: u32,
        _timeout: u32,
        _security: *const c_void,
    ) -> Handle {
        // SAFETY: the caller passes a NUL-terminated name or null.
        let Some(name) = (unsafe { crate::wide(name) }) else {
            return fail(ERROR_INVALID_PARAMETER, INVALID);
        };
        match path::from_wide(name) {
            Ok(Target::Pipe(name)) => create_result(pipes::create(&name, open_mode, pipe_mode)),
            _ => fail(ERROR_INVALID_NAME, INVALID),
        }
    }
}

/// Fills an overlapped structure's status and count, and sets its event.
unsafe fn complete(overlapped: *mut OVERLAPPED, status: usize, count: usize) {
    if overlapped.is_null() {
        return;
    }
    // SAFETY: the caller's structure.
    let event = unsafe {
        (*overlapped).Internal = status;
        (*overlapped).InternalHigh = count;
        (*overlapped).hEvent
    };
    signal(event);
}

/// Sets an overlapped request's event (`sunset-linux-rt`'s `SetEvent`). The low bit
/// set asks for no completion port notification, not for no event.
pub(crate) fn signal(event: Handle) {
    let event = (event as usize & !1) as Handle;
    #[cfg(not(test))]
    if !event.is_null() {
        // SAFETY: the caller's event handle, as Windows sets it.
        unsafe {
            windows_sys::Win32::System::Threading::SetEvent(event);
        }
    }
    #[cfg(test)]
    let _ = event;
}

fn offset_of(overlapped: *const OVERLAPPED) -> u64 {
    // SAFETY: the caller's structure; the offset half of its union.
    unsafe {
        let o = &(*overlapped).Anonymous.Anonymous;
        u64::from(o.Offset) | u64::from(o.OffsetHigh) << 32
    }
}

/// `read(2)` or `pread(2)` until `buf` is full, the end, or an error. A
/// pipe, socket or terminal returns what it has: after a short read the
/// descriptor's kind is asked once (`stream`, when not known yet), and a
/// stream stops there, as `ReadFile` on a pipe or console does.
fn read_all(fd: i32, buf: &mut [u8], at: Option<u64>, mut stream: Option<bool>) -> Result<usize, i32> {
    let mut done = 0;
    while done < buf.len() {
        let rest = &mut buf[done..];
        // SAFETY: a slice of the caller's buffer.
        let n = unsafe {
            match at {
                Some(at) => libc::pread(fd, rest.as_mut_ptr().cast(), rest.len(), (at + done as u64) as i64),
                None => libc::read(fd, rest.as_mut_ptr().cast(), rest.len()),
            }
        };
        if n < 0 {
            let e = crate::errno();
            if e == libc::EINTR {
                continue;
            }
            return if done > 0 { Ok(done) } else { Err(e) };
        }
        if n == 0 {
            break;
        }
        done += n as usize;
        if done < buf.len() && *stream.get_or_insert_with(|| is_stream(fd)) {
            break;
        }
    }
    Ok(done)
}

fn write_all(fd: i32, buf: &[u8], at: Option<u64>) -> Result<usize, i32> {
    let mut done = 0;
    while done < buf.len() {
        let rest = &buf[done..];
        // SAFETY: a slice of the caller's buffer.
        let n = unsafe {
            match at {
                Some(at) => libc::pwrite(fd, rest.as_ptr().cast(), rest.len(), (at + done as u64) as i64),
                None => libc::write(fd, rest.as_ptr().cast(), rest.len()),
            }
        };
        if n < 0 {
            let e = crate::errno();
            if e == libc::EINTR {
                continue;
            }
            return if done > 0 { Ok(done) } else { Err(e) };
        }
        done += n as usize;
    }
    Ok(done)
}

pub(crate) unsafe fn read_file(file: Handle, buffer: *mut u8, len: u32, read: *mut u32, overlapped: *mut OVERLAPPED) -> i32 {
    let Some(fd) = fd_of(file) else {
        return fail(ERROR_INVALID_HANDLE, 0);
    };
    // SAFETY: the caller's out pointer.
    unsafe { put(read, 0) };
    if len == 0 {
        // SAFETY: the caller's structure.
        unsafe { complete(overlapped, STATUS_SUCCESS_, 0) };
        return 1;
    }
    if buffer.is_null() {
        return fail(ERROR_NOACCESS, 0);
    }
    // SAFETY: the caller's buffer of `len` bytes.
    let buf = unsafe { std::slice::from_raw_parts_mut(buffer, len as usize) };
    let at = (!overlapped.is_null()).then(|| offset_of(overlapped));
    let mut stream = false;
    let result = match read_all(fd, buf, at, None) {
        Err(libc::ESPIPE) => {
            // A pipe given an offset: the offset means nothing to it.
            stream = true;
            read_all(fd, buf, None, Some(true))
        }
        other => other,
    };
    match result {
        Ok(0) => {
            if stream || is_stream(fd) {
                // No writer left on a pipe.
                // SAFETY: the caller's structure.
                unsafe { complete(overlapped, STATUS_END_OF_FILE_, 0) };
                return fail(ERROR_BROKEN_PIPE, 0);
            }
            if let Some(at) = at {
                // An offset at or past the end: Windows reports it.
                // SAFETY: as above.
                unsafe {
                    complete(overlapped, STATUS_END_OF_FILE_, 0);
                    libc::lseek(fd, at as i64, libc::SEEK_SET);
                }
                return fail(ERROR_HANDLE_EOF, 0);
            }
            set_error(ERROR_SUCCESS);
            1
        }
        Ok(n) => {
            // SAFETY: as above.
            unsafe {
                put(read, n as u32);
                complete(overlapped, STATUS_SUCCESS_, n);
                // A synchronous handle's position follows a read at an offset.
                if let Some(at) = at
                    && !stream
                {
                    libc::lseek(fd, (at + n as u64) as i64, libc::SEEK_SET);
                }
            }
            1
        }
        Err(e) => {
            let code = if e == libc::EAGAIN { ERROR_NO_DATA } else { win32_from_errno(e) };
            fail(code, 0)
        }
    }
}

pub(crate) unsafe fn write_file(file: Handle, buffer: *const u8, len: u32, written: *mut u32, overlapped: *mut OVERLAPPED) -> i32 {
    let Some(fd) = fd_of(file) else {
        return fail(ERROR_INVALID_HANDLE, 0);
    };
    // SAFETY: the caller's out pointer.
    unsafe { put(written, 0) };
    if len == 0 {
        // SAFETY: the caller's structure.
        unsafe { complete(overlapped, STATUS_SUCCESS_, 0) };
        return 1;
    }
    if buffer.is_null() {
        return fail(ERROR_NOACCESS, 0);
    }
    // SAFETY: the caller's buffer of `len` bytes.
    let buf = unsafe { std::slice::from_raw_parts(buffer, len as usize) };
    let mut at = (!overlapped.is_null()).then(|| offset_of(overlapped));
    if at == Some(u64::MAX) {
        // Offset 0xFFFFFFFF:0xFFFFFFFF writes at the end of the file.
        // SAFETY: a query of our own descriptor.
        at = fstat(fd).map(|st| st.st_size as u64);
    }
    let result = match write_all(fd, buf, at) {
        Err(libc::ESPIPE) => write_all(fd, buf, None),
        other => other,
    };
    match result {
        Ok(n) => {
            // SAFETY: as above.
            unsafe {
                put(written, n as u32);
                complete(overlapped, STATUS_SUCCESS_, n);
                if let Some(at) = at {
                    libc::lseek(fd, (at + n as u64) as i64, libc::SEEK_SET);
                }
            }
            1
        }
        Err(e) => fail(win32_from_errno(e), 0),
    }
}

unsafe fn overlapped_result(file: Handle, overlapped: *const OVERLAPPED, transferred: *mut u32) -> i32 {
    if overlapped.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    let _ = file;
    // SAFETY: the caller's structure.
    let (status, count) = unsafe { ((*overlapped).Internal, (*overlapped).InternalHigh) };
    // SAFETY: the caller's out pointer.
    unsafe { put(transferred, count as u32) };
    match status {
        STATUS_SUCCESS_ => 1,
        STATUS_END_OF_FILE_ => fail(ERROR_HANDLE_EOF, 0),
        STATUS_PENDING_ => fail(ERROR_IO_INCOMPLETE, 0),
        _ => fail(ERROR_GEN_FAILURE, 0),
    }
}

// The title's other handle calls (and the host's, for `sunset-hle`).

pub(crate) extern "win64" fn CreateFileA(
    name: *const u8,
    access: u32,
    _share: u32,
    _security: *const c_void,
    disposition: u32,
    flags: u32,
    _template: Handle,
) -> Handle {
    // SAFETY: the caller passes a NUL-terminated path or null.
    let Some(name) = (unsafe { crate::narrow(name) }) else {
        return fail(ERROR_INVALID_PARAMETER, INVALID);
    };
    create_result(path::from_narrow(name).and_then(|t| create(t, access, disposition, flags)))
}

/// `CREATEFILE2_EXTENDED_PARAMETERS`: size, attributes, flags, QoS flags, ...
#[repr(C)]
struct Create2Params {
    size: u32,
    attributes: u32,
    flags: u32,
    qos: u32,
    security: *const c_void,
    template: Handle,
}

pub(crate) extern "win64" fn CreateFile2(
    name: *const u16,
    access: u32,
    _share: u32,
    disposition: u32,
    params: *const c_void,
) -> Handle {
    // SAFETY: the caller passes a NUL-terminated path or null.
    let Some(name) = (unsafe { crate::wide(name) }) else {
        return fail(ERROR_INVALID_PARAMETER, INVALID);
    };
    let flags = if params.is_null() {
        0
    } else {
        // SAFETY: the caller's CREATEFILE2_EXTENDED_PARAMETERS.
        let p = unsafe { &*params.cast::<Create2Params>() };
        p.attributes | p.flags
    };
    create_result(path::from_wide(name).and_then(|t| create(t, access, disposition, flags)))
}

fn seek(fd: i32, distance: i64, method: u32) -> Result<u64, u32> {
    let whence = match method {
        FILE_BEGIN => libc::SEEK_SET,
        FILE_CURRENT => libc::SEEK_CUR,
        FILE_END => libc::SEEK_END,
        _ => return Err(ERROR_INVALID_PARAMETER),
    };
    // SAFETY: our own descriptor.
    let at = unsafe { libc::lseek(fd, distance, whence) };
    if at < 0 {
        let e = crate::errno();
        return Err(if e == libc::EINVAL { ERROR_NEGATIVE_SEEK } else { win32_from_errno(e) });
    }
    Ok(at as u64)
}

pub(crate) extern "win64" fn SetFilePointerEx(file: Handle, distance: i64, new: *mut i64, method: u32) -> i32 {
    let Some(fd) = fd_of(file) else {
        return fail(ERROR_INVALID_HANDLE, 0);
    };
    match seek(fd, distance, method) {
        Ok(at) => {
            // SAFETY: the caller's out pointer.
            unsafe { put(new, at as i64) };
            1
        }
        Err(e) => fail(e, 0),
    }
}

pub(crate) extern "win64" fn SetFilePointer(file: Handle, low: i32, high: *mut i32, method: u32) -> u32 {
    let Some(fd) = fd_of(file) else {
        return fail(ERROR_INVALID_HANDLE, INVALID_SET_FILE_POINTER);
    };
    let distance = if high.is_null() {
        i64::from(low)
    } else {
        // SAFETY: the caller's high word.
        i64::from(unsafe { high.read() }) << 32 | i64::from(low as u32)
    };
    match seek(fd, distance, method) {
        Ok(at) => {
            if !high.is_null() {
                // SAFETY: as above.
                unsafe { high.write((at >> 32) as i32) };
            }
            set_error(ERROR_SUCCESS);
            at as u32
        }
        Err(e) => fail(e, INVALID_SET_FILE_POINTER),
    }
}

win32! {
    fn GetFileSizeEx(file: Handle, size: *mut i64) -> i32 {
        match fd_of(file).and_then(fstat) {
            Some(st) => {
                // SAFETY: the caller's out pointer.
                unsafe { put(size, st.st_size) };
                1
            }
            None => fail(ERROR_INVALID_HANDLE, 0),
        }
    }
}

pub(crate) extern "win64" fn GetFileSize(file: Handle, high: *mut u32) -> u32 {
    match fd_of(file).and_then(fstat) {
        Some(st) => {
            // SAFETY: the caller's out pointer.
            unsafe { put(high, (st.st_size as u64 >> 32) as u32) };
            set_error(ERROR_SUCCESS);
            st.st_size as u32
        }
        None => fail(ERROR_INVALID_HANDLE, INVALID_FILE_SIZE),
    }
}

pub(crate) extern "win64" fn SetEndOfFile(file: Handle) -> i32 {
    let Some(fd) = fd_of(file) else {
        return fail(ERROR_INVALID_HANDLE, 0);
    };
    // SAFETY: our own descriptor: truncated or extended to its position.
    unsafe {
        let at = libc::lseek(fd, 0, libc::SEEK_CUR);
        if at < 0 || libc::ftruncate(fd, at) != 0 {
            return fail(win32_from_errno(crate::errno()), 0);
        }
    }
    1
}

pub(crate) extern "win64" fn FlushFileBuffers(file: Handle) -> i32 {
    let Some(fd) = fd_of(file) else {
        return fail(ERROR_INVALID_HANDLE, 0);
    };
    // SAFETY: our own descriptor.
    if unsafe { libc::fsync(fd) } != 0 {
        let e = crate::errno();
        // Pipes and terminals have nothing to flush.
        if e != libc::EINVAL && e != libc::EROFS {
            return fail(win32_from_errno(e), 0);
        }
    }
    1
}

pub(crate) extern "win64" fn GetFileType(file: Handle) -> u32 {
    let Some(st) = fd_of(file).and_then(fstat) else {
        return fail(ERROR_INVALID_HANDLE, FILE_TYPE_UNKNOWN);
    };
    set_error(ERROR_SUCCESS);
    match st.st_mode & libc::S_IFMT {
        libc::S_IFIFO | libc::S_IFSOCK => FILE_TYPE_PIPE,
        libc::S_IFCHR => FILE_TYPE_CHAR,
        _ => FILE_TYPE_DISK,
    }
}

/// A FILETIME from Unix seconds and nanoseconds.
pub(crate) fn filetime(sec: i64, nsec: i64) -> FILETIME {
    let ticks = ((sec + EPOCH_SECONDS) as u64).wrapping_mul(10_000_000).wrapping_add(nsec as u64 / 100);
    FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 }
}

/// Unix seconds and nanoseconds from a FILETIME's ticks.
pub(crate) fn unix_of_ticks(ticks: u64) -> (i64, i64) {
    let sec = (ticks / 10_000_000) as i64 - EPOCH_SECONDS;
    (sec, (ticks % 10_000_000) as i64 * 100)
}

/// The Windows attributes of a file (Wine's rules: archive for a file,
/// read-only without write permission, hidden for a dot name).
pub(crate) fn attributes_of(mode: u32, name: &[u8]) -> u32 {
    let mut a = match mode & libc::S_IFMT {
        libc::S_IFDIR => FILE_ATTRIBUTE_DIRECTORY,
        _ => FILE_ATTRIBUTE_ARCHIVE,
    };
    if mode & libc::S_IFMT != libc::S_IFDIR && mode & 0o222 == 0 {
        a |= FILE_ATTRIBUTE_READONLY;
    }
    if name.first() == Some(&b'.') && name != b"." && name != b".." {
        a |= FILE_ATTRIBUTE_HIDDEN;
    }
    a
}

/// The creation (birth) time of a descriptor or path, if the file system keeps one.
pub(crate) fn birth(fd: i32, path: Option<&Path>) -> Option<(i64, i64)> {
    // SAFETY: statx into a local, on our descriptor or a NUL-terminated path.
    unsafe {
        let mut stx: libc::statx = std::mem::zeroed();
        let rc = match path {
            Some(p) => {
                let mut c = path::bytes(p).to_vec();
                c.push(0);
                libc::statx(libc::AT_FDCWD, c.as_ptr().cast(), 0, libc::STATX_BTIME, &mut stx)
            }
            None => libc::statx(fd, c"".as_ptr(), libc::AT_EMPTY_PATH, libc::STATX_BTIME, &mut stx),
        };
        (rc == 0 && stx.stx_mask & libc::STATX_BTIME != 0)
            .then(|| (stx.stx_btime.tv_sec, i64::from(stx.stx_btime.tv_nsec)))
    }
}

pub(crate) extern "win64" fn GetFileInformationByHandle(file: Handle, out: *mut BY_HANDLE_FILE_INFORMATION) -> i32 {
    let Some(fd) = fd_of(file) else {
        return fail(ERROR_INVALID_HANDLE, 0);
    };
    let Some(st) = fstat(fd) else {
        return fail(ERROR_INVALID_HANDLE, 0);
    };
    let name = std::fs::read_link(format!("/proc/self/fd/{fd}")).ok();
    let base = name.as_ref().and_then(|p| p.file_name()).map(|n| n.as_bytes().to_vec()).unwrap_or_default();
    let (bs, bn) = birth(fd, None).unwrap_or((st.st_mtime, st.st_mtime_nsec));
    let info = BY_HANDLE_FILE_INFORMATION {
        dwFileAttributes: attributes_of(st.st_mode, &base),
        ftCreationTime: filetime(bs, bn),
        ftLastAccessTime: filetime(st.st_atime, st.st_atime_nsec),
        ftLastWriteTime: filetime(st.st_mtime, st.st_mtime_nsec),
        dwVolumeSerialNumber: st.st_dev as u32,
        nFileSizeHigh: (st.st_size as u64 >> 32) as u32,
        nFileSizeLow: st.st_size as u32,
        nNumberOfLinks: st.st_nlink as u32,
        nFileIndexHigh: (st.st_ino >> 32) as u32,
        nFileIndexLow: st.st_ino as u32,
    };
    // SAFETY: the caller's structure.
    unsafe { put(out, info) };
    1
}

pub(crate) extern "win64" fn GetFileTime(file: Handle, created: *mut FILETIME, accessed: *mut FILETIME, written: *mut FILETIME) -> i32 {
    let Some(fd) = fd_of(file) else {
        return fail(ERROR_INVALID_HANDLE, 0);
    };
    let Some(st) = fstat(fd) else {
        return fail(ERROR_INVALID_HANDLE, 0);
    };
    let (bs, bn) = birth(fd, None).unwrap_or((st.st_mtime, st.st_mtime_nsec));
    // SAFETY: the caller's out pointers.
    unsafe {
        put(created, filetime(bs, bn));
        put(accessed, filetime(st.st_atime, st.st_atime_nsec));
        put(written, filetime(st.st_mtime, st.st_mtime_nsec));
    }
    1
}

/// A time for `futimens` from an optional FILETIME (null, 0 or all ones:
/// left as it is).
unsafe fn timespec_of(ft: *const FILETIME) -> libc::timespec {
    let keep = libc::timespec { tv_sec: 0, tv_nsec: libc::UTIME_OMIT };
    if ft.is_null() {
        return keep;
    }
    // SAFETY: the caller's FILETIME.
    let ft = unsafe { ft.read_unaligned() };
    let ticks = u64::from(ft.dwLowDateTime) | u64::from(ft.dwHighDateTime) << 32;
    if ticks == 0 || ticks == u64::MAX {
        return keep;
    }
    let (sec, nsec) = unix_of_ticks(ticks);
    libc::timespec { tv_sec: sec, tv_nsec: nsec }
}

/// shortcut: the creation time is not set (Linux keeps it, but lets no one change it).
pub(crate) extern "win64" fn SetFileTime(file: Handle, _created: *const FILETIME, accessed: *const FILETIME, written: *const FILETIME) -> i32 {
    let Some(fd) = fd_of(file) else {
        return fail(ERROR_INVALID_HANDLE, 0);
    };
    // SAFETY: the caller's FILETIMEs, and our descriptor.
    unsafe {
        let times = [timespec_of(accessed), timespec_of(written)];
        if libc::futimens(fd, times.as_ptr()) != 0 {
            return fail(win32_from_errno(crate::errno()), 0);
        }
    }
    1
}

// Named pipes.

mod pipes {
    use super::*;

    /// Client ends waiting under their pipe's name.
    static WAITING: Mutex<Option<HashMap<String, Vec<i32>>>> = Mutex::new(None);

    fn waiting() -> std::sync::MutexGuard<'static, Option<HashMap<String, Vec<i32>>>> {
        WAITING.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub(super) fn create(name: &str, open_mode: u32, pipe_mode: u32) -> Result<Handle, u32> {
        let mut map = waiting();
        let map = map.get_or_insert_with(HashMap::new);
        if open_mode & FILE_FLAG_FIRST_PIPE_INSTANCE != 0 && map.get(name).is_some_and(|v| !v.is_empty()) {
            return Err(ERROR_ACCESS_DENIED);
        }
        let mut fds = [0i32; 2];
        let (server, client) = match open_mode & 3 {
            // PIPE_ACCESS_INBOUND: the server reads.
            1 => {
                // SAFETY: room for two descriptors.
                if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
                    return Err(win32_from_errno(crate::errno()));
                }
                (fds[0], fds[1])
            }
            // PIPE_ACCESS_OUTBOUND: the server writes.
            2 => {
                // SAFETY: as above.
                if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
                    return Err(win32_from_errno(crate::errno()));
                }
                (fds[1], fds[0])
            }
            3 => {
                // SAFETY: as above.
                if unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM | libc::SOCK_CLOEXEC, 0, fds.as_mut_ptr()) } != 0 {
                    return Err(win32_from_errno(crate::errno()));
                }
                (fds[0], fds[1])
            }
            _ => return Err(ERROR_INVALID_PARAMETER),
        };
        if pipe_mode & 1 != 0 {
            set_nonblocking(server, true);
        }
        map.entry(name.to_owned()).or_default().push(client);
        Ok(sunset_linux_core::fd_handle(server) as Handle)
    }

    pub(super) fn connect(name: &str) -> Result<Handle, u32> {
        let mut map = waiting();
        let map = map.get_or_insert_with(HashMap::new);
        match map.get_mut(name) {
            Some(ends) if !ends.is_empty() => Ok(sunset_linux_core::fd_handle(ends.remove(0)) as Handle),
            Some(_) => Err(ERROR_PIPE_BUSY),
            None => Err(ERROR_FILE_NOT_FOUND),
        }
    }

    pub(super) fn available(name: &str) -> Option<bool> {
        waiting().as_ref()?.get(name).map(|v| !v.is_empty())
    }

    pub(super) fn set_nonblocking(fd: i32, on: bool) {
        // SAFETY: flags of our own descriptor.
        unsafe {
            let flags = libc::fcntl(fd, libc::F_GETFL);
            if flags >= 0 {
                let flags = if on { flags | libc::O_NONBLOCK } else { flags & !libc::O_NONBLOCK };
                libc::fcntl(fd, libc::F_SETFL, flags);
            }
        }
    }
}

pub(crate) extern "win64" fn SetNamedPipeHandleState(pipe: Handle, mode: *const u32, _count: *const u32, _timeout: *const u32) -> i32 {
    let Some(fd) = fd_of(pipe) else {
        return fail(ERROR_INVALID_HANDLE, 0);
    };
    if !mode.is_null() {
        // SAFETY: the caller's mode word.
        pipes::set_nonblocking(fd, unsafe { mode.read() } & 1 != 0);
    }
    1
}

pub(crate) extern "win64" fn WaitNamedPipeW(name: *const u16, _timeout: u32) -> i32 {
    // SAFETY: the caller passes a NUL-terminated name or null.
    let Some(name) = (unsafe { crate::wide(name) }) else {
        return fail(ERROR_INVALID_PARAMETER, 0);
    };
    match path::from_wide(name) {
        Ok(Target::Pipe(name)) => match pipes::available(&name) {
            Some(true) => 1,
            Some(false) => fail(ERROR_SEM_TIMEOUT, 0),
            None => fail(ERROR_FILE_NOT_FOUND, 0),
        },
        _ => fail(ERROR_INVALID_NAME, 0),
    }
}

/// `CloseHandle` is `sunset-linux-core`'s; its Windows x64 entry is listed here
/// (no other lot lists one), for the title and for `sunset-hle`, whose
/// `host!` lookups panic on a name the host lacks.
pub(crate) extern "win64" fn CloseHandle(h: Handle) -> i32 {
    sunset_linux_core::CloseHandle(h)
}

/// `PathCreateFromUrlW`: a `file:` URL as a Windows path (`file:///C:/a%20b`
/// is `C:\a b`, `file://server/share/x` is `\\server\share\x`).
pub(crate) extern "win64" fn PathCreateFromUrlW(url: *const u16, out: *mut u16, len: *mut u32, _flags: u32) -> i32 {
    const E_INVALIDARG: i32 = 0x8007_0057u32 as i32;
    const E_POINTER: i32 = 0x8000_4003u32 as i32;
    // SAFETY: the caller's URL.
    let Some(text) = (unsafe { crate::wide_string(url) }) else { return E_INVALIDARG };
    let Some(rest) = text.get(..5).filter(|s| s.eq_ignore_ascii_case("file:")).map(|_| &text[5..]) else {
        return E_INVALIDARG;
    };
    let decoded = percent_decode(rest);
    let path = if let Some(local) = decoded.strip_prefix("///") {
        local.replace('/', "\\")
    } else if let Some(remote) = decoded.strip_prefix("//") {
        if remote.to_ascii_lowercase().starts_with("localhost/") {
            remote[10..].replace('/', "\\")
        } else {
            format!("\\\\{}", remote.replace('/', "\\"))
        }
    } else {
        decoded.replace('/', "\\")
    };
    let units: Vec<u16> = path.encode_utf16().collect();
    if len.is_null() || out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the caller's in-out length and buffer.
    unsafe {
        if (len.read() as usize) <= units.len() {
            len.write(units.len() as u32 + 1);
            return E_POINTER;
        }
        std::ptr::copy_nonoverlapping(units.as_ptr(), out, units.len());
        out.add(units.len()).write(0);
        len.write(units.len() as u32);
    }
    0
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or(""), 16)
        {
            out.push(v);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn exports(out: &mut Vec<crate::GuestExport>) {
    exports!(out, &["shlwapi.dll", "kernelbase.dll", "api-ms-win-core-path-*"]; PathCreateFromUrlW);
    exports!(out, KERNEL; CloseHandle);
    exports!(out, KERNEL;
        CreateFileW::win64, ReOpenFile::win64, ReadFile::win64, WriteFile::win64,
        GetOverlappedResult::win64, GetOverlappedResultEx::win64, CancelIoEx::win64,
        DeviceIoControl::win64, CreateNamedPipeW::win64,
        CreateFileA, CreateFile2, SetFilePointerEx, SetFilePointer, GetFileSizeEx::win64, GetFileSize,
        SetEndOfFile, FlushFileBuffers, GetFileType, GetFileInformationByHandle, GetFileTime,
        SetFileTime, SetNamedPipeHandleState, WaitNamedPipeW,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    fn open(path: &Path, access: u32, disposition: u32) -> Handle {
        let name = wide(&path.to_string_lossy());
        // SAFETY: a NUL-terminated path.
        unsafe { CreateFileW(name.as_ptr(), access, 0, std::ptr::null(), disposition, 0, std::ptr::null_mut()) }
    }

    #[test]
    fn dispositions_and_their_errors_are_windows() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("a.bin");
        let rw = GENERIC_READ | GENERIC_WRITE;
        assert_eq!(open(&p, rw, OPEN_EXISTING), INVALID);
        assert_eq!(sunset_linux_core::last_error(), ERROR_FILE_NOT_FOUND);
        assert_eq!(open(&dir.path().join("none/a.bin"), rw, OPEN_EXISTING), INVALID);
        assert_eq!(sunset_linux_core::last_error(), ERROR_PATH_NOT_FOUND);
        let h = open(&p, rw, CREATE_NEW);
        assert_ne!(h, INVALID);
        assert!(sunset_linux_core::close(h as usize));
        assert_eq!(open(&p, rw, CREATE_NEW), INVALID);
        assert_eq!(sunset_linux_core::last_error(), ERROR_FILE_EXISTS);
        let h = open(&p, rw, OPEN_ALWAYS);
        assert_eq!(sunset_linux_core::last_error(), ERROR_ALREADY_EXISTS);
        assert!(sunset_linux_core::close(h as usize));
        let h = open(&dir.path().join("b.bin"), rw, OPEN_ALWAYS);
        assert_eq!(sunset_linux_core::last_error(), ERROR_SUCCESS);
        assert!(sunset_linux_core::close(h as usize));
        assert_eq!(open(&p, GENERIC_READ, TRUNCATE_EXISTING), INVALID);
        assert_eq!(sunset_linux_core::last_error(), ERROR_INVALID_PARAMETER);
        // A directory needs backup semantics.
        assert_eq!(open(dir.path(), GENERIC_READ, OPEN_EXISTING), INVALID);
        assert_eq!(sunset_linux_core::last_error(), ERROR_ACCESS_DENIED);
        let name = wide(&dir.path().to_string_lossy());
        // SAFETY: a NUL-terminated path.
        let h = unsafe {
            CreateFileW(name.as_ptr(), GENERIC_READ, 0, std::ptr::null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS, std::ptr::null_mut())
        };
        assert_ne!(h, INVALID);
        assert!(sunset_linux_core::close(h as usize));
    }

    #[test]
    fn reads_writes_and_positions_follow_windows() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("Data.BIN");
        let h = open(&p, GENERIC_READ | GENERIC_WRITE, CREATE_ALWAYS);
        let mut n = 0;
        // SAFETY: our handle and buffers throughout.
        unsafe {
            assert_eq!(WriteFile(h, b"hello world".as_ptr(), 11, &mut n, std::ptr::null_mut()), 1);
            assert_eq!(n, 11);
            assert_eq!(SetFilePointerEx(h, 6, std::ptr::null_mut(), FILE_BEGIN), 1);
            let mut buf = [0u8; 16];
            assert_eq!(ReadFile(h, buf.as_mut_ptr(), 16, &mut n, std::ptr::null_mut()), 1);
            assert_eq!(&buf[..n as usize], b"world");
            // At the end: success with nothing read.
            assert_eq!(ReadFile(h, buf.as_mut_ptr(), 16, &mut n, std::ptr::null_mut()), 1);
            assert_eq!(n, 0);
            let mut size = 0;
            assert_eq!(GetFileSizeEx(h, &mut size), 1);
            assert_eq!(size, 11);
            assert_eq!(SetFilePointerEx(h, 5, std::ptr::null_mut(), FILE_BEGIN), 1);
            assert_eq!(SetEndOfFile(h), 1);
            assert_eq!(GetFileSizeEx(h, &mut size), 1);
            assert_eq!(size, 5);
            assert_eq!(GetFileType(h), FILE_TYPE_DISK);
            let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
            assert_eq!(GetFileInformationByHandle(h, &mut info), 1);
            assert_eq!(info.nFileSizeLow, 5);
            assert_eq!(info.dwFileAttributes & FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_ARCHIVE);
        }
        assert!(sunset_linux_core::close(h as usize));
        // Opened again in another case.
        let h = open(&dir.path().join("data.bin"), GENERIC_READ, OPEN_EXISTING);
        assert_ne!(h, INVALID, "case-insensitive open");
        assert!(sunset_linux_core::close(h as usize));
    }

    #[test]
    fn overlapped_reads_complete_at_once_and_report_the_end() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("x");
        std::fs::write(&p, (0..=255u8).collect::<Vec<_>>()).unwrap();
        let h = open(&p, GENERIC_READ, OPEN_EXISTING);
        let again = ReOpenFile::win64;
        // SAFETY: our handle, buffers and structure throughout.
        unsafe {
            let h2 = again(h, GENERIC_READ, 7, FILE_FLAG_OVERLAPPED | FILE_FLAG_NO_BUFFERING);
            assert_ne!(h2, INVALID);
            let mut ov: OVERLAPPED = std::mem::zeroed();
            ov.Anonymous.Anonymous.Offset = 100;
            let mut buf = [0u8; 8];
            assert_eq!(ReadFile(h2, buf.as_mut_ptr(), 8, std::ptr::null_mut(), &mut ov), 1);
            let mut n = 0;
            assert_eq!(GetOverlappedResult(h2, &ov, &mut n, 1), 1);
            assert_eq!(n, 8);
            assert_eq!(buf, [100, 101, 102, 103, 104, 105, 106, 107]);
            ov.Anonymous.Anonymous.Offset = 300;
            assert_eq!(ReadFile(h2, buf.as_mut_ptr(), 8, std::ptr::null_mut(), &mut ov), 0);
            assert_eq!(sunset_linux_core::last_error(), ERROR_HANDLE_EOF);
            assert_eq!(GetOverlappedResult(h2, &ov, &mut n, 1), 0);
            assert_eq!(sunset_linux_core::last_error(), ERROR_HANDLE_EOF);
            assert_eq!(CancelIoEx(h2, &ov), 0);
            assert_eq!(sunset_linux_core::last_error(), ERROR_NOT_FOUND);
            assert!(sunset_linux_core::close(h2 as usize));
        }
        assert!(sunset_linux_core::close(h as usize));
    }

    #[test]
    fn a_named_pipe_carries_bytes_and_reports_windows_errors() {
        let name = wide(r"\\.\pipe\sunset-linux-test-pipe");
        // SAFETY: NUL-terminated names, our handles and buffers.
        unsafe {
            let read = CreateNamedPipeW(
                name.as_ptr(),
                PIPE_ACCESS_INBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE,
                1, // PIPE_NOWAIT
                1,
                0,
                4096,
                0,
                std::ptr::null(),
            );
            assert_ne!(read, INVALID);
            let write = CreateFileW(name.as_ptr(), GENERIC_WRITE, 0, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut());
            assert_ne!(write, INVALID);
            // The one instance is taken.
            assert_eq!(CreateFileW(name.as_ptr(), GENERIC_WRITE, 0, std::ptr::null(), OPEN_EXISTING, 0, std::ptr::null_mut()), INVALID);
            assert_eq!(sunset_linux_core::last_error(), ERROR_PIPE_BUSY);
            let mut buf = [0u8; 16];
            let mut n = 0;
            assert_eq!(ReadFile(read, buf.as_mut_ptr(), 16, &mut n, std::ptr::null_mut()), 0);
            assert_eq!(sunset_linux_core::last_error(), ERROR_NO_DATA);
            assert_eq!(WriteFile(write, b"last error".as_ptr(), 10, &mut n, std::ptr::null_mut()), 1);
            assert_eq!(ReadFile(read, buf.as_mut_ptr(), 16, &mut n, std::ptr::null_mut()), 1);
            assert_eq!(&buf[..n as usize], b"last error");
            assert!(sunset_linux_core::close(write as usize));
            assert_eq!(ReadFile(read, buf.as_mut_ptr(), 16, &mut n, std::ptr::null_mut()), 0);
            assert_eq!(sunset_linux_core::last_error(), ERROR_BROKEN_PIPE);
            assert!(sunset_linux_core::close(read as usize));
        }
    }

    #[test]
    fn a_blocking_pipe_read_returns_what_is_there() {
        let mut fds = [0i32; 2];
        // SAFETY: a pipe of our own, both ends closed below.
        unsafe {
            assert_eq!(libc::pipe(fds.as_mut_ptr()), 0);
            assert_eq!(libc::write(fds[1], b"abc".as_ptr().cast(), 3), 3);
            let (mut buf, mut n) = ([0u8; 64], 0u32);
            // Blocking, with room for more than is there: three bytes come back at once.
            assert_eq!(ReadFile(sunset_linux_core::fd_handle(fds[0]) as Handle, buf.as_mut_ptr(), 64, &mut n, std::ptr::null_mut()), 1);
            assert_eq!(&buf[..n as usize], b"abc");
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
    }

    #[test]
    fn file_urls_become_windows_paths() {
        let path = |url: &str| {
            let url: Vec<u16> = url.encode_utf16().chain([0]).collect();
            let (mut out, mut n) = ([0u16; 260], 260u32);
            assert_eq!(PathCreateFromUrlW(url.as_ptr(), out.as_mut_ptr(), &mut n, 0), 0);
            String::from_utf16_lossy(&out[..n as usize])
        };
        assert_eq!(path("file:///C:/dir/a%20b.mp4"), r"C:\dir\a b.mp4");
        assert_eq!(path("file://server/share/a.mp4"), r"\\server\share\a.mp4");
        assert_eq!(path("file://localhost/C:/x"), r"C:\x");
        let fd = std::fs::File::open("/proc/self/stat").unwrap();
        let h = sunset_linux_core::fd_handle(std::os::fd::IntoRawFd::into_raw_fd(fd)) as Handle;
        assert_eq!(CloseHandle(h), 1);
        // Not closed twice: another test may hold that descriptor number by now.
        assert_eq!(CloseHandle(3 as Handle), 0);
    }

    #[test]
    fn file_times_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("t");
        std::fs::write(&p, b"x").unwrap();
        let h = open(&p, GENERIC_READ | GENERIC_WRITE, OPEN_EXISTING);
        let when = filetime(1_700_000_000, 123_456_700);
        // SAFETY: our handle and structures.
        unsafe {
            assert_eq!(SetFileTime(h, std::ptr::null(), &when, &when), 1);
            let mut written: FILETIME = std::mem::zeroed();
            assert_eq!(GetFileTime(h, std::ptr::null_mut(), std::ptr::null_mut(), &mut written), 1);
            assert_eq!((written.dwLowDateTime, written.dwHighDateTime), (when.dwLowDateTime, when.dwHighDateTime));
        }
        assert!(sunset_linux_core::close(h as usize));
    }
}
