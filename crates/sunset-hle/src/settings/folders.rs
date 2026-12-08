//! The F1 menu's DATA FOLDER and SHADER CACHE FOLDER rows (TOOLS): the
//! picks of `sunset folders`, kept in `%LOCALAPPDATA%\sunset\folders.txt`
//! (`apps/sunset` folders.rs reads them at every start, puts them into the
//! environment as `SUNSET_DATA_DIR` and `SUNSET_CACHE_DIR`, and the first start
//! after a pick copies the data and moves the cache). A row steps through
//! the default and a folder on each of the PC's fixed drives
//! (`X:\sunset-data`, `X:\sunset-cache`, as `sunset folders` suggests them).
//!
//! Ported from Sunset's sunset-gpu/src/host/menu.rs (`folder_choices`,
//! `fixed_drives`, the folder rows), on the file of `sunset folders`.

use std::path::PathBuf;

/// The file's name, in `%LOCALAPPDATA%\sunset` (as `apps/sunset` folders.rs).
const FILE: &str = "folders.txt";

/// A row's variable, the file's key of the folder in use when it was
/// picked, the marker `apps/sunset` sets beside a variable it put there, the
/// default folder's name in `%LOCALAPPDATA%\sunset`, and the suggested
/// folder's name on a drive.
struct Kind {
    var: &'static str,
    move_from: &'static str,
    picked: &'static str,
    default: &'static str,
    on_drive: &'static str,
}

const DATA: Kind = Kind {
    var: "SUNSET_DATA_DIR",
    move_from: "MOVE_DATA_FROM",
    picked: "SUNSET_DATA_DIR_PICKED",
    default: "data",
    on_drive: "sunset-data",
};
const CACHE: Kind = Kind {
    var: "SUNSET_CACHE_DIR",
    move_from: "MOVE_CACHE_FROM",
    picked: "SUNSET_CACHE_DIR_PICKED",
    default: "cache",
    on_drive: "sunset-cache",
};

fn kind(cache: bool) -> &'static Kind {
    if cache { &CACHE } else { &DATA }
}

fn file() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()).map(|base| PathBuf::from(base).join("sunset").join(FILE))
}

/// The file's `KEY=value` lines (the last of a key wins).
fn lines() -> Vec<(String, String)> {
    let text = file().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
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

fn value<'a>(lines: &'a [(String, String)], key: &str) -> &'a str {
    lines.iter().find(|(k, _)| k == key).map_or("", |(_, v)| v.as_str())
}

/// The folder in use in this run.
fn in_use(k: &Kind) -> String {
    match std::env::var_os(k.var).filter(|v| !v.is_empty()) {
        Some(v) => PathBuf::from(v).display().to_string(),
        None => std::env::var_os("LOCALAPPDATA")
            .map(|base| PathBuf::from(base).join("sunset").join(k.default).display().to_string())
            .unwrap_or_default(),
    }
}

/// The variable is set in Windows (not put there from the file), and wins.
fn outside(k: &Kind) -> bool {
    std::env::var_os(k.var).is_some_and(|v| !v.is_empty()) && std::env::var_os(k.picked).is_none_or(|v| v != "1")
}

fn norm(p: &str) -> String {
    format!("{}\\", p.replace('/', "\\").trim_end_matches('\\').to_ascii_lowercase())
}

/// The row's values: the default (`""`), a folder on each fixed drive, and
/// the pick when it is none of those.
fn choices(k: &Kind, pick: &str) -> Vec<String> {
    let mut all = vec![String::new()];
    all.extend(fixed_drives().into_iter().map(|(letter, _)| format!("{letter}:\\{}", k.on_drive)));
    if !pick.is_empty() && !all.iter().any(|c| norm(c) == norm(pick)) {
        all.push(pick.to_owned());
    }
    all
}

/// What the row shows.
pub(super) struct Shown {
    pub(super) value: String,
    pub(super) detail: Option<String>,
    pub(super) changed: bool,
    pub(super) place: Option<(usize, usize)>,
    /// The variable is set in Windows and wins over the pick.
    pub(super) outside: bool,
}

