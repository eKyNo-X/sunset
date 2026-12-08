//! COM with one class, for the title only: apartments initialise and count,
//! task memory is `malloc`'s, GUIDs are random (version 4) and print as
//! Windows prints them.
//!
//! Sunset asks COM for the audio endpoints (`audio/output.rs`,
//! `audio/capture.rs`), the controller haptics (`gameinput/haptics.rs`) and
//! the shell (`icon.rs`): each takes a class that is not registered as "not
//! there" and goes on without it, as on a Windows that lacks it. So Sunset's
//! `CoCreateInstance` (System V, the `no_mangle` symbol its `windows` calls
//! link to) still makes nothing (`REGDB_E_CLASSNOTREG`).
//!
//! The title's is another entry, win64 ([`CoCreateInstance::title`], not a
//! [`win32!`] twin): it makes `CLSID_MMDeviceEnumerator` (`crate::wasapi`),
//! whose objects have win64 tables, and answers any other class as Sunset's
//! does. Without that class the title's audio had no output and its loading
//! screen waited for good (runs 17 to 21, `wasapi`'s notes). Handing Sunset
//! an object of the title's convention would crash it, as one convention's
//! table called with the other's crashed runs 4 to 9.

use std::cell::Cell;
use std::ffi::c_void;

use windows_sys::core::GUID;

use crate::{exports, put, win32};

const S_OK: i32 = 0;
const S_FALSE: i32 = 1;
const E_INVALIDARG: i32 = 0x8007_0057u32 as i32;
const E_POINTER: i32 = 0x8000_4003u32 as i32;
const E_NOINTERFACE: i32 = 0x8000_4002u32 as i32;
const REGDB_E_CLASSNOTREG: i32 = 0x8004_0154u32 as i32;
const CO_E_NOTINITIALIZED: i32 = 0x8004_01F0u32 as i32;
const CLASS_E_NOAGGREGATION: i32 = 0x8004_0110u32 as i32;

thread_local! {
    /// This thread's `CoInitialize` count.
    static INITIALISED: Cell<u32> = const { Cell::new(0) };
}

fn initialise() -> i32 {
    INITIALISED.with(|c| {
        let n = c.get();
        c.set(n + 1);
        if n == 0 { S_OK } else { S_FALSE }
    })
}

win32! {
    fn CoInitializeEx(_reserved: *const c_void, _model: u32) -> i32 {
        initialise()
    }

    fn CoUninitialize() {
        INITIALISED.with(|c| c.set(c.get().saturating_sub(1)));
    }

    fn CoTaskMemFree(memory: *const c_void) {
        // SAFETY: a block from CoTaskMemAlloc (malloc) or null.
        unsafe { libc::free(memory.cast_mut()) };
    }

    fn PropVariantClear(variant: *mut c_void) -> i32 {
        // SAFETY: the caller's PROPVARIANT (24 bytes: type, three reserved words, the value).
        unsafe { prop_variant_clear(variant) }
    }

    /// The shell (larp main's settings: a file dialog's start folder, a restart as Administrator):
    /// there is none. `E_NOTIMPL`; the caller's pointer is nulled.
    fn SHCreateItemFromParsingName(_path: *const u16, _context: *const c_void, _iid: *const c_void, out: *mut *mut c_void) -> i32 {
        if !out.is_null() {
            // SAFETY: the caller's out pointer.
            unsafe { out.write(std::ptr::null_mut()) };
        }
        0x8000_4001_u32 as i32
    }

    /// As above: nothing is started; 2 (`ERROR_FILE_NOT_FOUND`: a value of 32 or less is a failure).
    fn ShellExecuteW(_window: *const c_void, _verb: *const u16, _file: *const u16, _parameters: *const u16, _folder: *const u16, _show: i32) -> isize {
        2
    }
}

/// Sunset's `CoCreateInstance` (System V): no class is registered for it.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn CoCreateInstance(class: *const GUID, outer: *mut c_void, _context: u32, _iid: *const GUID, out: *mut *mut c_void) -> i32 {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's out pointer.
    unsafe { out.write(std::ptr::null_mut()) };
    if class.is_null() {
        return E_INVALIDARG;
    }
    if !outer.is_null() {
        return CLASS_E_NOAGGREGATION;
    }
    // SAFETY: the caller's class id.
    tracing::debug!(class = %guid_text(unsafe { &*class }), "CoCreateInstance: no class is registered");
    REGDB_E_CLASSNOTREG
}

#[allow(non_snake_case)]
pub(crate) mod CoCreateInstance {
    use super::*;

