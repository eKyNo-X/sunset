//! The data and cache folders a player picks (`sunset folders`): where the
//! saves and the settings file go (`SUNSET_DATA_DIR`) and where the shader and
//! image caches go (`SUNSET_CACHE_DIR`), for a PC whose system drive is small.
//! Ported from Sunset's `sunset-core/src/folders.rs` (F1's SUNSET FOLDER and
//! SHADER CACHE FOLDER rows), as a command.
//!
//! The picks are kept in `%LOCALAPPDATA%\sunset\folders.txt`, always there:
//! the data folder cannot say where it is itself. At every start, [`apply`]
//! puts them into the environment as `SUNSET_DATA_DIR` and `SUNSET_CACHE_DIR`,
//! and the first start after a pick moves what was in the old folders: the
//! data is copied (never over a file already there; the old folder is kept
//! until the player deletes it), the cache is moved (renamed on the same
//! drive, else copied and the old one deleted; it is ours and made again
//! when missing). If the data copy fails, that run uses the old folder and
//! the next start retries. A variable set in Windows (`setx SUNSET_DATA_DIR
//! ...`) wins over the file, and then nothing is moved.
//!
//! The file's lines (`KEY=value`):
//! - `SUNSET_DATA_DIR`, `SUNSET_CACHE_DIR`: the picked folders, empty for the
//!   default;
//! - `MOVE_DATA_FROM`, `MOVE_CACHE_FROM`: the folders in use when the pick
//!   was made, until the next start has moved their files.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};

/// The file's name, in `%LOCALAPPDATA%\sunset`.
const FILE: &str = "folders.txt";
const DATA: &str = "SUNSET_DATA_DIR";
const CACHE: &str = "SUNSET_CACHE_DIR";
/// Set beside `SUNSET_DATA_DIR` / `SUNSET_CACHE_DIR` when [`apply`] put it there
/// from the file, so a relaunch (which inherits the environment) reads the
/// file again instead of taking the variable as set in Windows.
const PICKED_DATA: &str = "SUNSET_DATA_DIR_PICKED";
const PICKED_CACHE: &str = "SUNSET_CACHE_DIR_PICKED";
const MOVE_DATA_FROM: &str = "MOVE_DATA_FROM";
const MOVE_CACHE_FROM: &str = "MOVE_CACHE_FROM";

/// `%LOCALAPPDATA%\sunset\folders.txt`.
fn file() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(|base| PathBuf::from(base).join("sunset").join(FILE))
}

/// The file's `KEY=value` lines (the last of a key wins).
fn parse(text: &str) -> Vec<(String, String)> {
    let mut all: Vec<(String, String)> = Vec::new();
    for (k, v) in text.lines().filter_map(|l| l.split_once('=')) {
        let (k, v) = (k.trim().to_owned(), v.trim().to_owned());
        if k.starts_with('#') {
            continue;
        }
        all.retain(|(old, _)| *old != k);
        all.push((k, v));
    }
    all
}

fn value<'a>(lines: &'a [(String, String)], key: &str) -> Option<&'a str> {
    lines.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}

fn set(lines: &mut Vec<(String, String)>, key: &str, value: String) {
    lines.retain(|(k, _)| k != key);
    lines.push((key.to_owned(), value));
}

fn picked(marker: &str) -> bool {
    std::env::var_os(marker).is_some_and(|v| v == "1")
}

/// Set from the outside: present and not put there by [`apply`].
fn outside(var: &str, marker: &str) -> bool {
    std::env::var_os(var).is_some_and(|v| !v.is_empty()) && !picked(marker)
}

fn write_file(file: &Path, lines: &[(String, String)]) -> io::Result<()> {
    let mut text = String::from("# The folders picked with `sunset folders`. Empty: the default.\r\n");
    for (key, value) in lines {
        text.push_str(&format!("{key}={value}\r\n"));
    }
    if let Some(parent) = file.parent() {
        fs::create_dir_all(parent)?;
    }
    let new = file.with_extension("txt.new");
    fs::write(&new, text)?;
    fs::rename(&new, file)
}

