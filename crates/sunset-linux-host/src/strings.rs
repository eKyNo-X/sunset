//! Strings: code page conversions, comparisons, case mapping, character
//! types (`api-ms-win-core-string-*`, the `lstr*` calls).
//!
//! The ANSI code page is UTF-8 (`GetACP` is 65001, as for a title whose
//! manifest asks for UTF-8, and as Linux file names are): `CP_ACP`,
//! `CP_OEMCP` and `CP_THREAD_ACP` convert as `CP_UTF8`. Windows-1252,
//! Latin-1 (28591) and US-ASCII (20127) convert with their own tables.
//! A conversion that does not fit fails with `ERROR_INSUFFICIENT_BUFFER`,
//! a size of 0 asks for the size needed, a length of -1 includes the NUL,
//! and `MB_ERR_INVALID_CHARS` / `WC_ERR_INVALID_CHARS` refuse what cannot
//! be converted with `ERROR_NO_UNICODE_TRANSLATION`; without them a bad
//! sequence becomes U+FFFD, an unmappable character the default `?`.
//!
//! Comparisons are Windows' default kind, approximately: characters
//! compared folded first, then lower case before upper case when they tie
//! (`NORM_IGNORECASE` stops there), so "apple" < "Banana" < "banana2", where
//! code unit order would put "Banana" first. shortcut: no linguistic
//! weights beyond that (accents compare by code point, hyphens are not
//! ignored); `CompareStringOrdinal` is exact code unit order. Sort keys
//! (`LCMAP_SORTKEY`) order as `CompareStringEx` does.

use std::cmp::Ordering;
use std::ffi::c_void;

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Globalization::*;

use crate::path::fold_char;
use crate::{KERNEL, exports, fail, put, win32};

/// `n` units at `p`, or up to the NUL if `n` is negative.
pub(crate) unsafe fn units<'a, T: Copy + Default + PartialEq>(p: *const T, n: i32) -> &'a [T] {
    // SAFETY: the caller's string of `n` units, or NUL-terminated.
    unsafe {
        let len = if n < 0 { (0..).take_while(|&i| *p.add(i) != T::default()).count() } else { n as usize };
        std::slice::from_raw_parts(p, len)
    }
}

