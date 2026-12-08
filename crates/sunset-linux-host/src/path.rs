//! Windows paths on Linux.
//!
//! Every path a caller passes is one of: a Linux path Sunset made from its own
//! `std::path` (`/home/..`, wide through `encode_wide`); a title path that
//! `sunset-hle`'s `files` module rewrote from a console drive to the folder
//! behind it, which keeps the title's backslashes after a Linux root
//! (`/games/title\data\x.pak`), or the verbatim form it takes from 248
//! characters on (`\\?\/games/title\data\x.pak`); or a plain Windows path.
//! [`windows_to_unix`] turns all of them into a Linux path: the `\\?\` and
//! `\??\` prefixes go, `\` becomes `/`, `C:` is the root (the one drive
//! `GetLogicalDrives` reports), and `\\.\pipe\name` is a named pipe of this
//! process (`files`). Another drive letter is not found, as an unmapped drive
//! is on Windows.
//!
//! Then the case: btrfs and ext4 tell `Data.pak` from `data.pak`, Windows
//! does not, and the title asks for its files in whatever case its code
//! spells them. [`resolve`] first tries the path as it is (one `lstat`, the
//! case of every path Sunset makes and of most title paths); only when that
//! misses does it walk the components, looking each one up without regard
//! to case in a listing of its directory. Listings are cached per directory
//! and checked against the directory's modification time (which every
//! creation, removal or rename inside it changes), so a miss costs one
//! `stat` per component once the listings are warm. Case is folded one
//! character to one, as Windows' upcase table does (`ß` stays `ß`, where
//! `str::to_uppercase` would make it `SS`).
//!
//! shortcut: two entries of one directory that differ only in case (possible
//! on Linux) resolve to the one that sorts first; Windows' removal of
//! trailing dots and spaces from components (`"name."` is `"name"`) and
//! 8.3 short names are not done.

use std::collections::HashMap;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

use windows_sys::Win32::Foundation::{ERROR_BAD_NETPATH, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};

/// What a Windows path names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Target {
    /// A file or directory (not resolved for case yet).
    File(PathBuf),
    /// `\\.\pipe\<name>`, the name lower-cased (pipe names ignore case).
    Pipe(String),
    /// `NUL`, `\\.\NUL`: `/dev/null`.
    Null,
    /// `CONIN$` (0) or `CONOUT$` (1).
    Console(i32),
}

/// The Linux path for a Windows path given as UTF-16 (lossy for unpaired
/// surrogates), or the Win32 error Windows gives for it.
pub(crate) fn from_wide(path: &[u16]) -> Result<Target, u32> {
    parse(&String::from_utf16_lossy(path))
}

/// As [`from_wide`], for a narrow path in the ANSI code page (UTF-8 here).
pub(crate) fn from_narrow(path: &[u8]) -> Result<Target, u32> {
    parse(&String::from_utf8_lossy(path))
}

/// The Linux path for a Windows path: `None` for one that names no file
/// (a pipe, a device, a drive other than `C:`). Public for the other lots
/// (the loader maps the title's DLLs from paths it is given).
pub fn windows_to_unix(path: &str) -> Option<PathBuf> {
    match parse(path) {
        Ok(Target::File(p)) => Some(p),
        _ => None,
    }
}

fn parse(text: &str) -> Result<Target, u32> {
    if text.is_empty() {
        return Err(ERROR_PATH_NOT_FOUND);
    }
    let unified = text.replace('\\', "/");
    let mut rest = unified.as_str();
    // The device namespace: pipes and devices.
    if let Some(device) = rest.strip_prefix("//./") {
        let lower = device.to_ascii_lowercase();
        if let Some(name) = lower.strip_prefix("pipe/") {
            return Ok(Target::Pipe(name.to_owned()));
        }
        match lower.as_str() {
            "nul" => return Ok(Target::Null),
            "conin$" => return Ok(Target::Console(0)),
            "conout$" => return Ok(Target::Console(1)),
            _ => {}
        }
        if !is_drive(device) {
            // `\\.\PhysicalDrive0`, `\\.\HID#...`: no such device here.
            return Err(ERROR_FILE_NOT_FOUND);
        }
        rest = device;
    } else if let Some(verbatim) = rest.strip_prefix("//?/").or_else(|| rest.strip_prefix("/??/")) {
        if verbatim.len() >= 4 && verbatim[..4].eq_ignore_ascii_case("unc/") {
            return Err(ERROR_BAD_NETPATH);
        }
        rest = verbatim;
    } else if rest.starts_with("//") {
        // A UNC path: no network shares.
        return Err(ERROR_BAD_NETPATH);
    }
    let path = if is_drive(rest) {
        if !rest[..1].eq_ignore_ascii_case("c") {
            return Err(ERROR_PATH_NOT_FOUND);
        }
        // `C:`, `C:\x` and the drive-relative `C:x` all start at the root.
        format!("/{}", rest[2..].trim_start_matches('/'))
    } else {
        rest.to_owned()
    };
    // Reserved device names, as the last component.
    let last = path.rsplit('/').next().unwrap_or("");
    if last.eq_ignore_ascii_case("nul") {
        return Ok(Target::Null);
    }
    if last.eq_ignore_ascii_case("conin$") {
        return Ok(Target::Console(0));
    }
    if last.eq_ignore_ascii_case("conout$") {
        return Ok(Target::Console(1));
    }
    Ok(Target::File(PathBuf::from(path)))
}