/// At a start, before anything reads the folders: puts the picked folders
/// into the environment and, the first start after a pick, moves the old
/// folders' files. Returns lines to show.
///
/// # Safety
/// Sets environment variables: call before any other thread is started.
pub unsafe fn apply() -> Vec<String> {
    let Some(file) = file() else { return Vec::new() };
    let Ok(text) = fs::read_to_string(&file) else { return Vec::new() };
    let mut lines = parse(&text);
    let mut said = Vec::new();
    let data_outside = outside(DATA, PICKED_DATA);
    let cache_outside = outside(CACHE, PICKED_CACHE);
    for (var, marker, from_outside) in [(DATA, PICKED_DATA, data_outside), (CACHE, PICKED_CACHE, cache_outside)] {
        if from_outside {
            continue;
        }
        match value(&lines, var).filter(|v| !v.is_empty()) {
            // SAFETY: the caller's: no other thread yet.
            Some(v) => unsafe {
                std::env::set_var(var, v);
                std::env::set_var(marker, "1");
            },
            // SAFETY: the caller's: no other thread yet.
            None => unsafe {
                std::env::remove_var(var);
                std::env::remove_var(marker);
            },
        }
    }
    // A folder set in Windows decides this run: its move waits.
    let data_from = value(&lines, MOVE_DATA_FROM).filter(|v| !v.is_empty() && !data_outside).map(PathBuf::from);
    let cache_from = value(&lines, MOVE_CACHE_FROM).filter(|v| !v.is_empty() && !cache_outside).map(PathBuf::from);
    if data_from.is_none() && cache_from.is_none() {
        return said;
    }
    let config = match sunset_core::Config::load() {
        Ok(config) => config,
        Err(e) => {
            said.push(format!("folders        not moved: {e:#}"));
            return said;
        }
    };
    let mut changed = false;
    if let Some(from) = data_from {
        let to = &config.data_dir;
        if same(&from, to) || !from.is_dir() {
            changed = true;
        } else {
            said.push(format!("folders        copying the data (saves, settings) from {} to {} ...", from.display(), to.display()));
            match copy_data(&from, to) {
                Ok(()) => {
                    said.push(format!("folders        done; the old folder {} is kept, delete it once all is well", from.display()));
                    changed = true;
                }
                Err(e) => {
                    said.push(format!("folders        copying failed ({e}); {} is used for this run, the next start retries", from.display()));
                    // SAFETY: the caller's: no other thread yet. A relaunch
                    // still reads the pending pick.
                    unsafe {
                        std::env::set_var(DATA, &from);
                        std::env::set_var(PICKED_DATA, "1");
                    }
                }
            }
        }
        if changed {
            lines.retain(|(k, _)| k != MOVE_DATA_FROM);
        }
    }
    if let Some(from) = cache_from {
        if from.is_dir() && !same(&from, &config.cache_dir) {
            said.push(move_cache(&from, &config.cache_dir));
        }
        lines.retain(|(k, _)| k != MOVE_CACHE_FROM);
        changed = true;
    }
    if changed && let Err(e) = write_file(&file, &lines) {
        said.push(format!("folders        could not update {} ({e}); the picks are kept", file.display()));
    }
    said
}

/// `sunset folders`: with no pick, shows the folders in use, the picks and the
/// PC's fixed drives; with one, saves it for the next start. `Some(None)`
/// is the default folder.
pub fn command(data: Option<Option<PathBuf>>, cache: Option<Option<PathBuf>>) -> Result<()> {
    let config = sunset_core::Config::load()?;
    let file = file().context("LOCALAPPDATA is not set: no place for the picks")?;
    let mut lines = fs::read_to_string(&file).map(|t| parse(&t)).unwrap_or_default();
    if data.is_none() && cache.is_none() {
        println!("data folder    {}", config.data_dir.display());
        println!("cache folder   {}", config.cache_dir.display());
        for (key, value) in &lines {
            println!("  {key}={value}");
        }
        println!("fixed drives (pick one with `sunset folders --data X:\\sunset-data` or `--cache X:\\sunset-cache`, `default` for the default):");
        for (letter, free_gb) in fixed_drives() {
            println!("  {letter}:  {free_gb} GB free");
        }
        return Ok(());
    }
    let new_data = data.clone().unwrap_or_else(|| value(&lines, DATA).filter(|v| !v.is_empty()).map(PathBuf::from));
    let new_cache = cache.clone().unwrap_or_else(|| value(&lines, CACHE).filter(|v| !v.is_empty()).map(PathBuf::from));
    for path in new_data.iter().chain(&new_cache) {
        if !path.is_absolute() {
            bail!("{}: give a whole path (with its drive)", path.display());
        }
        sunset_core::ensure_outside_repo(path)?;
    }
    if let (Some(d), Some(c)) = (&new_data, &new_cache)
        && nested(d, c)
    {
        bail!("the data folder and the cache folder cannot be one inside the other");
    }
    for (asked, var, from_key, marker, now) in [
        (data, DATA, MOVE_DATA_FROM, PICKED_DATA, &config.data_dir),
        (cache, CACHE, MOVE_CACHE_FROM, PICKED_CACHE, &config.cache_dir),
    ] {
        let Some(asked) = asked else { continue };
        if outside(var, marker) {
            println!("note           {var} is set in Windows and wins over this pick until it is removed");
        }
        let text = asked.as_ref().map(|p| p.display().to_string()).unwrap_or_default();
        set(&mut lines, var, text);
        // The folder in use now, unless an earlier pick has not moved yet.
        if value(&lines, from_key).is_none_or(str::is_empty) {
            set(&mut lines, from_key, now.display().to_string());
        }
    }
    write_file(&file, &lines).with_context(|| format!("writing {}", file.display()))?;
    println!("saved to {}; the next start uses the folders and moves their files", file.display());
    Ok(())
}

