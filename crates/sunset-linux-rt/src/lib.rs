//! Sunset Linux runtime (lot "chargeur et fils"): threads, synchronisation, time,
//! exceptions, the module system and the native execution of title code on
//! Linux, without Wine.
//!
//! Two faces for one implementation:
//! - Sunset calls Win32 through `windows-sys`/`windows`, whose declarations
//!   have no library on Linux; the functions here named exactly like them,
//!   `#[unsafe(no_mangle)] pub extern "system"`, resolve those calls at link
//!   time (SysV on Linux, as the declarations).
//! - The title calls with the Windows x64 ABI: [`guest_exports`] lists
//!   `extern "win64"` twins, which `sunset_linux_core::exports` hands to the module
//!   system for system DLL names (kernel32, ntdll, `api-ms-win-core-*`…).
//!
//! How title code runs natively (each module's doc has the details):
//! - every thread that runs title code has a TEB on GS ([`teb`]): glibc keeps
//!   its thread pointer in FS, nothing else in the process uses GS, so the
//!   base is set once per thread with `arch_prctl(ARCH_SET_GS)` (or
//!   `wrgsbase`) and never swapped, unlike the macOS port's two bases
//!   (`docs/native-host.md` of Native-Victory-macOS, "TEB and GS under
//!   Rosetta");
//! - threads started by std (`pthread_create`, interposed in [`thread`]) and
//!   by `CreateThread` get their TEB and the title images' thread notices
//!   before they run, as on Windows;
//! - faults become Windows exceptions ([`seh`]): the signal handler builds an
//!   `EXCEPTION_RECORD` and a `CONTEXT` on the faulting stack and sends the
//!   thread to the dispatcher (vectored handlers, then the title's frame
//!   handlers through its `.pdata`, then the unhandled filter);
//! - PE images are mapped here ([`module`]), and system DLL names are pseudo
//!   modules answered by `sunset_linux_core::exports`.
//!
//! Waitable objects live in the `sunset_linux_core` handle table.

// The Win32 functions keep their Win32 names, exported or not.
#![allow(non_snake_case)]

pub mod locks;
pub mod mem;
pub mod module;
pub mod pe;
pub mod pool;
pub mod seh;
pub mod sync;
pub mod sys;
pub mod teb;
pub mod thread;
pub mod time;

use std::sync::OnceLock;

/// DLL patterns of the functions kernel32 exports and kernelbase implements,
/// with the API sets that name them (`api-ms-win-core-synch-*` and so on).
pub(crate) const CORE: &[&str] = &["kernel32.dll", "kernelbase.dll", "api-ms-win-core-*"];
/// ntdll's own (`Rtl*`, `Nt*`), which kernel32 also forwards.
pub(crate) const NT: &[&str] = &["ntdll.dll", "kernel32.dll", "kernelbase.dll", "api-ms-win-core-*"];
/// The C++ and SEH support the compiler's code imports.
pub(crate) const VCRT: &[&str] = &["vcruntime140.dll", "vcruntime140_1.dll", "ucrtbase.dll", "msvcrt.dll"];

/// One title-facing entry point: the DLL patterns that export it, its name,
/// its `extern "win64"` address.
pub(crate) type Export = (&'static [&'static str], &'static str, usize);

/// A win64 twin of `$f`, a function of this crate with the same parameters:
/// the title's calling convention on the outside, a plain call inside.
macro_rules! win64 {
    ($f:path; fn($($a:ident: $t:ty),* $(,)?) $(-> $r:ty)?) => {{
        extern "win64" fn twin($($a: $t),*) $(-> $r)? {
            #[allow(unused_unsafe)]
            // SAFETY: the title's arguments, passed on as they came; `$f`
            // checks them as it does for Sunset's own calls.
            unsafe { $f($($a),*) }
        }
        twin as *const () as usize
    }};
}
pub(crate) use win64;

