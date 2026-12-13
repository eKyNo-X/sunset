//! Sunset Linux host (lot "hôte système"): the Win32 system surface on Linux that is
//! neither memory (`sunset-linux-mem`), threads, waits, time, exceptions and modules
//! (`sunset-linux-rt`), nor the GPU and the window (`sunset-linux-gfx`).
//!
//! Two callers, two ABIs, one implementation:
//! - Sunset's own calls go through `windows-sys`/`windows`, which declare the
//!   Win32 functions without a library on Linux; each one is defined here as
//!   `#[unsafe(no_mangle)] extern "system"` (System V on Linux) with the
//!   `windows-sys` 0.61.2 signature, and the linker binds the call to it.
//! - The title calls with the Windows x64 ABI. [`guest_exports`] lists its
//!   entry points, `extern "win64"`: a thin twin of each function above
//!   ([`win32!`] makes both), the C runtime (`ucrt`), and the kernel32 parts
//!   only the title asks for. The loader lot's resolver merges this list with
//!   the other lots'.
//!
//! What the lot owns, by module: `path` (Windows paths to Linux ones,
//! case-insensitive lookup cached per directory), `files` (handles: files,
//! pipes, overlapped I/O), `fs` (path calls: attributes, directories, find,
//! disks), `console`, `strings` and `locale`, `time` (calendar and time
//! zones; clocks are `sunset-linux-rt`'s), `system` (processors, memory, versions,
//! power), `process`, `registry`, `security` (trust, random, certificates,
//! event tracing), `com`, `wasapi` (the title's audio endpoint, a 48 kHz
//! output), `audio` (the SDL3 output `wasapi` and `xaudio2` share), `net`
//! (`ws2_32`, `winhttp`, `iphlpapi`, offline), `resource` (`FindResourceW`), `ntdll` (`NtWriteFile`,
//! `RtlNtStatusToDosError`), `ucrt` (the C runtime) and `imports` (the title's
//! import list, classified).
//!
//! Handles are `sunset_linux_core`'s: a file is an fd handle, a find or a query a
//! table object. A failure sets the thread's last error (`sunset_linux_core`) and
//! `errno` to the same Win32 code, so `std::io::Error::last_os_error()`, which
//! Sunset reads after a failed call as it does on Windows, sees that code.

#![allow(non_snake_case)]
#![allow(clippy::missing_safety_doc)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]
#![allow(clippy::too_many_arguments)]

use std::ffi::c_void;
use std::sync::LazyLock;

mod audio;
mod com;
mod console;
mod files;
mod fs;
mod host;
#[cfg(test)]
mod imports;
mod locale;
mod media;
mod net;
mod ntdll;
mod path;
mod process;
mod registry;
mod resource;
mod security;
mod strings;
mod sunset_more;
mod system;
mod time;
mod ucrt;
mod wasapi;
mod xaudio2;

pub use host::host_exports;
pub use path::resolve as resolve_path;
pub use process::ChildProcess;
pub use path::windows_to_unix;
pub use system::{CPU_SET_BASE, cpu_of_set, priority_class_nice};
pub use ucrt::set_command_line;

/// A title-facing entry point: the DLL pattern (lower case; a trailing `*`
/// matches a prefix), the export's name and the function's address.
pub(crate) type GuestExport = (&'static str, &'static str, usize);

