//! The Universal C runtime for the title: `ucrtbase.dll` and the
//! `api-ms-win-crt-*` API sets, in Rust over Linux, every entry point
//! `extern "win64"`. Ported from the macOS port's `host_posix/ucrt`
//! (VIctory for macOS, GPL-3.0), whose rules hold unchanged; see its
//! `docs/native-host.md`, "The C runtime".
//!
//! Nothing here hands a Windows `va_list`, `wchar_t` or `FILE` to glibc:
//! `wchar_t` is two bytes (UTF-16), `va_list` is a pointer to 8-byte slots,
//! and `FILE*` is our own stream block (`stdio`). Callbacks into title code
//! (`qsort`, `_initterm`, `atexit`, signal handlers) are Windows x64
//! functions, called as such ([`call_win64`]): on Linux the title's TEB is
//! on GS and our code never touches GS, so no switch is needed around them.
//! Paths go through [`crate::path`] (case-insensitive); the console's drives
//! are rewritten by `sunset-hle`'s `files` module before they get here.
//!
//! Simplifications, all of the "C" locale: strings are UTF-8 (the process
//! code page), `setlocale` accepts only "C", the invalid-parameter handler is
//! called if the title set one and the call then returns its error code (no
//! fast-fail), text-mode files strip `\r` on reads and write `\n` as is.
//!
//! `vcruntime140*.dll` is the title's own (it ships one, with the C++
//! runtime); [`vcruntime_exports`] serves its memory and string functions to
//! a title that ships none. `msvcp140*.dll` is never served here.
#![allow(clippy::missing_safety_doc)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]
#![cfg_attr(test, allow(clippy::approx_constant, clippy::manual_c_str_literals, clippy::undocumented_unsafe_blocks))]

use std::cell::UnsafeCell;

mod convert;
mod format;
mod fs;
mod heap;
mod math;
mod runtime;
mod stdio;
mod string;
mod time;

pub use runtime::set_command_line;
pub(crate) use runtime::{GetCommandLineA, GetCommandLineW};

/// glibc functions this module calls beyond the `libc` crate's, under the
/// names the port uses.
pub(super) mod libc {
    pub(crate) use ::libc::{_exit, calloc, free, malloc, posix_memalign, realloc};

    // libm (linked with every Rust program on Linux).
    unsafe extern "C" {
        pub(crate) fn erf(x: f64) -> f64;
        pub(crate) fn erfc(x: f64) -> f64;
        pub(crate) fn tgamma(x: f64) -> f64;
        pub(crate) fn lgamma(x: f64) -> f64;
        pub(crate) fn j0(x: f64) -> f64;
        pub(crate) fn j1(x: f64) -> f64;
        pub(crate) fn y0(x: f64) -> f64;
        pub(crate) fn y1(x: f64) -> f64;
        pub(crate) fn jn(n: i32, x: f64) -> f64;
        pub(crate) fn yn(n: i32, x: f64) -> f64;
        pub(crate) fn remainder(x: f64, y: f64) -> f64;
        pub(crate) fn nextafter(x: f64, y: f64) -> f64;
        pub(crate) fn nextafterf(x: f32, y: f32) -> f32;
        pub(crate) fn scalbn(x: f64, n: i32) -> f64;
        pub(crate) fn logb(x: f64) -> f64;
        pub(crate) fn ilogb(x: f64) -> i32;
        pub(crate) fn fmod(x: f64, y: f64) -> f64;
    }

    /// The usable size of a `malloc` block (`malloc_size` on macOS).
    pub(crate) unsafe fn malloc_size(p: *const std::ffi::c_void) -> usize {
        // SAFETY: a block from malloc, as the caller promises.
        unsafe { ::libc::malloc_usable_size(p.cast_mut()) }
    }

    /// Random bytes (`arc4random_buf` on macOS).
    pub(crate) unsafe fn arc4random_buf(p: *mut std::ffi::c_void, n: usize) {
        // SAFETY: the caller's buffer of `n` bytes.
        crate::security::random(unsafe { std::slice::from_raw_parts_mut(p.cast::<u8>(), n) });
    }
}

/// Paths for the C runtime's file calls, as the port's `host_posix::files`
/// gave them: the caller's path made a Linux path, resolved for case.
pub(super) mod files {
    use std::ffi::c_char;
    use std::fs::{DirEntry, ReadDir};
    use std::path::PathBuf;

