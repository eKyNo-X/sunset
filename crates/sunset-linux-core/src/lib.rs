//! Sunset Linux core, shared by every Linux implementation crate (`sunset-linux-mem`,
//! `sunset-linux-rt`, `sunset-linux-host`, `sunset-linux-gfx`).
//!
//! It owns three things nobody else may redefine:
//! - the encoding of `HANDLE` values;
//! - the table of kernel objects behind table handles;
//! - the thread's last error (`GetLastError` / `SetLastError`).
//!
//! Handle values (all `usize`, the bits of a Win32 `HANDLE`):
//! - `0`: null. `usize::MAX - n`: pseudo handles (`-1` current process, `-2` current thread).
//! - multiples of 4 from [`TABLE_BASE`]: objects in the table ([`insert`], [`get`], [`close`]).
//! - [`FD_TAG`]` | fd`: a Unix file descriptor (files, pipes). `CloseHandle` closes the fd,
//!   `File::from_raw_handle` takes it over, exactly like a Windows file handle.
//! - [`PTHREAD_TAG`]` | pthread_t`: a thread known only by its pthread (std `JoinHandle`).

use std::any::Any;
use std::cell::Cell;
use std::os::fd::RawFd;
use std::sync::{Arc, RwLock};

pub mod abi;
pub mod exports;

pub use exports::Exports;

/// Pseudo handle returned by `GetCurrentProcess`.
pub const CURRENT_PROCESS: usize = usize::MAX;
/// Pseudo handle returned by `GetCurrentThread`.
pub const CURRENT_THREAD: usize = usize::MAX - 1;
/// First table handle value; table handles are multiples of 4 from here.
pub const TABLE_BASE: usize = 0x1000;
/// Tag of handles that are Unix file descriptors.
pub const FD_TAG: usize = 0x4000_0000_0000_0000;
/// Tag of handles that are pthreads (glibc `pthread_t` values are user addresses).
pub const PTHREAD_TAG: usize = 0x2000_0000_0000_0000;
const TAG_MASK: usize = FD_TAG | PTHREAD_TAG;

/// What a handle value is, without looking anything up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleKind {
    Null,
    CurrentProcess,
    CurrentThread,
    Fd(RawFd),
    Pthread(usize),
    Table(usize),
    Invalid,
}

pub fn classify(h: usize) -> HandleKind {
    match h {
        0 => HandleKind::Null,
        CURRENT_PROCESS => HandleKind::CurrentProcess,
        CURRENT_THREAD => HandleKind::CurrentThread,
        _ if h & TAG_MASK == FD_TAG => HandleKind::Fd((h & !TAG_MASK) as RawFd),
        _ if h & TAG_MASK == PTHREAD_TAG => HandleKind::Pthread(h & !TAG_MASK),
        _ if h >= TABLE_BASE && h.is_multiple_of(4) && h & TAG_MASK == 0 => HandleKind::Table((h - TABLE_BASE) / 4),
        _ => HandleKind::Invalid,
    }
}

/// The handle value of a file descriptor (ownership follows the caller's use).
pub fn fd_handle(fd: RawFd) -> usize {
    FD_TAG | fd as u32 as usize
}

/// The file descriptor behind a handle, for fd handles only.
pub fn handle_fd(h: usize) -> Option<RawFd> {
    match classify(h) {
        HandleKind::Fd(fd) => Some(fd),
        _ => None,
    }
}

/// The handle value of a pthread.
pub fn pthread_handle(thread: usize) -> usize {
    PTHREAD_TAG | (thread & !TAG_MASK)
}

/// A kernel object kept in the table. Objects are shared: duplicating a handle
/// adds a reference, the object is dropped when its last handle is closed.
pub type Object = Arc<dyn Any + Send + Sync>;

struct Entry {
    object: Object,
    kind: &'static str,
}

static TABLE: RwLock<Vec<Option<Entry>>> = RwLock::new(Vec::new());

/// Puts an object in the table and returns its new handle.
pub fn insert<T: Any + Send + Sync>(object: Arc<T>, kind: &'static str) -> usize {
    let mut table = TABLE.write().unwrap_or_else(|e| e.into_inner());
    let entry = Some(Entry { object, kind });
    let index = match table.iter().position(Option::is_none) {
        Some(i) => {
            table[i] = entry;
            i
        }
        None => {
            table.push(entry);
            table.len() - 1
        }
    };
    TABLE_BASE + index * 4
}

/// The object behind a table handle.
pub fn get(h: usize) -> Option<Object> {
    let HandleKind::Table(i) = classify(h) else { return None };
    let table = TABLE.read().unwrap_or_else(|e| e.into_inner());
    table.get(i)?.as_ref().map(|e| e.object.clone())
}

/// The object behind a table handle, if it has type `T`.
pub fn get_as<T: Any + Send + Sync>(h: usize) -> Option<Arc<T>> {
    get(h)?.downcast::<T>().ok()
}

/// The kind name given at [`insert`] (for logs).
pub fn kind(h: usize) -> Option<&'static str> {
    let HandleKind::Table(i) = classify(h) else { return None };
    let table = TABLE.read().unwrap_or_else(|e| e.into_inner());
    table.get(i)?.as_ref().map(|e| e.kind)
}

