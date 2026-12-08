//! The path calls: attributes, deletion, directories, moves and copies,
//! links, `FindFirstFile*`, disks and volumes, the temporary folder and the
//! current directory. Paths go through [`crate::path`], so a name in any
//! case finds the file; a name about to be made keeps its spelling under its
//! resolved folder (and a rename that changes only the case renames).
//!
//! A find handle is a `sunset_linux_core` table object holding the matching
//! entries, read when the search starts: Windows' own snapshot semantics
//! for a folder that changes during a search are unspecified anyway. `.`
//! and `..` are listed for a folder other than the root, as Windows does.
//! Wildcards are Windows': `*` and `?`, `*.*` matching every name (with or
//! without a dot), `*.` the names without one, all without regard to case.
//!
//! Drives: `GetLogicalDrives` reports `C:` alone, the root file system
//! (`crate::path`); `sunset-hle`'s `files` module mounts the console's
//! drives on letters the host does not use. Volumes report `NTFS`, as Wine
//! does, for titles that check for it.

use std::ffi::{OsStr, OsString, c_void};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;

use crate::files::{attributes_of, birth, filetime};
use crate::path::{self, Target};
use crate::{Handle, INVALID, KERNEL, exports, fail, put, set_error, win32, win32_from_errno};

// `GetDriveType` answers and volume flags (`Win32_System_WindowsProgramming`
// and `Win32_Storage_FileSystem` constants the workspace's features leave out).
const DRIVE_NO_ROOT_DIR: u32 = 1;
const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const DRIVE_CDROM: u32 = 5;
const DRIVE_RAMDISK: u32 = 6;
const FILE_CASE_PRESERVED_NAMES: u32 = 2;
const FILE_UNICODE_ON_DISK: u32 = 4;
const FILE_PERSISTENT_ACLS: u32 = 8;
const FILE_SUPPORTS_SPARSE_FILES: u32 = 0x40;
const FILE_SUPPORTS_HARD_LINKS: u32 = 0x0040_0000;

/// A caller's path as a Linux file path, resolved for case.
fn file_path(target: Result<Target, u32>) -> Result<PathBuf, u32> {
    match target? {
        Target::File(p) => Ok(path::resolve(&p)),
        Target::Null => Ok(PathBuf::from("/dev/null")),
        Target::Pipe(_) | Target::Console(_) => Err(ERROR_INVALID_NAME),
    }
}

unsafe fn wide_path(p: *const u16) -> Result<PathBuf, u32> {
    // SAFETY: the caller passes a NUL-terminated path or null.
    match unsafe { crate::wide(p) } {
        Some(w) => file_path(path::from_wide(w)),
        None => Err(ERROR_INVALID_PARAMETER),
    }
}

unsafe fn narrow_path(p: *const u8) -> Result<PathBuf, u32> {
    // SAFETY: as above.
    match unsafe { crate::narrow(p) } {
        Some(b) => file_path(path::from_narrow(b)),
        None => Err(ERROR_INVALID_PARAMETER),
    }
}

/// A caller's path for something about to be made or renamed to: the folder
/// resolved for case; the last component an existing entry's spelling when
/// one matches it without regard to case (it is replaced), else as given.
fn new_path(target: Result<Target, u32>) -> Result<PathBuf, u32> {
    match target? {
        Target::File(p) => Ok(path::resolve(&p)),
        _ => Err(ERROR_INVALID_NAME),
    }
}

/// The Win32 error for a failed call on `p`.
fn error_at(p: &Path, e: &std::io::Error) -> u32 {
    match e.raw_os_error() {
        Some(libc::ENOENT) => path::not_found(p),
        Some(errno) => win32_from_errno(errno),
        None => ERROR_GEN_FAILURE,
    }
}

/// `Ok(())` as `TRUE`, an error as `FALSE` with the last error set.
fn done(result: Result<(), u32>) -> i32 {
    match result {
        Ok(()) => {
            set_error(ERROR_SUCCESS);
            1
        }
        Err(e) => fail(e, 0),
    }
}

// Attributes.

fn attributes(p: &Path) -> Result<(u32, std::fs::Metadata), u32> {
    let meta = std::fs::metadata(p).map_err(|e| error_at(p, &e))?;
    let name = p.file_name().map(OsStr::as_bytes).unwrap_or_default();
    Ok((attributes_of(meta.mode(), name), meta))
}

fn file_times(p: &Path, meta: &std::fs::Metadata) -> (FILETIME, FILETIME, FILETIME) {
    let (bs, bn) = birth(-1, Some(p)).unwrap_or((meta.mtime(), meta.mtime_nsec()));
    (filetime(bs, bn), filetime(meta.atime(), meta.atime_nsec()), filetime(meta.mtime(), meta.mtime_nsec()))
}

fn get_attributes(p: Result<PathBuf, u32>) -> u32 {
    match p.and_then(|p| attributes(&p)) {
        Ok((a, _)) => {
            set_error(ERROR_SUCCESS);
            a
        }
        Err(e) => fail(e, INVALID_FILE_ATTRIBUTES),
    }
}

pub(crate) extern "win64" fn GetFileAttributesW(name: *const u16) -> u32 {
    // SAFETY: the caller's path.
    get_attributes(unsafe { wide_path(name) })
}

pub(crate) extern "win64" fn GetFileAttributesA(name: *const u8) -> u32 {
    // SAFETY: the caller's path.
    get_attributes(unsafe { narrow_path(name) })
}

fn get_attributes_ex(p: Result<PathBuf, u32>, level: i32, out: *mut WIN32_FILE_ATTRIBUTE_DATA) -> i32 {
    if level != GetFileExInfoStandard || out.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    let result = p.and_then(|p| {
        let (a, meta) = attributes(&p)?;
        let (created, accessed, written) = file_times(&p, &meta);
        Ok(WIN32_FILE_ATTRIBUTE_DATA {
            dwFileAttributes: a,
            ftCreationTime: created,
            ftLastAccessTime: accessed,
            ftLastWriteTime: written,
            nFileSizeHigh: if meta.is_dir() { 0 } else { (meta.len() >> 32) as u32 },
            nFileSizeLow: if meta.is_dir() { 0 } else { meta.len() as u32 },
        })
    });
    match result {
        Ok(data) => {
            // SAFETY: the caller's structure.
            unsafe { put(out, data) };
            done(Ok(()))
        }
        Err(e) => fail(e, 0),
    }
}

pub(crate) extern "win64" fn GetFileAttributesExW(name: *const u16, level: i32, out: *mut WIN32_FILE_ATTRIBUTE_DATA) -> i32 {
    // SAFETY: the caller's path.
    get_attributes_ex(unsafe { wide_path(name) }, level, out)
}

pub(crate) extern "win64" fn GetFileAttributesExA(name: *const u8, level: i32, out: *mut WIN32_FILE_ATTRIBUTE_DATA) -> i32 {
    // SAFETY: the caller's path.
    get_attributes_ex(unsafe { narrow_path(name) }, level, out)
}