    use crate::path::{self, Target};

    fn file(target: Result<Target, u32>) -> Option<PathBuf> {
        match target.ok()? {
            Target::File(p) => Some(path::resolve(&p)),
            Target::Null => Some(PathBuf::from("/dev/null")),
            _ => None,
        }
    }

    pub(crate) fn narrow_path(p: *const c_char) -> Option<PathBuf> {
        // SAFETY: the title passes a NUL-terminated path or null.
        file(path::from_narrow(unsafe { crate::narrow(p.cast()) }?))
    }

    pub(crate) fn wide_path(p: *const u16) -> Option<PathBuf> {
        // SAFETY: as above.
        file(path::from_wide(unsafe { crate::wide(p) }?))
    }

    #[cfg(test)]
    thread_local! {
        pub(crate) static FIND_METADATA_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    pub(crate) fn find_metadata(result: std::io::Result<std::fs::Metadata>) -> Option<std::fs::Metadata> {
        #[cfg(test)]
        FIND_METADATA_LOOKUPS.set(FIND_METADATA_LOOKUPS.get() + 1);
        result.ok()
    }

    /// Dot entries come first and have no `DirEntry`.
    pub(crate) fn matching_entries(read: ReadDir, pattern: &[char]) -> impl Iterator<Item = (String, Option<DirEntry>)> {
        let pattern: String = pattern.iter().collect();
        let dots = [".", ".."].into_iter().map(|name| (name.to_owned(), None));
        let children = read.flatten().map(|entry| (entry.file_name().to_string_lossy().into_owned(), Some(entry)));
        dots.chain(children).filter(move |(name, _)| path::wildcard(&pattern, name))
    }
}

/// Calls the Windows x64 function at `f` with up to six integer arguments
/// and returns `rax` (a title callback: comparator, handler, initialiser).
///
/// # Safety
/// `f` must be a Windows x64 function taking `args.len()` integer or pointer arguments.
pub(super) unsafe fn call_win64(f: usize, args: &[u64]) -> u64 {
    // SAFETY: as the caller promises; the function's signature has as many
    // integer arguments as passed, and Windows x64 passes extra ones as zeros harmlessly.
    unsafe {
        match args {
            [] => std::mem::transmute::<usize, extern "win64" fn() -> u64>(f)(),
            [a] => std::mem::transmute::<usize, extern "win64" fn(u64) -> u64>(f)(*a),
            [a, b] => std::mem::transmute::<usize, extern "win64" fn(u64, u64) -> u64>(f)(*a, *b),
            [a, b, c] => std::mem::transmute::<usize, extern "win64" fn(u64, u64, u64) -> u64>(f)(*a, *b, *c),
            [a, b, c, d] => std::mem::transmute::<usize, extern "win64" fn(u64, u64, u64, u64) -> u64>(f)(*a, *b, *c, *d),
            [a, b, c, d, e] => std::mem::transmute::<usize, extern "win64" fn(u64, u64, u64, u64, u64) -> u64>(f)(*a, *b, *c, *d, *e),
            [a, b, c, d, e, g] => std::mem::transmute::<usize, extern "win64" fn(u64, u64, u64, u64, u64, u64) -> u64>(f)(*a, *b, *c, *d, *e, *g),
            _ => panic!("call_win64: too many arguments"),
        }
    }
}

// The CRT's `errno` values (Windows numbers).
pub(super) const ENOENT: i32 = 2;
pub(super) const EBADF: i32 = 9;
pub(super) const EAGAIN: i32 = 11;
pub(super) const ENOMEM: i32 = 12;
pub(super) const EACCES: i32 = 13;
pub(super) const EEXIST: i32 = 17;
pub(super) const EINVAL: i32 = 22;
pub(super) const EMFILE: i32 = 24;
pub(super) const ENOSPC: i32 = 28;
pub(super) const EDOM: i32 = 33;
pub(super) const ERANGE: i32 = 34;
pub(super) const EILSEQ: i32 = 42;
pub(super) const STRUNCATE: i32 = 80;
/// `_TRUNCATE` and `SIZE_MAX`.
pub(super) const TRUNCATE: usize = usize::MAX;

thread_local! {
    static ERRNO: UnsafeCell<i32> = const { UnsafeCell::new(0) };
}

/// The CRT's `errno` (Windows numbers), per thread; not glibc's.
pub(super) fn set_errno(e: i32) {
    ERRNO.with(|c| {
        // SAFETY: this thread's own cell.
        unsafe { *c.get() = e }
    });
}

pub(super) fn errno() -> i32 {
    // SAFETY: this thread's own cell.
    ERRNO.with(|c| unsafe { *c.get() })
}

/// `errno` as a pointer, which is what `_errno()` hands out.
pub(super) fn errno_ptr() -> *mut i32 {
    ERRNO.with(UnsafeCell::get)
}

/// `errno = e` and `e` back, for `return fail(EINVAL)`.
pub(super) fn fail(e: i32) -> i32 {
    set_errno(e);
    e
}

/// The bytes of a NUL-terminated string.
pub(super) unsafe fn bytes<'a>(p: *const u8) -> &'a [u8] {
    // SAFETY: the caller passes a NUL-terminated string.
    unsafe { units(p) }
}

/// The units of a NUL-terminated wide string.
pub(super) unsafe fn wide<'a>(p: *const u16) -> &'a [u16] {
    // SAFETY: the caller passes a NUL-terminated wide string.
    unsafe { units(p) }
}

/// A character unit of narrow (`u8`) or wide (`u16`) strings.
pub(super) trait Ch: Copy + Eq + Ord + Default + 'static {
    fn get(self) -> u32;
    fn make(v: u32) -> Self;
}