/// Removes a table handle; returns false if it was not open.
pub fn remove(h: usize) -> bool {
    let HandleKind::Table(i) = classify(h) else { return false };
    let mut table = TABLE.write().unwrap_or_else(|e| e.into_inner());
    matches!(table.get_mut(i).map(Option::take), Some(Some(_)))
}

/// A second handle to the same object (table and fd handles).
pub fn duplicate(h: usize) -> Option<usize> {
    match classify(h) {
        HandleKind::Table(i) => {
            let (object, kind) = {
                let table = TABLE.read().unwrap_or_else(|e| e.into_inner());
                let e = table.get(i)?.as_ref()?;
                (e.object.clone(), e.kind)
            };
            Some(insert_object(object, kind))
        }
        HandleKind::Fd(fd) => {
            // SAFETY: dup on a descriptor the caller holds a handle to.
            let new = unsafe { abi::dup(fd) };
            (new >= 0).then(|| fd_handle(new))
        }
        HandleKind::CurrentProcess | HandleKind::CurrentThread | HandleKind::Pthread(_) => Some(h),
        _ => None,
    }
}

fn insert_object(object: Object, kind: &'static str) -> usize {
    let mut table = TABLE.write().unwrap_or_else(|e| e.into_inner());
    let entry = Some(Entry { object, kind });
    let index = match table.iter().position(Option::is_none) {
        Some(i) => {
            table[i] = entry;
            i
        }
        None => {
            table.push(entry);
            table.len() - 1
        }
    };
    TABLE_BASE + index * 4
}

/// Closes any handle: table entries are removed, fds are closed, pseudo
/// handles are accepted. Returns false for a handle that is not open.
pub fn close(h: usize) -> bool {
    match classify(h) {
        HandleKind::Table(_) => remove(h),
        // SAFETY: closing a descriptor the caller owns through its handle.
        HandleKind::Fd(fd) => unsafe { abi::close(fd) == 0 },
        HandleKind::CurrentProcess | HandleKind::CurrentThread | HandleKind::Pthread(_) => true,
        _ => false,
    }
}

thread_local! {
    static LAST_ERROR: Cell<u32> = const { Cell::new(0) };
}

pub fn set_last_error(code: u32) {
    LAST_ERROR.with(|e| e.set(code));
}

pub fn last_error() -> u32 {
    LAST_ERROR.with(Cell::get)
}

/// Win32 error codes used across the crates.
pub mod error {
    pub const SUCCESS: u32 = 0;
    pub const FILE_NOT_FOUND: u32 = 2;
    pub const PATH_NOT_FOUND: u32 = 3;
    pub const ACCESS_DENIED: u32 = 5;
    pub const INVALID_HANDLE: u32 = 6;
    pub const NOT_ENOUGH_MEMORY: u32 = 8;
    pub const INVALID_PARAMETER: u32 = 87;
    pub const CALL_NOT_IMPLEMENTED: u32 = 120;
    pub const INSUFFICIENT_BUFFER: u32 = 122;
    pub const ALREADY_EXISTS: u32 = 183;
    pub const NOT_SUPPORTED: u32 = 50;
}

// The three Win32 functions this crate owns. Sunset calls them through
// windows-sys/windows declarations, resolved here at link time.

#[unsafe(no_mangle)]
pub extern "system" fn GetLastError() -> u32 {
    last_error()
}

#[unsafe(no_mangle)]
pub extern "system" fn SetLastError(code: u32) {
    set_last_error(code)
}

#[unsafe(no_mangle)]
pub extern "system" fn CloseHandle(h: *mut core::ffi::c_void) -> i32 {
    if close(h as usize) {
        1
    } else {
        set_last_error(error::INVALID_HANDLE);
        0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_handles_are_multiples_of_four_and_reused() {
        let a = insert(Arc::new(1u32), "test");
        let b = insert(Arc::new(2u32), "test");
        assert_eq!(a % 4, 0);
        assert_ne!(a, b);
        assert_eq!(*get_as::<u32>(b).unwrap(), 2);
        assert!(close(a));
        assert!(!close(a));
        let c = insert(Arc::new(3u32), "test");
        assert_eq!(c, a, "a freed slot is reused");
        let d = duplicate(c).unwrap();
        assert!(close(c));
        assert_eq!(*get_as::<u32>(d).unwrap(), 3, "the duplicate keeps the object");
        assert!(close(d) && close(b));
    }

    #[test]
    fn tags_round_trip() {
        assert_eq!(classify(fd_handle(7)), HandleKind::Fd(7));
        assert_eq!(handle_fd(fd_handle(0)), Some(0));
        assert_eq!(classify(pthread_handle(0x7f00_1234_5000)), HandleKind::Pthread(0x7f00_1234_5000));
        assert_eq!(classify(CURRENT_THREAD), HandleKind::CurrentThread);
        assert_eq!(classify(3), HandleKind::Invalid);
    }

    #[test]
    fn last_error_is_per_thread() {
        SetLastError(5);
        std::thread::spawn(|| assert_eq!(GetLastError(), 0)).join().unwrap();
        assert_eq!(GetLastError(), 5);
    }
}