/// shortcut: only `FILE_ATTRIBUTE_READONLY` means something (the write bits);
/// hidden, system and archive have no Linux counterpart and are accepted.
fn set_attributes(p: Result<PathBuf, u32>, a: u32) -> i32 {
    done(p.and_then(|p| {
        let meta = std::fs::metadata(&p).map_err(|e| error_at(&p, &e))?;
        if meta.is_dir() {
            return Ok(());
        }
        let mut mode = meta.permissions().mode();
        mode = if a & FILE_ATTRIBUTE_READONLY != 0 { mode & !0o222 } else { mode | 0o200 };
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(mode)).map_err(|e| error_at(&p, &e))
    }))
}

pub(crate) extern "win64" fn SetFileAttributesW(name: *const u16, a: u32) -> i32 {
    // SAFETY: the caller's path.
    set_attributes(unsafe { wide_path(name) }, a)
}

pub(crate) extern "win64" fn SetFileAttributesA(name: *const u8, a: u32) -> i32 {
    // SAFETY: the caller's path.
    set_attributes(unsafe { narrow_path(name) }, a)
}

// Deleting, directories.

fn delete(p: Result<PathBuf, u32>) -> i32 {
    done(p.and_then(|p| {
        if std::fs::symlink_metadata(&p).is_ok_and(|m| m.is_dir()) {
            return Err(ERROR_ACCESS_DENIED);
        }
        std::fs::remove_file(&p).map_err(|e| error_at(&p, &e))
    }))
}

pub(crate) extern "win64" fn DeleteFileW(name: *const u16) -> i32 {
    // SAFETY: the caller's path.
    delete(unsafe { wide_path(name) })
}

pub(crate) extern "win64" fn DeleteFileA(name: *const u8) -> i32 {
    // SAFETY: the caller's path.
    delete(unsafe { narrow_path(name) })
}

fn create_directory(p: Result<PathBuf, u32>) -> i32 {
    done(p.and_then(|p| {
        std::fs::create_dir(&p).map_err(|e| match e.raw_os_error() {
            Some(libc::EEXIST) => ERROR_ALREADY_EXISTS,
            Some(libc::ENOENT) => ERROR_PATH_NOT_FOUND,
            _ => error_at(&p, &e),
        })
    }))
}

pub(crate) extern "win64" fn CreateDirectoryW(name: *const u16, _security: *const c_void) -> i32 {
    // SAFETY: the caller's path.
    create_directory(unsafe { crate::wide(name) }.map_or(Err(ERROR_INVALID_PARAMETER), |w| new_path(path::from_wide(w))))
}

pub(crate) extern "win64" fn CreateDirectoryA(name: *const u8, _security: *const c_void) -> i32 {
    // SAFETY: the caller's path.
    create_directory(unsafe { crate::narrow(name) }.map_or(Err(ERROR_INVALID_PARAMETER), |b| new_path(path::from_narrow(b))))
}

pub(crate) extern "win64" fn CreateDirectoryExW(_template: *const u16, name: *const u16, security: *const c_void) -> i32 {
    CreateDirectoryW(name, security)
}

pub(crate) extern "win64" fn CreateDirectoryExA(_template: *const u8, name: *const u8, security: *const c_void) -> i32 {
    CreateDirectoryA(name, security)
}

fn remove_directory(p: Result<PathBuf, u32>) -> i32 {
    done(p.and_then(|p| {
        std::fs::remove_dir(&p).map_err(|e| match e.raw_os_error() {
            Some(libc::ENOTDIR) => ERROR_DIRECTORY,
            Some(libc::ENOTEMPTY) | Some(libc::EEXIST) => ERROR_DIR_NOT_EMPTY,
            _ => error_at(&p, &e),
        })
    }))
}

pub(crate) extern "win64" fn RemoveDirectoryW(name: *const u16) -> i32 {
    // SAFETY: the caller's path.
    remove_directory(unsafe { wide_path(name) })
}

pub(crate) extern "win64" fn RemoveDirectoryA(name: *const u8) -> i32 {
    // SAFETY: the caller's path.
    remove_directory(unsafe { narrow_path(name) })
}

// Moves, copies, links.

