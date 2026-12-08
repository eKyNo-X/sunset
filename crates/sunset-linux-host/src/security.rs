//! Trust, random numbers, certificates and event tracing: `wintrust`,
//! `bcrypt`, `crypt32`, and the ETW half of `advapi32`.
//!
//! - `WinVerifyTrust` reports every file "not trusted"
//!   (`TRUST_E_SUBJECT_NOT_TRUSTED`): Authenticode cannot be checked here, and
//!   `sunset-gpu/src/streamline.rs` must not load NVIDIA Streamline's Windows
//!   DLLs natively on that answer. Closing a verification succeeds.
//! - `BCryptGenRandom` is `getrandom(2)`; the RNG algorithms open, others are
//!   not found.
//! - Certificate stores open empty: every search finds nothing
//!   (`CRYPT_E_NOT_FOUND`), so TLS through them fails as it does offline.
//!   `CryptStringToBinaryW` decodes base64 (with or without PEM headers) and
//!   hexadecimal.
//! - Event tracing has no listener: providers register, and every event is
//!   dropped (`EventWriteTransfer` succeeds, nothing is enabled).

use std::ffi::c_void;
use std::sync::Arc;

use windows_sys::Win32::Foundation::*;

use crate::{exports, fail, put, win32};

const TRUST_E_SUBJECT_NOT_TRUSTED: i32 = 0x800B_0004u32 as i32;
const WTD_STATEACTION_CLOSE: u32 = 2;
const STATUS_SUCCESS_: i32 = 0;
const STATUS_INVALID_PARAMETER_: i32 = 0xC000_000Du32 as i32;
const STATUS_NOT_FOUND_: i32 = 0xC000_0225u32 as i32;
const STATUS_INVALID_HANDLE_: i32 = 0xC000_0008u32 as i32;
const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 2;
const CRYPT_E_NOT_FOUND: u32 = 0x8009_2004;

/// Fills `buf` from the kernel's random source.
pub(crate) fn random(buf: &mut [u8]) -> bool {
    let mut done = 0;
    while done < buf.len() {
        // SAFETY: the rest of our buffer.
        let n = unsafe { libc::getrandom(buf[done..].as_mut_ptr().cast(), buf.len() - done, 0) };
        if n < 0 {
            if crate::errno() == libc::EINTR {
                continue;
            }
            return false;
        }
        done += n as usize;
    }
    true
}

/// `WINTRUST_DATA`'s first fields up to `dwStateAction` (its offset is fixed).
#[repr(C)]
struct TrustData {
    size: u32,
    policy: *mut c_void,
    sip: *mut c_void,
    ui: u32,
    revocation: u32,
    union_choice: u32,
    file: *mut c_void,
    state_action: u32,
}

win32! {
    fn WinVerifyTrust(_window: HWND, _action: *mut windows_sys::core::GUID, data: *mut c_void) -> i32 {
        if !data.is_null() {
            // SAFETY: the caller's WINTRUST_DATA.
            let action = unsafe { (*data.cast::<TrustData>()).state_action };
            if action == WTD_STATEACTION_CLOSE {
                return 0;
            }
        }
        TRUST_E_SUBJECT_NOT_TRUSTED
    }

    fn BCryptGenRandom(algorithm: *mut c_void, buffer: *mut u8, len: u32, flags: u32) -> i32 {
        if buffer.is_null() && len > 0 {
            return STATUS_INVALID_PARAMETER_;
        }
        if algorithm.is_null() && flags & BCRYPT_USE_SYSTEM_PREFERRED_RNG == 0 {
            return STATUS_INVALID_HANDLE_;
        }
        if len == 0 {
            return STATUS_SUCCESS_;
        }
        // SAFETY: the caller's buffer of `len` bytes.
        let buf = unsafe { std::slice::from_raw_parts_mut(buffer, len as usize) };
        if random(buf) { STATUS_SUCCESS_ } else { STATUS_INVALID_PARAMETER_ }
    }
}

/// An open algorithm provider (only the random number generators).
struct Algorithm;

pub(crate) extern "win64" fn BCryptOpenAlgorithmProvider(handle: *mut *mut c_void, id: *const u16, _implementation: *const u16, _flags: u32) -> i32 {
    if handle.is_null() {
        return STATUS_INVALID_PARAMETER_;
    }
    // SAFETY: the caller's algorithm name.
    let name = unsafe { crate::wide_string(id) }.unwrap_or_default();
    if !matches!(name.as_str(), "RNG" | "FIPS186DSARNG" | "DUALECRNG") {
        return STATUS_NOT_FOUND_;
    }
    let h = sunset_linux_core::insert(Arc::new(Algorithm), "bcrypt algorithm");
    // SAFETY: the caller's out pointer.
    unsafe { handle.write(h as *mut c_void) };
    STATUS_SUCCESS_
}

