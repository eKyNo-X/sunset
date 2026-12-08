//! Sunset Linux: what the F1 menu hands to Windows programs, done the Linux way.
//!
//! - [`open`]: a file or folder handed to the desktop's own program by `xdg-open` (ZIP LOGS'
//!   folder, where Windows starts File Explorer; KEY BINDINGS' `bindings.ini`, where it starts
//!   Notepad). Neither program is there natively (run f1-01 of branch `sunset_linux`: `explorer.exe`
//!   did not start).
//! - [`powershell_words`], [`powershell_vars`]: the restart's command line, which `sunset play`
//!   writes for Windows PowerShell (`SUNSET_MENU_ARGS`, `apps/sunset` play.rs `restart_args`), read
//!   as PowerShell passes it, so `crate::modules::lifecycle::restart_play` starts the play
//!   command directly (no PowerShell on Linux; branch `sunset_linux` cdb74b7 did the same for c8258f9).

use std::ffi::OsString;
use std::path::Path;

/// Hands `path` to `xdg-open`, apart from the game (no standard handles; reaped on a thread of
/// its own, since xdg-open can stay until the program it starts ends).
pub fn open(path: &Path) -> std::io::Result<()> {
    use std::process::Stdio;
    let mut child = std::process::Command::new("xdg-open")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    tracing::info!(pid = child.id(), path = %path.display(), "xdg-open started");
    let _ = std::thread::Builder::new().name("sunset: xdg-open".to_owned()).spawn(move || drop(child.wait()));
    Ok(())
}

/// The arguments PowerShell would pass for an argument line such as `SUNSET_MENU_ARGS`: blanks
/// split words, `'...'` is taken as it is (a doubled quote inside is one quote), `$env:NAME` is
/// that variable's value (nothing when unset).
pub fn powershell_words(line: &str) -> Vec<OsString> {
    let mut words = Vec::new();
    let mut rest = line.trim_start();
    while !rest.is_empty() {
        let mut word = OsString::new();
        while let Some(c) = rest.chars().next().filter(|c| !c.is_whitespace()) {
            if c == '\'' {
                rest = &rest[1..];
                loop {
                    match rest.find('\'') {
                        Some(i) if rest[i + 1..].starts_with('\'') => {
                            word.push(&rest[..=i]);
                            rest = &rest[i + 2..];
                        }
                        Some(i) => {
                            word.push(&rest[..i]);
                            rest = &rest[i + 1..];
                            break;
                        }
                        None => {
                            word.push(rest);
                            rest = "";
                            break;
                        }
                    }
                }
            } else if rest.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("$env:")) {
                let name = &rest[5..];
                let end = name.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(name.len());
                if let Some(value) = std::env::var_os(&name[..end]).filter(|_| end > 0) {
                    word.push(value);
                }
                rest = &name[end..];
            } else {
                word.push(&rest[..c.len_utf8()]);
                rest = &rest[c.len_utf8()..];
            }
        }
        words.push(word);
        rest = rest.trim_start();
    }
    words
}

/// The variables a restart's `then` sets (`$env:SUNSET_X='1'; ` statements, the only form the
/// layer writes); anything else in it is left out.
pub fn powershell_vars(then: &str) -> Vec<(String, OsString)> {
    then.split(';')
        .filter_map(|statement| {
            let statement = statement.trim();
            let assignment = statement.get(5..).filter(|_| statement[..5].eq_ignore_ascii_case("$env:"))?;
            let (name, value) = assignment.split_once('=')?;
            let value = powershell_words(value.trim()).into_iter().next().unwrap_or_default();
            Some((name.trim().to_owned(), value))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The restart passes what PowerShell would for the launcher's arguments: quoted words whole
    /// (a doubled quote is one), a variable's value as one word, blanks between them.
    #[test]
    fn launcher_arguments_are_split_as_powershell_passes_them() {
        // SAFETY: a variable of this test alone.
        unsafe { std::env::set_var("SUNSET_TEST_MENU_WORDS", "/games/it's here/game.exe") };
        let words =
            powershell_words("play $env:SUNSET_TEST_MENU_WORDS --res '1920x1080'  --set 'K=it''s a b' --fps 0 '' $ENV:SUNSET_TEST_UNSET_WORDS");
        assert_eq!(words, ["play", "/games/it's here/game.exe", "--res", "1920x1080", "--set", "K=it's a b", "--fps", "0", "", ""]);
        assert!(powershell_words("  ").is_empty());
    }

    #[test]
    fn a_restarts_then_gives_its_variables() {
        assert_eq!(powershell_vars("$env:SUNSET_PRELOAD='1'; "), [("SUNSET_PRELOAD".to_owned(), OsString::from("1"))]);
        assert_eq!(
            powershell_vars("$env:A='x y'; $ENV:B='it''s';"),
            [("A".to_owned(), OsString::from("x y")), ("B".to_owned(), OsString::from("it's"))]
        );
        assert!(powershell_vars("").is_empty());
        assert!(powershell_vars("Start-Sleep 3").is_empty());
    }
}
