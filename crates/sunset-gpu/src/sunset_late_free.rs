//! Sunset: host textures held a while after their last release (`SUNSET_LATE_FREE=<seconds>[,<MB>]`,
//! off by default). On the console the title cuts its textures from memory it owns, so a read of a
//! texture it freed seconds before finds old data; here the freed host texture's memory goes back to
//! the driver and such a late read faults the card (Xid 13, "Fault address is currently unmapped",
//! larp #1181 / #2426, 5 to 10 s after the free in the traces). `HostTexture`'s drop (hooked by
//! tools/sunset/hooks.py) hands its texture here: a reference is kept for the given seconds, at most
//! the given megabytes at once (the oldest let go first, counted as early), then dropped.
//! Every 10 s a line says what is held and what was let go, with the clock vkd3d-proton's address log
//! prints (`vkd3d_t`, CLOCK_MONOTONIC_RAW seconds), so a fault report can be set against it.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Graphics::Direct3D12::ID3D12Resource;

struct Held(Instant, u64, #[allow(dead_code)] ID3D12Resource);
// SAFETY: a D3D12 resource reference is free-threaded; it is only released here.
unsafe impl Send for Held {}

static HELD: Mutex<VecDeque<Held>> = Mutex::new(VecDeque::new());
static BYTES: AtomicU64 = AtomicU64::new(0);
static BY_AGE: AtomicU64 = AtomicU64::new(0);
static EARLY: AtomicU64 = AtomicU64::new(0);
static EARLY_YOUNGEST_MS: AtomicU64 = AtomicU64::new(u64::MAX);
static SAID_AT: AtomicU64 = AtomicU64::new(0);

fn asked() -> Option<(Duration, u64)> {
    static ASKED: OnceLock<Option<(Duration, u64)>> = OnceLock::new();
    *ASKED.get_or_init(|| {
        let v = std::env::var("SUNSET_LATE_FREE").ok()?;
        let mut it = v.split(',').map(str::trim);
        let secs: f64 = it.next()?.parse().ok().filter(|s: &f64| *s > 0.0)?;
        let mb: u64 = it.next().and_then(|m| m.parse().ok()).unwrap_or(512);
        tracing::info!(secs, mb, "SUNSET_LATE_FREE: freed host textures are held before their last release");
        Some((Duration::from_secs_f64(secs), mb << 20))
    })
}

/// Seconds of CLOCK_MONOTONIC_RAW, vkd3d-proton's `vkd3d_get_current_time_ns` clock (0 elsewhere).
fn vkd3d_t() -> f64 {
    #[cfg(unix)]
    {
        unsafe extern "C" {
            fn clock_gettime(clock: i32, ts: *mut [i64; 2]) -> i32;
        }
        let mut ts = [0i64; 2];
        // SAFETY: a timespec of two 64-bit words on x86-64 Linux; CLOCK_MONOTONIC_RAW is 4.
        if unsafe { clock_gettime(4, &mut ts) } == 0 {
            return ts[0] as f64 + ts[1] as f64 * 1e-9;
        }
    }
    0.0
}

/// A host texture's last release: held a while if asked, else nothing to do.
pub(crate) fn hold(texture: &ID3D12Resource, bytes: u64) {
    let Some((age, cap)) = asked() else { return };
    let now = Instant::now();
    let mut held = HELD.lock().unwrap_or_else(|e| e.into_inner());
    held.push_back(Held(now, bytes, texture.clone()));
    let mut total = BYTES.fetch_add(bytes, Relaxed) + bytes;
    while let Some(front) = held.front() {
        let old = now.duration_since(front.0);
        if old >= age {
            BY_AGE.fetch_add(1, Relaxed);
        } else if total > cap {
            EARLY.fetch_add(1, Relaxed);
            EARLY_YOUNGEST_MS.fetch_min(old.as_millis() as u64, Relaxed);
        } else {
            break;
        }
        total -= front.1;
        BYTES.fetch_sub(front.1, Relaxed);
        held.pop_front();
    }
    let count = held.len();
    drop(held);
    let ms = crate::host::now_ms();
    let said = SAID_AT.load(Relaxed);
    if ms >= said + 10_000 && SAID_AT.compare_exchange(said, ms, Relaxed, Relaxed).is_ok() {
        let youngest = EARLY_YOUNGEST_MS.swap(u64::MAX, Relaxed);
        tracing::info!(
            at_ms = ms,
            vkd3d_t = format_args!("{:.3}", vkd3d_t()),
            held = count,
            held_mb = BYTES.load(Relaxed) >> 20,
            let_go_by_age = BY_AGE.swap(0, Relaxed),
            let_go_early = EARLY.swap(0, Relaxed),
            early_youngest_ms = if youngest == u64::MAX { 0 } else { youngest },
            "late free: freed host textures held"
        );
    }
}
