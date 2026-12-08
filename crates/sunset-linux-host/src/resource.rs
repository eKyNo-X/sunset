//! `FindResourceW` for Sunset (`sunset-hle` finds a version resource in a
//! DLL it loaded as an image resource). The title's resource functions are
//! not this lot's: the census lists them only for DLLs it never loads.
//!
//! A module is an image at its RVAs, as `sunset-linux-rt` maps every PE, those
//! loaded as data (`LOAD_LIBRARY_AS_DATAFILE`, `AS_IMAGE_RESOURCE`)
//! included; the tag bits Windows puts in the low bits of such a handle are
//! dropped. A null module is Sunset's own ELF binary, which has none.
//! Types and names are integers (`MAKEINTRESOURCE`), `#123` strings, or
//! names compared without case. The tree is read with `process_vm_readv` on
//! this process, so a handle that is no image fails instead of faulting.
//! The language is chosen as Wine documents Windows choosing it for a
//! neutral request: the user's UI language, then the user's, each also with
//! a neutral sublanguage, then English, else the first listed.

use std::ffi::c_void;

use windows_sys::Win32::Foundation::{ERROR_BAD_EXE_FORMAT, ERROR_RESOURCE_DATA_NOT_FOUND, ERROR_RESOURCE_LANG_NOT_FOUND, ERROR_RESOURCE_NAME_NOT_FOUND, ERROR_RESOURCE_TYPE_NOT_FOUND};

use crate::{fail, win32};

/// A copy of the `T` at `addr`, or `None` where nothing readable is mapped.
fn peek<T: Copy>(addr: usize) -> Option<T> {
    let mut out = std::mem::MaybeUninit::<T>::uninit();
    let local = libc::iovec { iov_base: out.as_mut_ptr().cast(), iov_len: size_of::<T>() };
    let remote = libc::iovec { iov_base: addr as *mut c_void, iov_len: size_of::<T>() };
    // SAFETY: a copy from this process into a local; an unreadable address fails the call.
    let n = unsafe { libc::process_vm_readv(libc::getpid(), &local, 1, &remote, 1, 0) };
    if n == size_of::<T>() as isize {
        // SAFETY: filled whole by the call.
        return Some(unsafe { out.assume_init() });
    }
    // Where the call itself is not allowed (seccomp), read as Windows would.
    if matches!(crate::errno(), libc::ENOSYS | libc::EPERM) && addr >= 0x1_0000 {
        // SAFETY: as above, without the check.
        return Some(unsafe { (addr as *const T).read_unaligned() });
    }
    None
}

/// A type or name: `MAKEINTRESOURCE(id)`, `#id`, or a name (upper case).
#[derive(Debug, PartialEq)]
enum Key {
    Id(u16),
    Name(String),
}

impl Key {
    /// # Safety
    /// `p` is an integer resource or a NUL-terminated string.
    unsafe fn of(p: *const u16) -> Key {
        if (p as usize) >> 16 == 0 {
            return Key::Id(p as usize as u16);
        }
        // SAFETY: the caller's string.
        let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(p, (0..).take_while(|&i| *p.add(i) != 0).count()) });
        match text.strip_prefix('#').and_then(|n| n.parse::<u16>().ok()) {
            Some(id) => Key::Id(id),
            None => Key::Name(text.to_uppercase()),
        }
    }
}

/// The resource section of the image at `base`: (its address, its size).
fn section(base: usize) -> Result<(usize, u32), u32> {
    let bad = Err(ERROR_BAD_EXE_FORMAT);
    if peek::<u16>(base) != Some(0x5A4D) {
        return bad;
    }
    let Some(nt) = peek::<u32>(base + 0x3C).map(|o| base + o as usize) else { return bad };
    if peek::<u32>(nt) != Some(0x4550) {
        return bad;
    }
    let optional = nt + 24;
    let directories = match peek::<u16>(optional) {
        Some(0x20B) => optional + 112,
        Some(0x10B) => optional + 96,
        _ => return bad,
    };
    let count = peek::<u32>(directories - 4).unwrap_or(0);
    let (rva, size) = (peek::<u32>(directories + 16).unwrap_or(0), peek::<u32>(directories + 20).unwrap_or(0));
    if count < 3 || rva == 0 || size < 16 {
        return Err(ERROR_RESOURCE_DATA_NOT_FOUND);
    }
    Ok((base + rva as usize, size))
}

/// The directory at `dir`'s entries: (name word, offset word).
fn entries(root: usize, dir: u32) -> Vec<(u32, u32)> {
    let at = root + dir as usize;
    let (named, ids) = (peek::<u16>(at + 12).unwrap_or(0), peek::<u16>(at + 14).unwrap_or(0));
    (0..named as usize + ids as usize).map_while(|i| Some((peek::<u32>(at + 16 + i * 8)?, peek::<u32>(at + 20 + i * 8)?))).collect()
}

