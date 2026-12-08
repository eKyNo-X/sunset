//! The Linux calls the runtime is built on: thread ids, futexes, the GS base
//! and the clocks. Everything else in the crate goes through these.
//!
//! Futex waits take an absolute `CLOCK_MONOTONIC` deadline
//! (`FUTEX_WAIT_BITSET`), so a wait cut short by a signal (this process takes
//! many: SEH, the write watch) resumes with the time it had left, not a fresh
//! timeout.

use std::sync::atomic::AtomicU32;
use std::time::Duration;

/// The calling thread's kernel id: what `GetCurrentThreadId` answers.
pub fn gettid() -> u32 {
    // SAFETY: no preconditions.
    unsafe { libc::gettid() as u32 }
}

pub fn getpid() -> u32 {
    // SAFETY: no preconditions.
    unsafe { libc::getpid() as u32 }
}

/// Nanoseconds of `CLOCK_MONOTONIC`.
pub fn monotonic_ns() -> u64 {
    clock_ns(libc::CLOCK_MONOTONIC)
}

/// Nanoseconds of `clock` (as `u64`: monotonic clocks start at boot).
pub fn clock_ns(clock: libc::clockid_t) -> u64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a valid out pointer.
    unsafe { libc::clock_gettime(clock, &mut ts) };
    ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
}

/// `CLOCK_REALTIME` as (seconds, nanoseconds) since 1970.
pub fn realtime() -> (i64, u32) {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a valid out pointer.
    unsafe { libc::clock_gettime(libc::CLOCK_REALTIME, &mut ts) };
    (ts.tv_sec, ts.tv_nsec as u32)
}

/// A deadline on `CLOCK_MONOTONIC`, `None` for no end.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Deadline(Option<u64>);

impl Deadline {
    pub const NEVER: Deadline = Deadline(None);

    /// From a Win32 timeout in milliseconds (`INFINITE` is `u32::MAX`).
    pub fn after_ms(ms: u32) -> Deadline {
        if ms == u32::MAX {
            Deadline(None)
        } else {
            Deadline(Some(monotonic_ns().saturating_add(u64::from(ms) * 1_000_000)))
        }
    }

    pub fn after(d: Duration) -> Deadline {
        let ns = u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
        Deadline(Some(monotonic_ns().saturating_add(ns)))
    }

    pub fn at_ns(ns: u64) -> Deadline {
        Deadline(Some(ns))
    }

    pub fn ns(self) -> Option<u64> {
        self.0
    }

    pub fn passed(self) -> bool {
        self.0.is_some_and(|d| monotonic_ns() >= d)
    }

    /// The earlier of the two.
    pub fn min(self, other: Deadline) -> Deadline {
        match (self.0, other.0) {
            (Some(a), Some(b)) => Deadline(Some(a.min(b))),
            (a, b) => Deadline(a.or(b)),
        }
    }
}

const FUTEX_WAIT_BITSET_PRIVATE: i32 = libc::FUTEX_WAIT_BITSET | libc::FUTEX_PRIVATE_FLAG;
const FUTEX_WAKE_PRIVATE: i32 = libc::FUTEX_WAKE | libc::FUTEX_PRIVATE_FLAG;

/// Sleeps while `*word == expected`, until woken or `deadline`. Returns false
/// only when the deadline passed; true for a wake, a changed value or a
/// signal (callers check their condition again either way).
pub fn futex_wait(word: &AtomicU32, expected: u32, deadline: Deadline) -> bool {
    let ts;
    let timeout = match deadline.0 {
        None => std::ptr::null(),
        Some(ns) => {
            if monotonic_ns() >= ns {
                return false;
            }
            ts = libc::timespec {
                tv_sec: (ns / 1_000_000_000) as libc::time_t,
                tv_nsec: (ns % 1_000_000_000) as libc::c_long,
            };
            &ts as *const libc::timespec
        }
    };
    // SAFETY: `word` is a live, aligned u32; the timespec outlives the call.
    let r = unsafe {
        libc::syscall(
            libc::SYS_futex,
            word.as_ptr(),
            FUTEX_WAIT_BITSET_PRIVATE,
            expected,
            timeout,
            std::ptr::null::<u32>(),
            u32::MAX,
        )
    };
    !(r == -1 && errno() == libc::ETIMEDOUT)
}

/// Wakes up to `count` threads waiting on `word`; returns how many woke.
pub fn futex_wake(word: &AtomicU32, count: i32) -> usize {
    // SAFETY: `word` is a live, aligned u32.
    let r = unsafe { libc::syscall(libc::SYS_futex, word.as_ptr(), FUTEX_WAKE_PRIVATE, count) };
    r.max(0) as usize
}

