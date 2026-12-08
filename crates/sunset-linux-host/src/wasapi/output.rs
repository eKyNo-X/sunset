//! The output: one clock for every running stream, and where the sound goes.
//!
//! Windows' audio engine runs one period for all of a device's streams; so
//! does this. A thread of ours wakes every 10 ms (480 frames at 48 kHz) on
//! the monotonic clock, on absolute deadlines so that it does not drift, asks
//! every running stream for its period (a client's committed frames, a
//! spatial stream's last mixed pass), adds them into one 48 kHz stereo float
//! buffer, sets each stream's event, and hands the buffer to `device::sink`,
//! which queues it for SDL3 without ever waiting on it (`device.rs`): the
//! title's events keep this clock's pace, never the sound card's.
//!
//! Events are set while the stream list is locked: once a stream is stopped
//! (its [`Running`] dropped), its event is never set again, so a title may
//! close the event right after releasing the stream (and the handle number
//! may then be reused). Title events are sunset-linux-rt table handles, set with
//! sunset-linux-rt's `SetEvent` (`windows_sys`'s declaration links to it), never by
//! writing to an eventfd. The thread may be started from a title thread,
//! whose GS base it inherits at `clone`: it drops it first, as XAudio2's
//! threads do (`xaudio2::shed_inherited_gs`).
//!
//! A stall of the whole process (a debugger, a swap storm) is not made up in
//! a burst: more than 100 ms late, the clock starts again from now. The
//! thread ends when no stream runs any more (the queue is told it is idle),
//! and starts again with the next. Its first start opens the device, on a
//! thread of its own. After each period it reports the counters once a
//! minute (`stats.rs`).

use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use super::{Format, PERIOD_FRAMES, RATE, device, first_time, lock, stats};

/// What the clock asks of a running stream each period.
pub(super) trait Source: Send + Sync {
    /// Adds this period's frames (48 kHz stereo float, [`PERIOD_FRAMES`] of
    /// them) into `mix`, and returns the event to set after it (0: none).
    fn period(&self, mix: &mut [f32]) -> usize;
}

/// A running stream: its source is asked for a period every 10 ms until
/// this drops. After the drop its event is not set again.
pub(super) struct Running(u64);

impl Drop for Running {
    fn drop(&mut self) {
        lock(&CLOCK).sources.retain(|(id, _)| *id != self.0);
        WAKE.notify_all();
    }
}

struct Clock {
    sources: Vec<(u64, Arc<dyn Source>)>,
    next_id: u64,
    ticking: bool,
}

static CLOCK: Mutex<Clock> = Mutex::new(Clock { sources: Vec::new(), next_id: 1, ticking: false });
static WAKE: Condvar = Condvar::new();

/// Starts asking `source` for a period every 10 ms, and sets `event` at
/// once: a stream that starts is asked for its first buffer.
pub(super) fn start(source: Arc<dyn Source>, event: usize) -> Running {
    let mut clock = lock(&CLOCK);
    let id = clock.next_id;
    clock.next_id += 1;
    clock.sources.push((id, source));
    if !clock.ticking {
        match std::thread::Builder::new().name("wasapi-clock".into()).spawn(tick) {
            Ok(_) => clock.ticking = true,
            Err(error) => tracing::error!(%error, "WASAPI: the clock thread did not start: no audio period will run"),
        }
    }
    drop(clock);
    signal(event);
    Running(id)
}

/// The clock thread.
fn tick() {
    crate::xaudio2::shed_inherited_gs();
    if first_time("clock".into()) {
        tracing::info!(rate = RATE, frames = PERIOD_FRAMES, "WASAPI: the audio clock runs (10 ms periods)");
    }
    device::open();
    let period = Duration::from_millis(10);
    let mut mix = vec![0.0f32; PERIOD_FRAMES * 2];
    let mut next = Instant::now() + period;
    loop {
        let mut clock = lock(&CLOCK);
        loop {
            if clock.sources.is_empty() {
                clock.ticking = false;
                drop(clock);
                device::idle();
                return;
            }
            let now = Instant::now();
            if now >= next {
                break;
            }
            clock = WAKE.wait_timeout(clock, next - now).unwrap_or_else(|e| e.into_inner()).0;
        }
        mix.fill(0.0);
        for (_, source) in &clock.sources {
            let event = source.period(&mut mix);
            signal(event);
        }
        drop(clock);
        device::sink(&mix);
        next += period;
        let now = Instant::now();
        stats::report(now);
        if now.saturating_duration_since(next) > period * 10 {
            next = now + period;
        }
    }
}