pub(super) fn row(cache: bool) -> Shown {
    let k = kind(cache);
    let lines = lines();
    let pick = value(&lines, k.var);
    let all = choices(k, pick);
    let at = all.iter().position(|c| norm(c) == norm(pick)).unwrap_or(0);
    let now = in_use(k);
    let free = |path: &str| {
        let letter = path.chars().next().map(|c| c.to_ascii_uppercase());
        fixed_drives().into_iter().find(|(l, _)| Some(*l) == letter).map(|(_, gb)| gb)
    };
    // Sunset's texts for the default folders.
    let value = if pick.is_empty() {
        if cache { "DEFAULT CACHE FOLDER" } else { "DEFAULT (APPDATA ON C:)" }.to_owned()
    } else {
        match free(pick) {
            Some(gb) => format!("{} ({gb} GB FREE)", pick.to_ascii_uppercase()),
            None => pick.to_ascii_uppercase(),
        }
    };
    let outside = outside(k);
    let wanted = if pick.is_empty() { None } else { Some(norm(pick)) };
    let changed = !outside && wanted.is_some_and(|w| w != norm(&now));
    let detail = if outside {
        Some(format!("{} IS SET IN WINDOWS AND WINS: {}", k.var, now.to_ascii_uppercase()))
    } else {
        Some(format!("IN USE: {}", now.to_ascii_uppercase()))
    };
    Shown { value, detail, changed, place: Some((at + 1, all.len())), outside }
}

/// Steps the row by `step`, written to the file at once; the note to show.
pub(super) fn step(cache: bool, step: isize) -> String {
    let k = kind(cache);
    let Some(file) = file() else {
        return "NO %LOCALAPPDATA%: NOTHING SAVED".to_owned();
    };
    let mut lines = lines();
    let pick = value(&lines, k.var).to_owned();
    let all = choices(k, &pick);
    let at = all.iter().position(|c| norm(c) == norm(&pick)).unwrap_or(0) as isize;
    let to = all[(at + step).rem_euclid(all.len() as isize) as usize].clone();
    // The other folder may not be inside this one, nor this one inside it.
    let other = kind(!cache);
    let other_pick = value(&lines, other.var).to_owned();
    let other_now = if other_pick.is_empty() { in_use(other) } else { other_pick };
    let this = if to.is_empty() { in_use(k) } else { to.clone() };
    if !to.is_empty() && (norm(&this).starts_with(&norm(&other_now)) || norm(&other_now).starts_with(&norm(&this))) {
        return "NOT SAVED: THE DATA AND CACHE FOLDERS CANNOT BE ONE INSIDE THE OTHER".to_owned();
    }
    lines.retain(|(key, _)| key != k.var);
    lines.push((k.var.to_owned(), to.clone()));
    // The folder in use now, unless an earlier pick has not moved yet.
    if value(&lines, k.move_from).is_empty() {
        let now = in_use(k);
        lines.retain(|(key, _)| key != k.move_from);
        lines.push((k.move_from.to_owned(), now));
    }
    let mut text = String::from("# The folders picked with `sunset folders`. Empty: the default.\r\n");
    for (key, value) in &lines {
        text.push_str(&format!("{key}={value}\r\n"));
    }
    let written = file
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| {
            let new = file.with_extension("txt.new");
            std::fs::write(&new, text)?;
            std::fs::rename(&new, &file)
        });
    match written {
        Ok(()) => {
            println!("settings       menu: {}={to} in {}, moved at the next start", k.var, file.display());
            if outside(k) {
                format!("SAVED, BUT {} SET IN WINDOWS WINS OVER IT", k.var)
            } else {
                "SAVED. THE NEXT START MOVES THE FILES".to_owned()
            }
        }
        Err(e) => {
            tracing::warn!("settings: {} not written ({e})", file.display());
            "COULD NOT SAVE THE FOLDERS".to_owned()
        }
    }
}

/// The PC's fixed drives (no USB sticks, network or CD drives) and their
/// free space in GB (as `apps/sunset` folders.rs).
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
