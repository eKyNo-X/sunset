//! What differs between Linux and Windows for the launcher: folders, helper programs, the game's file name.
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

/// The game's file name beside the launcher.
pub const GAME_BIN: &str = if cfg!(windows) { "sunset.exe" } else { "sunset" };

fn env_dir(var: &str) -> PathBuf { PathBuf::from(std::env::var(var).unwrap_or_default()) }

pub fn home_dir() -> PathBuf { env_dir(if cfg!(windows) { "USERPROFILE" } else { "HOME" }) }

/// The launcher's own settings folder (~/.config/sunset, %APPDATA%\sunset).
pub fn config_dir() -> PathBuf {
    if cfg!(windows) { env_dir("APPDATA").join("sunset") } else { home_dir().join(".config/sunset") }
}

/// The profile's default folder (~/.local/share/sunset, %LOCALAPPDATA%\Sunset).
pub fn data_home() -> PathBuf {
    if cfg!(windows) { env_dir("LOCALAPPDATA").join("Sunset") } else { home_dir().join(".local/share/sunset") }
}

/// A helper program, started without a console window on Windows.
pub fn command(program: &str) -> Command {
    #[allow(unused_mut)]
    let mut c = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

/// A developer's build of the game in the source tree, for `profile`.
pub fn dev_build(root: &Path, profile: &str) -> PathBuf {
    if cfg!(windows) { root.join("target").join(profile).join(GAME_BIN) } else { root.join("target/x86_64-unknown-linux-gnu").join(profile).join(GAME_BIN) }
}

/// The game found on the PATH.
pub fn on_path() -> Option<String> {
    let o = if cfg!(windows) { command("where").arg(GAME_BIN).output() } else { command("sh").args(["-c", "command -v sunset"]).output() };
    let p = String::from_utf8_lossy(&o.ok()?.stdout).lines().next()?.trim().to_owned();
    (!p.is_empty()).then_some(p)
}

/// Opens `dir` in a file manager: the first one installed, else whatever the desktop opens folders with.
pub fn open_folder(dir: &Path) {
    if cfg!(windows) {
        let _ = Command::new("explorer").arg(dir).spawn();
        return;
    }
    for fm in ["nemo", "nautilus", "dolphin", "thunar", "pcmanfm", "caja"] {
        let found = command("sh").args(["-c", &format!("command -v {fm}")]).output().is_ok_and(|o| o.status.success());
        if found && Command::new(fm).arg(dir).spawn().is_ok() { return; }
    }
    let _ = Command::new("xdg-open").arg(dir).spawn();
}

/// Year, month, day, hour, minute, second of a time in seconds since 1970 (UTC; days to civil date).
#[cfg_attr(not(windows), allow(dead_code))]
fn civil(secs: u64) -> (i64, u32, u32, u32, u32, u32) {
    let (days, rest) = ((secs / 86_400) as i64, (secs % 86_400) as u32);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d, rest / 3600, rest / 60 % 60, rest % 60)
}

/// Now as `YYYYmmdd-HHMMSS`, for the names of copies and logs (UTC on Windows).
pub fn stamp() -> String {
    if cfg!(windows) {
        let s = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let (y, mo, d, h, mi, se) = civil(s);
        return format!("{y:04}{mo:02}{d:02}-{h:02}{mi:02}{se:02}");
    }
    command("date").arg("+%Y%m%d-%H%M%S").output().ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned()).unwrap_or_default()
}

/// A file time as `dd/mm HH:MM` (UTC on Windows).
pub fn when_text(t: SystemTime) -> String {
    let Ok(d) = t.duration_since(SystemTime::UNIX_EPOCH) else { return "-".into() };
    if cfg!(windows) {
        let (_, mo, day, h, mi, _) = civil(d.as_secs());
        return format!("{day:02}/{mo:02} {h:02}:{mi:02}");
    }
    let out = command("date").arg("-d").arg(format!("@{}", d.as_secs())).arg("+%d/%m %H:%M").output();
    out.ok().map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned()).unwrap_or_default()
}

/// Whether the desktop's main keyboard is a French or Belgian one (Hyprland's devices on Linux, the
/// first preloaded layout on Windows: 040c French, 080c Belgian).
pub fn desktop_azerty() -> bool {
    if cfg!(windows) {
        let out = command("reg").args(["query", r"HKCU\Keyboard Layout\Preload", "/v", "1"]).output().ok();
        let text = out.map(|o| String::from_utf8_lossy(&o.stdout).to_lowercase()).unwrap_or_default();
        return text.contains("040c") || text.contains("080c");
    }
    let out = command("hyprctl").args(["-j", "devices"]).output().ok();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    // the main keyboard's "layout" field; a desktop without hyprctl keeps AZERTY, the user's
    text.split("\"main\": true").next().and_then(|before| before.rsplit("\"layout\": \"").next())
        .map_or(true, |l| l.starts_with("fr") || l.starts_with("be"))
}

/// Copies a folder and everything in it (reflinks where the file system has them, on Linux).
pub fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    if cfg!(windows) {
        std::fs::create_dir_all(to)?;
        for e in std::fs::read_dir(from)? {
            let e = e?;
            let dest = to.join(e.file_name());
            if e.file_type()?.is_dir() { copy_tree(&e.path(), &dest)?; } else { std::fs::copy(e.path(), dest)?; }
        }
        return Ok(());
    }
    let st = Command::new("cp").arg("-a").arg("--reflink=auto").arg(from).arg(to).status()?;
    if st.success() { Ok(()) } else { Err(std::io::Error::other("cp failed")) }
}

/// A font file with Chinese characters (fontconfig's Noto Sans CJK on Linux, Microsoft YaHei on Windows).
pub fn cjk_font() -> Option<String> {
    if cfg!(windows) {
        let p = env_dir("WINDIR").join(r"Fonts\msyh.ttc");
        return p.is_file().then(|| p.display().to_string());
    }
    command("fc-match").args(["-f", "%{file}", "Noto Sans CJK SC"]).output().ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).filter(|p| !p.is_empty())
}

#[cfg(test)]
mod tests {
    #[test]
    fn civil_dates() {
        assert_eq!(super::civil(0), (1970, 1, 1, 0, 0, 0));
        assert_eq!(super::civil(951_782_400), (2000, 2, 29, 0, 0, 0));
        assert_eq!(super::civil(1_796_853_661), (2026, 12, 9, 22, 1, 1));
    }
}