/// Copies `text` out as the conversion calls do: the count needed when
/// `size` is 0, else the count written, or 0 with `ERROR_INSUFFICIENT_BUFFER`.
pub(crate) fn copy_out<T: Copy>(text: &[T], out: *mut T, size: i32) -> i32 {
    if size < 0 {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    if size == 0 {
        return text.len() as i32;
    }
    if out.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    if text.len() > size as usize {
        return fail(ERROR_INSUFFICIENT_BUFFER, 0);
    }
    // SAFETY: the caller's buffer of `size` elements.
    unsafe { std::ptr::copy_nonoverlapping(text.as_ptr(), out, text.len()) };
    text.len() as i32
}

/// Windows-1252's 0x80..0x9F (0 where it has no character).
const CP1252_HIGH: [u16; 32] = [
    0x20AC, 0, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021, 0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0, 0x017D, 0, 0, 0x2018, 0x2019,
    0x201C, 0x201D, 0x2022, 0x2013, 0x2014, 0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0, 0x017E, 0x0178,
];

/// The code page a conversion uses: UTF-8 for the ANSI, OEM and thread ones.
fn effective(code_page: u32) -> u32 {
    match code_page {
        CP_ACP | CP_OEMCP | CP_THREAD_ACP | CP_MACCP => CP_UTF8,
        other => other,
    }
}

fn known(code_page: u32) -> bool {
    matches!(effective(code_page), CP_UTF8 | 1252 | 28591 | 20127 | 437 | 850 | 65000)
}

/// Decodes bytes of `code_page` to UTF-16; `None` for a bad sequence when `strict`.
pub(crate) fn decode(code_page: u32, bytes: &[u8], strict: bool) -> Option<Vec<u16>> {
    match effective(code_page) {
        1252 => Some(bytes.iter().map(|&b| if (0x80..0xA0).contains(&b) { match CP1252_HIGH[usize::from(b - 0x80)] { 0 => u16::from(b), c => c } } else { u16::from(b) }).collect()),
        28591 | 437 | 850 => Some(bytes.iter().map(|&b| u16::from(b)).collect()),
        20127 => Some(bytes.iter().map(|&b| if b < 0x80 { u16::from(b) } else { u16::from(b & 0x7F) }).collect()),
        _ => {
            if strict {
                std::str::from_utf8(bytes).ok().map(|s| s.encode_utf16().collect())
            } else {
                Some(String::from_utf8_lossy(bytes).encode_utf16().collect())
            }
        }
    }
}

/// Encodes UTF-16 to `code_page`: the bytes and whether a default stood in;
/// `None` for an unpaired surrogate when `strict`.
pub(crate) fn encode(code_page: u32, units: &[u16], strict: bool, default: u8) -> Option<(Vec<u8>, bool)> {
    match effective(code_page) {
        cp @ (1252 | 28591 | 20127 | 437 | 850) => {
            let mut used = false;
            let mut out = Vec::with_capacity(units.len());
            for c in char::decode_utf16(units.iter().copied()) {
                let c = c.map_or(0xFFFD, u32::from);
                let b = match cp {
                    1252 => {
                        if c < 0x80 || (0xA0..0x100).contains(&c) {
                            Some(c as u8)
                        } else {
                            CP1252_HIGH.iter().position(|&h| h != 0 && u32::from(h) == c).map(|i| 0x80 + i as u8)
                        }
                    }
                    20127 => (c < 0x80).then_some(c as u8),
                    _ => (c < 0x100).then_some(c as u8),
                };
                out.push(b.unwrap_or_else(|| {
                    used = true;
                    default
                }));
            }
            Some((out, used))
        }
        _ => {
            if strict {
                String::from_utf16(units).ok().map(|s| (s.into_bytes(), false))
            } else {
                Some((String::from_utf16_lossy(units).into_bytes(), false))
            }
        }
    }
}

win32! {
    fn MultiByteToWideChar(code_page: u32, flags: u32, src: *const u8, src_len: i32, out: *mut u16, size: i32) -> i32 {
        if src.is_null() || src_len == 0 || (size > 0 && out.is_null()) {
            return fail(ERROR_INVALID_PARAMETER, 0);
        }
        if !known(code_page) {
            return fail(ERROR_INVALID_PARAMETER, 0);
        }
        // SAFETY: the caller's string.
        let bytes = unsafe { units(src, src_len) };
        let Some(mut text) = decode(code_page, bytes, flags & MB_ERR_INVALID_CHARS != 0) else {
            return fail(ERROR_NO_UNICODE_TRANSLATION, 0);
        };
        if src_len < 0 {
            text.push(0);
        }
        copy_out(&text, out, size)
    }

    fn WideCharToMultiByte(
        code_page: u32,
        flags: u32,
        src: *const u16,
        src_len: i32,
        out: *mut u8,
        size: i32,
        default: *const u8,
        used_default: *mut i32,
    ) -> i32 {
        if src.is_null() || src_len == 0 || (size > 0 && out.is_null()) {
            return fail(ERROR_INVALID_PARAMETER, 0);
        }
        if !known(code_page) {
            return fail(ERROR_INVALID_PARAMETER, 0);
        }
        // SAFETY: the caller's string and default character.
        let (text, default) = unsafe { (units(src, src_len), if default.is_null() { b'?' } else { default.read() }) };
        let Some((mut bytes, used)) = encode(code_page, text, flags & WC_ERR_INVALID_CHARS != 0, default) else {
            return fail(ERROR_NO_UNICODE_TRANSLATION, 0);
        };
        // SAFETY: the caller's out pointer.
        unsafe { put(used_default, i32::from(used)) };
        if src_len < 0 {
            bytes.push(0);
        }
        copy_out(&bytes, out, size)
    }
}

/// Windows' default comparison, approximately (see the module's notes).
pub(crate) fn compare(a: &[u16], b: &[u16], ignore_case: bool) -> Ordering {
    let chars = |s: &[u16]| -> Vec<char> { char::decode_utf16(s.iter().copied()).map(|c| c.unwrap_or('\u{FFFD}')).collect() };
    let (a, b) = (chars(a), chars(b));
    let fold = |c: &char| fold_char(*c);
    let primary = a.iter().map(fold).cmp(b.iter().map(fold));
    if primary != Ordering::Equal || ignore_case {
        return primary;
    }
    // Lower case sorts before upper case.
    let case = |c: &char| u8::from(c.is_uppercase());
    a.iter().map(case).cmp(b.iter().map(case))
}

fn result(o: Ordering) -> i32 {
    match o {
        Ordering::Less => CSTR_LESS_THAN,
        Ordering::Equal => CSTR_EQUAL,
        Ordering::Greater => CSTR_GREATER_THAN,
    }
}

pub(crate) extern "win64" fn CompareStringEx(
    _locale: *const u16,
    flags: u32,
    a: *const u16,
    a_len: i32,
    b: *const u16,
    b_len: i32,
    _version: *const c_void,
    _reserved: *const c_void,
    _param: isize,
) -> i32 {
    if a.is_null() || b.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    // SAFETY: the caller's strings.
    let (a, b) = unsafe { (units(a, a_len), units(b, b_len)) };
    result(compare(a, b, flags & (NORM_IGNORECASE | LINGUISTIC_IGNORECASE) != 0))
}

pub(crate) extern "win64" fn CompareStringW(_lcid: u32, flags: u32, a: *const u16, a_len: i32, b: *const u16, b_len: i32) -> i32 {
    CompareStringEx(std::ptr::null(), flags, a, a_len, b, b_len, std::ptr::null(), std::ptr::null(), 0)
}

pub(crate) extern "win64" fn CompareStringOrdinal(a: *const u16, a_len: i32, b: *const u16, b_len: i32, ignore_case: i32) -> i32 {
    if a.is_null() || b.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    // SAFETY: the caller's strings.
    let (a, b) = unsafe { (units(a, a_len), units(b, b_len)) };
    let up = |u: u16| if ignore_case != 0 { char::from_u32(u32::from(u)).map_or(u, |c| fold_char(c) as u32 as u16) } else { u };
    result(a.iter().map(|&u| up(u)).cmp(b.iter().map(|&u| up(u))))
}

pub(crate) extern "win64" fn lstrcmpW(a: *const u16, b: *const u16) -> i32 {
    // SAFETY: the caller's NUL-terminated strings (null is the empty string).
    let (a, b) = unsafe { (if a.is_null() { &[][..] } else { units(a, -1) }, if b.is_null() { &[][..] } else { units(b, -1) }) };
    compare(a, b, false) as i32
}

pub(crate) extern "win64" fn lstrcmpiW(a: *const u16, b: *const u16) -> i32 {
    // SAFETY: as above.
    let (a, b) = unsafe { (if a.is_null() { &[][..] } else { units(a, -1) }, if b.is_null() { &[][..] } else { units(b, -1) }) };
    compare(a, b, true) as i32
}

pub(crate) extern "win64" fn lstrcmpA(a: *const u8, b: *const u8) -> i32 {
    // SAFETY: as above.
    let (a, b) = unsafe { (if a.is_null() { &[][..] } else { units(a, -1) }, if b.is_null() { &[][..] } else { units(b, -1) }) };
    let w = |s: &[u8]| decode(CP_UTF8, s, false).unwrap_or_default();
    compare(&w(a), &w(b), false) as i32
}

pub(crate) extern "win64" fn lstrcmpiA(a: *const u8, b: *const u8) -> i32 {
    // SAFETY: as above.
    let (a, b) = unsafe { (if a.is_null() { &[][..] } else { units(a, -1) }, if b.is_null() { &[][..] } else { units(b, -1) }) };
    let w = |s: &[u8]| decode(CP_UTF8, s, false).unwrap_or_default();
    compare(&w(a), &w(b), true) as i32
}

pub(crate) extern "win64" fn lstrlenW(s: *const u16) -> i32 {
    // SAFETY: the caller's NUL-terminated string.
    if s.is_null() { 0 } else { unsafe { units(s, -1) }.len() as i32 }
}

pub(crate) extern "win64" fn lstrlenA(s: *const u8) -> i32 {
    // SAFETY: as above.
    if s.is_null() { 0 } else { unsafe { units(s, -1) }.len() as i32 }
}

/// `CT_CTYPE1` bits of a character.
pub(crate) fn ctype1(c: char) -> u16 {
    let mut t = 0u16;
    if c.is_uppercase() {
        t |= C1_UPPER as u16;
    }
    if c.is_lowercase() {
        t |= C1_LOWER as u16;
    }
    if c.is_ascii_digit() {
        t |= C1_DIGIT as u16;
    }
    if c.is_whitespace() {
        t |= C1_SPACE as u16;
    }
    if c.is_ascii_punctuation() || (!c.is_ascii() && !c.is_alphanumeric() && !c.is_whitespace() && !c.is_control()) {
        t |= C1_PUNCT as u16;
    }
    if c.is_control() {
        t |= C1_CNTRL as u16;
    }
    if c == ' ' || c == '\t' || c == '\u{A0}' || c == '\u{3000}' {
        t |= C1_BLANK as u16;
    }
    if c.is_ascii_hexdigit() {
        t |= C1_XDIGIT as u16;
    }
    if c.is_alphabetic() {
        t |= C1_ALPHA as u16;
    }
    if c != '\u{FFFF}' {
        t |= C1_DEFINED as u16;
    }
    t
}

fn ctype2(c: char) -> u16 {
    if c.is_ascii_digit() {
        C2_EUROPENUMBER as u16
    } else if c.is_whitespace() {
        C2_WHITESPACE as u16
    } else if c.is_alphabetic() {
        C2_LEFTTORIGHT as u16
    } else if c.is_control() {
        C2_NOTAPPLICABLE as u16
    } else {
        C2_OTHERNEUTRAL as u16
    }
}

fn ctype3(c: char, unit: u16) -> u16 {
    let mut t = 0u16;
    if c.is_alphabetic() {
        t |= C3_ALPHA as u16;
    }
    if !c.is_alphanumeric() && !c.is_whitespace() && !c.is_control() {
        t |= C3_SYMBOL as u16;
    }
    match unit {
        0xD800..=0xDBFF => t |= C3_HIGHSURROGATE as u16,
        0xDC00..=0xDFFF => t |= C3_LOWSURROGATE as u16,
        0x3041..=0x309F => t |= C3_HIRAGANA as u16,
        0x30A0..=0x30FF => t |= C3_KATAKANA as u16,
        0x4E00..=0x9FFF => t |= C3_IDEOGRAPH as u16,
        _ => {}
    }
    t
}

pub(crate) extern "win64" fn GetStringTypeW(kind: u32, src: *const u16, len: i32, out: *mut u16) -> i32 {
    if src.is_null() || out.is_null() || len == 0 {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    // SAFETY: the caller's string.
    let text = unsafe { units(src, len) };
    for (i, &unit) in text.iter().enumerate() {
        let c = char::from_u32(u32::from(unit)).unwrap_or('\u{FFFD}');
        let t = match kind {
            CT_CTYPE1 => ctype1(c),
            CT_CTYPE2 => ctype2(c),
            CT_CTYPE3 => ctype3(c, unit),
            _ => return fail(ERROR_INVALID_FLAGS, 0),
        };
        // SAFETY: the caller's array, one word per unit.
        unsafe { out.add(i).write(t) };
    }
    1
}

pub(crate) extern "win64" fn GetStringTypeExW(_locale: u32, kind: u32, src: *const u16, len: i32, out: *mut u16) -> i32 {
    GetStringTypeW(kind, src, len, out)
}

pub(crate) extern "win64" fn GetStringTypeA(_locale: u32, kind: u32, src: *const u8, len: i32, out: *mut u16) -> i32 {
    if src.is_null() || out.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    // SAFETY: the caller's string; ANSI bytes typed one word each.
    let bytes = unsafe { units(src, len) };
    let wide: Vec<u16> = bytes.iter().map(|&b| u16::from(b)).collect();
    GetStringTypeW(kind, wide.as_ptr(), wide.len() as i32, out)
}

pub(crate) extern "win64" fn GetCPInfo(code_page: u32, info: *mut CPINFO) -> i32 {
    if info.is_null() || !known(code_page) {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    let data = CPINFO { MaxCharSize: if effective(code_page) == CP_UTF8 { 4 } else { 1 }, DefaultChar: [b'?', 0], LeadByte: [0; 12] };
    // SAFETY: the caller's structure.
    unsafe { put(info, data) };
    1
}

pub(crate) extern "win64" fn GetCPInfoExW(code_page: u32, _flags: u32, info: *mut CPINFOEXW) -> i32 {
    if info.is_null() || !known(code_page) {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    let cp = effective(code_page);
    // SAFETY: a zeroed structure, written whole.
    let mut data: CPINFOEXW = unsafe { std::mem::zeroed() };
    data.MaxCharSize = if cp == CP_UTF8 { 4 } else { 1 };
    data.DefaultChar = [b'?', 0];
    data.UnicodeDefaultChar = u16::from(b'?');
    data.CodePage = cp;
    let name: Vec<u16> = format!("{cp}").encode_utf16().collect();
    data.CodePageName[..name.len()].copy_from_slice(&name);
    // SAFETY: the caller's structure.
    unsafe { put(info, data) };
    1
}

win32! {
    fn GetACP() -> u32 {
        CP_UTF8
    }
}

pub(crate) extern "win64" fn GetOEMCP() -> u32 {
    CP_UTF8
}

pub(crate) extern "win64" fn IsValidCodePage(code_page: u32) -> i32 {
    i32::from(code_page != CP_ACP && code_page != CP_OEMCP && known(code_page))
}

pub(crate) extern "win64" fn IsDBCSLeadByte(_b: u8) -> i32 {
    0
}

pub(crate) extern "win64" fn IsDBCSLeadByteEx(_code_page: u32, _b: u8) -> i32 {
    0
}

/// A sort key that orders as [`compare`]: the folded characters, then the
/// case of each (lower first), as big-endian bytes.
fn sort_key(text: &[u16], ignore_case: bool) -> Vec<u8> {
    let chars: Vec<char> = char::decode_utf16(text.iter().copied()).map(|c| c.unwrap_or('\u{FFFD}')).collect();
    let mut key = Vec::with_capacity(chars.len() * 5 + 4);
    for c in &chars {
        // Three bytes a character; the first is 2 or more, so a string that
        // ends (separator 1) sorts before a longer one it starts.
        let w = fold_char(*c) as u32;
        key.extend_from_slice(&[2 + (w >> 16) as u8, (w >> 8) as u8, w as u8]);
    }
    key.push(1);
    if !ignore_case {
        key.extend(chars.iter().map(|c| 2 + u8::from(c.is_uppercase())));
    }
    key.push(1);
    key.push(0);
    key
}

pub(crate) extern "win64" fn LCMapStringEx(
    _locale: *const u16,
    flags: u32,
    src: *const u16,
    len: i32,
    out: *mut u16,
    size: i32,
    _version: *const c_void,
    _reserved: *const c_void,
    _param: isize,
) -> i32 {
    if src.is_null() || len == 0 {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    // SAFETY: the caller's string.
    let text = unsafe { units(src, len) };
    if flags & LCMAP_SORTKEY != 0 {
        let key = sort_key(text, flags & (NORM_IGNORECASE | LINGUISTIC_IGNORECASE) != 0);
        return copy_out(&key, out.cast::<u8>(), size);
    }
    let mut mapped: Vec<u16> = Vec::with_capacity(text.len());
    for c in char::decode_utf16(text.iter().copied()) {
        let c = c.unwrap_or('\u{FFFD}');
        let m = if flags & LCMAP_LOWERCASE != 0 {
            let mut l = c.to_lowercase();
            match (l.next(), l.next()) {
                (Some(x), None) => x,
                _ => c,
            }
        } else if flags & LCMAP_UPPERCASE != 0 {
            fold_char(c)
        } else {
            c
        };
        let mut buf = [0u16; 2];
        mapped.extend_from_slice(m.encode_utf16(&mut buf));
    }
    if len < 0 {
        mapped.push(0);
    }
    copy_out(&mapped, out, size)
}

pub(crate) extern "win64" fn LCMapStringW(_lcid: u32, flags: u32, src: *const u16, len: i32, out: *mut u16, size: i32) -> i32 {
    LCMapStringEx(std::ptr::null(), flags, src, len, out, size, std::ptr::null(), std::ptr::null(), 0)
}

pub(crate) fn exports(out: &mut Vec<crate::GuestExport>) {
    exports!(out, KERNEL;
        MultiByteToWideChar::win64, WideCharToMultiByte::win64,
        CompareStringEx, CompareStringW, CompareStringOrdinal, lstrcmpW, lstrcmpiW, lstrcmpA, lstrcmpiA, lstrlenW, lstrlenA,
        GetStringTypeW, GetStringTypeExW, GetStringTypeA, GetCPInfo, GetCPInfoExW, GetACP::win64, GetOEMCP, IsValidCodePage,
        IsDBCSLeadByte, IsDBCSLeadByteEx, LCMapStringEx, LCMapStringW,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn utf8_converts_both_ways_and_sizes_first() {
        let text = "Lucía → 東京";
        // SAFETY: local buffers and lengths.
        unsafe {
            let n = MultiByteToWideChar(CP_ACP, 0, text.as_ptr(), text.len() as i32, std::ptr::null_mut(), 0);
            assert_eq!(n as usize, w(text).len());
            let mut wide = vec![0u16; n as usize];
            assert_eq!(MultiByteToWideChar(CP_UTF8, 0, text.as_ptr(), text.len() as i32, wide.as_mut_ptr(), n), n);
            assert_eq!(wide, w(text));
            // Too small: nothing, and the error.
            assert_eq!(MultiByteToWideChar(CP_UTF8, 0, text.as_ptr(), text.len() as i32, wide.as_mut_ptr(), 2), 0);
            assert_eq!(sunset_linux_core::last_error(), ERROR_INSUFFICIENT_BUFFER);
            // -1 counts the NUL.
            let c = c"abc";
            assert_eq!(MultiByteToWideChar(CP_UTF8, 0, c.as_ptr().cast(), -1, std::ptr::null_mut(), 0), 4);
            let n = WideCharToMultiByte(CP_UTF8, 0, wide.as_ptr(), wide.len() as i32, std::ptr::null_mut(), 0, std::ptr::null(), std::ptr::null_mut());
            assert_eq!(n as usize, text.len());
            let mut back = vec![0u8; n as usize];
            WideCharToMultiByte(CP_UTF8, 0, wide.as_ptr(), wide.len() as i32, back.as_mut_ptr(), n, std::ptr::null(), std::ptr::null_mut());
            assert_eq!(back, text.as_bytes());
            // Invalid UTF-8 is refused only when asked.
            let bad = [b'a', 0xFF, b'b'];
            assert_eq!(MultiByteToWideChar(CP_UTF8, MB_ERR_INVALID_CHARS, bad.as_ptr(), 3, std::ptr::null_mut(), 0), 0);
            assert_eq!(sunset_linux_core::last_error(), ERROR_NO_UNICODE_TRANSLATION);
            assert_eq!(MultiByteToWideChar(CP_UTF8, 0, bad.as_ptr(), 3, std::ptr::null_mut(), 0), 3);
        }
    }

    #[test]
    fn windows_1252_has_its_own_table() {
        let euro = [0x80u8, b'e'];
        let mut wide = [0u16; 2];
        let mut used = 0;
        // SAFETY: local buffers.
        unsafe {
            assert_eq!(MultiByteToWideChar(1252, 0, euro.as_ptr(), 2, wide.as_mut_ptr(), 2), 2);
            assert_eq!(wide, [0x20AC, u16::from(b'e')]);
            let japanese = w("日");
            let mut out = [0u8; 2];
            assert_eq!(WideCharToMultiByte(1252, 0, japanese.as_ptr(), 1, out.as_mut_ptr(), 2, std::ptr::null(), &mut used), 1);
            assert_eq!((out[0], used), (b'?', 1));
        }
    }

    #[test]
    fn comparisons_fold_then_put_lower_case_first() {
        let cmp = |a: &str, b: &str, flags: u32| {
            let (a, b) = (w(a), w(b));
            CompareStringEx(std::ptr::null(), flags, a.as_ptr(), a.len() as i32, b.as_ptr(), b.len() as i32, std::ptr::null(), std::ptr::null(), 0)
        };
        assert_eq!(cmp("apple", "Banana", 0), CSTR_LESS_THAN);
        assert_eq!(cmp("banana", "Banana", 0), CSTR_LESS_THAN);
        assert_eq!(cmp("banana", "BANANA", NORM_IGNORECASE), CSTR_EQUAL);
        assert_eq!(cmp("b", "a", 0), CSTR_GREATER_THAN);
        let (a, b) = (w("ABC"), w("abd"));
        assert_eq!(CompareStringOrdinal(a.as_ptr(), 3, b.as_ptr(), 3, 0), CSTR_LESS_THAN);
        assert_eq!(CompareStringOrdinal(a.as_ptr(), 3, b.as_ptr(), 2, 1), CSTR_GREATER_THAN);
        // Sort keys order the same way.
        let key = |s: &str| sort_key(&w(s), false);
        assert!(key("apple") < key("Banana") && key("banana") < key("Banana") && key("Banana") < key("banana2"));
    }

    #[test]
    fn case_maps_and_types() {
        let s = w("Straße");
        let mut out = [0u16; 8];
        let n = LCMapStringEx(std::ptr::null(), LCMAP_UPPERCASE, s.as_ptr(), s.len() as i32, out.as_mut_ptr(), 8, std::ptr::null(), std::ptr::null(), 0);
        assert_eq!(String::from_utf16_lossy(&out[..n as usize]), "STRAßE");
        let mut types = [0u16; 3];
        let t = w("a1 ");
        assert_eq!(GetStringTypeW(CT_CTYPE1, t.as_ptr(), 3, types.as_mut_ptr()), 1);
        assert_ne!(types[0] & C1_ALPHA as u16, 0);
        assert_ne!(types[1] & C1_DIGIT as u16, 0);
        assert_ne!(types[2] & C1_SPACE as u16, 0);
    }
}
