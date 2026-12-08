//! Where the clock's mix goes: SDL3 (`crate::audio`, the output XAudio2
//! plays Bink through), behind a bounded queue, so that the title keeps our
//! clock and never SDL's.
//!
//! Why a queue. The title's audio thread is fragile about time, as the pilot
//! read it after run 24 (the first native run into the game world, its audio
//! engine on our clock): it waits 100 ms for the stream's event, calls `Reset`
//! on a timeout, and rebuilds its whole audio after four timeouts or a failed
//! `Reset`. So the clock (`output.rs`) stays our monotonic 10 ms one and
//! never waits on SDL: it hands each period to [`sink`], which only copies it
//! into [`Queue`]. SDL's own thread drains the queue from the stream's
//! callback (`audio::Sdl`), at the device's pace and in the device's chunk
//! size. `SDL_PutAudioStreamData` from the clock thread was not used: it
//! can only add data, never drop the oldest, and SDL3 makes a stream
//! thread-safe with a lock of its own, which (supposed, not read in SDL's
//! source nor measured) its device thread holds while it pulls and converts.
//! A queue of ours does not depend on how long SDL holds anything.
//!
//! The clock thread never blocks here: it takes the queue's lock with
//! `try_lock`, and when SDL's thread holds it (for one copy of at most
//! 10 ms) the period waits in a spill buffer only the clock thread touches,
//! handed over with the next period. Nothing under the queue's lock calls
//! SDL, logs or allocates.
//!
//! Two clocks drift (ours, the sound card's crystal), and SDL may stall
//! (a suspended sink): when the queue is full the oldest frames go, counted
//! as dropped; when SDL asks for more than there is, the rest is silence,
//! counted as dry, and the queue first refills a cushion before it plays
//! again. While no stream runs (the clock thread has ended), SDL's pulls get
//! silence that is not counted: idle is not dry. Before SDL's first pull
//! after a start, neither the cushion's silence nor what the full queue
//! drops is counted either: SDL has not fallen behind, it has not started.
//! Once the cushion is there, the queue plays from it and drops what piled
//! up beyond it (not counted after a start, counted after an underrun): the
//! queue's level is the latency it adds, and it would keep the level it
//! started at.
//!
//! The cushion's size, measured on the user's PipeWire (2026-12-05, under
//! the run's `unshare --user --map-current-user --net`, driver `pipewire`):
//! SDL's callback comes every 21.3 ms (PipeWire's 1024-frame quantum at
//! 48 kHz) and takes two or three of our 10 ms passes at once (three on the
//! first call and on every eighth); the device opens in 15 to 36 ms; SDL's
//! first pull sometimes comes ~180 ms after the open (3 of 18 runs). With a
//! 40 ms cushion, one 3 s run of six had an underrun just after the start
//! (the first call's three passes left one); with 60 ms, six runs of 10 s
//! had no dropped or dry frame (`the_clock_plays_silence_through_the_default_device`).
//! The counts are logged once a minute while they change (`stats.rs`).
//!
//! The device is opened once per process, on a thread of ours, the first
//! time the clock starts: `SDL_InitSubSystem` and the device open talk to the
//! sound server and may take longer than a period. Until it is open the clock
//! drops its periods, as it did when the output was silent (57d01bf). If SDL3
//! is missing or opens no device (no sound server reachable), the reason is
//! logged once and the clock stays silent for the rest of the run: the title
//! sees exactly what it saw with 57d01bf. Tests never open a device.
//!
//! No resampling and no volume of ours: the stream is 48 kHz stereo float,
//! SDL converts to the device's format, and the title mixes its own levels.
//!
//! shortcut: the cushion (60 ms) is sized on PipeWire's default quantum
//! only; a device that pulls bigger chunks (a larger quantum, ALSA with a
//! long buffer) would underrun and refill until it is made larger. The
//! queue's bound (120 ms) is picked, not measured.

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex, TryLockError};

use super::{PERIOD_FRAMES, RATE, lock};

/// What SDL waits for before it plays: 6 periods (see the module notes).
const CUSHION_FRAMES: usize = 6 * PERIOD_FRAMES;
/// The most the queue holds: 12 periods, the latency it adds at worst.
const CAPACITY_FRAMES: usize = 12 * PERIOD_FRAMES;
const CHANNELS: usize = 2;

