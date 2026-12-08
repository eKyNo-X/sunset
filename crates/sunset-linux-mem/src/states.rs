//! A byte per page of the memory this crate committed, read without any
//! lock: the fault handler ([`crate::fault`]) runs inside SIGSEGV, on the
//! path of Sunset's guard faults (a write to a block its copies left
//! read-only), where it may neither allocate nor wait for a lock.
//!
//! The bytes live in chunks of 256 KiB, one per GiB of address space
//! touched, made with `mmap` under the region map's write lock and never
//! given back, so a pointer the handler loaded stays valid. A lookup is two
//! atomic loads. Below `2^47` only: nothing of ours lies higher.
//!
//! Writers hold the region map's write lock, and a byte never says more
//! access than the kernel gives: a change first narrows the bytes to what the
//! old and new states both allow ([`claim`]), then calls the kernel, then
//! writes the new value ([`fill`]). So a fault on a page whose byte allows
//! the access is a stale one (the protection was widened meanwhile).
//!
//! The handler writes one thing, a guard page's first touch, with no lock:
//! it claims the page ([`BUSY`], a compare-and-swap that fails if a writer
//! got there first), opens it with `mprotect`, and clears the guard. A
//! writer's [`claim`] waits for such a claim to end and marks the guard
//! pages it is changing [`PENDING`], which the handler answers by letting
//! the access run again. So the handler and a writer never change the same
//! page's protection at once, and the handler never waits.

use std::ptr::null_mut;
use std::sync::atomic::{AtomicPtr, AtomicU8, Ordering};

use crate::sys::PAGE;

/// A committed page of ours.
pub(crate) const OURS: u8 = 1;
pub(crate) const READ: u8 = 2;
pub(crate) const WRITE: u8 = 4;
pub(crate) const EXEC: u8 = 8;
/// `PAGE_GUARD`: no access in the kernel, and the bits above say what the
/// page becomes once touched.
pub(crate) const GUARD: u8 = 16;
/// The fault handler is opening this guard page.
pub(crate) const BUSY: u8 = 32;
/// A writer is changing this guard page.
pub(crate) const PENDING: u8 = 64;
/// A page of a range released and kept with no access
/// ([`crate::quarantine`]): not a page of ours ([`OURS`] is clear), and the
/// fault handler is told so ([`crate::fault::released`]).
pub(crate) const RELEASED: u8 = 128;
const ACCESS: u8 = READ | WRITE | EXEC;

const ADDRESS_BITS: u32 = 47;
const CHUNK_BITS: u32 = 30;
const CHUNK_PAGES: usize = 1 << (CHUNK_BITS - 12);
const CHUNKS: usize = 1 << (ADDRESS_BITS - CHUNK_BITS);

static CHUNK: [AtomicPtr<AtomicU8>; CHUNKS] = [const { AtomicPtr::new(null_mut()) }; CHUNKS];

/// The byte of the page holding `at` (0: not a committed page of ours).
/// Signal safe.
#[inline]
pub(crate) fn get(at: usize) -> u8 {
    if at >> ADDRESS_BITS != 0 {
        return 0;
    }
    let chunk = CHUNK[at >> CHUNK_BITS].load(Ordering::Acquire);
    if chunk.is_null() {
        return 0;
    }
    // SAFETY: a chunk holds CHUNK_PAGES bytes and is never unmapped.
    unsafe { (*chunk.add((at / PAGE) & (CHUNK_PAGES - 1))).load(Ordering::Acquire) }
}

/// The byte of the chunk holding page `at`, made if `make`.
fn slot(at: usize, make: bool) -> Option<&'static AtomicU8> {
    if at >> ADDRESS_BITS != 0 {
        return None;
    }
    let cell = &CHUNK[at >> CHUNK_BITS];
    let mut chunk = cell.load(Ordering::Acquire);
    if chunk.is_null() {
        if !make {
            return None;
        }
        let bytes = CHUNK_PAGES;
        // SAFETY: a new private mapping, zero-filled; never unmapped.
        let p = unsafe {
            libc::mmap(null_mut(), bytes, libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE | libc::MAP_ANONYMOUS, -1, 0)
        };
        if p == libc::MAP_FAILED {
            tracing::error!(error = %std::io::Error::last_os_error(), "no memory for the page states: the fault handler will not know these pages");
            return None;
        }
        match cell.compare_exchange(null_mut(), p.cast(), Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) => chunk = p.cast(),
            Err(other) => {
                // SAFETY: ours, never published.
                unsafe { libc::munmap(p, bytes) };
                chunk = other;
            }
        }
    }
    // SAFETY: a chunk holds CHUNK_PAGES bytes and is never unmapped.
    Some(unsafe { &*chunk.add((at / PAGE) & (CHUNK_PAGES - 1)) })
}