    /// The title's `CoCreateInstance` (win64): the audio device enumerator
    /// (`crate::wasapi`), and Sunset's answer for any other class.
    pub(crate) unsafe extern "win64" fn title(class: *const GUID, outer: *mut c_void, context: u32, iid: *const GUID, out: *mut *mut c_void) -> i32 {
        // SAFETY: the title's arguments, as CoCreateInstance takes them.
        unsafe {
            if crate::wasapi::serves(class) {
                return crate::wasapi::create(outer, iid, out);
            }
            super::CoCreateInstance(class, outer, context, iid, out)
        }
    }
}

/// Frees what a PROPVARIANT owns (the strings and blobs task memory holds)
/// and empties it.
unsafe fn prop_variant_clear(variant: *mut c_void) -> i32 {
    const VT_LPSTR: u16 = 30;
    const VT_LPWSTR: u16 = 31;
    const VT_BSTR: u16 = 8;
    const VT_CLSID: u16 = 72;
    const VT_BLOB: u16 = 65;
    if variant.is_null() {
        return S_OK;
    }
    // SAFETY: the caller's 24-byte PROPVARIANT.
    unsafe {
        let kind = variant.cast::<u16>().read_unaligned();
        let value = variant.cast::<u8>().add(8);
        match kind {
            VT_LPSTR | VT_LPWSTR | VT_CLSID => libc::free(value.cast::<*mut c_void>().read_unaligned()),
            // A BSTR's block starts 4 bytes before its text (the length).
            VT_BSTR => {
                let text = value.cast::<*mut u8>().read_unaligned();
                if !text.is_null() {
                    libc::free(text.sub(4).cast());
                }
            }
            VT_BLOB => libc::free(value.add(8).cast::<*mut c_void>().read_unaligned()),
            _ => {}
        }
        variant.cast::<u8>().write_bytes(0, 24);
    }
    S_OK
}

pub(crate) extern "win64" fn CoInitialize(_reserved: *const c_void) -> i32 {
    initialise()
}

pub(crate) extern "win64" fn OleInitialize(_reserved: *const c_void) -> i32 {
    initialise()
}

pub(crate) extern "win64" fn OleUninitialize() {
    // SAFETY: no arguments.
    unsafe { CoUninitialize() }
}

pub(crate) extern "win64" fn CoTaskMemAlloc(size: usize) -> *mut c_void {
    // SAFETY: a plain allocation.
    unsafe { libc::malloc(size.max(1)) }
}

pub(crate) extern "win64" fn CoTaskMemRealloc(memory: *mut c_void, size: usize) -> *mut c_void {
    // SAFETY: a block from CoTaskMemAlloc or null.
    unsafe { libc::realloc(memory, size.max(1)) }
}

pub(crate) fn random_guid() -> GUID {
    let mut b = [0u8; 16];
    crate::security::random(&mut b);
    b[7] = (b[7] & 0x0F) | 0x40;
    b[8] = (b[8] & 0x3F) | 0x80;
    GUID::from_u128(u128::from_be_bytes([b[3], b[2], b[1], b[0], b[5], b[4], b[7], b[6], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]]))
}

pub(crate) extern "win64" fn CoCreateGuid(out: *mut GUID) -> i32 {
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the caller's GUID.
    unsafe { put(out, random_guid()) };
    S_OK
}

/// A GUID as the 128-bit number `GUID::from_u128` takes.
#[cfg(test)]
fn guid_u128(g: &GUID) -> u128 {
    u128::from(g.data1) << 96 | u128::from(g.data2) << 80 | u128::from(g.data3) << 64 | u128::from(u64::from_be_bytes(g.data4))
}

/// `{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`, upper case.
pub(crate) fn guid_text(g: &GUID) -> String {
    format!(
        "{{{:08X}-{:04X}-{:04X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}}}",
        g.data1, g.data2, g.data3, g.data4[0], g.data4[1], g.data4[2], g.data4[3], g.data4[4], g.data4[5], g.data4[6], g.data4[7]
    )
}

pub(crate) extern "win64" fn StringFromGUID2(guid: *const GUID, out: *mut u16, size: i32) -> i32 {
    if guid.is_null() || out.is_null() {
        return 0;
    }
    // SAFETY: the caller's GUID.
    let units: Vec<u16> = guid_text(unsafe { &*guid }).encode_utf16().chain([0]).collect();
    if (size as usize) < units.len() {
        return 0;
    }
    // SAFETY: the caller's buffer of `size` units.
    unsafe { std::ptr::copy_nonoverlapping(units.as_ptr(), out, units.len()) };
    units.len() as i32
}

pub(crate) extern "win64" fn CoGetApartmentType(kind: *mut i32, qualifier: *mut i32) -> i32 {
    if kind.is_null() || qualifier.is_null() {
        return E_INVALIDARG;
    }
    let initialised = INITIALISED.with(Cell::get) > 0;
    // SAFETY: the caller's out pointers: the multithreaded apartment (1), implicitly when not initialised.
    unsafe {
        kind.write(1);
        qualifier.write(if initialised { 0 } else { 1 });
    }
    S_OK
}