/// A bounded queue of interleaved stereo float frames: one producer (the
/// clock) that never blocks, one consumer (SDL's thread).
pub(super) struct Queue {
    ring: Mutex<Ring>,
    /// Frames the producer could not hand over because the consumer held
    /// the ring; only the producer takes this lock.
    spill: Mutex<Vec<f32>>,
    /// In samples.
    capacity: usize,
    cushion: usize,
    /// Frames dropped, oldest first, when the queue was full.
    pub(super) dropped: AtomicU64,
    /// Frames of silence given while a stream ran and the queue was empty.
    pub(super) dry: AtomicU64,
    /// Times the consumer found less than it asked for.
    pub(super) underruns: AtomicU64,
}

struct Ring {
    data: Box<[f32]>,
    start: usize,
    len: usize,
    /// A stream runs: the producer pushes every period.
    running: bool,
    /// The consumer waits for this many samples before it takes any.
    waiting: Waiting,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Waiting {
    No,
    /// After a start: the silence until the cushion is there is not dry.
    Start,
    /// After an underrun: it is.
    Refill,
}

impl Ring {
    /// Appends `samples`, dropping the oldest ones that do not fit; returns
    /// the samples dropped.
    fn write(&mut self, samples: &[f32]) -> usize {
        let capacity = self.data.len();
        let samples = &samples[samples.len().saturating_sub(capacity)..];
        let over = (self.len + samples.len()).saturating_sub(capacity);
        self.start = (self.start + over) % capacity;
        self.len -= over;
        let at = (self.start + self.len) % capacity;
        let first = samples.len().min(capacity - at);
        self.data[at..at + first].copy_from_slice(&samples[..first]);
        self.data[..samples.len() - first].copy_from_slice(&samples[first..]);
        self.len += samples.len();
        if !self.running {
            self.running = true;
            self.waiting = Waiting::Start;
        }
        over
    }

    /// Takes up to `out.len()` samples into the front of `out`; returns how
    /// many.
    fn read(&mut self, out: &mut [f32]) -> usize {
        let capacity = self.data.len();
        let n = self.len.min(out.len());
        let first = n.min(capacity - self.start);
        out[..first].copy_from_slice(&self.data[self.start..self.start + first]);
        out[first..n].copy_from_slice(&self.data[..n - first]);
        self.start = (self.start + n) % capacity;
        self.len -= n;
        n
    }
}

impl Queue {
    pub(super) fn new(capacity_frames: usize, cushion_frames: usize) -> Queue {
        let capacity = capacity_frames.max(1) * CHANNELS;
        Queue {
            ring: Mutex::new(Ring { data: vec![0.0; capacity].into_boxed_slice(), start: 0, len: 0, running: false, waiting: Waiting::Start }),
            spill: Mutex::new(Vec::with_capacity(capacity)),
            capacity,
            cushion: (cushion_frames * CHANNELS).min(capacity),
            dropped: AtomicU64::new(0),
            dry: AtomicU64::new(0),
            underruns: AtomicU64::new(0),
        }
    }

    /// The producer's side: never waits for the consumer.
    pub(super) fn push(&self, samples: &[f32]) {
        let mut ring = match self.ring.try_lock() {
            Ok(ring) => ring,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => {
                let mut spill = lock(&self.spill);
                let samples = &samples[samples.len().saturating_sub(self.capacity)..];
                let over = (spill.len() + samples.len()).saturating_sub(self.capacity);
                spill.drain(..over);
                spill.extend_from_slice(samples);
                self.dropped.fetch_add((over / CHANNELS) as u64, Ordering::Relaxed);
                return;
            }
        };
        let mut over = 0;
        {
            let mut spill = lock(&self.spill);
            if !spill.is_empty() {
                over += ring.write(&spill);
                spill.clear();
            }
        }
        over += ring.write(samples);
        // Not counted before SDL's first pull after a start (module notes).
        let counted = ring.waiting != Waiting::Start;
        drop(ring);
        let over = if counted { over } else { 0 };
        if over != 0 {
            self.dropped.fetch_add((over / CHANNELS) as u64, Ordering::Relaxed);
        }
    }