/// Defines Win32 functions once and binds each twice: the `#[unsafe(no_mangle)]`
/// `extern "system"` symbol Sunset's `windows-sys` calls link to, and a module
/// of the same name holding `win64`, its Windows x64 twin for the title
/// (`CreateFileW::win64`, listed by [`exports!`] as `CreateFileW::win64`).
macro_rules! win32 {
    ($(
        $(#[$meta:meta])*
        fn $name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? $body:block
    )*) => {$(
        $(#[$meta])*
        #[unsafe(no_mangle)]
        pub unsafe extern "system" fn $name($($arg: $ty),*) $(-> $ret)? $body

        #[allow(non_snake_case, dead_code)]
        pub(crate) mod $name {
            #[allow(unused_imports)]
            use super::*;
            /// The Windows x64 entry point of the function of the same name.
            pub(crate) unsafe extern "win64" fn win64($($arg: $ty),*) $(-> $ret)? {
                // SAFETY: the title passes what the Win32 function takes.
                unsafe { super::$name($($arg),*) }
            }
        }
    )*};
}
pub(crate) use win32;

/// Pushes `(pattern, name, address)` for every pattern of `$patterns` and
/// every function named: `Name` is an `extern "win64"` function of that
/// name, `Name::win64` the twin [`win32!`] made.
macro_rules! exports {
    ($out:ident, $patterns:expr; $($name:ident $(:: $twin:ident)?),* $(,)?) => {
        for &pattern in $patterns {
            $( $out.push((pattern, stringify!($name), $name $(:: $twin)? as *const () as usize)); )*
        }
    };
}
pub(crate) use exports;

/// kernel32, its API sets and ntdll: names are unique across them.
pub(crate) const KERNEL: &[&str] = &["kernel32.dll", "kernelbase.dll", "api-ms-win-core-*", "ntdll.dll"];

/// The title-facing (`extern "win64"`) entry points this crate implements,
/// as `(dll pattern, name, address)`; a trailing `*` in the pattern matches a
/// prefix (API sets). The `sunset_linux` umbrella registers it with
/// `sunset_linux_core::exports` before `main`, where the loader lot's module system
/// looks names up.
///
/// `vcruntime140*.dll` is not listed: the title ships its own (with the C++
/// runtime); a title that ships none gets [`vcruntime_exports`].
pub fn guest_exports() -> sunset_linux_core::Exports {
    static ALL: LazyLock<Vec<GuestExport>> = LazyLock::new(|| {
        let mut out = Vec::new();
        files::exports(&mut out);
        fs::exports(&mut out);
        console::exports(&mut out);
        strings::exports(&mut out);
        locale::exports(&mut out);
        time::exports(&mut out);
        system::exports(&mut out);
        process::exports(&mut out);
        registry::exports(&mut out);
        ntdll::exports(&mut out);
        security::exports(&mut out);
        com::exports(&mut out);
        net::exports(&mut out);
        media::exports(&mut out);
        xaudio2::guest(&mut out);
        ucrt::guest(&mut out);
        // The title imports part of ws2_32 by ordinal (`WS2_32.dll!#57` is
        // gethostname): the same entry points under their fixed ordinals.
        let ordinals: Vec<GuestExport> = WS2_32_ORDINALS
            .iter()
            .filter_map(|&(ordinal, name)| {
                out.iter()
                    .find(|(dll, export, _)| dll.eq_ignore_ascii_case("ws2_32.dll") && *export == name)
                    .map(|&(dll, _, address)| (dll, ordinal, address))
            })
            .collect();
        out.extend(ordinals);
        out
    });
    &ALL
}

/// ws2_32's fixed export ordinals (the same in every Windows release since NT 4).
const WS2_32_ORDINALS: [(&str, &str); 37] = [
    ("#1", "accept"), ("#2", "bind"), ("#3", "closesocket"), ("#4", "connect"), ("#5", "getpeername"),
    ("#6", "getsockname"), ("#7", "getsockopt"), ("#8", "htonl"), ("#9", "htons"), ("#10", "ioctlsocket"),
    ("#11", "inet_addr"), ("#12", "inet_ntoa"), ("#13", "listen"), ("#14", "ntohl"), ("#15", "ntohs"),
    ("#16", "recv"), ("#17", "recvfrom"), ("#18", "select"), ("#19", "send"), ("#20", "sendto"),
    ("#21", "setsockopt"), ("#22", "shutdown"), ("#23", "socket"), ("#51", "gethostbyaddr"),
    ("#52", "gethostbyname"), ("#53", "getprotobyname"), ("#54", "getprotobynumber"), ("#55", "getservbyname"),
    ("#56", "getservbyport"), ("#57", "gethostname"), ("#111", "WSAGetLastError"), ("#112", "WSASetLastError"),
    ("#113", "WSACancelBlockingCall"), ("#114", "WSAIsBlocking"), ("#115", "WSAStartup"), ("#116", "WSACleanup"),
    ("#151", "__WSAFDIsSet"),
];

/// `vcruntime140.dll`'s memory and string functions, and
/// `__std_type_info_destroy_list`, served by the C runtime for a title that
/// ships no `vcruntime140.dll` of its own (the resolver asks for these only
/// then; the C++ exception functions are not among them).
pub fn vcruntime_exports() -> sunset_linux_core::Exports {
    static ALL: LazyLock<Vec<GuestExport>> = LazyLock::new(ucrt::vcruntime_exports);
    &ALL
}

// Errors.

/// Sets the thread's last error and `errno` to the Win32 `code`.
pub(crate) fn set_error(code: u32) {
    sunset_linux_core::set_last_error(code);
    // SAFETY: this thread's errno.
    unsafe { *libc::__errno_location() = code as i32 };
}

/// [`set_error`], then `value`: `return fail(ERROR_X, 0)`.
pub(crate) fn fail<T>(code: u32, value: T) -> T {
    set_error(code);
    value
}

/// The Win32 error for a Linux `errno`, as Windows reports the same failure.
pub(crate) fn win32_from_errno(errno: i32) -> u32 {
    use windows_sys::Win32::Foundation::*;
    match errno {
        0 => ERROR_SUCCESS,
        libc::ENOENT => ERROR_FILE_NOT_FOUND,
        libc::ENOTDIR => ERROR_PATH_NOT_FOUND,
        libc::EACCES | libc::EPERM | libc::EROFS | libc::EISDIR => ERROR_ACCESS_DENIED,
        libc::EEXIST => ERROR_ALREADY_EXISTS,
        libc::EBADF => ERROR_INVALID_HANDLE,
        libc::EMFILE | libc::ENFILE => ERROR_TOO_MANY_OPEN_FILES,
        libc::ENOMEM => ERROR_NOT_ENOUGH_MEMORY,
        libc::EINVAL => ERROR_INVALID_PARAMETER,
        libc::ENOSPC | libc::EDQUOT => ERROR_DISK_FULL,
        libc::ENOTEMPTY => ERROR_DIR_NOT_EMPTY,
        libc::EXDEV => ERROR_NOT_SAME_DEVICE,
        libc::ENAMETOOLONG => ERROR_FILENAME_EXCED_RANGE,
        libc::EPIPE => ERROR_NO_DATA,
        libc::EAGAIN => ERROR_NO_DATA,
        libc::ELOOP => ERROR_CANT_RESOLVE_FILENAME,
        libc::ETXTBSY | libc::EBUSY => ERROR_SHARING_VIOLATION,
        libc::ENOSYS | libc::EOPNOTSUPP => ERROR_NOT_SUPPORTED,
        libc::EIO => ERROR_GEN_FAILURE,
        libc::EFBIG => ERROR_FILE_TOO_LARGE,
        libc::ESPIPE => ERROR_SEEK,
        libc::ESRCH => ERROR_INVALID_HANDLE,
        _ => ERROR_GEN_FAILURE,
    }
}

/// The Win32 error for a failed `std::io` call.
pub(crate) fn win32_from_io(error: &std::io::Error) -> u32 {
    error.raw_os_error().map_or(windows_sys::Win32::Foundation::ERROR_GEN_FAILURE, win32_from_errno)
}

/// The current `errno`.
pub(crate) fn errno() -> i32 {
    std::io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

// Strings handed over by callers.

/// The units of a NUL-terminated wide string, `None` for a null pointer.
pub(crate) unsafe fn wide<'a>(p: *const u16) -> Option<&'a [u16]> {
    if p.is_null() {
        return None;
    }
    // SAFETY: the caller passes a NUL-terminated wide string.
    unsafe {
        let len = (0..).take_while(|&i| *p.add(i) != 0).count();
        Some(std::slice::from_raw_parts(p, len))
    }
}

/// The bytes of a NUL-terminated narrow string, `None` for a null pointer.
pub(crate) unsafe fn narrow<'a>(p: *const u8) -> Option<&'a [u8]> {
    if p.is_null() {
        return None;
    }
    // SAFETY: the caller passes a NUL-terminated string.
    Some(unsafe { std::ffi::CStr::from_ptr(p.cast()) }.to_bytes())
}

/// A wide NUL-terminated string as UTF-8 (lossy), `None` for a null pointer.
pub(crate) unsafe fn wide_string(p: *const u16) -> Option<String> {
    // SAFETY: as [`wide`].
    unsafe { wide(p) }.map(String::from_utf16_lossy)
}

/// Copies `units` and a NUL into `out` of `size` units, as the "W" calls that
/// return a length do: the length without the NUL if it fits, else the size
/// needed with the NUL (and nothing written).
pub(crate) unsafe fn copy_wide_out(units: &[u16], out: *mut u16, size: u32) -> u32 {
    let needed = units.len() as u32 + 1;
    if out.is_null() || size < needed {
        return needed;
    }
    // SAFETY: the caller's buffer holds `size` units.
    unsafe {
        std::ptr::copy_nonoverlapping(units.as_ptr(), out, units.len());
        out.add(units.len()).write(0);
    }
    units.len() as u32
}

/// As [`copy_wide_out`], for narrow strings.
pub(crate) unsafe fn copy_narrow_out(bytes: &[u8], out: *mut u8, size: u32) -> u32 {
    let needed = bytes.len() as u32 + 1;
    if out.is_null() || size < needed {
        return needed;
    }
    // SAFETY: the caller's buffer holds `size` bytes.
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len());
        out.add(bytes.len()).write(0);
    }
    bytes.len() as u32
}

/// Writes `value` through `out` when it is not null.
pub(crate) unsafe fn put<T>(out: *mut T, value: T) {
    if !out.is_null() {
        // SAFETY: the caller's out pointer, possibly unaligned (packed Win32 structures).
        unsafe { out.write_unaligned(value) };
    }
}

/// `HANDLE` as Sunset and the title hold it.
pub(crate) type Handle = *mut c_void;

/// `INVALID_HANDLE_VALUE`.
pub(crate) const INVALID: Handle = usize::MAX as Handle;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_is_seen_by_last_os_error() {
        set_error(windows_sys::Win32::Foundation::ERROR_IO_PENDING);
        assert_eq!(std::io::Error::last_os_error().raw_os_error(), Some(997));
        assert_eq!(sunset_linux_core::last_error(), 997);
    }

    #[test]
    fn every_export_is_unique_per_pattern() {
        let mut seen = std::collections::HashSet::new();
        for &(pattern, name, address) in guest_exports() {
            assert!(address != 0, "{pattern}!{name}");
            assert!(pattern == pattern.to_ascii_lowercase(), "{pattern}");
            assert!(seen.insert((pattern, name)), "listed twice: {pattern}!{name}");
        }
    }
}