/// The destination of a move: an existing entry of another case is replaced,
/// unless it is the source itself (a rename of the case alone).
fn destination(from: &Path, to: &Path) -> PathBuf {
    let resolved = path::resolve(to);
    let same = |a: &Path, b: &Path| match (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) {
        (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
        _ => false,
    };
    if resolved != to && same(from, &resolved) {
        // Keep the new spelling under the resolved folder.
        let parent = resolved.parent().map(Path::to_owned).unwrap_or_default();
        return parent.join(to.file_name().unwrap_or_default());
    }
    resolved
}

fn rename_noreplace(from: &Path, to: &Path) -> std::io::Result<()> {
    let (mut a, mut b) = (path::bytes(from).to_vec(), path::bytes(to).to_vec());
    a.push(0);
    b.push(0);
    // SAFETY: two NUL-terminated paths.
    let rc = unsafe {
        libc::renameat2(libc::AT_FDCWD, a.as_ptr().cast(), libc::AT_FDCWD, b.as_ptr().cast(), libc::RENAME_NOREPLACE)
    };
    if rc == 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    if error.raw_os_error() == Some(libc::EINVAL) || error.raw_os_error() == Some(libc::ENOSYS) {
        // A file system without RENAME_NOREPLACE: check, then rename.
        if std::fs::symlink_metadata(to).is_ok() {
            return Err(std::io::Error::from_raw_os_error(libc::EEXIST));
        }
        return std::fs::rename(from, to);
    }
    Err(error)
}

fn move_file(from: Result<PathBuf, u32>, to: Option<Result<Target, u32>>, flags: u32) -> i32 {
    done(from.and_then(|from| {
        let Some(to) = to else {
            // MOVEFILE_DELAY_UNTIL_REBOOT with no destination: nothing reboots here.
            return Err(ERROR_ACCESS_DENIED);
        };
        let to = match to? {
            Target::File(p) => destination(&from, &p),
            _ => return Err(ERROR_INVALID_NAME),
        };
        if std::fs::symlink_metadata(&from).is_err() {
            return Err(path::not_found(&from));
        }
        let replace = flags & MOVEFILE_REPLACE_EXISTING != 0;
        if replace && std::fs::metadata(&to).is_ok_and(|m| m.is_dir()) {
            return Err(ERROR_ACCESS_DENIED);
        }
        let moved = if replace { std::fs::rename(&from, &to) } else { rename_noreplace(&from, &to) };
        match moved {
            Ok(()) => Ok(()),
            Err(e) if e.raw_os_error() == Some(libc::EXDEV) && flags & MOVEFILE_COPY_ALLOWED != 0 => {
                std::fs::copy(&from, &to).map_err(|e| error_at(&to, &e))?;
                std::fs::remove_file(&from).map_err(|e| error_at(&from, &e))
            }
            Err(e) if e.raw_os_error() == Some(libc::EEXIST) => Err(ERROR_ALREADY_EXISTS),
            Err(e) => Err(error_at(&to, &e)),
        }
    }))
}

pub(crate) extern "win64" fn MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32 {
    // SAFETY: the caller's paths.
    let (src, dst) = unsafe { (wide_path(from), crate::wide(to).map(path::from_wide)) };
    move_file(src, dst, flags)
}

pub(crate) extern "win64" fn MoveFileExA(from: *const u8, to: *const u8, flags: u32) -> i32 {
    // SAFETY: the caller's paths.
    let (src, dst) = unsafe { (narrow_path(from), crate::narrow(to).map(path::from_narrow)) };
    move_file(src, dst, flags)
}

pub(crate) extern "win64" fn MoveFileW(from: *const u16, to: *const u16) -> i32 {
    MoveFileExW(from, to, MOVEFILE_COPY_ALLOWED)
}

pub(crate) extern "win64" fn MoveFileA(from: *const u8, to: *const u8) -> i32 {
    MoveFileExA(from, to, MOVEFILE_COPY_ALLOWED)
}

fn copy_file(from: Result<PathBuf, u32>, to: Option<Result<Target, u32>>, fail_if_exists: bool) -> Result<(), u32> {
    let from = from?;
    let to = match to.ok_or(ERROR_INVALID_PARAMETER)?? {
        Target::File(p) => path::resolve(&p),
        _ => return Err(ERROR_INVALID_NAME),
    };
    if !std::fs::metadata(&from).map_err(|e| error_at(&from, &e))?.is_file() {
        return Err(ERROR_ACCESS_DENIED);
    }
    if fail_if_exists && std::fs::symlink_metadata(&to).is_ok() {
        return Err(ERROR_FILE_EXISTS);
    }
    std::fs::copy(&from, &to).map(drop).map_err(|e| error_at(&to, &e))
}

pub(crate) extern "win64" fn CopyFileW(from: *const u16, to: *const u16, fail_if_exists: i32) -> i32 {
    // SAFETY: the caller's paths.
    let (src, dst) = unsafe { (wide_path(from), crate::wide(to).map(path::from_wide)) };
    done(copy_file(src, dst, fail_if_exists != 0))
}

pub(crate) extern "win64" fn CopyFileA(from: *const u8, to: *const u8, fail_if_exists: i32) -> i32 {
    // SAFETY: the caller's paths.
    let (src, dst) = unsafe { (narrow_path(from), crate::narrow(to).map(path::from_narrow)) };
    done(copy_file(src, dst, fail_if_exists != 0))
}

/// shortcut: the progress routine is never called (the copy is one step).
pub(crate) extern "win64" fn CopyFileExW(
    from: *const u16,
    to: *const u16,
    _progress: *const c_void,
    _data: *const c_void,
    _cancel: *const i32,
    flags: u32,
) -> i32 {
    CopyFileW(from, to, i32::from(flags & COPY_FILE_FAIL_IF_EXISTS != 0))
}

pub(crate) extern "win64" fn CopyFileExA(
    from: *const u8,
    to: *const u8,
    _progress: *const c_void,
    _data: *const c_void,
    _cancel: *const i32,
    flags: u32,
) -> i32 {
    CopyFileA(from, to, i32::from(flags & COPY_FILE_FAIL_IF_EXISTS != 0))
}

/// `COPYFILE2_EXTENDED_PARAMETERS`: size, copy flags, cancel, progress, context.
#[repr(C)]
struct CopyParams {
    size: u32,
    flags: u32,
    cancel: *const i32,
    progress: *const c_void,
    context: *const c_void,
}

pub(crate) extern "win64" fn CopyFile2(from: *const u16, to: *const u16, params: *const c_void) -> i32 {
    let flags = if params.is_null() {
        0
    } else {
        // SAFETY: the caller's COPYFILE2_EXTENDED_PARAMETERS.
        unsafe { (*params.cast::<CopyParams>()).flags }
    };
    // SAFETY: the caller's paths.
    let (src, dst) = unsafe { (wide_path(from), crate::wide(to).map(path::from_wide)) };
    match copy_file(src, dst, flags & COPY_FILE_FAIL_IF_EXISTS != 0) {
        Ok(()) => 0,
        Err(e) => {
            set_error(e);
            (0x8007_0000 | (e & 0xFFFF)) as i32
        }
    }
}

fn replace_file(replaced: Result<PathBuf, u32>, replacement: Result<PathBuf, u32>, backup: Option<Result<Target, u32>>) -> i32 {
    done((|| {
        let (replaced, replacement) = (replaced?, replacement?);
        if std::fs::symlink_metadata(&replaced).is_err() {
            return Err(ERROR_FILE_NOT_FOUND);
        }
        if let Some(backup) = backup {
            let backup = new_path(backup)?;
            std::fs::rename(&replaced, &backup).map_err(|e| error_at(&backup, &e))?;
        }
        std::fs::rename(&replacement, &replaced).map_err(|e| error_at(&replaced, &e))
    })())
}

pub(crate) extern "win64" fn ReplaceFileW(
    replaced: *const u16,
    replacement: *const u16,
    backup: *const u16,
    _flags: u32,
    _exclude: *const c_void,
    _reserved: *const c_void,
) -> i32 {
    // SAFETY: the caller's paths.
    unsafe { replace_file(wide_path(replaced), wide_path(replacement), crate::wide(backup).map(path::from_wide)) }
}

pub(crate) extern "win64" fn ReplaceFileA(
    replaced: *const u8,
    replacement: *const u8,
    backup: *const u8,
    _flags: u32,
    _exclude: *const c_void,
    _reserved: *const c_void,
) -> i32 {
    // SAFETY: the caller's paths.
    unsafe { replace_file(narrow_path(replaced), narrow_path(replacement), crate::narrow(backup).map(path::from_narrow)) }
}

pub(crate) extern "win64" fn CreateHardLinkW(new: *const u16, existing: *const u16, _security: *const c_void) -> i32 {
    // SAFETY: the caller's paths.
    let (existing, new) = unsafe { (wide_path(existing), crate::wide(new).map_or(Err(ERROR_INVALID_PARAMETER), |w| new_path(path::from_wide(w)))) };
    done(existing.and_then(|existing| {
        let new = new?;
        std::fs::hard_link(&existing, &new).map_err(|e| if e.raw_os_error() == Some(libc::EEXIST) { ERROR_ALREADY_EXISTS } else { error_at(&new, &e) })
    }))
}

pub(crate) extern "win64" fn CreateSymbolicLinkW(link: *const u16, target: *const u16, _flags: u32) -> u8 {
    // SAFETY: the caller's paths.
    let (link, target) = unsafe {
        (
            crate::wide(link).map_or(Err(ERROR_INVALID_PARAMETER), |w| new_path(path::from_wide(w))),
            crate::wide(target).map_or(Err(ERROR_INVALID_PARAMETER), path::from_wide),
        )
    };
    let result = link.and_then(|link| {
        let Target::File(target) = target? else { return Err(ERROR_INVALID_NAME) };
        std::os::unix::fs::symlink(&target, &link).map_err(|e| if e.raw_os_error() == Some(libc::EEXIST) { ERROR_ALREADY_EXISTS } else { error_at(&link, &e) })
    });
    done(result) as u8
}

// Finding files.

/// One entry of a search: its name, and its metadata if it could be read.
struct Found {
    name: OsString,
    meta: Option<std::fs::Metadata>,
    path: PathBuf,
}

/// A search in progress (a table object, `FindClose` ends it).
struct Search {
    found: Vec<Found>,
    next: Mutex<usize>,
}

fn search(target: Result<Target, u32>) -> Result<Search, u32> {
    let Target::File(spec) = target? else { return Err(ERROR_INVALID_NAME) };
    let text = spec.to_string_lossy().into_owned();
    if text.ends_with('/') {
        return Err(ERROR_FILE_NOT_FOUND);
    }
    let (dir, pattern) = match text.rfind('/') {
        Some(i) => (PathBuf::from(if i == 0 { "/" } else { &text[..i] }), text[i + 1..].to_owned()),
        None => (PathBuf::from("."), text.clone()),
    };
    let dir = path::resolve(&dir);
    let wild = pattern.contains('*') || pattern.contains('?');
    let mut found = Vec::new();
    if !wild {
        // One name: the entry of that name in any case, or nothing.
        let p = path::resolve(&dir.join(&pattern));
        let meta = std::fs::metadata(&p).map_err(|e| error_at(&p, &e))?;
        let name = p.file_name().map(OsStr::to_owned).unwrap_or_else(|| OsString::from(&pattern));
        found.push(Found { name, meta: Some(meta), path: p });
        return Ok(Search { found, next: Mutex::new(0) });
    }
    let entries = std::fs::read_dir(&dir).map_err(|e| match e.raw_os_error() {
        Some(libc::ENOENT) | Some(libc::ENOTDIR) => ERROR_PATH_NOT_FOUND,
        _ => error_at(&dir, &e),
    })?;
    if dir != Path::new("/") {
        for dot in [".", ".."] {
            if path::wildcard(&pattern, dot) {
                let p = dir.join(dot);
                found.push(Found { name: dot.into(), meta: std::fs::metadata(&p).ok(), path: p });
            }
        }
    }
    let mut names: Vec<(OsString, PathBuf)> = entries.filter_map(|e| e.ok().map(|e| (e.file_name(), e.path()))).collect();
    names.sort();
    for (name, p) in names {
        if path::wildcard(&pattern, &name.to_string_lossy()) {
            found.push(Found { meta: std::fs::metadata(&p).ok(), name, path: p });
        }
    }
    if found.is_empty() {
        return Err(ERROR_FILE_NOT_FOUND);
    }
    Ok(Search { found, next: Mutex::new(0) })
}

fn fill_wide(f: &Found, out: *mut WIN32_FIND_DATAW) {
    // SAFETY: a zeroed structure written to the caller's out pointer.
    let mut data: WIN32_FIND_DATAW = unsafe { std::mem::zeroed() };
    fill_common(f, &mut data.dwFileAttributes, &mut data.ftCreationTime, &mut data.ftLastAccessTime, &mut data.ftLastWriteTime, &mut data.nFileSizeHigh, &mut data.nFileSizeLow);
    let name: Vec<u16> = f.name.to_string_lossy().encode_utf16().take(MAX_PATH as usize - 1).collect();
    data.cFileName[..name.len()].copy_from_slice(&name);
    // SAFETY: the caller's structure.
    unsafe { put(out, data) };
}

fn fill_narrow(f: &Found, out: *mut WIN32_FIND_DATAA) {
    // SAFETY: a zeroed structure written to the caller's out pointer.
    let mut data: WIN32_FIND_DATAA = unsafe { std::mem::zeroed() };
    fill_common(f, &mut data.dwFileAttributes, &mut data.ftCreationTime, &mut data.ftLastAccessTime, &mut data.ftLastWriteTime, &mut data.nFileSizeHigh, &mut data.nFileSizeLow);
    let name = f.name.as_bytes();
    let n = name.len().min(MAX_PATH as usize - 1);
    for (d, s) in data.cFileName.iter_mut().zip(&name[..n]) {
        *d = *s as _;
    }
    // SAFETY: the caller's structure.
    unsafe { put(out, data) };
}

fn fill_common(f: &Found, a: &mut u32, c: &mut FILETIME, ac: &mut FILETIME, w: &mut FILETIME, hi: &mut u32, lo: &mut u32) {
    let Some(meta) = &f.meta else {
        *a = FILE_ATTRIBUTE_ARCHIVE;
        return;
    };
    *a = attributes_of(meta.mode(), f.name.as_bytes());
    let (cc, aa, ww) = file_times(&f.path, meta);
    (*c, *ac, *w) = (cc, aa, ww);
    if !meta.is_dir() {
        (*hi, *lo) = ((meta.len() >> 32) as u32, meta.len() as u32);
    }
}

fn start(target: Result<Target, u32>, fill: impl Fn(&Found)) -> Handle {
    match search(target) {
        Ok(s) => {
            fill(&s.found[0]);
            *s.next.lock().unwrap_or_else(|e| e.into_inner()) = 1;
            set_error(ERROR_SUCCESS);
            sunset_linux_core::insert(Arc::new(s), "find") as Handle
        }
        Err(e) => fail(e, INVALID),
    }
}

fn step(find: Handle, fill: impl Fn(&Found)) -> i32 {
    let Some(s) = sunset_linux_core::get_as::<Search>(find as usize) else {
        return fail(ERROR_INVALID_HANDLE, 0);
    };
    let mut next = s.next.lock().unwrap_or_else(|e| e.into_inner());
    match s.found.get(*next) {
        Some(f) => {
            fill(f);
            *next += 1;
            1
        }
        None => fail(ERROR_NO_MORE_FILES, 0),
    }
}

pub(crate) extern "win64" fn FindFirstFileW(name: *const u16, out: *mut WIN32_FIND_DATAW) -> Handle {
    // SAFETY: the caller's pattern.
    let target = unsafe { crate::wide(name) }.map_or(Err(ERROR_INVALID_PARAMETER), path::from_wide);
    start(target, |f| fill_wide(f, out))
}

pub(crate) extern "win64" fn FindFirstFileA(name: *const u8, out: *mut WIN32_FIND_DATAA) -> Handle {
    // SAFETY: the caller's pattern.
    let target = unsafe { crate::narrow(name) }.map_or(Err(ERROR_INVALID_PARAMETER), path::from_narrow);
    start(target, |f| fill_narrow(f, out))
}

/// shortcut: `FindExSearchLimitToDirectories` is advisory on Windows too, and ignored.
pub(crate) extern "win64" fn FindFirstFileExW(
    name: *const u16,
    _level: i32,
    out: *mut c_void,
    _op: i32,
    _filter: *const c_void,
    _flags: u32,
) -> Handle {
    FindFirstFileW(name, out.cast())
}

pub(crate) extern "win64" fn FindFirstFileExA(
    name: *const u8,
    _level: i32,
    out: *mut c_void,
    _op: i32,
    _filter: *const c_void,
    _flags: u32,
) -> Handle {
    FindFirstFileA(name, out.cast())
}

pub(crate) extern "win64" fn FindNextFileW(find: Handle, out: *mut WIN32_FIND_DATAW) -> i32 {
    step(find, |f| fill_wide(f, out))
}

pub(crate) extern "win64" fn FindNextFileA(find: Handle, out: *mut WIN32_FIND_DATAA) -> i32 {
    step(find, |f| fill_narrow(f, out))
}

win32! {
    fn FindClose(find: Handle) -> i32 {
        if sunset_linux_core::kind(find as usize) != Some("find") {
            return fail(ERROR_INVALID_HANDLE, 0);
        }
        sunset_linux_core::remove(find as usize);
        1
    }
}

// Disks and volumes.

fn statvfs(p: &Path) -> Result<libc::statvfs, u32> {
    let mut c = path::bytes(p).to_vec();
    c.push(0);
    // SAFETY: a NUL-terminated path, a local out structure.
    unsafe {
        let mut st: libc::statvfs = std::mem::zeroed();
        if libc::statvfs(c.as_ptr().cast(), &mut st) != 0 {
            let e = crate::errno();
            return Err(if e == libc::ENOENT { ERROR_PATH_NOT_FOUND } else { win32_from_errno(e) });
        }
        Ok(st)
    }
}

/// The folder a disk call is about: the caller's, or the current one for null.
unsafe fn disk_wide(root: *const u16) -> Result<PathBuf, u32> {
    if root.is_null() {
        return std::env::current_dir().map_err(|e| crate::win32_from_io(&e));
    }
    // SAFETY: the caller's path.
    unsafe { wide_path(root) }
}

unsafe fn disk_narrow(root: *const u8) -> Result<PathBuf, u32> {
    if root.is_null() {
        return std::env::current_dir().map_err(|e| crate::win32_from_io(&e));
    }
    // SAFETY: the caller's path.
    unsafe { narrow_path(root) }
}

fn free_space(p: Result<PathBuf, u32>, caller: *mut u64, total: *mut u64, free: *mut u64) -> i32 {
    match p.and_then(|p| statvfs(&p)) {
        Ok(st) => {
            let unit = st.f_frsize;
            // SAFETY: the caller's out pointers.
            unsafe {
                put(caller, st.f_bavail * unit);
                put(total, st.f_blocks * unit);
                put(free, st.f_bfree * unit);
            }
            done(Ok(()))
        }
        Err(e) => fail(e, 0),
    }
}

fn free_clusters(p: Result<PathBuf, u32>, per_cluster: *mut u32, per_sector: *mut u32, free: *mut u32, total: *mut u32) -> i32 {
    match p.and_then(|p| statvfs(&p)) {
        Ok(st) => {
            let sector = 512u64;
            let cluster = st.f_frsize.max(sector);
            // SAFETY: the caller's out pointers.
            unsafe {
                put(per_cluster, (cluster / sector) as u32);
                put(per_sector, sector as u32);
                put(free, st.f_bavail.min(u64::from(u32::MAX)) as u32);
                put(total, st.f_blocks.min(u64::from(u32::MAX)) as u32);
            }
            done(Ok(()))
        }
        Err(e) => fail(e, 0),
    }
}

/// The drive type of a folder, from its file system and block device.
fn drive_type(p: Result<PathBuf, u32>) -> u32 {
    let Ok(p) = p else { return DRIVE_NO_ROOT_DIR };
    let mut c = path::bytes(&p).to_vec();
    c.push(0);
    // SAFETY: a NUL-terminated path, local out structures.
    let (fs, st) = unsafe {
        let mut fs: libc::statfs = std::mem::zeroed();
        let mut st: libc::stat = std::mem::zeroed();
        if libc::statfs(c.as_ptr().cast(), &mut fs) != 0 || libc::stat(c.as_ptr().cast(), &mut st) != 0 {
            return DRIVE_NO_ROOT_DIR;
        }
        (fs, st)
    };
    match fs.f_type as u32 {
        0x0102_1994 | 0x8584_58F6 => return DRIVE_RAMDISK,
        0x6969 | 0x517B | 0xFF53_4D42 | 0xFE53_4D42 => return DRIVE_REMOTE,
        0x9660 | 0x1501_3346 => return DRIVE_CDROM,
        _ => {}
    }
    let (major, minor) = (libc::major(st.st_dev), libc::minor(st.st_dev));
    for at in [format!("/sys/dev/block/{major}:{minor}/removable"), format!("/sys/dev/block/{major}:{minor}/../removable")] {
        if let Ok(text) = std::fs::read_to_string(at) {
            return if text.trim() == "1" { DRIVE_REMOVABLE } else { DRIVE_FIXED };
        }
    }
    DRIVE_FIXED
}

win32! {
    fn GetDiskFreeSpaceExW(root: *const u16, caller: *mut u64, total: *mut u64, free: *mut u64) -> i32 {
        // SAFETY: the caller's path.
        free_space(unsafe { disk_wide(root) }, caller, total, free)
    }

    fn GetDriveTypeW(root: *const u16) -> u32 {
        // SAFETY: the caller's path.
        drive_type(unsafe { disk_wide(root) })
    }

    fn GetLogicalDrives() -> u32 {
        // `C:`, the root file system.
        1 << 2
    }

    fn K32GetMappedFileNameW(_process: Handle, address: *const c_void, out: *mut u16, size: u32) -> u32 {
        match mapped_file(address as usize) {
            Some(p) => {
                let w = path::to_wide(&p);
                if out.is_null() || size == 0 {
                    return fail(ERROR_INSUFFICIENT_BUFFER, 0);
                }
                let n = w.len().min(size as usize - 1);
                // SAFETY: the caller's buffer of `size` units.
                unsafe {
                    std::ptr::copy_nonoverlapping(w.as_ptr(), out, n);
                    out.add(n).write(0);
                }
                if n < w.len() {
                    set_error(ERROR_INSUFFICIENT_BUFFER);
                }
                n as u32
            }
            None => fail(ERROR_FILE_INVALID, 0),
        }
    }
}

/// The file mapped at `address` in this process (`/proc/self/maps`); none
/// for anonymous memory and memory files (the page file's, on Windows).
fn mapped_file(address: usize) -> Option<PathBuf> {
    let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
    for line in maps.lines() {
        let (range, rest) = line.split_once(' ')?;
        let (lo, hi) = range.split_once('-')?;
        let (lo, hi) = (usize::from_str_radix(lo, 16).ok()?, usize::from_str_radix(hi, 16).ok()?);
        if !(lo..hi).contains(&address) {
            continue;
        }
        // perms offset dev inode path
        let path = rest.splitn(5, ' ').nth(4).map(str::trim_start).unwrap_or("");
        if !path.starts_with('/') || path.starts_with("/memfd:") || path.starts_with("/dev/zero") {
            return None;
        }
        return Some(PathBuf::from(path.trim_end_matches(" (deleted)")));
    }
    None
}

pub(crate) extern "win64" fn GetDiskFreeSpaceExA(root: *const u8, caller: *mut u64, total: *mut u64, free: *mut u64) -> i32 {
    // SAFETY: the caller's path.
    free_space(unsafe { disk_narrow(root) }, caller, total, free)
}

pub(crate) extern "win64" fn GetDiskFreeSpaceW(root: *const u16, per_cluster: *mut u32, per_sector: *mut u32, free: *mut u32, total: *mut u32) -> i32 {
    // SAFETY: the caller's path.
    free_clusters(unsafe { disk_wide(root) }, per_cluster, per_sector, free, total)
}

pub(crate) extern "win64" fn GetDiskFreeSpaceA(root: *const u8, per_cluster: *mut u32, per_sector: *mut u32, free: *mut u32, total: *mut u32) -> i32 {
    // SAFETY: the caller's path.
    free_clusters(unsafe { disk_narrow(root) }, per_cluster, per_sector, free, total)
}

pub(crate) extern "win64" fn GetDriveTypeA(root: *const u8) -> u32 {
    // SAFETY: the caller's path.
    drive_type(unsafe { disk_narrow(root) })
}

/// The flags a volume reports: case preserved (but not sensitive, since
/// lookups here ignore case), Unicode names, sparse files, hard links.
const VOLUME_FLAGS: u32 = FILE_CASE_PRESERVED_NAMES | FILE_UNICODE_ON_DISK | FILE_PERSISTENT_ACLS | FILE_SUPPORTS_SPARSE_FILES | FILE_SUPPORTS_HARD_LINKS;

fn volume_information(p: Result<PathBuf, u32>) -> Result<(String, u32), u32> {
    let p = p?;
    let meta = std::fs::metadata(&p).map_err(|e| error_at(&p, &e))?;
    Ok((String::new(), meta.dev() as u32))
}

pub(crate) extern "win64" fn GetVolumeInformationW(
    root: *const u16,
    name: *mut u16,
    name_size: u32,
    serial: *mut u32,
    max_component: *mut u32,
    flags: *mut u32,
    fs_name: *mut u16,
    fs_size: u32,
) -> i32 {
    // SAFETY: the caller's path and out pointers.
    unsafe {
        match volume_information(disk_wide(root)) {
            Ok((label, id)) => {
                let label: Vec<u16> = label.encode_utf16().collect();
                let fs: Vec<u16> = "NTFS".encode_utf16().collect();
                if (!name.is_null() && crate::copy_wide_out(&label, name, name_size) > label.len() as u32)
                    || (!fs_name.is_null() && crate::copy_wide_out(&fs, fs_name, fs_size) > fs.len() as u32)
                {
                    return fail(ERROR_BAD_LENGTH, 0);
                }
                put(serial, id);
                put(max_component, 255);
                put(flags, VOLUME_FLAGS);
                1
            }
            Err(e) => fail(e, 0),
        }
    }
}

pub(crate) extern "win64" fn GetVolumeInformationA(
    root: *const u8,
    name: *mut u8,
    name_size: u32,
    serial: *mut u32,
    max_component: *mut u32,
    flags: *mut u32,
    fs_name: *mut u8,
    fs_size: u32,
) -> i32 {
    // SAFETY: the caller's path and out pointers.
    unsafe {
        match volume_information(disk_narrow(root)) {
            Ok((label, id)) => {
                if (!name.is_null() && crate::copy_narrow_out(label.as_bytes(), name, name_size) > label.len() as u32)
                    || (!fs_name.is_null() && crate::copy_narrow_out(b"NTFS", fs_name, fs_size) > 4)
                {
                    return fail(ERROR_BAD_LENGTH, 0);
                }
                put(serial, id);
                put(max_component, 255);
                put(flags, VOLUME_FLAGS);
                1
            }
            Err(e) => fail(e, 0),
        }
    }
}

/// The mount point holding `p` (with a trailing slash).
fn volume_path(p: &Path) -> Option<PathBuf> {
    let p = std::path::absolute(p).ok()?;
    let mut at = p.as_path();
    while std::fs::metadata(at).is_err() {
        at = at.parent()?;
    }
    let dev = std::fs::metadata(at).ok()?.dev();
    while let Some(parent) = at.parent() {
        if std::fs::metadata(parent).ok()?.dev() != dev {
            break;
        }
        at = parent;
    }
    let mut s = at.as_os_str().to_owned();
    if !s.as_bytes().ends_with(b"/") {
        s.push("/");
    }
    Some(PathBuf::from(s))
}

pub(crate) extern "win64" fn GetVolumePathNameW(name: *const u16, out: *mut u16, size: u32) -> i32 {
    // SAFETY: the caller's path and buffer.
    unsafe {
        let Ok(p) = wide_path(name) else { return fail(ERROR_INVALID_PARAMETER, 0) };
        let Some(v) = volume_path(&p) else { return fail(ERROR_PATH_NOT_FOUND, 0) };
        let w = path::to_wide(&v);
        if crate::copy_wide_out(&w, out, size) > w.len() as u32 {
            return fail(ERROR_FILENAME_EXCED_RANGE, 0);
        }
        1
    }
}

pub(crate) extern "win64" fn GetVolumePathNameA(name: *const u8, out: *mut u8, size: u32) -> i32 {
    // SAFETY: the caller's path and buffer.
    unsafe {
        let Ok(p) = narrow_path(name) else { return fail(ERROR_INVALID_PARAMETER, 0) };
        let Some(v) = volume_path(&p) else { return fail(ERROR_PATH_NOT_FOUND, 0) };
        let b = path::bytes(&v);
        if crate::copy_narrow_out(b, out, size) > b.len() as u32 {
            return fail(ERROR_FILENAME_EXCED_RANGE, 0);
        }
        1
    }
}

// The temporary folder, the current directory, searches.

fn temp_dir() -> Vec<u8> {
    let mut t = path::bytes(&std::env::temp_dir()).to_vec();
    if !t.ends_with(b"/") {
        t.push(b'/');
    }
    t
}

pub(crate) extern "win64" fn GetTempPathW(size: u32, out: *mut u16) -> u32 {
    let w: Vec<u16> = String::from_utf8_lossy(&temp_dir()).encode_utf16().collect();
    // SAFETY: the caller's buffer of `size` units.
    unsafe { crate::copy_wide_out(&w, out, size) }
}

pub(crate) extern "win64" fn GetTempPathA(size: u32, out: *mut u8) -> u32 {
    // SAFETY: the caller's buffer of `size` bytes.
    unsafe { crate::copy_narrow_out(&temp_dir(), out, size) }
}

pub(crate) extern "win64" fn GetTempPath2W(size: u32, out: *mut u16) -> u32 {
    GetTempPathW(size, out)
}

pub(crate) extern "win64" fn GetTempFileNameW(dir: *const u16, prefix: *const u16, unique: u32, out: *mut u16) -> u32 {
    // SAFETY: the caller's strings and MAX_PATH buffer.
    unsafe {
        let Ok(dir) = wide_path(dir) else { return fail(ERROR_DIRECTORY, 0) };
        if out.is_null() {
            return fail(ERROR_INVALID_PARAMETER, 0);
        }
        let prefix: String = crate::wide_string(prefix).unwrap_or_default().chars().take(3).collect();
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let start = if unique != 0 { unique } else { (std::process::id() ^ NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)) & 0xFFFF };
        for i in 0..0x10000u32 {
            let n = if unique != 0 { unique & 0xFFFF } else { ((start + i) & 0xFFFF).max(1) };
            let p = dir.join(format!("{prefix}{n:X}.tmp"));
            if unique == 0 {
                match std::fs::OpenOptions::new().write(true).create_new(true).open(&p) {
                    Ok(_) => {}
                    Err(e) if e.raw_os_error() == Some(libc::EEXIST) => continue,
                    Err(e) => return fail(error_at(&p, &e), 0),
                }
            }
            let w = path::to_wide(&p);
            if w.len() >= MAX_PATH as usize {
                return fail(ERROR_BUFFER_OVERFLOW, 0);
            }
            std::ptr::copy_nonoverlapping(w.as_ptr(), out, w.len());
            out.add(w.len()).write(0);
            return n;
        }
        fail(ERROR_FILE_EXISTS, 0)
    }
}

