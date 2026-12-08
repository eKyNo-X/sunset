//! Time: the performance counter, ticks, system time as `FILETIME`, sleeps.
//!
//! - `QueryPerformanceFrequency` is 10 MHz, what Windows 10 and later report
//!   on current PCs (the counter is `CLOCK_MONOTONIC` in 100 ns units), so a
//!   title or Sunset computing with the frequency gets the same numbers as on
//!   Windows.
//! - `GetTickCount64` is `CLOCK_MONOTONIC` in milliseconds (Windows counts
//!   from boot too).
//! - `FILETIME` counts 100 ns from 1601: `CLOCK_REALTIME` plus 11644473600 s.
//! - `Sleep(0)` yields, as on Windows (`sched_yield`); `timeBeginPeriod` has
//!   nothing to do, Linux timers are high resolution already.

use crate::{CORE, Export, sys, win64};

/// 100 ns units between 1601-01-01 and 1970-01-01.
pub const EPOCH_1601: u64 = 11_644_473_600 * 10_000_000;

/// `QueryPerformanceFrequency`'s value.
pub const QPC_FREQUENCY: i64 = 10_000_000;

/// Now as a `FILETIME` (100 ns since 1601).
pub fn filetime_now() -> u64 {
    let (s, ns) = sys::realtime();
    (s as u64) * 10_000_000 + u64::from(ns) / 100 + EPOCH_1601
}

/// The counter `QueryPerformanceCounter` returns.
pub fn qpc() -> i64 {
    (sys::monotonic_ns() / 100) as i64
}