fn norm(p: &Path) -> String {
    format!("{}\\", p.to_string_lossy().replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase())
}

fn same(a: &Path, b: &Path) -> bool {
    norm(a) == norm(b)
}

/// One folder inside the other (or the same).
fn nested(a: &Path, b: &Path) -> bool {
    let (a, b) = (norm(a), norm(b));
    a.starts_with(&b) || b.starts_with(&a)
}

/// Copies the old data folder's files into the new one, never over a file
/// already there; the old one stays.
fn copy_data(from: &Path, to: &Path) -> io::Result<()> {
    if nested(from, to) {
        return Err(io::Error::other("one folder is inside the other"));
    }
    copy_tree(from, to)
}

/// Copies `from` (a file or a folder) to `to`, keeping any file already at `to`.
fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    let kind = fs::symlink_metadata(from)?.file_type();
    if kind.is_dir() {
        fs::create_dir_all(to)?;
        for entry in fs::read_dir(from)? {
            let entry = entry?;
            copy_tree(&entry.path(), &to.join(entry.file_name()))?;
        }
    } else if kind.is_file() && !to.exists() {
        // Through a new name: a copy cut short never stands as the file.
        let part = to.with_extension("sunset-copy");
        fs::copy(from, &part).map_err(|e| io::Error::new(e.kind(), format!("copying {}: {e}", from.display())))?;
        fs::rename(&part, to)?;
    }
    // Links are left out: the folder holds none of ours.
    Ok(())
}

fn is_empty_dir(p: &Path) -> bool {
    fs::read_dir(p).map_or(true, |mut d| d.next().is_none())
}

/// Moves the cache: renamed on the same drive, else copied, then the old
/// one deleted. A new folder that already holds files is used as it is and
/// the old one kept.
fn move_cache(from: &Path, to: &Path) -> String {
    if nested(from, to) {
        return format!("folders        cache: {} and {} are one inside the other; not moved", from.display(), to.display());
    }
    if to.exists() && !is_empty_dir(to) {
        return format!("folders        cache: {} already holds files and is used as it is; the old cache {} is kept", to.display(), from.display());
    }
    if let Some(parent) = to.parent()
        && let Err(e) = fs::create_dir_all(parent)
    {
        return format!("folders        cache: could not make {} ({e}); the old cache {} is kept", parent.display(), from.display());
    }
    let _ = fs::remove_dir(to);
    if fs::rename(from, to).is_ok() {
        return format!("folders        cache moved from {} to {}", from.display(), to.display());
    }
    println!("folders        cache: copying {} to {} (another drive: this can take a few minutes) ...", from.display(), to.display());
    match copy_tree(from, to) {
        Ok(()) => match fs::remove_dir_all(from) {
            Ok(()) => format!("folders        cache moved to {}", to.display()),
            Err(e) => format!("folders        cache copied to {}; the old one at {} could not all be deleted ({e})", to.display(), from.display()),
        },
        Err(e) => format!("folders        cache: copying to {} failed ({e}); what is missing is made again; the old cache {} is kept", to.display(), from.display()),
    }
}

/// The PC's fixed drives (no USB sticks, network or CD drives) and their
/// free space in GB.
fn fixed_drives() -> Vec<(char, u64)> {
    use windows_sys::Win32::Storage::FileSystem::{GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives};
    const DRIVE_FIXED: u32 = 3;
    // SAFETY: no arguments.
    let mask = unsafe { GetLogicalDrives() };
    let mut all = Vec::new();
    for i in 0..26u8 {
        if mask & (1 << i) == 0 {
            continue;
        }
        let letter = (b'A' + i) as char;
        let root: Vec<u16> = format!("{letter}:\\").encode_utf16().chain([0]).collect();
        // SAFETY: a NUL-terminated root path of ours.
        if unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_FIXED {
            continue;
        }
        let mut free = 0u64;
        // SAFETY: as above; one out value of ours, the others may be null.
        if unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut free, std::ptr::null_mut(), std::ptr::null_mut()) } == 0 {
            continue;
        }
        all.push((letter, free >> 30));
    }
    all
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_line_of_a_key_wins_and_comments_are_skipped() {
        let lines = parse("# x\r\nSUNSET_DATA_DIR=C:\\a\r\nSUNSET_DATA_DIR=D:\\sunset\r\nSUNSET_CACHE_DIR=\r\n");
        assert_eq!(value(&lines, DATA), Some("D:\\sunset"));
        assert_eq!(value(&lines, CACHE), Some(""));
        assert_eq!(lines.len(), 2);
    }

    #[test]
    fn folders_compare_without_case_or_a_last_slash() {
        assert!(same(Path::new(r"D:\Sunset\"), Path::new(r"d:\sunset")));
        assert!(nested(Path::new(r"D:\sunset"), Path::new(r"D:\sunset\cache")));
        assert!(!nested(Path::new(r"D:\sunset"), Path::new(r"D:\sunset-cache")));
    }
}
