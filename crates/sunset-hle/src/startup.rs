//! The layer's switches read once, before the title runs
//! (`sunset_game::settings::Startup`): skip the intro movies, no aim
//! vignette, no lens flare. The settings file (or its `SUNSET_` variable)
//! gives each its value at [`crate::settings::load`]; what acts on it
//! ([`crate::modules::bink`], `apps/sunset` `effects.rs`) reads it here and
//! says how it went, which the menu shows.
//!
//! Ported from Sunset's F1 rows of the same switches (`SUNSET_SKIP_BINK`,
//! `SUNSET_NO_AIM_VIGNETTE`, `SUNSET_NO_LENS_FLARE`).

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

pub use sunset_game::settings::Startup;

static ON: [AtomicBool; 3] = [const { AtomicBool::new(false) }; 3];
static STATUS: Mutex<[Option<String>; 3]> = Mutex::new([None, None, None]);

/// The settings' value of `which` (on or off).
pub fn ask(which: Startup, on: bool) {
    ON[which.index()].store(on, Ordering::Relaxed);
}

/// Whether `which` is asked for.
pub fn wanted(which: Startup) -> bool {
    ON[which.index()].load(Ordering::Relaxed)
}

/// What became of `which` in this run, for the menu.
pub fn report(which: Startup, line: impl Into<String>) {
    STATUS.lock().unwrap_or_else(|e| e.into_inner())[which.index()] = Some(line.into());
}

/// The line [`report`] gave for `which`, empty if none.
pub fn status(which: Startup) -> String {
    STATUS.lock().unwrap_or_else(|e| e.into_inner())[which.index()].clone().unwrap_or_default()
}