fn search_path(dirs: Option<String>, file: String, ext: Option<String>) -> Option<PathBuf> {
    let with_ext = |f: &str| match &ext {
        Some(e) if !f.rsplit('/').next().unwrap_or("").contains('.') => format!("{f}{e}"),
        _ => f.to_owned(),
    };
    let file = with_ext(&file.replace('\\', "/"));
    if file.contains('/') {
        let p = path::resolve(Path::new(&path::windows_to_unix(&file)?));
        return p.exists().then_some(p);
    }
    let dirs: Vec<PathBuf> = match dirs {
        Some(list) => list.split(';').filter(|s| !s.is_empty()).filter_map(path::windows_to_unix).collect(),
        None => {
            let mut v = vec![std::env::current_dir().ok()?];
            if let Some(p) = std::env::var_os("PATH") {
                v.extend(std::env::split_paths(&p));
            }
            v
        }
    };
    dirs.into_iter().map(|d| path::resolve(&d.join(&file))).find(|p| p.is_file())
}

pub(crate) extern "win64" fn SearchPathW(dirs: *const u16, file: *const u16, ext: *const u16, size: u32, out: *mut u16, part: *mut *mut u16) -> u32 {
    // SAFETY: the caller's strings and buffer.
    unsafe {
        let Some(file) = crate::wide_string(file) else { return fail(ERROR_INVALID_PARAMETER, 0) };
        let Some(found) = search_path(crate::wide_string(dirs), file, crate::wide_string(ext)) else {
            return fail(ERROR_FILE_NOT_FOUND, 0);
        };
        let w = path::to_wide(&found);
        let n = crate::copy_wide_out(&w, out, size);
        if n == w.len() as u32 && !part.is_null() {
            let at = w.iter().rposition(|&c| c == u16::from(b'/')).map_or(0, |i| i + 1);
            part.write(out.add(at));
        }
        n
    }
}