/// The entry of `dir` for `key`: its offset word.
fn find_entry(root: usize, dir: u32, key: &Key) -> Option<u32> {
    entries(root, dir).into_iter().find_map(|(name, offset)| {
        let hit = match key {
            Key::Id(id) => name & 0x8000_0000 == 0 && name as u16 == *id,
            Key::Name(want) => {
                let at = root + (name & 0x7FFF_FFFF) as usize;
                name & 0x8000_0000 != 0
                    && peek::<u16>(at).is_some_and(|len| {
                        let text: Option<Vec<u16>> = (0..len as usize).map(|i| peek::<u16>(at + 2 + i * 2)).collect();
                        text.is_some_and(|t| String::from_utf16_lossy(&t).to_uppercase() == *want)
                    })
            }
        };
        hit.then_some(offset)
    })
}

/// The data entry (an `HRSRC`) for `kind`/`name` in `language`, under the
/// image at `base`.
fn find(base: usize, kind: &Key, name: &Key, language: u16) -> Result<usize, u32> {
    let (root, _) = section(base)?;
    let subdirectory = |o: u32| (o & 0x8000_0000 != 0).then_some(o & 0x7FFF_FFFF);
    let names = find_entry(root, 0, kind).and_then(subdirectory).ok_or(ERROR_RESOURCE_TYPE_NOT_FOUND)?;
    let languages = find_entry(root, names, name).and_then(subdirectory).ok_or(ERROR_RESOURCE_NAME_NOT_FOUND)?;
    let neutral = |l: u16| l & 0x3FF;
    let mut wanted = vec![language, neutral(language), 0];
    if neutral(language) == 0 {
        let ui = crate::locale::GetUserDefaultUILanguage();
        let user = crate::locale::GetUserDefaultLangID();
        wanted.extend([ui, neutral(ui), user, neutral(user), 0x0409]);
    }
    let listed = entries(root, languages);
    let data = wanted
        .iter()
        .find_map(|&l| listed.iter().find(|&&(id, _)| id & 0x8000_0000 == 0 && id as u16 == l))
        .or_else(|| listed.first())
        .filter(|&&(_, offset)| offset & 0x8000_0000 == 0)
        .ok_or(ERROR_RESOURCE_LANG_NOT_FOUND)?;
    Ok(root + data.1 as usize)
}

/// The image a module handle names, the tag bits of a data load dropped.
fn image(module: *mut c_void) -> usize {
    module as usize & !3
}

