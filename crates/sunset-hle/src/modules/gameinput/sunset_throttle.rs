//! Sunset: progressive throttle from keys and buttons (a suggestion of a tester, "0 to 100"). A key or
//! a mouse button is all or nothing, where a pad's trigger is pressed gradually: the gas (right
//! trigger) a key gives while driving, and the throttle the left mouse button gives in a pilot's seat,
//! now rise from 0 to 100 % over `SUNSET_THROTTLE_RAMP_MS` (400 by default; 0: at once, as before)
//! and drop at once when let go.
use std::sync::Mutex;
use std::time::Instant;

fn ramp_s() -> f32 {
    static MS: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *MS.get_or_init(|| {
        std::env::var("SUNSET_THROTTLE_RAMP_MS").ok().and_then(|v| v.trim().parse::<f32>().ok()).unwrap_or(400.0).max(0.0)
    }) / 1000.0
}

/// The gas after the ramp, for the asked value `want` (0..1) this poll.
pub(super) fn gas(want: f32) -> f32 {
    static LAST: Mutex<(f32, Option<Instant>)> = Mutex::new((0.0, None));
    let ramp = ramp_s();
    let now = Instant::now();
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    let dt = last.1.map_or(0.0, |t| now.duration_since(t).as_secs_f32()).min(0.1);
    last.1 = Some(now);
    let value = if ramp <= 0.0 || want <= last.0 {
        want
    } else {
        (last.0 + dt / ramp).min(want)
    };
    last.0 = value;
    value
}