fn is_drive(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':'
}

/// `path` with each component in the case the file system has it: the
/// path itself when it exists as given; else, component by component, the
/// entry that matches without regard to case, as far as entries exist.
/// The rest is kept as given (a file about to be made, or one that is not
/// there: the caller's open then fails as it would have).
pub fn resolve(path: &Path) -> PathBuf {
    if std::fs::symlink_metadata(path).is_ok() {
        return path.to_owned();
    }
    let mut out = PathBuf::new();
    let mut components = path.components();
    for component in components.by_ref() {
        match component {
            Component::Normal(name) => {
                let candidate = out.join(name);
                if std::fs::symlink_metadata(&candidate).is_ok() {
                    out = candidate;
                    continue;
                }
                match lookup(&out, name) {
                    Some(actual) => out.push(actual),
                    None => {
                        out.push(name);
                        break;
                    }
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out.extend(components);
    out
}

/// Whether `path`'s parent directory exists (after case resolution): what
/// tells `ERROR_PATH_NOT_FOUND` from `ERROR_FILE_NOT_FOUND` for a missing file.
pub(crate) fn parent_exists(path: &Path) -> bool {
    match path.parent() {
        None => true,
        Some(p) if p.as_os_str().is_empty() => true,
        Some(p) => std::fs::metadata(p).is_ok_and(|m| m.is_dir()),
    }
}

/// `ERROR_FILE_NOT_FOUND` or `ERROR_PATH_NOT_FOUND` for a missing `path`.
pub(crate) fn not_found(path: &Path) -> u32 {
    if parent_exists(path) { ERROR_FILE_NOT_FOUND } else { ERROR_PATH_NOT_FOUND }
}

/// Windows' case folding for one character: its single upper-case form,
/// itself when it has none or several.
pub(crate) fn fold_char(c: char) -> char {
    let mut upper = c.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(u), None) => u,
        _ => c,
    }
}

/// A name folded for comparison; `None` for a name that is not UTF-8 (only
/// ever matched exactly).
pub(crate) fn fold(name: &OsStr) -> Option<String> {
    name.to_str().map(|s| s.chars().map(fold_char).collect())
}

/// One directory's entries by folded name, with the stamp they were read at.
struct Listing {
    stamp: (i64, i64, u64),
    names: HashMap<String, OsString>,
}

/// Listings by directory. Bounded: cleared whole past [`MOST_LISTINGS`].
static LISTINGS: Mutex<Option<HashMap<PathBuf, Arc<Listing>>>> = Mutex::new(None);
const MOST_LISTINGS: usize = 4096;

/// The entry of `dir` whose name matches `name` without regard to case.
fn lookup(dir: &Path, name: &OsStr) -> Option<OsString> {
    let key = fold(name)?;
    let shown = if dir.as_os_str().is_empty() { Path::new(".") } else { dir };
    let meta = std::fs::metadata(shown).ok()?;
    let stamp = (meta.mtime(), meta.mtime_nsec(), meta.ino());
    let listing = {
        let mut cache = LISTINGS.lock().unwrap_or_else(|e| e.into_inner());
        let cache = cache.get_or_insert_with(HashMap::new);
        match cache.get(dir) {
            Some(listing) if listing.stamp == stamp => listing.clone(),
            _ => {
                let listing = Arc::new(read_listing(shown, stamp)?);
                if cache.len() >= MOST_LISTINGS {
                    cache.clear();
                }
                cache.insert(dir.to_owned(), listing.clone());
                listing
            }
        }
    };
    listing.names.get(&key).cloned()
}

fn read_listing(dir: &Path, stamp: (i64, i64, u64)) -> Option<Listing> {
    let mut entries: Vec<OsString> = std::fs::read_dir(dir).ok()?.filter_map(|e| e.ok().map(|e| e.file_name())).collect();
    entries.sort();
    let mut names = HashMap::with_capacity(entries.len());
    for entry in entries {
        if let Some(key) = fold(&entry) {
            names.entry(key).or_insert(entry);
        }
    }
    Some(Listing { stamp, names })
}

/// One element of a search mask, after Windows' DOS rewrite of `*`, `?` and
/// `.` (from the macOS port's `host_posix/files.rs`).
#[derive(Clone, Copy, PartialEq)]
enum Mask {
    Char(char),
    /// `*`: any run of characters.
    Star,
    /// `<`: any run that ends at or before the name's last `.` (`*` before a final `.`).
    DosStar,
    /// `>`: one character, or none at a `.` or the end of the name (every `?`).
    DosQm,
    /// `"`: a `.`, or nothing at the end of the name (a `.` before `*` or `?`).
    DosDot,
}

/// The mask `FindFirstFile` hands the file system for `pattern`: trailing
/// dots and spaces dropped, a `.` before `*` or `?` that may match the end of
/// the name, `?` that may match nothing at a `.` or the end, and a `*` that
/// ended in dropped dots stopping at the last `.`. The three DOS wildcards
/// may also be written as `<`, `>` and `"`.
fn dos_mask(pattern: &[char]) -> Vec<Mask> {
    let no_ext = pattern.last() == Some(&'.');
    let len = pattern.len() - pattern.iter().rev().take_while(|&&c| c == '.' || c == ' ').count();
    let p = &pattern[..len];
    let mut mask: Vec<Mask> = p
        .iter()
        .enumerate()
        .map(|(i, &c)| match c {
            '.' if matches!(p.get(i + 1), Some('*' | '?')) => Mask::DosDot,
            '?' | '>' => Mask::DosQm,
            '*' => Mask::Star,
            '<' => Mask::DosStar,
            '"' => Mask::DosDot,
            c => Mask::Char(c),
        })
        .collect();
    if no_ext && let Some(last) = mask.last_mut() && *last == Mask::Star {
        *last = Mask::DosStar;
    }
    mask
}

/// Whether `name` matches a mask from [`dos_mask`], without regard to case.
fn mask_matches(mask: &[Mask], name: &[char]) -> bool {
    let Some((&m, rest)) = mask.split_first() else {
        return name.is_empty();
    };
    match m {
        Mask::Char(c) => name.split_first().is_some_and(|(n, tail)| fold_char(c) == fold_char(*n) && mask_matches(rest, tail)),
        Mask::Star => (0..=name.len()).any(|i| mask_matches(rest, &name[i..])),
        Mask::DosStar => {
            // It may take the last `.` but nothing of the extension after it.
            let end = name.iter().rposition(|&c| c == '.').map_or(name.len(), |d| d + 1);
            (0..=end).any(|i| mask_matches(rest, &name[i..]))
        }
        Mask::DosQm => match name.first() {
            None => mask_matches(rest, name),
            Some('.') => {
                // Nothing at a `.`, unless the run of `?` ends the mask: then it takes the `.`.
                let after = &rest[rest.iter().take_while(|&&m| m == Mask::DosQm).count()..];
                if after.is_empty() { mask_matches(after, &name[1..]) } else { mask_matches(after, name) }
            }
            Some(_) => mask_matches(rest, &name[1..]),
        },
        Mask::DosDot => match name.split_first() {
            None => mask_matches(rest, name),
            Some(('.', tail)) => mask_matches(rest, tail),
            Some(_) => false,
        },
    }
}

/// Whether `name` matches a `FindFirstFile` pattern as Windows matches long
/// names, without regard to case: `*.*` matches every name, `a.*` also `a`,
/// `*.` only names without an extension.
pub(crate) fn wildcard(pattern: &str, name: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let name: Vec<char> = name.chars().collect();
    // The file system matches `..` as `.`.
    let name = if name == ['.', '.'] { &name[..1] } else { &name[..] };
    mask_matches(&dos_mask(&pattern), name)
}

/// A Linux path as UTF-16, as `encode_wide` gives it (lossy for non-UTF-8).
pub(crate) fn to_wide(path: &Path) -> Vec<u16> {
    path.to_string_lossy().encode_utf16().collect()
}

/// The bytes of a path (for C strings).
pub(crate) fn bytes(path: &Path) -> &[u8] {
    path.as_os_str().as_bytes()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(s: &str) -> PathBuf {
        match parse(s) {
            Ok(Target::File(p)) => p,
            other => panic!("{s}: {other:?}"),
        }
    }

    #[test]
    fn sunset_and_title_paths_become_linux_paths() {
        assert_eq!(file("/home/user/cache/x.bin"), Path::new("/home/user/cache/x.bin"));
        assert_eq!(file(r"/games/title\data\x.pak"), Path::new("/games/title/data/x.pak"));
        assert_eq!(file(r"\\?\/games/title\data\x.pak"), Path::new("/games/title/data/x.pak"));
        assert_eq!(file(r"C:\Users\x"), Path::new("/Users/x"));
        assert_eq!(file("c:"), Path::new("/"));
        assert_eq!(file(r"relative\file.txt"), Path::new("relative/file.txt"));
        assert_eq!(parse(r"Q:\x"), Err(ERROR_PATH_NOT_FOUND));
        assert_eq!(parse(r"\\server\share\x"), Err(ERROR_BAD_NETPATH));
        assert_eq!(parse(r"\\?\UNC\server\share"), Err(ERROR_BAD_NETPATH));
        assert_eq!(parse(r"\\.\pipe\Sunset-Warm-1"), Ok(Target::Pipe("sunset-warm-1".into())));
        assert_eq!(parse(r"\\.\HID#VID_054C"), Err(ERROR_FILE_NOT_FOUND));
        assert_eq!(parse("NUL"), Ok(Target::Null));
        assert_eq!(parse(r"C:\dir\nul"), Ok(Target::Null));
        assert_eq!(parse("CONOUT$"), Ok(Target::Console(1)));
        assert_eq!(parse(""), Err(ERROR_PATH_NOT_FOUND));
        assert_eq!(windows_to_unix(r"\\?\C:\a\b"), Some(PathBuf::from("/a/b")));
    }

    #[test]
    fn paths_resolve_without_regard_to_case() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("Data/Levels")).unwrap();
        std::fs::write(root.join("Data/Levels/Big.pak"), b"x").unwrap();
        // As given: untouched.
        let exact = root.join("Data/Levels/Big.pak");
        assert_eq!(resolve(&exact), exact);
        // Any case finds it.
        assert_eq!(resolve(&root.join("data/LEVELS/big.pak")), exact);
        // A missing last component keeps its spelling under the resolved parent.
        assert_eq!(resolve(&root.join("DATA/levels/New.bin")), root.join("Data/Levels/New.bin"));
        // A missing middle keeps the rest as given.
        assert_eq!(resolve(&root.join("data/nope/BIG.pak")), root.join("Data/nope/BIG.pak"));
        // A file made after the listing was cached is found: the directory's stamp changed.
        std::fs::write(root.join("Data/Levels/Later.dat"), b"y").unwrap();
        assert_eq!(resolve(&root.join("data/levels/LATER.DAT")), root.join("Data/Levels/Later.dat"));
        // Folding is one to one: `ß` does not match `SS`.
        std::fs::write(root.join("straße"), b"z").unwrap();
        assert_eq!(resolve(&root.join("STRASSE")), root.join("STRASSE"));
        assert_eq!(resolve(&root.join("STRAßE")), root.join("straße"));
    }

    #[test]
    fn wildcards_follow_the_dos_rules_for_dots() {
        // What FindFirstFile on Windows gives for these long names.
        let names = [".", "..", "a", "aa", "a.a", "a..a", "a.a.a", ".a", "readme", "x.txt"];
        let matches = |p: &str| -> Vec<&str> { names.iter().copied().filter(|n| wildcard(p, n)).collect() };
        assert_eq!(matches("*.*"), names);
        assert_eq!(matches("aa.*"), ["aa"]);
        assert_eq!(matches("README.*"), ["readme"]);
        assert_eq!(matches("*."), [".", "..", "a", "aa", "readme"]);
        assert_eq!(matches("a*."), ["a", "aa"]);
        assert_eq!(matches("?"), [".", "..", "a"]);
        assert_eq!(matches("??."), [".", "..", "a", "aa"]);
        assert_eq!(matches("?.??."), [".", "..", "a", "a.a", ".a"]);
        assert_eq!(matches("*.a"), ["a.a", "a..a", "a.a.a", ".a"]);
        assert_eq!(matches("*..*"), [".", "..", "a..a"]);
        assert_eq!(matches("*.TXT"), ["x.txt"]);
        assert_eq!(matches("<.a"), ["a.a", "a..a", "a.a.a", ".a"]);
        assert_eq!(matches(r#"a"*"a"#), ["a..a", "a.a.a"]);
    }

    #[test]
    fn missing_files_and_missing_folders_are_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(not_found(&dir.path().join("none")), ERROR_FILE_NOT_FOUND);
        assert_eq!(not_found(&dir.path().join("none/none")), ERROR_PATH_NOT_FOUND);
    }
}
