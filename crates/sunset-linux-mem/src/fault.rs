//! What a fault in memory of ours is, for the runtime lot's SIGSEGV handler:
//! [`on_access`] says whether the fault is a guard page's first touch
//! ([`Fault::Guard`]: the handler raises `STATUS_GUARD_PAGE_VIOLATION`), a
//! fault that no longer holds ([`Fault::Handled`]: resume, the access runs
//! again), or anything else ([`Fault::NotOurs`]: an access violation, which
//! Sunset's own handlers may still take, e.g. the first write to a block its
//! copies left read-only).
//!
//! It runs inside the signal handler, on that hot path: it never allocates,
//! takes no lock and never waits. It reads the page bytes of
//! [`crate::states`] (two atomic loads). Only a guard's first touch changes
//! anything: the page is claimed with a compare-and-swap, opened with
//! `mprotect` and its guard cleared, in the page byte alone (the runs are
//! not touched: that would allocate), where `VirtualQuery` reads it
//! (`space::live`). A guard page a writer is changing meanwhile (under the
//! region map's lock) answers `Handled`: the access runs again, and faults
//! again until the change is done (a few microseconds). An earlier version
//! took the region map's lock with `try_write` for this, and starved: with
//! threads querying the map without pause, the lock was never free at the
//! moment of the try (seen in this crate's own tests).
//!
//! `Handled` for an access the page byte allows: the bytes never allow more
//! than the kernel (`space::set_pages`), so the fault came before a change
//! that now lets it through. The handler is told only read or write, not an
//! instruction fetch, so a fetch from a readable page that does not execute
//! looks allowed: the same page faulting again and again at once (within
//! about 10 ms) on the same thread is taken as such and answered `NotOurs`.

use std::cell::Cell;

use crate::states;
use crate::sys::PAGE;

/// What a fault is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// Not a fault this crate answers: an access violation.
    NotOurs,
    /// The first touch of a `PAGE_GUARD` page: its guard is gone, the
    /// caller raises `STATUS_GUARD_PAGE_VIOLATION`.
    Guard,
    /// Resolved: resume, the access runs again.
    Handled,
}

thread_local! {
    /// The page of this thread's last `Handled` answer, how many in a row,
    /// and when (time-stamp counter) the first of them was.
    static AGAIN: Cell<(usize, u32, u64)> = const { Cell::new((0, 0, 0)) };
}

/// How many `Handled` in a row for one page before it is taken for a fault
/// that holds.
const RETRIES: u32 = 3;
/// "In a row": within this many time-stamp ticks of the first (about 10 ms
/// at 2-5 GHz); later faults on the page start counting anew.
const AT_ONCE: u64 = 30_000_000;

fn now() -> u64 {
    // SAFETY: reads the time-stamp counter, which every x86-64 has; a plain
    // instruction, signal safe.
    unsafe { core::arch::x86_64::_rdtsc() }
}

/// The fault at `addr` (`write`: a write access). Async-signal-safe.
pub fn on_access(addr: usize, write: bool) -> Fault {
    let page = addr & !(PAGE - 1);
    loop {
        let byte = states::get(addr);
        if byte & states::OURS == 0 {
            return settled(Fault::NotOurs);
        }
        if byte & (states::BUSY | states::PENDING) != 0 {
            // Being opened by another thread's fault, or changed by a writer:
            // run the access again.
            return Fault::Handled;
        }
        if byte & states::GUARD == 0 {
            return stale(page, byte, write);
        }
        if states::take_guard(addr, byte) {
            let opened = crate::sys::protect(page, PAGE, states::prot(byte)).is_ok();
            states::end_guard(addr, byte, opened);
            return settled(if opened { Fault::Guard } else { Fault::NotOurs });
        }
        // The byte changed between the load and the claim: look again.
    }
}

/// Whether `addr` is in a range released earlier and kept with no access
/// (`SUNSET_MEM_QUARANTINE=1`, [`crate::quarantine`]): the access went
/// through a pointer kept past the release, and the handler names it.
/// Async-signal-safe.
pub fn released(addr: usize) -> bool {
    states::get(addr) & states::RELEASED != 0
}

fn settled(f: Fault) -> Fault {
    AGAIN.with(|a| a.set((0, 0, 0)));
    f
}

/// A fault the page byte may no longer explain.
fn stale(page: usize, byte: u8, write: bool) -> Fault {
    if !states::allows(byte, write) {
        return settled(Fault::NotOurs);
    }
    AGAIN.with(|a| {
        let (last, n, first) = a.get();
        let t = now();
        let (n, first) = if last == page && t.wrapping_sub(first) < AT_ONCE { (n + 1, first) } else { (1, t) };
        if n > RETRIES {
            a.set((0, 0, 0));
            Fault::NotOurs
        } else {
            a.set((page, n, first));
            Fault::Handled
        }
    })
}