pub(crate) extern "win64" fn BCryptCloseAlgorithmProvider(handle: *mut c_void, _flags: u32) -> i32 {
    if sunset_linux_core::kind(handle as usize) != Some("bcrypt algorithm") {
        return STATUS_INVALID_HANDLE_;
    }
    sunset_linux_core::remove(handle as usize);
    STATUS_SUCCESS_
}

pub(crate) extern "win64" fn BCryptGenRandomW64(algorithm: *mut c_void, buffer: *mut u8, len: u32, flags: u32) -> i32 {
    // SAFETY: as BCryptGenRandom.
    unsafe { BCryptGenRandom(algorithm, buffer, len, flags) }
}

/// `SystemFunction036`, `RtlGenRandom`: the CRT's `rand_s` on Windows.
pub(crate) extern "win64" fn SystemFunction036(buffer: *mut u8, len: u32) -> u8 {
    if buffer.is_null() {
        return 0;
    }
    // SAFETY: the caller's buffer of `len` bytes.
    u8::from(random(unsafe { std::slice::from_raw_parts_mut(buffer, len as usize) }))
}

// Certificates: empty stores.

struct Store;

fn open_store() -> *mut c_void {
    sunset_linux_core::insert(Arc::new(Store), "certificate store") as *mut c_void
}

pub(crate) extern "win64" fn CertOpenStore(_provider: *const u8, _encoding: u32, _crypt: usize, _flags: u32, _para: *const c_void) -> *mut c_void {
    open_store()
}

pub(crate) extern "win64" fn CertOpenSystemStoreW(_provider: usize, _name: *const u16) -> *mut c_void {
    open_store()
}

pub(crate) extern "win64" fn CertOpenSystemStoreA(_provider: usize, _name: *const u8) -> *mut c_void {
    open_store()
}

pub(crate) extern "win64" fn CertCloseStore(store: *mut c_void, _flags: u32) -> i32 {
    if sunset_linux_core::kind(store as usize) == Some("certificate store") {
        sunset_linux_core::remove(store as usize);
    }
    1
}

pub(crate) extern "win64" fn CertFindCertificateInStore(_store: *mut c_void, _encoding: u32, _flags: u32, _kind: u32, _para: *const c_void, _previous: *const c_void) -> *const c_void {
    fail(CRYPT_E_NOT_FOUND, std::ptr::null())
}

pub(crate) extern "win64" fn CertEnumCertificatesInStore(_store: *mut c_void, _previous: *const c_void) -> *const c_void {
    fail(CRYPT_E_NOT_FOUND, std::ptr::null())
}

pub(crate) extern "win64" fn CertFindChainInStore(_store: *mut c_void, _encoding: u32, _flags: u32, _kind: u32, _para: *const c_void, _previous: *const c_void) -> *const c_void {
    fail(CRYPT_E_NOT_FOUND, std::ptr::null())
}

pub(crate) extern "win64" fn CertFreeCertificateChain(_chain: *const c_void) {}

pub(crate) extern "win64" fn CertFreeCertificateContext(_context: *const c_void) -> i32 {
    1
}

pub(crate) extern "win64" fn CertGetCertificateChain(
    _engine: *mut c_void,
    _context: *const c_void,
    _time: *const FILETIME,
    _store: *mut c_void,
    _para: *const c_void,
    _flags: u32,
    _reserved: *const c_void,
    chain: *mut *const c_void,
) -> i32 {
    // SAFETY: the caller's out pointer.
    unsafe { put(chain, std::ptr::null()) };
    fail(CRYPT_E_NOT_FOUND, 0)
}

const CRYPT_STRING_BASE64HEADER: u32 = 0;
const CRYPT_STRING_BASE64: u32 = 1;
const CRYPT_STRING_HEX: u32 = 4;
const CRYPT_STRING_BASE64REQUESTHEADER: u32 = 3;
const CRYPT_STRING_BASE64X509CRLHEADER: u32 = 9;
const CRYPT_STRING_ANY: u32 = 7;
const CRYPT_STRING_BASE64_ANY: u32 = 6;

/// Base64 to bytes, skipping white space; `None` for anything else.
pub(crate) fn base64(text: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0u32);
    for c in text.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => break,
            b' ' | b'\t' | b'\r' | b'\n' => continue,
            _ => return None,
        };
        acc = acc << 6 | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// The base64 body of a PEM block (`-----BEGIN X-----` .. `-----END X-----`).
fn pem_body(text: &str) -> Option<&str> {
    let start = text.find("-----BEGIN")?;
    let body = &text[start..];
    let body = &body[body.find('\n')? + 1..];
    Some(&body[..body.find("-----END")?])
}

