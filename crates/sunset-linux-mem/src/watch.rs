//! `MEM_WRITE_WATCH`, `GetWriteWatch` and `ResetWriteWatch`.
//!
//! Sunset asks the kernel which pages the title wrote since its last copy,
//! every frame, for every buffer it copies (decision 0007): about 3.5 ms a
//! frame on Windows, and 49.5 ms under Wine, whose write watch traps each
//! first write with `mprotect` and a signal. Here the kernel tracks the
//! writes itself: a watched allocation is registered with the process's
//! userfaultfd in asynchronous write-protect mode, so a first write to a
//! protected page only clears the page's protection bit, inside the kernel
//! (no signal, no thread woken); `PAGEMAP_SCAN` reads those bits for a range
//! and, for `WRITE_WATCH_FLAG_RESET`, sets them again on exactly the pages
//! it reports.
//!
//! Measured on the development PC (24 threads, kernel 7.2.11, 2026-12-05,
//! `tests::write_watch_cost`, release build): one `GetWriteWatch(RESET)`
//! finding about 2,000 pages written by 8 threads, over 1, 4 and 16 GiB of
//! touched watched memory, takes 0.78, 2.3 and 5.6 ms (median) while the 8
//! threads keep running, 1.15 and 4.1 ms over 4 and 16 GiB once they sleep.
//! The walk of the page tables alone (the same answer without re-arming) is
//! about 0.2 ms a GiB (0.20, 0.75, 3.4 ms); the rest is the re-arming's TLB
//! flushes, about 0.8 us for each page table holding a written page when
//! the other cores are busy. A downtown frame as Sunset's askfast.rs
//! measured it on Windows (455 calls over two 1 GiB reservations, about
//! 2,000 pages written; about 3.5 ms a frame there) costs 1.9 ms here, and
//! 0.66 ms asked without the reset (`SUNSET_ASK_FAST=1` asks so on the
//! submitting thread and resets on a helper). The flushes cannot be batched
//! from here: the kernel flushes inside the walk, once per page table it
//! re-protects, however the ranges are grouped into calls.
//!
//! Every page that becomes committed is write-protected first ([`arm`]),
//! with the reserved pages that share its page tables, because the scan
//! counts an empty entry of an existing page table as written. A scan goes
//! over the committed spans of the range alone, one call each: it counts a
//! hole with no page table as written too, and a reset fills such a hole
//! with markers (measured: 11.6 ms and 32 MiB of page tables for an empty
//! 16 GiB reservation, and each later scan of it walks them, 7.5 ms). Asked
//! whole, the 24 GiB title heap with one 64 KiB block committed cost 0.6 s
//! of kernel time in a test; asked by spans it costs that block's walk.
//!
//! Tracking is per mapping: writes through another view of the same pages
//! are not seen, as on Windows, where views are not watched at all.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::space::{self, Alloc, Watch, pages};
use crate::sys::{self, PAGE, PageRegion, TABLE};
use crate::win::*;

/// Watches the new allocation `[base, base + len)`: how.
pub(crate) fn start(base: usize, len: usize) -> Watch {
    let Some(u) = sys::uffd() else { return Watch::All };
    // A huge page would be found written whole.
    let _ = sys::advise(base, len, libc::MADV_NOHUGEPAGE);
    match u.register(base, len) {
        Ok(()) => Watch::Kernel,
        Err(error) => {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                tracing::warn!(%error, len, "write watch: userfaultfd registration refused; such memory reports every committed page as written");
            }
            Watch::All
        }
    }
}

/// Before `[start, end)` of the watched allocation at `base` becomes
/// committed: its reserved pages, and those of the page tables it spans,
/// are write-protected (empty entries get markers). Committed pages are left
/// alone: what was written there stays written.
pub(crate) fn arm(base: usize, a: &Alloc, start: usize, end: usize) {
    let Some(u) = sys::uffd() else { return };
    let lo = (start & !(TABLE - 1)).max(base);
    let hi = end.next_multiple_of(TABLE).min(base + a.size);
    for (s, e, p) in a.runs.iter(lo - base, hi - base) {
        if !p.committed
            && let Err(error) = u.protect(base + s, e - s)
        {
            tracing::warn!(%error, at = format_args!("{:#x}", base + s), len = e - s, "write watch: pages not armed");
        }
    }
}

/// The watched allocation holding `[start, end)`: how it is watched, and its
/// committed spans there.
fn watched(start: usize, end: usize) -> Win<(Watch, Vec<(usize, usize)>)> {
    let space = space::read();
    let Some((base, a)) = space.holding(start, end) else { return Err(ERROR_INVALID_PARAMETER) };
    if a.watch == Watch::No {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let mut spans: Vec<(usize, usize)> = Vec::new();
    for (s, e, p) in a.runs.iter(start - base, end - base) {
        if !p.committed {
            continue;
        }
        match spans.last_mut() {
            Some((_, last)) if *last == base + s => *last = base + e,
            _ => spans.push((base + s, base + e)),
        }
    }
    Ok((a.watch, spans))
}

thread_local! {
    /// A scan's answer room, kept per thread.
    static FOUND: RefCell<Vec<PageRegion>> = const { RefCell::new(Vec::new()) };
}

/// `GetWriteWatch`: the written pages of `[at, at + size)`, at most `room`,
/// written to `out` in address order; re-armed when `reset`. The count.
pub(crate) fn written(reset: bool, at: usize, size: usize, out: *mut *mut c_void, room: usize) -> Win<usize> {
    let (start, end) = pages(at, size).ok_or(ERROR_INVALID_PARAMETER)?;
    let (watch, spans) = watched(start, end)?;
    if room == 0 {
        return Ok(0);
    }
    let mut n = 0;
    // SAFETY: the caller's answer room holds `room` entries, `k < room`.
    let put = |k: usize, page: usize| unsafe { out.add(k).write(page as *mut c_void) };
    if watch == Watch::All {
        'all: for (s, e) in spans {
            for page in (s..e).step_by(PAGE) {
                if n == room {
                    break 'all;
                }
                put(n, page);
                n += 1;
            }
        }
        return Ok(n);
    }
    FOUND.with_borrow_mut(|found| {
        if found.is_empty() {
            found.resize(512, PageRegion::default());
        }
        for (s, e) in spans {
            let mut cursor = s;
            while cursor < e && n < room {
                let (filled, walk_end) =
                    sys::scan_written(cursor, e, reset, room - n, found).map_err(|_| ERROR_INVALID_PARAMETER)?;
                for r in &found[..filled] {
                    let mut page = r.start as usize;
                    while page < (r.end as usize).min(e) && n < room {
                        put(n, page);
                        n += 1;
                        page += PAGE;
                    }
                }
                if walk_end <= cursor {
                    break;
                }
                cursor = walk_end;
            }
            if n == room {
                break;
            }
        }
        Ok(n)
    })
}

/// `ResetWriteWatch`.
pub(crate) fn reset(at: usize, size: usize) -> Win<()> {
    let (start, end) = pages(at, size).ok_or(ERROR_INVALID_PARAMETER)?;
    let (watch, spans) = watched(start, end)?;
    if watch == Watch::Kernel {
        for (s, e) in spans {
            sys::scan_written(s, e, true, 0, &mut []).map_err(|_| ERROR_INVALID_PARAMETER)?;
        }
    }
    Ok(())
}