    /// The consumer's side: fills `out` whole, with silence where the queue
    /// has nothing.
    pub(super) fn pop(&self, out: &mut [f32]) {
        let mut ring = lock(&self.ring);
        if !ring.running {
            let n = ring.read(out);
            drop(ring);
            out[n..].fill(0.0);
            return;
        }
        if ring.waiting != Waiting::No {
            if ring.len < self.cushion {
                let counted = ring.waiting == Waiting::Refill;
                drop(ring);
                out.fill(0.0);
                if counted {
                    self.dry.fetch_add((out.len() / CHANNELS) as u64, Ordering::Relaxed);
                }
                return;
            }
            // Play from the cushion, not from whatever piled up while SDL
            // did not pull (its first pull can come late): the queue's level
            // is the latency it adds, and it keeps the level it starts at.
            let excess = ring.len - self.cushion;
            let excess = excess - excess % CHANNELS;
            let capacity = ring.data.len();
            ring.start = (ring.start + excess) % capacity;
            ring.len -= excess;
            if ring.waiting == Waiting::Refill && excess != 0 {
                self.dropped.fetch_add((excess / CHANNELS) as u64, Ordering::Relaxed);
            }
            ring.waiting = Waiting::No;
        }
        let n = ring.read(out);
        if n < out.len() {
            ring.waiting = Waiting::Refill;
        }
        drop(ring);
        if n < out.len() {
            out[n..].fill(0.0);
            self.dry.fetch_add(((out.len() - n) / CHANNELS) as u64, Ordering::Relaxed);
            self.underruns.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// No stream runs any more: what is queued plays out, then silence that
    /// is not counted.
    pub(super) fn idle(&self) {
        lock(&self.ring).running = false;
        lock(&self.spill).clear();
    }
}

const UNTRIED: u8 = 0;
const OPENING: u8 = 1;
const OPEN: u8 = 2;
const NONE: u8 = 3;

static STATE: AtomicU8 = AtomicU8::new(UNTRIED);
static QUEUE: LazyLock<Queue> = LazyLock::new(|| Queue::new(CAPACITY_FRAMES, CUSHION_FRAMES));
/// The open output, kept for the rest of the run.
static OUTPUT: Mutex<Option<crate::audio::Sdl>> = Mutex::new(None);

/// Opens the device the first time it is asked, on a thread of its own;
/// from the clock thread, which has shed the title's GS base, so SDL's
/// threads made from ours start without it too.
pub(super) fn open() {
    if STATE.compare_exchange(UNTRIED, OPENING, Ordering::AcqRel, Ordering::Acquire).is_err() {
        return;
    }
    #[cfg(test)]
    if !tests::REAL_DEVICE.load(Ordering::Relaxed) {
        STATE.store(NONE, Ordering::Release);
        return;
    }
    if let Err(error) = std::thread::Builder::new().name("wasapi-device".into()).spawn(open_device) {
        tracing::warn!(%error, "WASAPI: no audio device (the thread to open it did not start): the clock stays silent");
        STATE.store(NONE, Ordering::Release);
    }
}

fn open_device() {
    crate::xaudio2::shed_inherited_gs();
    let render: crate::audio::Render = Box::new(|out| {
        if let Ok(out) = out {
            QUEUE.pop(out);
        }
    });
    match crate::audio::Sdl::open("WASAPI", RATE, CHANNELS as u32, render) {
        Ok(output) => {
            tracing::info!(driver = output.driver(), cushion_ms = CUSHION_FRAMES * 1000 / RATE as usize,
                bound_ms = CAPACITY_FRAMES * 1000 / RATE as usize, "WASAPI: the clock's mix plays through SDL3");
            *lock(&OUTPUT) = Some(output);
            STATE.store(OPEN, Ordering::Release);
        }
        Err((error, _)) => {
            tracing::warn!(%error, "WASAPI: no audio device (SDL3): the clock stays silent");
            STATE.store(NONE, Ordering::Release);
        }
    }
}

/// One period of the mix, from the clock thread: queued for SDL, or dropped
/// while there is no device.
pub(super) fn sink(frames: &[f32]) {
    if STATE.load(Ordering::Acquire) == OPEN {
        QUEUE.push(frames);
    }
}

/// The clock thread ends: no stream runs.
pub(super) fn idle() {
    if STATE.load(Ordering::Acquire) == OPEN {
        QUEUE.idle();
    }
}

/// Frames dropped, frames of dry silence, underruns; `None` while there is
/// no device.
pub(super) fn counts() -> Option<[u64; 3]> {
    (STATE.load(Ordering::Acquire) == OPEN).then(|| {
        [QUEUE.dropped.load(Ordering::Relaxed), QUEUE.dry.load(Ordering::Relaxed), QUEUE.underruns.load(Ordering::Relaxed)]
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicBool;
    use std::sync::{Arc, Barrier};
    use std::time::{Duration, Instant};

    /// Set only by `the_clock_plays_silence_through_the_default_device`:
    /// every other test keeps the clock off any device.
    pub(super) static REAL_DEVICE: AtomicBool = AtomicBool::new(false);

    /// One period whose every sample is `n`.
    fn period(n: f32) -> Vec<f32> {
        vec![n; PERIOD_FRAMES * CHANNELS]
    }

    /// The first sample of each period popped, one period at a time.
    fn pop_periods(queue: &Queue, count: usize) -> Vec<f32> {
        let mut out = period(-1.0);
        (0..count)
            .map(|_| {
                queue.pop(&mut out);
                assert!(out.iter().all(|&s| s == out[0]), "periods stay whole");
                out[0]
            })
            .collect()
    }

    #[test]
    fn the_clock_never_waits_for_a_stalled_consumer_and_drops_the_oldest() {
        let queue = Arc::new(Queue::new(12 * PERIOD_FRAMES, 4 * PERIOD_FRAMES));
        // Playing: the cushion came and SDL pulled once.
        for n in 0..4 {
            queue.push(&period(n as f32));
        }
        assert_eq!(pop_periods(&queue, 1), [0.0]);

        // SDL's thread stuck inside a pull: it holds the ring.
        let (held, release) = (Arc::new(Barrier::new(2)), Arc::new(Barrier::new(2)));
        let consumer = {
            let (queue, held, release) = (queue.clone(), held.clone(), release.clone());
            std::thread::spawn(move || {
                let ring = lock(&queue.ring);
                held.wait();
                release.wait();
                drop(ring);
            })
        };
        held.wait();
        let start = Instant::now();
        let mut slowest = Duration::ZERO;
        for n in 10..30 {
            let t = Instant::now();
            queue.push(&period(n as f32));
            slowest = slowest.max(t.elapsed());
        }
        // A push that waited would hang here (the ring is held until
        // `release`); the bound only catches a pathological runner.
        assert!(start.elapsed() < Duration::from_secs(2), "20 pushes took {:?}", start.elapsed());
        assert!(slowest < Duration::from_secs(1), "a push took {slowest:?}");
        // The spill keeps the newest 12 periods; 8 were dropped.
        assert_eq!(queue.dropped.load(Ordering::Relaxed), 8 * PERIOD_FRAMES as u64);
        release.wait();
        consumer.join().unwrap();

        // The consumer no longer pulls at all: the clock goes on, oldest out
        // (the 3 periods left, the spill's oldest, one a period after).
        for n in 30..50 {
            queue.push(&period(n as f32));
        }
        assert_eq!(queue.dropped.load(Ordering::Relaxed), 31 * PERIOD_FRAMES as u64);
        let expected: Vec<f32> = (38..50).map(|n| n as f32).collect();
        assert_eq!(pop_periods(&queue, 12), expected);
        assert_eq!(queue.dry.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn before_the_first_pull_nothing_is_counted_and_play_starts_at_the_cushion() {
        let queue = Queue::new(12 * PERIOD_FRAMES, 4 * PERIOD_FRAMES);
        for n in 0..20 {
            queue.push(&period(n as f32));
        }
        assert_eq!(queue.dropped.load(Ordering::Relaxed), 0);
        assert_eq!(pop_periods(&queue, 5), [16.0, 17.0, 18.0, 19.0, 0.0]);
        assert_eq!(queue.dropped.load(Ordering::Relaxed), 0);
        assert_eq!(queue.dry.load(Ordering::Relaxed), PERIOD_FRAMES as u64);
        assert_eq!(queue.underruns.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn a_dry_queue_is_filled_with_silence_and_counted() {
        let queue = Queue::new(12 * PERIOD_FRAMES, 4 * PERIOD_FRAMES);
        // A start waits for the cushion; that silence is not dry.
        queue.push(&period(1.0));
        assert_eq!(pop_periods(&queue, 2), [0.0, 0.0]);
        assert_eq!(queue.dry.load(Ordering::Relaxed), 0);
        for n in 2..5 {
            queue.push(&period(n as f32));
        }
        assert_eq!(pop_periods(&queue, 4), [1.0, 2.0, 3.0, 4.0]);
        assert_eq!(queue.dry.load(Ordering::Relaxed), 0);

        // Half a period left, a whole one asked: the rest is dry silence.
        queue.push(&vec![5.0; PERIOD_FRAMES]);
        let mut out = period(-1.0);
        queue.pop(&mut out);
        assert!(out[..PERIOD_FRAMES].iter().all(|&s| s == 5.0));
        assert!(out[PERIOD_FRAMES..].iter().all(|&s| s == 0.0));
        assert_eq!(queue.dry.load(Ordering::Relaxed), PERIOD_FRAMES as u64 / 2);
        assert_eq!(queue.underruns.load(Ordering::Relaxed), 1);

        // Refilling the cushion after it is dry too, then it plays again.
        queue.push(&period(6.0));
        assert_eq!(pop_periods(&queue, 1), [0.0]);
        assert_eq!(queue.dry.load(Ordering::Relaxed), PERIOD_FRAMES as u64 * 3 / 2);
        for n in 7..10 {
            queue.push(&period(n as f32));
        }
        assert_eq!(pop_periods(&queue, 4), [6.0, 7.0, 8.0, 9.0]);
        assert_eq!(queue.underruns.load(Ordering::Relaxed), 1);

        // No stream: what is left plays out, then silence that is not dry.
        queue.push(&period(10.0));
        queue.idle();
        assert_eq!(pop_periods(&queue, 3), [10.0, 0.0, 0.0]);
        assert_eq!(queue.dry.load(Ordering::Relaxed), PERIOD_FRAMES as u64 * 3 / 2);
        assert_eq!(queue.underruns.load(Ordering::Relaxed), 1);
        assert_eq!(queue.dropped.load(Ordering::Relaxed), 0);
    }

    /// A stream that plays nothing (never a tone) and has no event.
    struct Silence;

    impl super::super::output::Source for Silence {
        fn period(&self, _mix: &mut [f32]) -> usize {
            0
        }
    }

    /// The whole path on the user's real device: the clock, the open on its
    /// own thread, the queue, SDL's pulls, for ten seconds of silence. It
    /// prints the queue's counts. Run alone (`--exact`, `--ignored`).
    #[test]
    #[ignore = "wants the user's sound server and a process of its own"]
    fn the_clock_plays_silence_through_the_default_device() {
        REAL_DEVICE.store(true, Ordering::Relaxed);
        let running = super::super::output::start(Arc::new(Silence), 0);
        let start = Instant::now();
        while STATE.load(Ordering::Acquire) == OPENING || STATE.load(Ordering::Acquire) == UNTRIED {
            assert!(start.elapsed() < Duration::from_secs(5), "the device did not open in 5 s");
            std::thread::sleep(Duration::from_millis(5));
        }
        let opened = start.elapsed();
        assert_eq!(STATE.load(Ordering::Acquire), OPEN, "no device");
        std::thread::sleep(Duration::from_secs(10));
        let [dropped, dry, underruns] = counts().unwrap();
        drop(running);
        let driver = lock(&OUTPUT).as_ref().map(|o| o.driver().to_owned()).unwrap_or_default();
        println!("opened in {opened:?} ({driver}); in 10 s: {dropped} frames dropped, {dry} dry, {underruns} underruns");
        assert_ne!(driver, "dummy");
    }
}
