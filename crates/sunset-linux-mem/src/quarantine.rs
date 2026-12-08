//! A diagnostic, off by default: with `SUNSET_MEM_QUARANTINE=1` in the
//! environment, memory that is released keeps its addresses, mapped with no
//! access, instead of going back to the kernel.
//!
//! Why: `VirtualFree(MEM_RELEASE)` and `UnmapViewOfFile` are `munmap` here,
//! and the kernel hands a range it got back to the next `mmap` of anyone in
//! the process: glibc takes thread stacks and `malloc` arenas there, the GPU
//! driver its buffers. A write through a pointer kept past the release then
//! lands in whatever lives there, and shows up later and elsewhere. On
//! Windows the same write faults (the addresses stay free until asked for
//! again). With the quarantine it faults here too, at the writer:
//! [`crate::fault::released`] tells the runtime lot's signal handler that
//! the address was released, and it says the address and the instruction on
//! stderr before the fault takes its usual course (an access violation,
//! which Sunset's protected copies take, as on Windows).
//!
//! Asked for by the pilot on 2026-12-05 for the Xid 13 of run 29 (a card
//! lost after 437 s) and the start crashes of 2026-12-06, where a thread's
//! stack was found zeroed; those turned out to be `sunset-linux-rt`'s own (its
//! `teb.rs` and `seh/signal.rs` tell), so this stays a tool for the next
//! such doubt, not a fix.
//!
//! What Windows promises is kept:
//! - the range is free in the books: `VirtualQuery` says `MEM_FREE`, and
//!   memory asked for at an address there gets it (what is kept there leaves
//!   first: a title that releases and reserves again at one address is not
//!   refused);
//! - a search for room in an address range that finds none empties the
//!   quarantine in that range and looks again;
//! - `VirtualProtect`, `VirtualLock` and `VirtualUnlock` of a kept range are
//!   refused with `ERROR_INVALID_ADDRESS` and said in the log (without the
//!   quarantine they act on whatever mapping is there: `virt.rs`,
//!   `foreign_protect`).
//!
//! What it costs: address space and one kernel mapping per range kept, so at
//! most [`MOST`] ranges and [`MOST_BYTES`] are kept; the oldest leave first
//! (really unmapped then). No memory: the pages go at the release.
//!
//! shortcut: a kept range is one free region to `VirtualQuery`, ending where
//! the range ends (Windows joins it with the free space around it).
//! shortcut: the executable heap's blocks (`heap.rs`) are not kept.

use std::collections::{BTreeMap, VecDeque};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};

use crate::space::{self, Space};
use crate::states;
use crate::sys;
use crate::win::*;

/// The most ranges kept: each is a kernel mapping, and the title's views
/// (about 100,000) live under the same `vm.max_map_count`.
const MOST: usize = 32_768;
/// The most address space kept (16 TiB of the 128 the process has).
const MOST_BYTES: usize = 1 << 44;

#[cfg(test)]
thread_local! {
    /// A test turns the quarantine on for the releases of its own thread
    /// (tests run side by side in one process).
    pub(crate) static FORCED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Whether released memory is kept (`SUNSET_MEM_QUARANTINE=1`, read once).
pub(crate) fn on() -> bool {
    #[cfg(test)]
    if FORCED.get() {
        return true;
    }
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("SUNSET_MEM_QUARANTINE").is_ok_and(|v| v == "1");
        if on {
            tracing::warn!(
                most_ranges = MOST,
                most_gib = MOST_BYTES >> 30,
                "SUNSET_MEM_QUARANTINE=1: released memory keeps its addresses with no access (a diagnostic: an access to it faults and is named on stderr)"
            );
        }
        on
    })
}

/// The released ranges kept; part of [`Space`], under its lock.
pub(crate) struct Quarantine {
    /// start → end, disjoint.
    ranges: BTreeMap<usize, usize>,
    /// The ranges as they were released, oldest first (parts of them may
    /// have left since, asked for by address).
    order: VecDeque<(usize, usize)>,
    bytes: usize,
    released: u64,
    left_old: u64,
    taken_back: u64,
}

impl Quarantine {
    pub(crate) const fn new() -> Quarantine {
        Quarantine { ranges: BTreeMap::new(), order: VecDeque::new(), bytes: 0, released: 0, left_old: 0, taken_back: 0 }
    }