/// Pages `[start, end)` say `byte`: fresh pages (all 0 before), or the end
/// of a change begun by [`claim`]. Region map write lock held.
pub(crate) fn fill(start: usize, end: usize, byte: u8) {
    let mut at = start;
    while at < end {
        match slot(at, byte != 0) {
            Some(s) => s.store(byte, Ordering::Release),
            // Nothing there: already 0. Skip the rest of the chunk.
            None if byte == 0 => {
                at = ((at >> CHUNK_BITS) + 1) << CHUNK_BITS;
                continue;
            }
            None => {}
        }
        at += PAGE;
    }
}

/// What a page allows while it changes from `old` to `new`: no more than
/// both (a guard on either side stays).
fn narrowed(old: u8, new: u8) -> u8 {
    let both = old & new & (OURS | ACCESS) | (old | new) & GUARD;
    if both & OURS == 0 { 0 } else { both }
}

/// Before pages `[start, end)` change to `byte`: each allows no more than
/// both its old state and `byte`, and a guard page (once the handler is done
/// opening it, if it is) is marked [`PENDING`]. Region map write lock held.
pub(crate) fn claim(start: usize, end: usize, byte: u8) {
    let mut at = start;
    while at < end {
        let Some(s) = slot(at, false) else {
            at = ((at >> CHUNK_BITS) + 1) << CHUNK_BITS;
            continue;
        };
        let mut old = s.load(Ordering::Acquire);
        loop {
            if old & BUSY != 0 {
                // The handler's `mprotect` of this page: a moment.
                std::thread::yield_now();
                old = s.load(Ordering::Acquire);
                continue;
            }
            let both = narrowed(old, byte);
            if old & GUARD == 0 {
                // Only a guard page is ever written by the handler.
                s.store(both, Ordering::Release);
                break;
            }
            let want = if both & OURS != 0 { both | PENDING } else { both };
            match s.compare_exchange_weak(old, want, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => break,
                Err(now) => old = now,
            }
        }
        at += PAGE;
    }
}

/// The fault handler claims the guard page holding `at`, if its byte is
/// still `seen`. Signal safe.
pub(crate) fn take_guard(at: usize, seen: u8) -> bool {
    slot(at, false).is_some_and(|s| s.compare_exchange(seen, seen | BUSY, Ordering::AcqRel, Ordering::Acquire).is_ok())
}

/// The handler's claim ends: the guard is gone if `opened`, else kept.
/// Signal safe.
pub(crate) fn end_guard(at: usize, seen: u8, opened: bool) {
    if let Some(s) = slot(at, false) {
        s.store(if opened { seen & !GUARD } else { seen }, Ordering::Release);
    }
}

/// The byte of a page in state `page`.
pub(crate) fn of(committed: bool, protect: u32) -> u8 {
    use crate::win::*;
    if !committed {
        return 0;
    }
    let access = match protect & 0xff {
        PAGE_READONLY => READ,
        PAGE_READWRITE | PAGE_WRITECOPY => READ | WRITE,
        PAGE_EXECUTE => EXEC,
        PAGE_EXECUTE_READ => READ | EXEC,
        PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY => READ | WRITE | EXEC,
        _ => 0,
    };
    OURS | access | if protect & PAGE_GUARD != 0 { GUARD } else { 0 }
}

/// The kernel protection a byte stands for, its guard aside.
pub(crate) fn prot(byte: u8) -> i32 {
    let mut p = libc::PROT_NONE;
    if byte & READ != 0 {
        p |= libc::PROT_READ;
    }
    if byte & WRITE != 0 {
        p |= libc::PROT_WRITE;
    }
    if byte & EXEC != 0 {
        p |= libc::PROT_EXEC | libc::PROT_READ;
    }
    p
}

/// Whether a page whose byte is `byte` lets this access through now.
pub(crate) fn allows(byte: u8, write: bool) -> bool {
    byte & OURS != 0 && byte & (GUARD | BUSY | PENDING) == 0 && if write { byte & WRITE != 0 } else { byte & (READ | EXEC) != 0 }
}
