//! The registry, as on a clean install with nothing of Sunset's, the
//! title's or a driver's in it: every key and value is not found
//! (`ERROR_FILE_NOT_FOUND`), and writes are refused. Sunset's readers of
//! driver and Windows settings (`tdr.rs`, `residency.rs`, `specs.rs`,
//! `streamline.rs`, `theme.rs`) take the absence as "default"; the title's
//! device type key is answered by `sunset-hle`'s `xsystem` module before it
//! reaches here.

use std::ffi::c_void;

use windows_sys::Win32::Foundation::*;

use crate::{exports, win32};

/// The predefined keys (`HKEY_CLASSES_ROOT` .. `HKEY_CURRENT_USER_LOCAL_SETTINGS`).
fn predefined(key: isize) -> bool {
    (0x8000_0000..=0x8000_0007).contains(&(key as u32)) && (key as usize >> 32 == 0 || key as usize >> 32 == 0xFFFF_FFFF)
}

win32! {
    fn RegGetValueW(_key: isize, _sub: *const u16, _value: *const u16, _flags: u32, kind: *mut u32, _data: *mut c_void, size: *mut u32) -> u32 {
        // SAFETY: the caller's out pointers.
        unsafe {
            crate::put(kind, 0);
            crate::put(size, 0);
        }
        ERROR_FILE_NOT_FOUND
    }
}

pub(crate) extern "win64" fn RegOpenKeyExW(key: isize, _sub: *const u16, _options: u32, _access: u32, result: *mut isize) -> u32 {
    // SAFETY: the caller's out pointer.
    unsafe { crate::put(result, 0) };
    if !predefined(key) {
        return ERROR_INVALID_HANDLE;
    }
    ERROR_FILE_NOT_FOUND
}

pub(crate) extern "win64" fn RegOpenKeyExA(key: isize, _sub: *const u8, _options: u32, _access: u32, result: *mut isize) -> u32 {
    RegOpenKeyExW(key, std::ptr::null(), 0, 0, result)
}

pub(crate) extern "win64" fn RegOpenKeyW(key: isize, _sub: *const u16, result: *mut isize) -> u32 {
    RegOpenKeyExW(key, std::ptr::null(), 0, 0, result)
}

pub(crate) extern "win64" fn RegOpenKeyA(key: isize, _sub: *const u8, result: *mut isize) -> u32 {
    RegOpenKeyExW(key, std::ptr::null(), 0, 0, result)
}

pub(crate) extern "win64" fn RegQueryValueExW(key: isize, _name: *const u16, _reserved: *const u32, kind: *mut u32, _data: *mut u8, size: *mut u32) -> u32 {
    // SAFETY: the caller's out pointers.
    unsafe {
        crate::put(kind, 0);
        crate::put(size, 0);
    }
    if !predefined(key) {
        return ERROR_INVALID_HANDLE;
    }
    ERROR_FILE_NOT_FOUND
}

pub(crate) extern "win64" fn RegQueryValueExA(key: isize, _name: *const u8, reserved: *const u32, kind: *mut u32, data: *mut u8, size: *mut u32) -> u32 {
    RegQueryValueExW(key, std::ptr::null(), reserved, kind, data, size)
}

pub(crate) extern "win64" fn RegGetValueA(key: isize, _sub: *const u8, _value: *const u8, flags: u32, kind: *mut u32, data: *mut c_void, size: *mut u32) -> u32 {
    // SAFETY: as RegGetValueW.
    unsafe { RegGetValueW(key, std::ptr::null(), std::ptr::null(), flags, kind, data, size) }
}

pub(crate) extern "win64" fn RegEnumKeyExW(key: isize, _index: u32, _name: *mut u16, _len: *mut u32, _reserved: *const u32, _class: *mut u16, _class_len: *mut u32, _time: *mut FILETIME) -> u32 {
    if !predefined(key) {
        return ERROR_INVALID_HANDLE;
    }
    ERROR_NO_MORE_ITEMS
}

pub(crate) extern "win64" fn RegEnumValueW(key: isize, _index: u32, _name: *mut u16, _len: *mut u32, _reserved: *const u32, _kind: *mut u32, _data: *mut u8, _size: *mut u32) -> u32 {
    if !predefined(key) {
        return ERROR_INVALID_HANDLE;
    }
    ERROR_NO_MORE_ITEMS
}

/// Writes are refused: nothing here persists a key.
pub(crate) extern "win64" fn RegCreateKeyExW(
    _key: isize,
    _sub: *const u16,
    _reserved: u32,
    _class: *const u16,
    _options: u32,
    _access: u32,
    _security: *const c_void,
    result: *mut isize,
    disposition: *mut u32,
) -> u32 {
    // SAFETY: the caller's out pointers.
    unsafe {
        crate::put(result, 0);
        crate::put(disposition, 0);
    }
    ERROR_ACCESS_DENIED
}

pub(crate) extern "win64" fn RegSetValueExW(_key: isize, _name: *const u16, _reserved: u32, _kind: u32, _data: *const u8, _size: u32) -> u32 {
    ERROR_ACCESS_DENIED
}

pub(crate) extern "win64" fn RegDeleteValueW(_key: isize, _name: *const u16) -> u32 {
    ERROR_FILE_NOT_FOUND
}

pub(crate) extern "win64" fn RegCloseKey(key: isize) -> u32 {
    if predefined(key) { ERROR_SUCCESS } else { ERROR_INVALID_HANDLE }
}

pub(crate) fn exports(out: &mut Vec<crate::GuestExport>) {
    exports!(out, &["advapi32.dll", "kernelbase.dll", "api-ms-win-core-registry-*"];
        RegGetValueW::win64, RegOpenKeyExW, RegOpenKeyExA, RegOpenKeyW, RegOpenKeyA, RegQueryValueExW,
        RegQueryValueExA, RegGetValueA, RegEnumKeyExW, RegEnumValueW, RegCreateKeyExW, RegSetValueExW,
        RegDeleteValueW, RegCloseKey,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_clean_install_has_no_keys() {
        const HKEY_LOCAL_MACHINE: isize = 0x8000_0002u32 as i32 as isize;
        let mut key = 1isize;
        assert_eq!(RegOpenKeyExW(HKEY_LOCAL_MACHINE, std::ptr::null(), 0, 0, &mut key), ERROR_FILE_NOT_FOUND);
        assert_eq!(key, 0);
        // SAFETY: null strings and out pointers are accepted.
        assert_eq!(unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, std::ptr::null(), std::ptr::null(), 0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) }, ERROR_FILE_NOT_FOUND);
        assert_eq!(RegCloseKey(HKEY_LOCAL_MACHINE), ERROR_SUCCESS);
        assert_eq!(RegCloseKey(0x1234), ERROR_INVALID_HANDLE);
    }
}