pub(crate) extern "win64" fn CoIncrementMTAUsage(cookie: *mut *mut c_void) -> i32 {
    // SAFETY: the caller's out pointer.
    unsafe { put(cookie, std::ptr::dangling_mut()) };
    S_OK
}

pub(crate) extern "win64" fn CoDecrementMTAUsage(_cookie: *mut c_void) -> i32 {
    S_OK
}

pub(crate) extern "win64" fn CoGetObjectContext(_iid: *const GUID, out: *mut *mut c_void) -> i32 {
    // SAFETY: the caller's out pointer.
    unsafe { put(out, std::ptr::null_mut()) };
    if INITIALISED.with(Cell::get) == 0 { CO_E_NOTINITIALIZED } else { E_NOINTERFACE }
}

pub(crate) extern "win64" fn CoGetContextToken(token: *mut usize) -> i32 {
    // SAFETY: the caller's out pointer.
    unsafe { put(token, 0) };
    CO_E_NOTINITIALIZED
}

/// Server process references (COM servers count them; nothing serves here).
pub(crate) extern "win64" fn CoAddRefServerProcess() -> u32 {
    use std::sync::atomic::Ordering;
    SERVER_REFS.fetch_add(1, Ordering::AcqRel) + 1
}

pub(crate) extern "win64" fn CoReleaseServerProcess() -> u32 {
    use std::sync::atomic::Ordering;
    SERVER_REFS.fetch_sub(1, Ordering::AcqRel).saturating_sub(1)
}

static SERVER_REFS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

const E_NOTIMPL: i32 = 0x8000_4001u32 as i32;

/// No cross-apartment marshaling: nothing is registered to marshal with.
pub(crate) extern "win64" fn CoCreateFreeThreadedMarshaler(_outer: *mut c_void, out: *mut *mut c_void) -> i32 {
    // SAFETY: the caller's out pointer.
    unsafe { put(out, std::ptr::null_mut()) };
    E_NOTIMPL
}

pub(crate) extern "win64" fn CoMarshalInterThreadInterfaceInStream(_iid: *const GUID, _unknown: *mut c_void, out: *mut *mut c_void) -> i32 {
    // SAFETY: the caller's out pointer.
    unsafe { put(out, std::ptr::null_mut()) };
    E_NOTIMPL
}

pub(crate) extern "win64" fn CoGetInterfaceAndReleaseStream(_stream: *mut c_void, _iid: *const GUID, out: *mut *mut c_void) -> i32 {
    // SAFETY: the caller's out pointer.
    unsafe { put(out, std::ptr::null_mut()) };
    E_NOTIMPL
}

pub(crate) extern "win64" fn CLSIDFromString(text: *const u16, out: *mut GUID) -> i32 {
    // SAFETY: the caller's string.
    let Some(s) = (unsafe { crate::wide_string(text) }) else { return E_INVALIDARG };
    let hex: String = s.trim_matches(['{', '}']).chars().filter(|c| *c != '-').collect();
    if hex.len() != 32 {
        return 0x8004_01F3u32 as i32; // CO_E_CLASSSTRING
    }
    match u128::from_str_radix(&hex, 16) {
        Ok(v) => {
            // SAFETY: the caller's GUID.
            unsafe { put(out, GUID::from_u128(v)) };
            S_OK
        }
        Err(_) => 0x8004_01F3u32 as i32,
    }
}