pub(crate) extern "win64" fn CryptStringToBinaryW(text: *const u16, len: u32, flags: u32, out: *mut u8, size: *mut u32, skip: *mut u32, used: *mut u32) -> i32 {
    if text.is_null() || size.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    // SAFETY: the caller's string (NUL-terminated when `len` is 0).
    let units = unsafe { if len == 0 { crate::wide(text).unwrap_or_default() } else { std::slice::from_raw_parts(text, len as usize) } };
    let s = String::from_utf16_lossy(units);
    let decoded = match flags {
        CRYPT_STRING_BASE64HEADER | CRYPT_STRING_BASE64REQUESTHEADER | CRYPT_STRING_BASE64X509CRLHEADER => pem_body(&s).and_then(base64),
        CRYPT_STRING_BASE64 => base64(&s),
        CRYPT_STRING_BASE64_ANY | CRYPT_STRING_ANY => pem_body(&s).and_then(base64).or_else(|| base64(&s)),
        CRYPT_STRING_HEX => {
            let digits: Vec<u8> = s.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
            digits.len().is_multiple_of(2)
                .then(|| digits.chunks(2).map(|p| u8::from_str_radix(std::str::from_utf8(p).ok()?, 16).ok()).collect::<Option<Vec<u8>>>())
                .flatten()
        }
        _ => None,
    };
    let Some(bytes) = decoded else {
        return fail(ERROR_INVALID_DATA, 0);
    };
    // SAFETY: the caller's in-out size, buffer and out pointers.
    unsafe {
        let room = size.read();
        size.write(bytes.len() as u32);
        put(skip, 0);
        put(used, flags);
        if out.is_null() {
            return 1;
        }
        if (room as usize) < bytes.len() {
            return fail(ERROR_MORE_DATA, 0);
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), out, bytes.len());
    }
    1
}

// Event tracing: no listeners.

pub(crate) extern "win64" fn EventRegister(_provider: *const windows_sys::core::GUID, _callback: *const c_void, _context: *const c_void, handle: *mut u64) -> u32 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    // SAFETY: the caller's out pointer.
    unsafe { put(handle, NEXT.fetch_add(1, Ordering::Relaxed)) };
    ERROR_SUCCESS
}

pub(crate) extern "win64" fn EventUnregister(_handle: u64) -> u32 {
    ERROR_SUCCESS
}

pub(crate) extern "win64" fn EventSetInformation(_handle: u64, _class: i32, _info: *const c_void, _len: u32) -> u32 {
    ERROR_SUCCESS
}

pub(crate) extern "win64" fn EventWriteTransfer(_handle: u64, _descriptor: *const c_void, _activity: *const c_void, _related: *const c_void, _count: u32, _data: *const c_void) -> u32 {
    ERROR_SUCCESS
}

pub(crate) extern "win64" fn EventWrite(_handle: u64, _descriptor: *const c_void, _count: u32, _data: *const c_void) -> u32 {
    ERROR_SUCCESS
}

pub(crate) extern "win64" fn EventWriteString(_handle: u64, _level: u8, _keyword: u64, _text: *const u16) -> u32 {
    ERROR_SUCCESS
}

pub(crate) extern "win64" fn EventEnabled(_handle: u64, _descriptor: *const c_void) -> u8 {
    0
}

pub(crate) extern "win64" fn EventProviderEnabled(_handle: u64, _level: u8, _keyword: u64) -> u8 {
    0
}

pub(crate) extern "win64" fn EventActivityIdControl(_code: u32, id: *mut windows_sys::core::GUID) -> u32 {
    if !id.is_null() {
        // SAFETY: the caller's GUID.
        unsafe { id.write(std::mem::zeroed()) };
    }
    ERROR_SUCCESS
}

pub(crate) extern "win64" fn RegisterTraceGuidsW(
    _callback: *const c_void,
    _context: *const c_void,
    _control: *const windows_sys::core::GUID,
    _count: u32,
    _registrations: *mut c_void,
    _image: *const u16,
    _resource: *const u16,
    handle: *mut u64,
) -> u32 {
    // SAFETY: the caller's out pointer.
    unsafe { put(handle, 1) };
    ERROR_SUCCESS
}

pub(crate) extern "win64" fn UnregisterTraceGuids(_handle: u64) -> u32 {
    ERROR_SUCCESS
}

/// No session enables the provider: there is no logger.
pub(crate) extern "win64" fn GetTraceLoggerHandle(_buffer: *const c_void) -> u64 {
    fail(ERROR_INVALID_HANDLE, u64::MAX)
}