pub fn errno() -> i32 {
    // SAFETY: glibc's per-thread errno location.
    unsafe { *libc::__errno_location() }
}

const ARCH_SET_GS: libc::c_long = 0x1001;
const ARCH_GET_GS: libc::c_long = 0x1004;

/// Whether the CPU and kernel let user code read and write the GS base
/// directly (`rdgsbase`/`wrgsbase`, Linux 5.9 and later).
fn fsgsbase() -> bool {
    use std::sync::atomic::{AtomicU8, Ordering};
    static KNOWN: AtomicU8 = AtomicU8::new(0);
    match KNOWN.load(Ordering::Relaxed) {
        1 => false,
        2 => true,
        _ => {
            const HWCAP2_FSGSBASE: libc::c_ulong = 1 << 1;
            // SAFETY: no preconditions.
            let on = unsafe { libc::getauxval(libc::AT_HWCAP2) } & HWCAP2_FSGSBASE != 0;
            KNOWN.store(if on { 2 } else { 1 }, Ordering::Relaxed);
            on
        }
    }
}

/// Sets the calling thread's GS base (its TEB, for title code).
pub fn set_gs_base(base: usize) {
    if fsgsbase() {
        // SAFETY: allowed by the kernel (checked above); only GS changes.
        unsafe { std::arch::asm!("wrgsbase {}", in(reg) base, options(nostack, preserves_flags)) };
    } else {
        // SAFETY: arch_prctl on the calling thread.
        unsafe { libc::syscall(libc::SYS_arch_prctl, ARCH_SET_GS, base) };
    }
}

/// The calling thread's GS base. Async-signal-safe.
pub fn gs_base() -> usize {
    if fsgsbase() {
        let base: usize;
        // SAFETY: allowed by the kernel (checked above).
        unsafe { std::arch::asm!("rdgsbase {}", out(reg) base, options(nostack, nomem, preserves_flags)) };
        base
    } else {
        let mut base = 0usize;
        // SAFETY: arch_prctl writes one word.
        unsafe { libc::syscall(libc::SYS_arch_prctl, ARCH_GET_GS, &mut base as *mut usize) };
        base
    }
}

/// Anonymous read-write memory, page granular; null on failure.
/// Async-signal-safe.
pub fn map(len: usize) -> *mut u8 {
    // SAFETY: a fresh anonymous mapping.
    let p = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
            -1,
            0,
        )
    };
    if p == libc::MAP_FAILED { std::ptr::null_mut() } else { p.cast() }
}

/// # Safety
/// `p` and `len` are a mapping made by [`map`] that nothing uses any more.
pub unsafe fn unmap(p: *mut u8, len: usize) {
    // SAFETY: forwarded from the caller.
    unsafe { libc::munmap(p.cast(), len) };
}

pub const PAGE: usize = 4096;

/// The calling thread's stack: (lowest usable address, top). The main thread's
/// comes from its rlimit, as glibc reports it.
pub fn stack_bounds() -> (usize, usize) {
    // SAFETY: attributes of the calling thread, destroyed after use.
    unsafe {
        let mut attr: libc::pthread_attr_t = std::mem::zeroed();
        if libc::pthread_getattr_np(libc::pthread_self(), &mut attr) != 0 {
            return (0, 0);
        }
        let mut addr = std::ptr::null_mut();
        let mut size = 0usize;
        let mut guard = 0usize;
        libc::pthread_attr_getstack(&attr, &mut addr, &mut size);
        libc::pthread_attr_getguardsize(&attr, &mut guard);
        libc::pthread_attr_destroy(&mut attr);
        let low = addr as usize;
        (low, low + size)
    }
}

/// The number of processors this process may run on.
pub fn cpu_count() -> usize {
    // SAFETY: no preconditions.
    let n = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
    if n > 0 { n as usize } else { 1 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_futex_wait_ends_at_its_deadline() {
        let word = AtomicU32::new(0);
        let start = std::time::Instant::now();
        assert!(!futex_wait(&word, 0, Deadline::after(Duration::from_millis(20))));
        assert!(start.elapsed() >= Duration::from_millis(19));
        // A value that differs returns at once.
        assert!(futex_wait(&word, 1, Deadline::NEVER));
    }

    #[test]
    fn the_gs_base_is_per_thread() {
        let here = gs_base();
        std::thread::spawn(|| {
            let mine = Box::leak(Box::new([0u8; 64])).as_ptr() as usize;
            set_gs_base(mine);
            assert_eq!(gs_base(), mine);
        })
        .join()
        .unwrap();
        assert_eq!(gs_base(), here);
    }
}