pub(crate) fn exports(out: &mut Vec<crate::GuestExport>) {
    exports!(out, &["ole32.dll", "combase.dll", "api-ms-win-core-com-*"];
        CoInitializeEx::win64, CoUninitialize::win64, CoCreateInstance::title, CoTaskMemFree::win64,
        PropVariantClear::win64, CoInitialize, OleInitialize, OleUninitialize, CoTaskMemAlloc, CoTaskMemRealloc,
        CoCreateGuid, StringFromGUID2, CoGetApartmentType, CoIncrementMTAUsage, CoDecrementMTAUsage,
        CoGetObjectContext, CoGetContextToken, CLSIDFromString, CoAddRefServerProcess, CoReleaseServerProcess,
        CoCreateFreeThreadedMarshaler, CoMarshalInterThreadInterfaceInStream, CoGetInterfaceAndReleaseStream,
    );
    exports!(out, &["propsys.dll"]; PropVariantClear::win64);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apartments_count_and_no_class_is_registered() {
        // SAFETY: plain COM calls with local pointers.
        unsafe {
            assert_eq!(CoInitializeEx(std::ptr::null(), 0), S_OK);
            assert_eq!(CoInitializeEx(std::ptr::null(), 0), S_FALSE);
            CoUninitialize();
            CoUninitialize();
            let class = GUID::from_u128(0xBCDE0395_E52F_467C_8E3D_C4579291692E);
            let mut out = std::ptr::dangling_mut::<c_void>();
            assert_eq!(CoCreateInstance(&class, std::ptr::null_mut(), 1, &class, &mut out), REGDB_E_CLASSNOTREG);
            assert!(out.is_null());
        }
    }

    /// Sunset's own `CoCreateInstance` (System V, as its `windows` calls
    /// link to it) still finds no audio device enumerator, while the title's
    /// entry (win64, the one the guest list gives) makes one, and answers any
    /// other class as Sunset's does.
    #[test]
    fn only_the_title_s_entry_makes_the_device_enumerator() {
        let enumerator = GUID::from_u128(0xBCDE0395_E52F_467C_8E3D_C4579291692E);
        let iid = GUID::from_u128(0xA95664D2_9614_4F35_A746_DE8DB63617E6);
        let mut out = std::ptr::dangling_mut::<c_void>();
        let sysv: unsafe extern "system" fn(*const GUID, *mut c_void, u32, *const GUID, *mut *mut c_void) -> i32 = CoCreateInstance;
        // SAFETY: Sunset's entry, called as Sunset calls it, with local pointers.
        assert_eq!(unsafe { sysv(&enumerator, std::ptr::null_mut(), 0x17, &iid, &mut out) }, REGDB_E_CLASSNOTREG);
        assert!(out.is_null());

        let mut listed = Vec::new();
        exports(&mut listed);
        let title = listed.iter().find(|e| e.0 == "api-ms-win-core-com-*" && e.1 == "CoCreateInstance").unwrap().2;
        assert_eq!(title, CoCreateInstance::title as *const () as usize);
        assert_ne!(title, sysv as *const () as usize);
        for dll in ["ole32.dll", "combase.dll"] {
            assert!(listed.iter().any(|e| e.0 == dll && e.1 == "CoCreateInstance" && e.2 == title), "{dll}");
        }
        // SAFETY: the guest entry is the win64 function above.
        let title: unsafe extern "win64" fn(*const GUID, *mut c_void, u32, *const GUID, *mut *mut c_void) -> i32 = unsafe { std::mem::transmute(title) };
        // SAFETY: as the title calls it, with local pointers.
        unsafe {
            assert_eq!(title(&enumerator, std::ptr::null_mut(), 0x17, &iid, &mut out), S_OK);
            assert!(!out.is_null());
            // Release, slot 2 of its win64 table: the last reference.
            let release: unsafe extern "win64" fn(*mut c_void) -> u32 = std::mem::transmute(*(*(out as *const *const usize)).add(2));
            assert_eq!(release(out), 0);
            let other = GUID::from_u128(0xCAFE0000_0000_4000_8000_000000000001);
            assert_eq!(title(&other, std::ptr::null_mut(), 0x17, &iid, &mut out), REGDB_E_CLASSNOTREG);
            assert!(out.is_null());
            let outer = std::ptr::dangling_mut::<c_void>();
            assert_eq!(title(&enumerator, outer, 0x17, &iid, &mut out), CLASS_E_NOAGGREGATION);
            assert!(out.is_null());
        }
    }

    #[test]
    fn guids_are_random_version_4_and_print_as_windows_does() {
        let (a, b) = (random_guid(), random_guid());
        assert_ne!(guid_u128(&a), guid_u128(&b));
        assert_eq!(a.data3 >> 12, 4);
        let g = GUID::from_u128(0x6B29FC40_CA47_1067_B31D_00DD010662DA);
        let mut out = [0u16; 39];
        assert_eq!(StringFromGUID2(&g, out.as_mut_ptr(), 39), 39);
        assert_eq!(String::from_utf16_lossy(&out[..38]), "{6B29FC40-CA47-1067-B31D-00DD010662DA}");
        let mut back = GUID::from_u128(0);
        assert_eq!(CLSIDFromString(out.as_ptr(), &mut back), S_OK);
        assert_eq!(guid_u128(&back), guid_u128(&g));
    }

    #[test]
    fn prop_variants_free_their_strings() {
        let mut v = [0u8; 24];
        // SAFETY: a VT_LPWSTR PROPVARIANT owning a malloc'd string.
        unsafe {
            let s = libc::malloc(8);
            v[0] = 31;
            v.as_mut_ptr().add(8).cast::<*mut c_void>().write_unaligned(s);
            assert_eq!(PropVariantClear(v.as_mut_ptr().cast()), S_OK);
        }
        assert_eq!(v, [0u8; 24]);
    }
}