win32! {
    /// The data entry (`HRSRC`) of the resource, in a neutral language.
    fn FindResourceW(module: *mut c_void, name: *const u16, kind: *const u16) -> *mut c_void {
        let base = image(module);
        if base == 0 {
            return fail(ERROR_RESOURCE_DATA_NOT_FOUND, std::ptr::null_mut());
        }
        // SAFETY: the caller's integer resources or strings.
        let (kind, name) = unsafe { (Key::of(kind), Key::of(name)) };
        match find(base, &kind, &name, 0) {
            Ok(entry) => entry as *mut c_void,
            Err(e) => fail(e, std::ptr::null_mut()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An image at its RVAs with a resource tree: type 16 holds name 1 in
    /// German and English; type `MYTYPE` holds `Thing` in no language.
    fn image_with_resources() -> Vec<u64> {
        let mut words = vec![0u64; 0x1000 / 8];
        // SAFETY: a byte view of the local buffer.
        let b = unsafe { std::slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u8>(), 0x1000) };
        let put16 = |b: &mut [u8], at: usize, v: u16| b[at..at + 2].copy_from_slice(&v.to_le_bytes());
        let put32 = |b: &mut [u8], at: usize, v: u32| b[at..at + 4].copy_from_slice(&v.to_le_bytes());
        put16(b, 0, 0x5A4D);
        put32(b, 0x3C, 0x40);
        put32(b, 0x40, 0x4550);
        put16(b, 0x44, 0x8664);
        put16(b, 0x54, 0xF0);
        put16(b, 0x58, 0x20B);
        put32(b, 0x58 + 56, 0x1000);
        put32(b, 0x58 + 108, 16);
        put32(b, 0x58 + 112 + 16, 0x400);
        put32(b, 0x58 + 112 + 20, 0x400);
        let r = 0x400;
        let dir = |b: &mut [u8], at: usize, named: u16, ids: u16| {
            put16(b, r + at + 12, named);
            put16(b, r + at + 14, ids);
        };
        let entry = |b: &mut [u8], at: usize, name: u32, offset: u32| {
            put32(b, r + at, name);
            put32(b, r + at + 4, offset);
        };
        let sub = 0x8000_0000;
        dir(b, 0, 1, 1);
        entry(b, 0x10, sub | 0x2F0, sub | 0x100);
        entry(b, 0x18, 16, sub | 0x40);
        dir(b, 0x40, 0, 1);
        entry(b, 0x50, 1, sub | 0x60);
        dir(b, 0x60, 0, 2);
        entry(b, 0x70, 0x0407, 0x200);
        entry(b, 0x78, 0x0409, 0x210);
        dir(b, 0x100, 1, 0);
        entry(b, 0x110, sub | 0x300, sub | 0x120);
        dir(b, 0x120, 0, 1);
        entry(b, 0x130, 0, 0x220);
        for (at, rva, size) in [(0x200, 0x800, 2), (0x210, 0x810, 7), (0x220, 0x820, 3)] {
            put32(b, r + at, rva);
            put32(b, r + at + 4, size);
        }
        for (at, text) in [(0x2F0, "MYTYPE"), (0x300, "THING")] {
            put16(b, r + at, text.len() as u16);
            for (i, c) in text.encode_utf16().enumerate() {
                put16(b, r + at + 2 + i * 2, c);
            }
        }
        b[0x800..0x802].copy_from_slice(b"de");
        b[0x810..0x817].copy_from_slice(b"english");
        b[0x820..0x823].copy_from_slice(b"abc");
        words
    }

    fn w(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(Some(0)).collect()
    }

    #[test]
    fn resources_are_found_by_id_name_and_language() {
        let image = image_with_resources();
        let module = image.as_ptr() as *mut c_void;
        let base = module as usize;
        let id = |n: usize| std::ptr::without_provenance::<u16>(n);
        let bytes = |entry: usize| -> Vec<u8> {
            // SAFETY: a data entry of the image (RVA, size), and the bytes it names.
            unsafe {
                let (rva, size) = (*(entry as *const u32), *(entry as *const u32).add(1));
                std::slice::from_raw_parts((base + rva as usize) as *const u8, size as usize).to_vec()
            }
        };
        let (version, one) = (Key::Id(16), Key::Id(1));
        let english = find(base, &version, &one, 0x0409).unwrap();
        assert_eq!(english, base + 0x400 + 0x210);
        assert_eq!(bytes(english), b"english");
        assert_eq!(bytes(find(base, &version, &one, 0x0407).unwrap()), b"de");
        // Swiss German: neither it, nor German with a neutral sublanguage, nor
        // neutral is listed, so the first listed.
        assert_eq!(bytes(find(base, &version, &one, 0x0807).unwrap()), b"de");
        // SAFETY: integer resources and NUL-terminated names.
        unsafe {
            assert!(!FindResourceW(module, id(1), id(16)).is_null());
            assert_eq!(FindResourceW(module, w("#1").as_ptr(), w("#16").as_ptr()), FindResourceW(module, id(1), id(16)));
            assert_eq!(bytes(FindResourceW(module, w("thing").as_ptr(), w("MyType").as_ptr()) as usize), b"abc");

            assert!(FindResourceW(module, id(1), id(99)).is_null());
            assert_eq!(sunset_linux_core::last_error(), ERROR_RESOURCE_TYPE_NOT_FOUND);
            assert!(FindResourceW(module, id(2), id(16)).is_null());
            assert_eq!(sunset_linux_core::last_error(), ERROR_RESOURCE_NAME_NOT_FOUND);
            assert!(FindResourceW(module, w("OTHER").as_ptr(), w("MYTYPE").as_ptr()).is_null());
            assert_eq!(sunset_linux_core::last_error(), ERROR_RESOURCE_NAME_NOT_FOUND);
        }
    }

    #[test]
    fn modules_without_resources_or_images_are_refused() {
        let id = |n: usize| std::ptr::without_provenance::<u16>(n);
        let mut image = image_with_resources();
        // SAFETY: integer resources; the handles are probed, not trusted.
        unsafe {
            // Sunset's own null module, and its ELF binary, have none.
            assert!(FindResourceW(std::ptr::null_mut(), id(1), id(16)).is_null());
            assert_eq!(sunset_linux_core::last_error(), ERROR_RESOURCE_DATA_NOT_FOUND);
            // An unmapped address fails instead of faulting, as does memory that is no image.
            assert!(FindResourceW(std::ptr::without_provenance_mut(0x10), id(1), id(16)).is_null());
            assert_eq!(sunset_linux_core::last_error(), ERROR_BAD_EXE_FORMAT);
            let zeros = [0u64; 64];
            assert!(FindResourceW(zeros.as_ptr() as *mut c_void, id(1), id(16)).is_null());
            assert_eq!(sunset_linux_core::last_error(), ERROR_BAD_EXE_FORMAT);
            // No resource directory.
            image[(0x58 + 112 + 16) / 8] = 0;
            assert!(FindResourceW(image.as_mut_ptr().cast(), id(1), id(16)).is_null());
            assert_eq!(sunset_linux_core::last_error(), ERROR_RESOURCE_DATA_NOT_FOUND);
        }
    }
}
