//! Counters of the title's audio event path, and of the output queue, logged
//! once a minute while they change.
//!
//! Why. After run 24 the title's audio frame counter advancing only showed
//! that its lock is free: the title also has a fallback that would look the
//! same from outside, a 100 ms wait on the stream's event that times out,
//! then `Reset` (the pilot's reading). These say which path it is on:
//! spatial update passes (`BeginUpdatingAudioObjects` and
//! `EndUpdatingAudioObjects` pairs) and event signals per second, `Reset`
//! calls (spatial streams and plain clients apart), and timeout-like gaps,
//! where a spatial stream's event was set and no `BeginUpdatingAudioObjects`
//! came within 100 ms. A healthy run shows about 100 passes and 100 signals
//! a second, no `Reset` and no gap. The output queue's dropped and dry frames
//! (`device.rs`) are logged the same way, on a line of their own.
//!
//! Relaxed atomics only, on the title's threads and the clock's; the report
//! runs on the clock thread, after its period is handed over, never under a
//! lock of the stream list or the queue. The first report comes at the first
//! pass, or a minute after the clock first ran if no pass came (the case
//! these counters are for: a title stuck on its timeouts), then one a minute
//! while anything changed. A gap is counted at the Begin that ends it: a
//! title that never begins again shows as no passes, not as a gap.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use super::lock;

static PASSES: AtomicU64 = AtomicU64::new(0);
static SIGNALS: AtomicU64 = AtomicU64::new(0);
static SPATIAL_RESETS: AtomicU64 = AtomicU64::new(0);
static CLIENT_RESETS: AtomicU64 = AtomicU64::new(0);
static GAPS: AtomicU64 = AtomicU64::new(0);
static LONGEST_GAP_US: AtomicU64 = AtomicU64::new(0);

/// What a gap is: the title's own wait for the event.
const GAP: Duration = Duration::from_millis(100);
const EVERY: Duration = Duration::from_secs(60);

static EPOCH: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Nanoseconds since the first call, never 0 (0 means "none" below).
fn now_ns() -> u64 {
    EPOCH.elapsed().as_nanos() as u64 + 1
}

/// A spatial pass ended (`EndUpdatingAudioObjects` after a Begin).
pub(super) fn pass() {
    PASSES.fetch_add(1, Ordering::Relaxed);
}

/// The clock set a stream's event.
pub(super) fn signal() {
    SIGNALS.fetch_add(1, Ordering::Relaxed);
}

/// `Reset` on a spatial stream (`spatial`) or a plain client.
pub(super) fn reset(spatial: bool) {
    if spatial { &SPATIAL_RESETS } else { &CLIENT_RESETS }.fetch_add(1, Ordering::Relaxed);
}

/// A spatial stream's event is about to be set: `since` keeps when the
/// oldest set not yet answered by a Begin was.
pub(super) fn awaiting(since: &AtomicU64) {
    let _ = since.compare_exchange(0, now_ns(), Ordering::Relaxed, Ordering::Relaxed);
}

/// A Begin answers the stream's event: a gap if the oldest unanswered set
/// was more than 100 ms ago.
pub(super) fn answered(since: &AtomicU64) {
    let set = since.swap(0, Ordering::Relaxed);
    if set == 0 {
        return;
    }
    let waited = now_ns().saturating_sub(set);
    if waited > GAP.as_nanos() as u64 {
        GAPS.fetch_add(1, Ordering::Relaxed);
        LONGEST_GAP_US.fetch_max(waited / 1000, Ordering::Relaxed);
    }
}

struct Reporter {
    since: Option<Instant>,
    events: [u64; 6],
    queue: Option<[u64; 3]>,
    first_done: bool,
}

static REPORTER: Mutex<Reporter> = Mutex::new(Reporter { since: None, events: [0; 6], queue: None, first_done: false });

/// From the clock thread every period: logs at the first pass, then once a
/// minute what changed.
pub(super) fn report(now: Instant) {
    let mut r = lock(&REPORTER);
    let since = *r.since.get_or_insert(now);
    let passes = PASSES.load(Ordering::Relaxed);
    let due = now.saturating_duration_since(since) >= EVERY || (!r.first_done && passes != 0);
    if !due {
        return;
    }
    let events = [
        passes,
        SIGNALS.load(Ordering::Relaxed),
        SPATIAL_RESETS.load(Ordering::Relaxed),
        CLIENT_RESETS.load(Ordering::Relaxed),
        GAPS.load(Ordering::Relaxed),
        LONGEST_GAP_US.load(Ordering::Relaxed),
    ];
    let queue = super::device::counts();
    let seconds = now.saturating_duration_since(since).as_secs_f64().max(0.001);
    if events != r.events || !r.first_done {
        let rate = |i: usize| ((events[i] - r.events[i]) as f64 / seconds).round() as u64;
        tracing::info!(
            passes_per_s = rate(0),
            signals_per_s = rate(1),
            passes = events[0],
            signals = events[1],
            spatial_resets = events[2],
            client_resets = events[3],
            gaps_over_100ms = events[4],
            longest_gap_ms = events[5] / 1000,
            seconds = seconds.round() as u64,
            "WASAPI: the title's audio event path"
        );
    }
    if let Some(counts) = queue
        && Some(counts) != r.queue
    {
        let [dropped, dry, underruns] = counts;
        tracing::info!(dropped_frames = dropped, dry_frames = dry, underruns, "WASAPI: the SDL3 output queue (since the device opened)");
    }
    r.first_done = true;
    r.since = Some(now);
    r.events = events;
    r.queue = queue;
}