/// Sets a title event: a sunset-linux-rt table handle, so sunset-linux-rt's `SetEvent`.
fn signal(event: usize) {
    if event == 0 {
        return;
    }
    stats::signal();
    #[cfg(not(test))]
    // SAFETY: the title's event handle; a stale one only fails (ERROR_INVALID_HANDLE).
    unsafe {
        windows_sys::Win32::System::Threading::SetEvent(event as *mut std::ffi::c_void);
    }
    #[cfg(test)]
    events::set(event);
}

/// The stereo gains of a spatial audio object: a static object by its
/// speaker, as a stereo downmix folds it (the low-frequency one dropped), a
/// dynamic one panned at constant power by its position's azimuth (x right,
/// z back, as Windows' spatial coordinates go).
pub(super) fn gains(kind: u32, position: [f32; 3]) -> (f32, f32) {
    const HALF: f32 = std::f32::consts::FRAC_1_SQRT_2;
    match kind {
        0x2 => (1.0, 0.0),
        0x4 => (0.0, 1.0),
        0x8 | 0x2_0000 => (HALF, HALF),
        0x10 => (0.0, 0.0),
        0x20 | 0x80 | 0x200 | 0x800 | 0x2000 | 0x8000 => (HALF, 0.0),
        0x40 | 0x100 | 0x400 | 0x1000 | 0x4000 | 0x1_0000 => (0.0, HALF),
        _ => {
            let [x, _, z] = position;
            let pan = (x.atan2(-z).sin() + 1.0) * std::f32::consts::FRAC_PI_4;
            (pan.cos(), pan.sin())
        }
    }
}

/// Adds a client's frames (`bytes`, in `format`) into `mix` (stereo float):
/// mono to both sides, the front pair of anything wider.
/// shortcut: a surround client's other channels are dropped.
pub(super) fn add_frames(format: &Format, bytes: &[u8], mix: &mut [f32]) {
    let width = usize::from(format.bits / 8);
    let sample = |b: &[u8]| -> f32 {
        match (format.float, format.bits) {
            (true, _) => f32::from_le_bytes([b[0], b[1], b[2], b[3]]),
            (false, 8) => (f32::from(b[0]) - 128.0) / 128.0,
            (false, 16) => f32::from(i16::from_le_bytes([b[0], b[1]])) / 32_768.0,
            (false, 24) => (i32::from_le_bytes([0, b[0], b[1], b[2]]) >> 8) as f32 / 8_388_608.0,
            _ => i32::from_le_bytes([b[0], b[1], b[2], b[3]]) as f32 / 2_147_483_648.0,
        }
    };
    for (frame, out) in bytes.chunks_exact(format.block()).zip(mix.chunks_exact_mut(2)) {
        let left = sample(&frame[..width]);
        let right = if format.channels > 1 { sample(&frame[width..2 * width]) } else { left };
        out[0] += left;
        out[1] += right;
    }
}

/// Stand-ins for title events in tests (sunset-linux-rt is not linked there):
/// auto-reset, and they keep the times they were set.
#[cfg(test)]
pub(super) mod events {
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, LazyLock, Mutex};
    use std::time::{Duration, Instant};

    use super::lock;

    pub(in super::super) struct Event {
        state: Mutex<(bool, Vec<Instant>)>,
        set: Condvar,
    }

    static EVENTS: LazyLock<Mutex<HashMap<usize, Arc<Event>>>> = LazyLock::new(Default::default);
    static NEXT: AtomicUsize = AtomicUsize::new(0x7E57_0000);

    /// A new event and the handle the code under test sets.
    pub(in super::super) fn new() -> (usize, Arc<Event>) {
        let handle = NEXT.fetch_add(4, Ordering::Relaxed);
        let event = Arc::new(Event { state: Mutex::new((false, Vec::new())), set: Condvar::new() });
        lock(&EVENTS).insert(handle, event.clone());
        (handle, event)
    }

    pub(super) fn set(handle: usize) {
        let event = lock(&EVENTS).get(&handle).cloned();
        if let Some(event) = event {
            let mut state = lock(&event.state);
            state.0 = true;
            state.1.push(Instant::now());
            event.set.notify_all();
        }
    }

    impl Event {
        /// Waits for the event and resets it, as an auto-reset event's
        /// waiter does; false on a timeout.
        pub(in super::super) fn wait(&self, timeout: Duration) -> bool {
            let state = lock(&self.state);
            let (mut state, _) = self.set.wait_timeout_while(state, timeout, |s| !s.0).unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut state.0, false)
        }

        /// When it was set, oldest first.
        pub(in super::super) fn times(&self) -> Vec<Instant> {
            lock(&self.state).1.clone()
        }
    }
}