pub(crate) extern "win64" fn SearchPathA(dirs: *const u8, file: *const u8, ext: *const u8, size: u32, out: *mut u8, part: *mut *mut u8) -> u32 {
    // SAFETY: the caller's strings and buffer.
    unsafe {
        let s = |p: *const u8| crate::narrow(p).map(|b| String::from_utf8_lossy(b).into_owned());
        let Some(file) = s(file) else { return fail(ERROR_INVALID_PARAMETER, 0) };
        let Some(found) = search_path(s(dirs), file, s(ext)) else {
            return fail(ERROR_FILE_NOT_FOUND, 0);
        };
        let b = path::bytes(&found);
        let n = crate::copy_narrow_out(b, out, size);
        if n == b.len() as u32 && !part.is_null() {
            let at = b.iter().rposition(|&c| c == b'/').map_or(0, |i| i + 1);
            part.write(out.add(at));
        }
        n
    }
}

pub(crate) extern "win64" fn SetCurrentDirectoryW(dir: *const u16) -> i32 {
    // SAFETY: the caller's path.
    done(unsafe { wide_path(dir) }.and_then(|p| std::env::set_current_dir(&p).map_err(|e| error_at(&p, &e))))
}

pub(crate) extern "win64" fn SetCurrentDirectoryA(dir: *const u8) -> i32 {
    // SAFETY: the caller's path.
    done(unsafe { narrow_path(dir) }.and_then(|p| std::env::set_current_dir(&p).map_err(|e| error_at(&p, &e))))
}