impl Ch for u8 {
    fn get(self) -> u32 {
        u32::from(self)
    }
    fn make(v: u32) -> Self {
        v as u8
    }
}

impl Ch for u16 {
    fn get(self) -> u32 {
        u32::from(self)
    }
    fn make(v: u32) -> Self {
        v as u16
    }
}

/// The units of a NUL-terminated string of either width.
pub(super) unsafe fn units<'a, C: Ch>(p: *const C) -> &'a [C] {
    // SAFETY: the caller passes a NUL-terminated string.
    unsafe { std::slice::from_raw_parts(p, (0..).take_while(|&i| (*p.add(i)).get() != 0).count()) }
}

/// Leaks `bytes` plus a NUL: a string the title may keep for good.
pub(super) fn leak_cstr(bytes: &[u8]) -> *mut u8 {
    let mut v = bytes.to_vec();
    v.push(0);
    Box::leak(v.into_boxed_slice()).as_mut_ptr()
}

/// Leaks `units` plus a NUL.
pub(super) fn leak_wstr(units: &[u16]) -> *mut u16 {
    let mut v = units.to_vec();
    v.push(0);
    Box::leak(v.into_boxed_slice()).as_mut_ptr()
}

/// A `fn() -> Vec<(name, address)>` over functions named as their exports,
/// plus `"export" => function` aliases.
macro_rules! exports {
    ($vis:vis fn $list:ident; $($name:ident),* $(,)?; $($alias:literal => $f:ident),* $(,)?) => {
        $vis fn $list() -> Vec<(&'static str, usize)> {
            vec![
                $((stringify!($name), $name as *const () as usize),)*
                $(($alias, $f as *const () as usize),)*
            ]
        }
    };
}

/// The port's name for [`exports!`] over functions with floating point
/// arguments (the macOS port told its bridge about them; every entry here is win64).
macro_rules! exports64 {
    ($($t:tt)*) => { $crate::ucrt::exports!($($t)*); };
}
pub(super) use {exports, exports64};

/// Every function this C runtime serves, by name.
pub(super) fn table() -> Vec<(&'static str, usize)> {
    let mut all = heap::lookup();
    all.extend(math::lookup());
    all.extend(string::lookup());
    all.extend(convert::lookup());
    all.extend(stdio::lookup());
    all.extend(runtime::lookup());
    all.extend(time::lookup());
    all.extend(fs::lookup());
    let mut seen = std::collections::HashSet::new();
    all.retain(|(name, _)| seen.insert(*name));
    all
}

/// The address served for `name`, as the resolver would find it.
#[cfg(test)]
pub(super) fn find(name: &str) -> Option<usize> {
    table().into_iter().find(|(n, _)| *n == name).map(|(_, a)| a)
}

const DLLS: &[&str] = &["ucrtbase.dll", "api-ms-win-crt-*"];