    /// `[start, end)` was released and mapped over with no access (the
    /// caller did both): it stays so, and its page bytes say it.
    pub(crate) fn keep(&mut self, start: usize, end: usize) {
        states::fill(start, end, states::RELEASED);
        self.ranges.insert(start, end);
        self.order.push_back((start, end));
        self.bytes += end - start;
        self.released += 1;
        while self.order.len() > MOST || self.bytes > MOST_BYTES {
            let Some((s, e)) = self.order.pop_front() else { break };
            if self.leave(s, e) > 0 {
                self.left_old += 1;
            }
        }
        if self.released.is_power_of_two() || self.released.is_multiple_of(8192) {
            tracing::info!(
                released = self.released,
                kept = self.ranges.len(),
                kept_mib = self.bytes >> 20,
                left_as_oldest = self.left_old,
                taken_back_by_address = self.taken_back,
                "quarantine: released ranges kept with no access"
            );
        }
    }

    /// What is kept of `[start, end)` goes back to the kernel; the bytes
    /// that went.
    fn leave(&mut self, start: usize, end: usize) -> usize {
        if self.ranges.is_empty() || start >= end {
            return 0;
        }
        let mut hits: Vec<(usize, usize)> =
            self.ranges.range(..start).next_back().filter(|&(_, &e)| e > start).map(|(&s, &e)| (s, e)).into_iter().collect();
        hits.extend(self.ranges.range(start..end).map(|(&s, &e)| (s, e)));
        let mut bytes = 0;
        for (s, e) in hits {
            self.ranges.remove(&s);
            if s < start {
                self.ranges.insert(s, start);
            }
            if e > end {
                self.ranges.insert(end, e);
            }
            let (from, to) = (s.max(start), e.min(end));
            // The bytes first: once unmapped, the range may be anyone's.
            states::fill(from, to, 0);
            if let Err(error) = sys::unmap(from, to - from) {
                tracing::warn!(%error, from = format_args!("{from:#x}"), to = format_args!("{to:#x}"), "quarantine: a kept range did not unmap");
            }
            bytes += to - from;
        }
        self.bytes -= bytes;
        bytes
    }

    /// Memory is asked for at `[start, end)` by address: what is kept there
    /// leaves, so the kernel gives the range as it would a free one.
    pub(crate) fn make_room(&mut self, start: usize, end: usize) {
        if self.leave(start, end) > 0 {
            self.taken_back += 1;
        }
    }

    /// The kept range holding `at`.
    pub(crate) fn holding(&self, at: usize) -> Option<(usize, usize)> {
        let (&s, &e) = self.ranges.range(..=at).next_back()?;
        (at < e).then_some((s, e))
    }

    /// Whether any kept range meets `[start, end)`.
    pub(crate) fn meets(&self, start: usize, end: usize) -> bool {
        self.holding(start).is_some() || self.ranges.range(start..end).next().is_some()
    }
}

/// [`space::reserve_in`]; with no room, once more after what the quarantine
/// keeps in `[lowest, highest]` has left.
pub(crate) fn reserve_in(space: &mut Space, lowest: usize, highest: usize, len: usize, align: usize, top_down: bool) -> Win<usize> {
    match space::reserve_in(lowest, highest, len, align, top_down) {
        Err(ERROR_NOT_ENOUGH_MEMORY) if space.quarantine.leave(lowest, highest.saturating_add(1)) > 0 => {
            space.quarantine.taken_back += 1;
            space::reserve_in(lowest, highest, len, align, top_down)
        }
        r => r,
    }
}

/// Says (the first times) that `call` was refused on a kept range: a caller
/// that still holds the address of memory it released.
pub(crate) fn refused(call: &str, start: usize, end: usize) {
    static SAID: AtomicU32 = AtomicU32::new(0);
    if SAID.fetch_add(1, Ordering::Relaxed) < 64 {
        tracing::warn!(
            call,
            start = format_args!("{start:#x}"),
            end = format_args!("{end:#x}"),
            "quarantine: a call on memory released earlier is refused (ERROR_INVALID_ADDRESS, as on Windows)"
        );
    }
}
