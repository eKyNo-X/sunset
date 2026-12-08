//! The performance panel's rows of what limits the frame rate, the
//! processor's use and the PC's free memory, from the layer's own counters
//! (the card's busy share of the frame line, the host pipelines being made,
//! the card's memory) and the system's (process and system times, memory
//! status).
//!
//! What limits, first that holds: host pipelines being made (stutter and
//! missing objects are the compiling then); the card, busy 85% of the time
//! or more; a frame-rate cap (a rate within 2% of 30, 40 or 60 with the card
//! less busy: the title's own cap); else the processor (the title's threads
//! and the layer's). With the card's memory at 97% of its budget or more,
//! a row says so too.
//!
//! Ported from Sunset's sunset-gpu/src/host/panel.rs (`advice`, `cpu_times`,
//! `cpu_percent`, `pc_memory`; its F2 advisor's verdict as one row).

use std::sync::Mutex;
use std::time::Instant;

use super::super::Tone;

/// The card is the limit when busy this share of the time or more.
const GPU_BUSY: f32 = 85.0;
/// The card's memory is called full at this share of its budget.
const VRAM_FULL: f64 = 0.97;
/// The processor's use is measured over at least this long.
const CPU_EVERY_S: f64 = 1.0;

/// CPU time in 100 ns units: this process's (kernel and user), and the
/// whole PC's idle and busy-or-idle (kernel, which holds idle, and user).
fn cpu_times() -> (u64, u64, u64) {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes, GetSystemTimes};
    let t = |f: FILETIME| (u64::from(f.dwHighDateTime) << 32) | u64::from(f.dwLowDateTime);
    let z = || FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut created, mut exited, mut kernel, mut user) = (z(), z(), z(), z());
    // SAFETY: our own process; room for the answers.
    unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) };
    let (mut idle, mut sys_kernel, mut sys_user) = (z(), z(), z());
    // SAFETY: room for the answers.
    unsafe { GetSystemTimes(&mut idle, &mut sys_kernel, &mut sys_user) };
    (t(kernel) + t(user), t(idle), t(sys_kernel) + t(sys_user))
}

/// The game's and the PC's CPU use in percent between two [`cpu_times`]
/// `seconds` apart on `cores` logical processors.
fn cpu_percent(before: (u64, u64, u64), now: (u64, u64, u64), seconds: f64, cores: f64) -> (f64, f64) {
    let ours = now.0.saturating_sub(before.0) as f64 / 1e7;
    let game = 100.0 * ours / (seconds * cores).max(1e-9);
    let (idle, all) = (now.1.saturating_sub(before.1) as f64, now.2.saturating_sub(before.2) as f64);
    let pc = if all > 0.0 { 100.0 * (all - idle) / all } else { 0.0 };
    (game.clamp(0.0, 100.0), pc.clamp(0.0, 100.0))
}

/// The last sample of [`cpu_times`] and the use measured up to it.
struct Cpu {
    at: Instant,
    times: (u64, u64, u64),
    used: Option<(f64, f64)>,
}

static CPU: Mutex<Option<Cpu>> = Mutex::new(None);

/// The game's and the PC's CPU use in percent, measured anew once a
/// second; `None` until the first second.
pub(in crate::overlay) fn cpu_use() -> Option<(f64, f64)> {
    let mut held = CPU.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let times = cpu_times();
    let Some(c) = held.as_mut() else {
        *held = Some(Cpu { at: now, times, used: None });
        return None;
    };
    let seconds = now.duration_since(c.at).as_secs_f64();
    if seconds >= CPU_EVERY_S {
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get()) as f64;
        c.used = Some(cpu_percent(c.times, times, seconds, cores));
        c.at = now;
        c.times = times;
    }
    c.used
}

/// The PC's memory in bytes: physical free and in all.
pub(in crate::overlay) fn pc_memory() -> (u64, u64) {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    // SAFETY: plain data the call fills in.
    let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
    m.dwLength = size_of::<MEMORYSTATUSEX>() as u32;
    // SAFETY: a sized structure.
    unsafe { GlobalMemoryStatusEx(&mut m) };
    (m.ullAvailPhys, m.ullTotalPhys)
}

/// What limits the frame rate: the verdict and its tone.
pub(in crate::overlay) fn limit(fps: Option<f32>, busy: f32, making: u64) -> (String, Tone) {
    if making > 0 {
        return (format!("shaders ({making} compiling)"), Tone::Fixed);
    }
    if busy.is_nan() {
        return ("-".to_owned(), Tone::Dim);
    }
    if busy >= GPU_BUSY {
        return (format!("GPU (busy {busy:.0}%)"), Tone::Fixed);
    }
    if let Some(fps) = fps
        && let Some(cap) = [30.0f32, 40.0, 60.0].into_iter().find(|cap| (fps - cap).abs() <= cap * 0.02)
    {
        return (format!("frame cap {cap:.0}"), Tone::Value);
    }
    (format!("CPU (GPU {busy:.0}%)"), Tone::Fixed)
}

/// The rows, as `(label, value, tone)`: `fps` the last second's rate,
/// `busy` the card's busy share in percent (NaN before the frame line's
/// first second), `vram` the card's memory in use and its budget, `making`
/// the host pipelines being made now.
pub(super) fn lines(fps: Option<f32>, busy: f32, vram: Option<(u64, u64)>, making: u64) -> Vec<(&'static str, String, Tone)> {
    let mut out = Vec::new();
    let (verdict, tone) = limit(fps, busy, making);
    out.push(("limit", verdict, tone));
    if let Some((used, budget)) = vram
        && budget > 0
        && used as f64 >= budget as f64 * VRAM_FULL
    {
        out.push(("also", "VRAM nearly full".to_owned(), Tone::Fixed));
    }
    match cpu_use() {
        Some((game, pc)) => out.push(("CPU", format!("game {game:.0}%  PC {pc:.0}%"), Tone::Value)),
        None => out.push(("CPU", "-".to_owned(), Tone::Dim)),
    }
    let gb = |bytes: u64| bytes as f64 / f64::from(1u32 << 30);
    let (free, total) = pc_memory();
    // Little free memory in the note's colour.
    let tone = if free < 3 << 30 { Tone::Fixed } else { Tone::Value };
    out.push(("RAM free", format!("{:.1} / {:.0} GB", gb(free), gb(total)), tone));
    out
}