pub(crate) fn guest(out: &mut Vec<crate::GuestExport>) {
    let table = table();
    for &dll in DLLS {
        out.extend(table.iter().map(|&(name, address)| (dll, name, address)));
    }
}

/// System V entries of the C runtime functions Sunset's wrappers call by name
/// (`sunset-hle`'s `files` module, through `ucrtbase.dll`): see `crate::host`.
mod sysv {
    use std::ffi::c_void;

    use super::{fs, stdio};

    crate::host::sysv! {
        _close(fd: i32) -> i32 => stdio::_close;
        fclose(file: *mut c_void) -> i32 => stdio::fclose;
        fopen(path: *const u8, mode: *const u8) -> *mut c_void => stdio::fopen;
        fopen_s(out: *mut *mut c_void, path: *const u8, mode: *const u8) -> i32 => stdio::fopen_s;
        fread(buf: *mut u8, size: usize, count: usize, file: *mut c_void) -> usize => stdio::fread;
        _open(path: *const u8, oflag: i32, pmode: i32) -> i32 => stdio::_open;
        _wopen(path: *const u16, oflag: i32, pmode: i32) -> i32 => stdio::_wopen;
        _wfopen(path: *const u16, mode: *const u16) -> *mut c_void => stdio::_wfopen;
        _wfopen_s(out: *mut *mut c_void, path: *const u16, mode: *const u16) -> i32 => stdio::_wfopen_s;
        remove(path: *const u8) -> i32 => fs::remove;
        _wremove(path: *const u16) -> i32 => fs::_wremove;
        _stat64i32(path: *const u8, out: *mut u8) -> i32 => fs::_stat64i32;
        _wstat64(path: *const u16, out: *mut u8) -> i32 => fs::_wstat64;
        _wstat64i32(path: *const u16, out: *mut u8) -> i32 => fs::_wstat64i32;
        _wchmod(path: *const u16, mode: i32) -> i32 => fs::_wchmod;
        _wutime64(path: *const u16, times: *const [i64; 2]) -> i32 => fs::_wutime64;
    }

    /// `_wfsopen(path, mode, share)`: `_wfopen` (share modes are not kept).
    pub(crate) extern "system" fn _wfsopen(path: *const u16, mode: *const u16, _share: i32) -> *mut c_void {
        stdio::_wfopen(path, mode)
    }
}

pub(crate) fn host(out: &mut Vec<crate::GuestExport>) {
    macro_rules! list {
        ($($name:ident),*) => { $( out.push(("ucrtbase.dll", stringify!($name), sysv::$name as *const () as usize)); )* };
    }
    list!(_close, fclose, fopen, fopen_s, fread, _open, _wopen, _wfopen, _wfopen_s, _wfsopen, remove, _wremove, _stat64i32, _wstat64, _wstat64i32, _wchmod, _wutime64);
}

/// `vcruntime140.dll`'s memory and string functions, and
/// `__std_type_info_destroy_list`, for a title that ships no
/// `vcruntime140.dll` (its exception functions are the C++ runtime's).
pub(crate) fn vcruntime_exports() -> Vec<crate::GuestExport> {
    const NAMES: &[&str] = &["memcpy", "memmove", "memset", "memcmp", "memchr", "strchr", "strrchr", "strstr", "wcschr", "wcsrchr", "wcsstr", "_purecall"];
    let table = table();
    let mut out = Vec::new();
    for dll in ["vcruntime140.dll", "vcruntime140_1.dll"] {
        out.extend(table.iter().filter(|(n, _)| NAMES.contains(n)).map(|&(name, address)| (dll, name, address)));
    }
    out.push(("vcruntime140.dll", "__std_type_info_destroy_list", __std_type_info_destroy_list as *const () as usize));
    out
}

/// `__std_type_info_destroy_list(PSLIST_HEADER)`: what a module's CRT runs
/// as the module unloads, to free the names `__std_type_info_name` kept on
/// the module's list (`malloc`'d nodes, each starting with its
/// `SLIST_ENTRY`). The x64 header holds the depth in its bits 0..16 and the
/// first entry in bits 68..128 (16-byte aligned): the list is taken whole,
/// as `InterlockedFlushSList` does, then each node freed.
extern "win64" fn __std_type_info_destroy_list(root: *mut u64) {
    use std::sync::atomic::{AtomicU64, Ordering};
    if root.is_null() {
        return;
    }
    // SAFETY: the module's 16-byte aligned list header, two words.
    let (head, links) = unsafe { (AtomicU64::from_ptr(root), AtomicU64::from_ptr(root.add(1))) };
    let mut node = (links.swap(0, Ordering::AcqRel) & !0xF) as *mut usize;
    head.fetch_and(!0xFFFF, Ordering::AcqRel);
    while !node.is_null() {
        // SAFETY: a node of the list, its first word the next one, `malloc`'d.
        unsafe {
            let next = node.read() as *mut usize;
            ::libc::free(node.cast());
            node = next;
        }
    }
}