pub(crate) extern "win64" fn GetCurrentDirectoryW(size: u32, out: *mut u16) -> u32 {
    match std::env::current_dir() {
        // SAFETY: the caller's buffer of `size` units.
        Ok(d) => unsafe { crate::copy_wide_out(&path::to_wide(&d), out, size) },
        Err(e) => fail(crate::win32_from_io(&e), 0),
    }
}

pub(crate) extern "win64" fn GetCurrentDirectoryA(size: u32, out: *mut u8) -> u32 {
    match std::env::current_dir() {
        // SAFETY: the caller's buffer of `size` bytes.
        Ok(d) => unsafe { crate::copy_narrow_out(path::bytes(&d), out, size) },
        Err(e) => fail(crate::win32_from_io(&e), 0),
    }
}

/// An absolute path with `.` and `..` resolved by name, as `GetFullPathName` does.
fn full_path(p: &Path) -> PathBuf {
    let abs = std::path::absolute(p).unwrap_or_else(|_| p.to_owned());
    let mut out = PathBuf::new();
    for c in abs.components() {
        match c {
            std::path::Component::ParentDir => {
                out.pop();
            }
            std::path::Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}

pub(crate) extern "win64" fn GetFullPathNameW(name: *const u16, size: u32, out: *mut u16, part: *mut *mut u16) -> u32 {
    // SAFETY: the caller's string and buffer.
    unsafe {
        let Some(w) = crate::wide(name) else { return fail(ERROR_INVALID_PARAMETER, 0) };
        let Ok(Target::File(p)) = path::from_wide(w) else { return fail(ERROR_INVALID_NAME, 0) };
        let full = path::to_wide(&full_path(&p));
        let n = crate::copy_wide_out(&full, out, size);
        if n == full.len() as u32 && !part.is_null() {
            let at = full.iter().rposition(|&c| c == u16::from(b'/')).map_or(0, |i| i + 1);
            part.write(if at < full.len() { out.add(at) } else { std::ptr::null_mut() });
        }
        n
    }
}

pub(crate) extern "win64" fn GetFullPathNameA(name: *const u8, size: u32, out: *mut u8, part: *mut *mut u8) -> u32 {
    // SAFETY: the caller's string and buffer.
    unsafe {
        let Some(b) = crate::narrow(name) else { return fail(ERROR_INVALID_PARAMETER, 0) };
        let Ok(Target::File(p)) = path::from_narrow(b) else { return fail(ERROR_INVALID_NAME, 0) };
        let full = full_path(&p);
        let full = path::bytes(&full);
        let n = crate::copy_narrow_out(full, out, size);
        if n == full.len() as u32 && !part.is_null() {
            let at = full.iter().rposition(|&c| c == b'/').map_or(0, |i| i + 1);
            part.write(if at < full.len() { out.add(at) } else { std::ptr::null_mut() });
        }
        n
    }
}

/// Windows Error Reporting: no reports are sent, so no file is kept for one.
pub(crate) extern "win64" fn WerRegisterFile(_file: *const u16, _kind: i32, _flags: u32) -> i32 {
    0
}

pub(crate) extern "win64" fn WerUnregisterFile(_file: *const u16) -> i32 {
    0
}

pub(crate) fn exports(out: &mut Vec<crate::GuestExport>) {
    exports!(out, KERNEL;
        GetDiskFreeSpaceExW::win64, GetDriveTypeW::win64, GetLogicalDrives::win64, K32GetMappedFileNameW::win64,
        GetFileAttributesW, GetFileAttributesA, GetFileAttributesExW, GetFileAttributesExA,
        SetFileAttributesW, SetFileAttributesA, DeleteFileW, DeleteFileA,
        CreateDirectoryW, CreateDirectoryA, CreateDirectoryExW, CreateDirectoryExA,
        RemoveDirectoryW, RemoveDirectoryA, MoveFileExW, MoveFileExA, MoveFileW, MoveFileA,
        CopyFileW, CopyFileA, CopyFileExW, CopyFileExA, CopyFile2, ReplaceFileW, ReplaceFileA,
        CreateHardLinkW, CreateSymbolicLinkW,
        FindFirstFileW, FindFirstFileA, FindFirstFileExW, FindFirstFileExA, FindNextFileW, FindNextFileA, FindClose::win64,
        GetDiskFreeSpaceExA, GetDiskFreeSpaceW, GetDiskFreeSpaceA, GetDriveTypeA,
        GetVolumeInformationW, GetVolumeInformationA, GetVolumePathNameW, GetVolumePathNameA,
        GetTempPathW, GetTempPathA, GetTempPath2W, GetTempFileNameW, SearchPathW, SearchPathA,
        SetCurrentDirectoryW, SetCurrentDirectoryA, GetCurrentDirectoryW, GetCurrentDirectoryA,
        GetFullPathNameW, GetFullPathNameA, WerRegisterFile, WerUnregisterFile,
    );
    // `psapi.dll` exports the K32 calls under their old names too.
    exports!(out, &["psapi.dll"]; K32GetMappedFileNameW::win64);
    exports!(out, &["wer.dll"]; WerRegisterFile, WerUnregisterFile);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    #[test]
    fn find_lists_matches_in_any_case_with_dots() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("Saves")).unwrap();
        for n in ["Slot1.SAV", "slot2.sav", "notes.txt"] {
            std::fs::write(dir.path().join("Saves").join(n), b"12345").unwrap();
        }
        let pattern = wide(&format!("{}\\saves\\*.sav", dir.path().display()));
        // SAFETY: a zeroed out structure; our find handle.
        unsafe {
            let mut data: WIN32_FIND_DATAW = std::mem::zeroed();
            let h = FindFirstFileW(pattern.as_ptr(), &mut data);
            assert_ne!(h, INVALID);
            let mut names = vec![String::from_utf16_lossy(&data.cFileName[..data.cFileName.iter().position(|&c| c == 0).unwrap()])];
            assert_eq!(data.nFileSizeLow, 5);
            while FindNextFileW(h, &mut data) != 0 {
                names.push(String::from_utf16_lossy(&data.cFileName[..data.cFileName.iter().position(|&c| c == 0).unwrap()]));
            }
            assert_eq!(sunset_linux_core::last_error(), ERROR_NO_MORE_FILES);
            assert_eq!(names, ["Slot1.SAV", "slot2.sav"]);
            assert_eq!(FindClose(h), 1);
            assert_eq!(FindClose(h), 0);
            let all = wide(&format!("{}\\Saves\\*", dir.path().display()));
            let h = FindFirstFileW(all.as_ptr(), &mut data);
            assert_eq!(data.cFileName[0], u16::from(b'.'));
            assert_eq!(data.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_DIRECTORY);
            FindClose(h);
            let none = wide(&format!("{}\\Saves\\*.xyz", dir.path().display()));
            assert_eq!(FindFirstFileW(none.as_ptr(), &mut data), INVALID);
            assert_eq!(sunset_linux_core::last_error(), ERROR_FILE_NOT_FOUND);
        }
    }

    #[test]
    fn path_calls_report_windows_errors() {
        let dir = tempfile::tempdir().unwrap();
        let sub = wide(&format!("{}\\Sub", dir.path().display()));
        let file = wide(&format!("{}\\SUB\\f.txt", dir.path().display()));
        let moved = wide(&format!("{}\\sub\\F.TXT", dir.path().display()));
        assert_eq!(CreateDirectoryW(sub.as_ptr(), std::ptr::null()), 1);
        assert_eq!(CreateDirectoryW(sub.as_ptr(), std::ptr::null()), 0);
        assert_eq!(sunset_linux_core::last_error(), ERROR_ALREADY_EXISTS);
        std::fs::write(dir.path().join("Sub/f.txt"), b"x").unwrap();
        assert_eq!(GetFileAttributesW(file.as_ptr()), FILE_ATTRIBUTE_ARCHIVE);
        assert_eq!(GetFileAttributesW(sub.as_ptr()), FILE_ATTRIBUTE_DIRECTORY);
        assert_eq!(RemoveDirectoryW(sub.as_ptr()), 0);
        assert_eq!(sunset_linux_core::last_error(), ERROR_DIR_NOT_EMPTY);
        // A rename of the case alone renames.
        assert_eq!(MoveFileExW(file.as_ptr(), moved.as_ptr(), 0), 1);
        assert!(dir.path().join("Sub/F.TXT").exists());
        assert!(!dir.path().join("Sub/f.txt").exists());
        assert_eq!(DeleteFileW(moved.as_ptr()), 1);
        assert_eq!(DeleteFileW(moved.as_ptr()), 0);
        assert_eq!(sunset_linux_core::last_error(), ERROR_FILE_NOT_FOUND);
        assert_eq!(DeleteFileW(sub.as_ptr()), 0);
        assert_eq!(sunset_linux_core::last_error(), ERROR_ACCESS_DENIED);
        assert_eq!(RemoveDirectoryW(sub.as_ptr()), 1);
    }

    #[test]
    fn disks_report_space_and_type() {
        let here = wide("/");
        let (mut caller, mut total, mut free) = (0u64, 0u64, 0u64);
        // SAFETY: a NUL-terminated path and local out values.
        unsafe {
            assert_eq!(GetDiskFreeSpaceExW(here.as_ptr(), &mut caller, &mut total, &mut free), 1);
            assert!(total > 0 && free <= total && caller <= free.max(caller));
            assert_eq!(GetLogicalDrives(), 4);
            let c = wide(r"C:\");
            assert_ne!(GetDriveTypeW(c.as_ptr()), DRIVE_NO_ROOT_DIR);
            let none = wide(r"Q:\");
            assert_eq!(GetDriveTypeW(none.as_ptr()), DRIVE_NO_ROOT_DIR);
        }
    }

    #[test]
    fn a_mapped_file_is_named_and_memory_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("mapped.bin");
        std::fs::write(&p, vec![7u8; 8192]).unwrap();
        let f = std::fs::File::open(&p).unwrap();
        // SAFETY: a private read-only mapping of our own file, unmapped below.
        unsafe {
            use std::os::fd::AsRawFd;
            let at = libc::mmap(std::ptr::null_mut(), 8192, libc::PROT_READ, libc::MAP_PRIVATE, f.as_raw_fd(), 0);
            assert_ne!(at, libc::MAP_FAILED);
            let mut name = [0u16; 512];
            let n = K32GetMappedFileNameW(std::ptr::null_mut(), at.cast::<u8>().add(100).cast(), name.as_mut_ptr(), 512);
            assert_eq!(String::from_utf16_lossy(&name[..n as usize]), p.to_string_lossy());
            let local = 5u64;
            assert_eq!(K32GetMappedFileNameW(std::ptr::null_mut(), (&raw const local).cast(), name.as_mut_ptr(), 512), 0);
            libc::munmap(at, 8192);
        }
    }
}
