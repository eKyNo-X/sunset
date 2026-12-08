//! Sunset: one key (F3) for the performance overlays, in three steps from the start: the small FPS
//! box (`sunset_fps`, the frame rate and its milliseconds), the stats box alone (headed SUNSET),
//! nothing; then the small box again. larp's performance panel stays hidden. Upstream keeps its own
//! keys for each; Sunset routes F3 here (tools/sunset/hooks.py).
use std::sync::atomic::{AtomicU32, Ordering};

/// 0: the small box (as at the start), 1: the stats box, 2: nothing.
static STEP: AtomicU32 = AtomicU32::new(0);

/// The next step.
pub fn cycle() {
    let step = (STEP.load(Ordering::Relaxed) + 1) % 3;
    STEP.store(step, Ordering::Relaxed);
    super::perf::set_size(super::perf::Size::Off);
    super::sunset_fps::set_on(step == 0);
    super::stats::set_shown(step == 1);
}
