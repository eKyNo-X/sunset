//! Media Foundation, minimal: the six imports of the title's that
//! `sunset-hle`'s `media` module does not take (`imports.rs`): `MFStartup`,
//! `MFShutdown`, `MFCreateAttributes`, `MFCreateMediaType`,
//! `MFGetSystemTime` (`mfplat.dll`) and `MFCreateSourceReaderFromMediaSource`
//! (`mfreadwrite.dll`).
//!
//! What Sunset itself expects, from `sunset-hle/src/modules/media.rs`: the
//! host's Media Foundation behind its URL and path checks, reached through
//! `host_or_return!`, which answers `PROC_NOT_FOUND` when the host lacks a
//! function ("Windows N editions without the Media Feature Pack"), and a
//! source resolver that answers `MF_E_UNSUPPORTED_SCHEME` without one. Those
//! host functions are deliberately not in `host_exports` (`crate::host`), so
//! the title meets a PC without Media Foundation's codecs, which it is
//! written to survive: it plays its movies through Bink, not Media
//! Foundation.
//!
//! So: `MFStartup` and `MFShutdown` succeed (a title that checks them goes
//! on), `MFGetSystemTime` is a real clock (100 ns units, monotonic), and
//! every call that would make an object fails with `E_NOTIMPL` and a null
//! out pointer, the way a refused media pipeline reports, so the title takes
//! its path without that piece of media.

use std::ffi::c_void;

use crate::{exports, put};

const S_OK: i32 = 0;
const E_POINTER: i32 = 0x8000_4003u32 as i32;
const E_NOTIMPL: i32 = 0x8000_4001u32 as i32;
/// `MF_SDK_VERSION << 16 | MF_API_VERSION`, Windows 7 on: what `MF_VERSION` is.
const MF_VERSION_MIN: u32 = 0x0002_0070;

/// Says once that the title asked Media Foundation for something.
fn refused(call: &'static str) -> i32 {
    static SAID: std::sync::Mutex<Vec<&'static str>> = std::sync::Mutex::new(Vec::new());
    let mut said = SAID.lock().unwrap_or_else(|e| e.into_inner());
    if !said.contains(&call) {
        said.push(call);
        tracing::info!(call, "Media Foundation: refused with E_NOTIMPL (no Media Foundation here)");
    }
    E_NOTIMPL
}

pub(crate) extern "win64" fn MFStartup(version: u32, _flags: u32) -> i32 {
    if version < MF_VERSION_MIN {
        tracing::debug!(version = format_args!("{version:#x}"), "MFStartup with an old version");
    }
    S_OK
}

pub(crate) extern "win64" fn MFShutdown() -> i32 {
    S_OK
}

/// `MFTIME`: 100 ns units of a monotonic clock.
pub(crate) extern "win64" fn MFGetSystemTime() -> i64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a clock read into a local.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut ts) };
    ts.tv_sec * 10_000_000 + ts.tv_nsec / 100
}

pub(crate) extern "win64" fn MFCreateAttributes(out: *mut *mut c_void, _initial: u32) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the title's out pointer.
    unsafe { put(out, std::ptr::null_mut()) };
    refused("MFCreateAttributes")
}

pub(crate) extern "win64" fn MFCreateMediaType(out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the title's out pointer.
    unsafe { put(out, std::ptr::null_mut()) };
    refused("MFCreateMediaType")
}

pub(crate) extern "win64" fn MFCreateSourceReaderFromMediaSource(_source: *mut c_void, _attributes: *mut c_void, out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the title's out pointer.
    unsafe { put(out, std::ptr::null_mut()) };
    refused("MFCreateSourceReaderFromMediaSource")
}

pub(crate) fn exports(out: &mut Vec<crate::GuestExport>) {
    exports!(out, &["mfplat.dll"]; MFStartup, MFShutdown, MFGetSystemTime, MFCreateAttributes, MFCreateMediaType);
    exports!(out, &["mfreadwrite.dll"]; MFCreateSourceReaderFromMediaSource);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_succeeds_and_objects_are_refused() {
        assert_eq!(MFStartup(0x0002_0070, 0), S_OK);
        let mut out = std::ptr::dangling_mut::<c_void>();
        assert_eq!(MFCreateAttributes(&mut out, 4), E_NOTIMPL);
        assert!(out.is_null());
        out = std::ptr::dangling_mut();
        assert_eq!(MFCreateMediaType(&mut out), E_NOTIMPL);
        assert!(out.is_null());
        assert_eq!(MFCreateSourceReaderFromMediaSource(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()), E_POINTER);
        let (a, b) = (MFGetSystemTime(), MFGetSystemTime());
        assert!(a > 0 && b >= a);
        assert_eq!(MFShutdown(), S_OK);
    }
}
