// Sunset: changes the title applies by a frame reset (VSync, resolution...) settle before they are given.
// Each such change makes the title rebuild its targets and pools; several in a row (a row clicked
// fast in F1) piled up rebuilds beyond the card's memory and once hung the NVIDIA driver and the
// desktop (user-26, 2026-12-07). The last value is given once the menu has been still for
// SETTLE_MS, and never sooner than SPACING_MS after the reset given before.
// Included by settings.rs (tools/sunset/hooks.py).

const SETTLE_MS: u64 = 1200;
const SPACING_MS: u64 = 3000;
static SUNSET_RESET_PENDING: AtomicBool = AtomicBool::new(false);
static SUNSET_LAST_CHANGE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static SUNSET_LAST_GIVEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

fn sunset_now_ms() -> u64 {
    static START: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    // +1: zero stands for "never"
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64 + 1
}

/// The menu queued a change the title applies by a frame reset.
pub(crate) fn sunset_settle_touched() {
    SUNSET_LAST_CHANGE.store(sunset_now_ms(), Ordering::Release);
    SUNSET_RESET_PENDING.store(true, Ordering::Release);
}

/// True while the queued changes wait: a frame-reset change still settling, or the reset before too recent.
fn sunset_settle_hold() -> bool {
    if !SUNSET_RESET_PENDING.load(Ordering::Acquire) { return false; }
    let now = sunset_now_ms();
    let given = SUNSET_LAST_GIVEN.load(Ordering::Acquire);
    if now < SUNSET_LAST_CHANGE.load(Ordering::Acquire) + SETTLE_MS || (given != 0 && now < given + SPACING_MS) {
        return true;
    }
    SUNSET_RESET_PENDING.store(false, Ordering::Release);
    SUNSET_LAST_GIVEN.store(now, Ordering::Release);
    false
}

/// Frame-reset changes that wait for the next start: VSync always (one change hung the NVIDIA driver
/// even settled, user-28), any while frame generation runs (its feature is made again beside the old).
fn sunset_reset_at_start(key: &str) -> bool {
    key == "sync_interval" || sunset_gpu::dlssfg::running().is_some()
}