/// A lock taken in one call and released in another (`_lock_locales` /
/// `_unlock_locales`), reentrant for its owner thread.
pub(super) struct HeldLock {
    state: std::sync::Mutex<(i32, u32)>,
    free: std::sync::Condvar,
}

impl HeldLock {
    pub(super) const fn new() -> Self {
        HeldLock { state: std::sync::Mutex::new((0, 0)), free: std::sync::Condvar::new() }
    }

    pub(super) fn acquire(&self) {
        // SAFETY: a plain query of this thread's id.
        let me = unsafe { ::libc::gettid() };
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while s.1 > 0 && s.0 != me {
            s = self.free.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        *s = (me, s.1 + 1);
    }

    /// Takes the lock if no other thread holds it.
    #[cfg(test)]
    pub(super) fn try_acquire(&self) -> bool {
        // SAFETY: a plain query of this thread's id.
        let me = unsafe { ::libc::gettid() };
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.1 > 0 && s.0 != me {
            return false;
        }
        *s = (me, s.1 + 1);
        true
    }

    pub(super) fn release(&self) {
        // SAFETY: as above.
        let me = unsafe { ::libc::gettid() };
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.0 == me && s.1 > 0 {
            s.1 -= 1;
            if s.1 == 0 {
                self.free.notify_one();
            }
        }
    }
}

/// A mutable static the title gets a pointer to (`__p___argc`, `_fmode`).
pub(super) struct Shared<T>(UnsafeCell<T>);

// SAFETY: written by the host at startup, then by the title the way it
// would write the C runtime's own variables in one process.
unsafe impl<T> Sync for Shared<T> {}

impl<T> Shared<T> {
    pub(super) const fn new(v: T) -> Self {
        Shared(UnsafeCell::new(v))
    }
    pub(super) fn ptr(&self) -> *mut T {
        self.0.get()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn msvcp140_ucrt_imports_are_served() {
        for name in ["_wgetcwd", "_lock_locales", "_unlock_locales", "_endthreadex", "ungetwc", "__strncnt", "_Getdays", "_Getmonths", "_Gettnames", "_Strftime", "_W_Getdays", "_W_Getmonths", "_W_Gettnames", "_Wcsftime"] {
            assert!(find(name).is_some(), "{name}");
        }
    }

    #[test]
    fn vcruntimes_memory_functions_are_there_for_a_title_without_one() {
        let v = vcruntime_exports();
        assert!(v.iter().any(|&(d, n, _)| d == "vcruntime140.dll" && n == "memcpy"));
        assert!(!v.iter().any(|&(_, n, _)| n == "__CxxFrameHandler4"));
        assert!(v.iter().any(|&(d, n, _)| d == "vcruntime140.dll" && n == "__std_type_info_destroy_list"));
    }

    /// The list is emptied (depth 0, the sequence kept) and its nodes freed.
    #[test]
    fn a_modules_type_names_are_freed_as_it_unloads() {
        #[repr(C, align(16))]
        struct Header([u64; 2]);
        // SAFETY: three `malloc`'d nodes linked as an SLIST, handed over whole.
        unsafe {
            let nodes: Vec<*mut usize> = (0..3).map(|_| ::libc::malloc(32).cast::<usize>()).collect();
            for i in 0..3 {
                nodes[i].write(nodes.get(i + 1).map_or(0, |&n| n as usize));
            }
            let mut header = Header([3 | 7 << 16, nodes[0] as u64]);
            __std_type_info_destroy_list(header.0.as_mut_ptr());
            assert_eq!(header.0, [7 << 16, 0]);
            // An empty list, and no list, are nothing to do.
            __std_type_info_destroy_list(header.0.as_mut_ptr());
            __std_type_info_destroy_list(std::ptr::null_mut());
        }
    }
}