pub(crate) extern "win64" fn GetTraceEnableFlags(_logger: u64) -> u32 {
    0
}

pub(crate) extern "win64" fn GetTraceEnableLevel(_logger: u64) -> u8 {
    0
}

/// `TraceMessage` is variadic; with no logger nothing is read.
pub(crate) extern "win64" fn TraceMessage(_logger: u64, _flags: u32, _guid: *const c_void, _number: u16) -> u32 {
    ERROR_SUCCESS
}

pub(crate) fn exports(out: &mut Vec<crate::GuestExport>) {
    exports!(out, &["wintrust.dll"]; WinVerifyTrust::win64);
    exports!(out, &["bcrypt.dll", "bcryptprimitives.dll"]; BCryptGenRandom::win64, BCryptOpenAlgorithmProvider, BCryptCloseAlgorithmProvider);
    exports!(out, &["advapi32.dll", "cryptbase.dll"]; SystemFunction036);
    exports!(out, &["crypt32.dll"];
        CertOpenStore, CertOpenSystemStoreW, CertOpenSystemStoreA, CertCloseStore, CertFindCertificateInStore,
        CertEnumCertificatesInStore, CertFindChainInStore, CertFreeCertificateChain, CertFreeCertificateContext,
        CertGetCertificateChain, CryptStringToBinaryW,
    );
    exports!(out, &["advapi32.dll", "api-ms-win-eventing-*"];
        EventRegister, EventUnregister, EventSetInformation, EventWriteTransfer, EventWrite, EventWriteString,
        EventEnabled, EventProviderEnabled, EventActivityIdControl,
        RegisterTraceGuidsW, UnregisterTraceGuids, GetTraceLoggerHandle, GetTraceEnableFlags, GetTraceEnableLevel, TraceMessage,
    );
    let _ = BCryptGenRandomW64;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_trusted_and_closing_succeeds() {
        let mut data = TrustData {
            size: 0,
            policy: std::ptr::null_mut(),
            sip: std::ptr::null_mut(),
            ui: 0,
            revocation: 0,
            union_choice: 0,
            file: std::ptr::null_mut(),
            state_action: 1,
        };
        // SAFETY: our structure.
        unsafe {
            assert_eq!(WinVerifyTrust(std::ptr::null_mut(), std::ptr::null_mut(), (&raw mut data).cast()), TRUST_E_SUBJECT_NOT_TRUSTED);
            data.state_action = WTD_STATEACTION_CLOSE;
            assert_eq!(WinVerifyTrust(std::ptr::null_mut(), std::ptr::null_mut(), (&raw mut data).cast()), 0);
        }
    }

    #[test]
    fn random_bytes_come_from_the_system() {
        let mut a = [0u8; 32];
        let mut b = [0u8; 32];
        // SAFETY: our buffers.
        unsafe {
            assert_eq!(BCryptGenRandom(std::ptr::null_mut(), a.as_mut_ptr(), 32, BCRYPT_USE_SYSTEM_PREFERRED_RNG), 0);
            assert_eq!(BCryptGenRandom(std::ptr::null_mut(), b.as_mut_ptr(), 32, BCRYPT_USE_SYSTEM_PREFERRED_RNG), 0);
            assert_ne!(a, b);
            assert_eq!(BCryptGenRandom(std::ptr::null_mut(), a.as_mut_ptr(), 32, 0), STATUS_INVALID_HANDLE_);
        }
        let mut h = std::ptr::null_mut();
        let rng: Vec<u16> = "RNG\0".encode_utf16().collect();
        assert_eq!(BCryptOpenAlgorithmProvider(&mut h, rng.as_ptr(), std::ptr::null(), 0), 0);
        assert_eq!(BCryptCloseAlgorithmProvider(h, 0), 0);
    }

    #[test]
    fn base64_and_pem_decode() {
        assert_eq!(base64("aGVsbG8=").unwrap(), b"hello");
        let pem: Vec<u16> = "-----BEGIN CERTIFICATE-----\naGVs\nbG8=\n-----END CERTIFICATE-----\n\0".encode_utf16().collect();
        let mut size = 0u32;
        assert_eq!(CryptStringToBinaryW(pem.as_ptr(), 0, CRYPT_STRING_BASE64HEADER, std::ptr::null_mut(), &mut size, std::ptr::null_mut(), std::ptr::null_mut()), 1);
        assert_eq!(size, 5);
        let mut out = [0u8; 5];
        assert_eq!(CryptStringToBinaryW(pem.as_ptr(), 0, CRYPT_STRING_BASE64HEADER, out.as_mut_ptr(), &mut size, std::ptr::null_mut(), std::ptr::null_mut()), 1);
        assert_eq!(&out, b"hello");
    }
}