#[unsafe(no_mangle)]
pub extern "system" fn QueryPerformanceCounter(count: *mut i64) -> i32 {
    if count.is_null() {
        return 0;
    }
    // SAFETY: the caller's out pointer.
    unsafe { count.write(qpc()) };
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn QueryPerformanceFrequency(frequency: *mut i64) -> i32 {
    if frequency.is_null() {
        return 0;
    }
    // SAFETY: the caller's out pointer.
    unsafe { frequency.write(QPC_FREQUENCY) };
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn GetTickCount64() -> u64 {
    sys::monotonic_ns() / 1_000_000
}

pub extern "system" fn GetTickCount() -> u32 {
    GetTickCount64() as u32
}

/// `FILETIME` is two `u32`s, low first: one `u64` in memory, 4-aligned.
#[unsafe(no_mangle)]
pub extern "system" fn GetSystemTimeAsFileTime(out: *mut [u32; 2]) {
    if out.is_null() {
        return;
    }
    let now = filetime_now();
    // SAFETY: the caller's FILETIME.
    unsafe { out.write([now as u32, (now >> 32) as u32]) };
}

pub extern "system" fn GetSystemTimePreciseAsFileTime(out: *mut [u32; 2]) {
    GetSystemTimeAsFileTime(out)
}

/// Sleeps `ms` milliseconds (`INFINITE`: forever; 0: yields).
pub fn sleep_ms(ms: u32) {
    match ms {
        0 => {
            // SAFETY: no preconditions.
            unsafe { libc::sched_yield() };
        }
        u32::MAX => loop {
            std::thread::park();
        },
        ms => std::thread::sleep(std::time::Duration::from_millis(u64::from(ms))),
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Sleep(ms: u32) {
    sleep_ms(ms)
}

/// No APCs are queued here, so an alertable sleep ends only by its time.
pub extern "system" fn SleepEx(ms: u32, _alertable: i32) -> u32 {
    sleep_ms(ms);
    0
}

pub extern "system" fn SwitchToThread() -> i32 {
    // SAFETY: no preconditions.
    unsafe { libc::sched_yield() };
    1
}

/// `TIMERR_NOERROR`: the timer resolution is already fine.
#[unsafe(no_mangle)]
pub extern "system" fn timeBeginPeriod(_period: u32) -> u32 {
    0
}

pub extern "system" fn timeEndPeriod(_period: u32) -> u32 {
    0
}

/// `timeGetTime`: milliseconds, as `GetTickCount`.
pub extern "system" fn timeGetTime() -> u32 {
    GetTickCount()
}

/// `NtDelayExecution(alertable, interval)`: a negative interval is relative,
/// in 100 ns units; a positive one an absolute `FILETIME`.
pub extern "system" fn NtDelayExecution(_alertable: u8, interval: *const i64) -> i32 {
    let ticks = if interval.is_null() {
        0
    } else {
        // SAFETY: the caller's interval.
        unsafe { interval.read() }
    };
    let ns = if ticks < 0 {
        ticks.unsigned_abs() * 100
    } else {
        (ticks as u64).saturating_sub(filetime_now()) * 100
    };
    if ns == 0 {
        // SAFETY: no preconditions.
        unsafe { libc::sched_yield() };
    } else {
        std::thread::sleep(std::time::Duration::from_nanos(ns));
    }
    0
}

/// `QueryUnbiasedInterruptTime`: 100 ns units since boot.
pub extern "system" fn QueryUnbiasedInterruptTime(out: *mut u64) -> i32 {
    if out.is_null() {
        return 0;
    }
    // SAFETY: the caller's out pointer.
    unsafe { out.write(sys::monotonic_ns() / 100) };
    1
}

/// `QueryInterruptTime(Precise)`: the same clock.
pub extern "system" fn QueryInterruptTime(out: *mut u64) {
    QueryUnbiasedInterruptTime(out);
}

pub(crate) fn exports() -> Vec<Export> {
    const WINMM: &[&str] = &["winmm.dll", "api-ms-win-mm-*"];
    const NTDLL: &[&str] = &["ntdll.dll"];
    vec![
        (CORE, "QueryPerformanceCounter", win64!(QueryPerformanceCounter; fn(a: *mut i64) -> i32)),
        (CORE, "QueryPerformanceFrequency", win64!(QueryPerformanceFrequency; fn(a: *mut i64) -> i32)),
        (NTDLL, "RtlQueryPerformanceCounter", win64!(QueryPerformanceCounter; fn(a: *mut i64) -> i32)),
        (NTDLL, "RtlQueryPerformanceFrequency", win64!(QueryPerformanceFrequency; fn(a: *mut i64) -> i32)),
        (CORE, "GetTickCount", win64!(GetTickCount; fn() -> u32)),
        (CORE, "GetTickCount64", win64!(GetTickCount64; fn() -> u64)),
        (CORE, "GetSystemTimeAsFileTime", win64!(GetSystemTimeAsFileTime; fn(a: *mut [u32; 2]))),
        (CORE, "GetSystemTimePreciseAsFileTime", win64!(GetSystemTimePreciseAsFileTime; fn(a: *mut [u32; 2]))),
        (CORE, "Sleep", win64!(Sleep; fn(ms: u32))),
        (CORE, "SleepEx", win64!(SleepEx; fn(ms: u32, alertable: i32) -> u32)),
        (CORE, "SwitchToThread", win64!(SwitchToThread; fn() -> i32)),
        (NTDLL, "NtDelayExecution", win64!(NtDelayExecution; fn(a: u8, i: *const i64) -> i32)),
        (NTDLL, "NtYieldExecution", win64!(SwitchToThread; fn() -> i32)),
        (CORE, "QueryUnbiasedInterruptTime", win64!(QueryUnbiasedInterruptTime; fn(a: *mut u64) -> i32)),
        (CORE, "QueryInterruptTime", win64!(QueryInterruptTime; fn(a: *mut u64))),
        (CORE, "QueryInterruptTimePrecise", win64!(QueryInterruptTime; fn(a: *mut u64))),
        (WINMM, "timeBeginPeriod", win64!(timeBeginPeriod; fn(p: u32) -> u32)),
        (WINMM, "timeEndPeriod", win64!(timeEndPeriod; fn(p: u32) -> u32)),
        (WINMM, "timeGetTime", win64!(timeGetTime; fn() -> u32)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_counter_runs_at_its_frequency() {
        let (mut a, mut f) = (0, 0);
        QueryPerformanceCounter(&mut a);
        QueryPerformanceFrequency(&mut f);
        std::thread::sleep(std::time::Duration::from_millis(50));
        let mut b = 0;
        QueryPerformanceCounter(&mut b);
        let seconds = (b - a) as f64 / f as f64;
        assert!((0.045..0.5).contains(&seconds), "{seconds}");
    }

    #[test]
    fn filetime_is_counted_from_1601() {
        let mut ft = [0u32; 2];
        GetSystemTimeAsFileTime(&mut ft);
        let t = u64::from(ft[0]) | u64::from(ft[1]) << 32;
        // 2020-01-01 is 132223104000000000 in FILETIME units.
        assert!(t > 132_223_104_000_000_000, "{t}");
    }
}
