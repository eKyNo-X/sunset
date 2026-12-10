//! Sunset: F1's "Skip intro movies" (`skip_intro_movies` in the settings file) at the next start.
//! The title's Bink imports are bound before the settings file is read (`crate::run`), and
//! `sunset_hle::modules::bink` decides from the environment at that binding: so the file's choice
//! becomes `SUNSET_SKIP_INTRO=1` (or `SUNSET_SKIP_BINK=all` for `all`) just before it, unless the
//! environment already says.
use std::path::Path;

/// Reads the settings file's `skip_intro_movies` and sets the variable the movie skipper reads.
pub(crate) fn from_settings(settings: &Path) {
    if std::env::var_os("SUNSET_SKIP_INTRO").is_some() || std::env::var_os("SUNSET_SKIP_BINK").is_some() {
        return;
    }
    let Ok(text) = std::fs::read_to_string(settings) else { return };
    let value = text.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == "skip_intro_movies").then(|| v.trim().to_ascii_lowercase())
    });
    let (var, to) = match value.as_deref() {
        Some("1" | "on") => ("SUNSET_SKIP_INTRO", "1"),
        Some("all") => ("SUNSET_SKIP_BINK", "all"),
        _ => return,
    };
    // SAFETY: at the start, before the title's threads run.
    unsafe { std::env::set_var(var, to) };
    println!("settings       skip_intro_movies: {var}={to}");
}