/// The title-facing (`extern "win64"`) entry points this crate implements,
/// as `(dll pattern, name, address)`; a trailing `*` in the pattern matches a
/// prefix (API sets). The `sunset_linux` umbrella registers this list with
/// `sunset_linux_core::exports` before `main`.
pub fn guest_exports() -> &'static [(&'static str, &'static str, usize)] {
    static LIST: OnceLock<Vec<(&'static str, &'static str, usize)>> = OnceLock::new();
    LIST.get_or_init(|| {
        let mut all: Vec<Export> = Vec::new();
        all.extend(time::exports());
        all.extend(sync::exports());
        all.extend(locks::exports());
        all.extend(teb::exports());
        all.extend(thread::exports());
        all.extend(module::exports());
        all.extend(pool::exports());
        all.extend(seh::exports());
        all.into_iter()
            .flat_map(|(dlls, name, address)| dlls.iter().map(move |dll| (*dll, name, address)))
            .collect()
    })
}

/// The System V entry points Sunset looks up by name (`sunset-hle`'s `host!`) among the
/// functions this crate defines: post-merge's `sunset_hle::modules::placement` stands in
/// front of the title's thread calls and asks kernel32 for the host's own. `CreateThread`
/// is the symbol itself: it runs a start routine that lies in a title image as win64,
/// which is what that module passes on. Registered by the `sunset_linux` umbrella as this
/// crate's `host` list (`sunset_linux_core::exports`).
pub fn host_exports() -> sunset_linux_core::Exports {
    static LIST: OnceLock<Vec<(&'static str, &'static str, usize)>> = OnceLock::new();
    LIST.get_or_init(|| {
        vec![
            ("kernel32.dll", "CreateThread", thread::CreateThread as *const () as usize),
            ("kernel32.dll", "GetCurrentThread", thread::GetCurrentThread as *const () as usize),
            ("kernel32.dll", "ResumeThread", thread::ResumeThread as *const () as usize),
            ("kernel32.dll", "SetThreadAffinityMask", thread::SetThreadAffinityMask as *const () as usize),
            ("kernel32.dll", "SetThreadGroupAffinity", thread::SetThreadGroupAffinity as *const () as usize),
            ("kernel32.dll", "GetThreadGroupAffinity", thread::GetThreadGroupAffinity as *const () as usize),
            ("kernel32.dll", "GetProcessAffinityMask", thread::GetProcessAffinityMask as *const () as usize),
        ]
    })
}

/// A NUL-terminated UTF-16 string, or `None` for a null pointer.
pub(crate) fn wide(p: *const u16) -> Option<String> {
    if p.is_null() {
        return None;
    }
    let mut len = 0;
    // SAFETY: the caller's NUL-terminated string.
    while unsafe { *p.add(len) } != 0 {
        len += 1;
    }
    // SAFETY: `len` units read above.
    Some(String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, len) }))
}

/// A NUL-terminated byte string (ANSI code page: UTF-8 here), or `None`.
pub(crate) fn narrow(p: *const u8) -> Option<String> {
    if p.is_null() {
        return None;
    }
    // SAFETY: the caller's NUL-terminated string.
    Some(unsafe { std::ffi::CStr::from_ptr(p.cast()) }.to_string_lossy().into_owned())
}

/// Installs what title code needs before it runs (the signal handlers),
/// once. Every entry that can lead to title code calls it.
pub fn init() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        seh::signal::install();
        thread::install();
    });
}

#[cfg(test)]
mod tests {
    #[test]
    fn every_guest_export_has_a_lowercase_pattern_and_an_address() {
        let all = super::guest_exports();
        assert!(all.len() > 100, "{}", all.len());
        for (dll, name, address) in all {
            assert_eq!(*dll, dll.to_ascii_lowercase(), "{name}");
            assert_ne!(*address, 0, "{name}");
        }
        let names: std::collections::HashSet<_> = all.iter().map(|(_, n, _)| *n).collect();
        for name in ["CreateThread", "WaitForSingleObject", "EnterCriticalSection", "TlsGetValue", "RaiseException"] {
            assert!(names.contains(name), "{name}");
        }
    }
}
