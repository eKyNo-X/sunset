//! `VirtualAlloc`, `VirtualFree`, `VirtualProtect` and the placeholder calls
//! on private memory, as Windows does them, on `mmap`:
//! - a reservation is `PROT_NONE` with `MAP_NORESERVE`, at a multiple of
//!   64 KiB (the allocation granularity: Sunset's 64 KiB blocks and the
//!   title's pages rely on it), exactly where asked with
//!   `MAP_FIXED_NOREPLACE` (the title's heap at 0x1_0000_0000, 24 GiB);
//! - committing is `mprotect` (pages come zeroed as they are touched: what
//!   Windows promises), decommitting `MADV_DONTNEED` then `PROT_NONE`;
//! - a placeholder is a reservation in our books only: splitting and joining
//!   placeholders change no mapping, and replacing one maps over it in one
//!   call (`MAP_FIXED`), so no thread ever sees the range half done.
//!
//! What Windows refuses is refused here with its error (a commit in a
//! placeholder, a release not at an allocation's base, a split of a whole
//! placeholder), because Sunset reads those refusals: `xmem` tries a view
//! over a placeholder first and splits it when that fails.

use crate::space::{self, Alloc, Kind, Page, Space, Watch, os_error, pages};
use crate::sys::{self, GRANULE, PAGE, Place};
use crate::win::*;
use crate::{quarantine, states, watch};

/// What `VirtualAlloc`/`VirtualAlloc2` are asked.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Ask {
    pub at: usize,
    pub size: usize,
    pub kind: u32,
    pub protect: u32,
    /// `MEM_ADDRESS_REQUIREMENTS` (0s: none): lowest address, highest
    /// (inclusive), alignment.
    pub lowest: usize,
    pub highest: usize,
    pub align: usize,
}

pub(crate) fn alloc(ask: &Ask) -> Win<usize> {
    const KNOWN: u32 = MEM_COMMIT
        | MEM_RESERVE
        | MEM_REPLACE_PLACEHOLDER
        | MEM_RESERVE_PLACEHOLDER
        | MEM_RESET
        | MEM_RESET_UNDO
        | MEM_TOP_DOWN
        | MEM_WRITE_WATCH
        | MEM_LARGE_PAGES;
    if ask.size == 0 || ask.kind & !KNOWN != 0 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    if ask.kind & (MEM_RESET | MEM_RESET_UNDO) != 0 {
        return match ask.kind {
            MEM_RESET => reset(ask.at, ask.size, false),
            MEM_RESET_UNDO => reset(ask.at, ask.size, true),
            _ => Err(ERROR_INVALID_PARAMETER),
        };
    }
    if !valid_protection(ask.protect) || ask.kind & (MEM_COMMIT | MEM_RESERVE | MEM_REPLACE_PLACEHOLDER) == 0 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    // A commit at no address reserves first, as Windows does.
    let ask = &Ask { kind: if ask.at == 0 && ask.kind & MEM_COMMIT != 0 { ask.kind | MEM_RESERVE } else { ask.kind }, ..*ask };
    let mut space = space::write();
    if ask.kind & MEM_REPLACE_PLACEHOLDER != 0 {
        return replace(&mut space, ask);
    }
    if ask.kind & MEM_RESERVE == 0 {
        if ask.kind & (MEM_WRITE_WATCH | MEM_RESERVE_PLACEHOLDER) != 0 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        return commit(&mut space, ask.at, ask.size, ask.protect);
    }
    let base = reserve(&mut space, ask)?;
    if ask.kind & MEM_COMMIT != 0 {
        let len = space.allocs.get(&base).map_or(0, |a| a.size);
        if let Err(error) = commit(&mut space, base, len, ask.protect) {
            let _ = release(&mut space, base, 0);
            return Err(error);
        }
    }
    Ok(base)
}

fn reserve(space: &mut Space, ask: &Ask) -> Win<usize> {
    sys::check_map_count();
    let placeholder = ask.kind & MEM_RESERVE_PLACEHOLDER != 0;
    if placeholder && (ask.protect != PAGE_NOACCESS || ask.kind & (MEM_COMMIT | MEM_WRITE_WATCH) != 0) {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let (base, len) = if ask.at != 0 {
        // Windows rounds a reservation's address down to the granularity.
        let base = ask.at & !(GRANULE - 1);
        let (_, end) = pages(ask.at, ask.size).ok_or(ERROR_INVALID_PARAMETER)?;
        if end > space::TOP || space.overlaps(base, end) {
            return Err(ERROR_INVALID_ADDRESS);
        }
        space.quarantine.make_room(base, end);
        sys::map_anon(Place::Exactly(base), end - base, libc::PROT_NONE).map_err(|e| os_error(&e))?;
        (base, end - base)
    } else {
        let len = ask.size.checked_next_multiple_of(PAGE).ok_or(ERROR_INVALID_PARAMETER)?;
        let align = ask.align.max(GRANULE);
        if !align.is_power_of_two() {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let top_down = ask.kind & MEM_TOP_DOWN != 0;
        let at = if ask.lowest != 0 || ask.highest != 0 || align > GRANULE {
            let highest = if ask.highest == 0 { space::TOP - 1 } else { ask.highest };
            quarantine::reserve_in(space, ask.lowest, highest, len, align, top_down)?
        } else if top_down {
            space::reserve_top(len, GRANULE)?
        } else {
            // The kernel's choice: below its other mappings.
            sys::reserve_aligned(len, GRANULE).map_err(|e| os_error(&e))?
        };
        (at, len)
    };
    let mut a = Alloc::new(len, if placeholder { Kind::Placeholder } else { Kind::Private }, ask.protect);
    if placeholder {
        a.origin = space.origin();
    }
    if ask.kind & MEM_WRITE_WATCH != 0 {
        a.watch = watch::start(base, len);
    }
    space.allocs.insert(base, a);
    Ok(base)
}

/// `MEM_REPLACE_PLACEHOLDER`: the placeholder at `ask.at`, exactly
/// `ask.size` long, becomes private memory (reserved, or committed).
fn replace(space: &mut Space, ask: &Ask) -> Win<usize> {
    if ask.kind & MEM_RESERVE_PLACEHOLDER != 0 || matches!(base_protection(ask.protect), Some(PAGE_WRITECOPY | PAGE_EXECUTE_WRITECOPY)) {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let len = ask.size.checked_next_multiple_of(PAGE).ok_or(ERROR_INVALID_PARAMETER)?;
    let origin = match space.allocs.get(&ask.at) {
        Some(a) if a.placeholder() && a.size == len => a.origin,
        _ => return Err(ERROR_INVALID_ADDRESS),
    };
    let commit = ask.kind & MEM_COMMIT != 0;
    let page = if commit { Page::committed(ask.protect) } else { Page::RESERVED };
    // One call in place of the placeholder: never a moment unmapped.
    sys::map_anon(Place::Over(ask.at), len, page.prot()).map_err(|e| os_error(&e))?;
    let mut a = Alloc::new(len, Kind::Private, ask.protect);
    a.origin = origin;
    if ask.kind & MEM_WRITE_WATCH != 0 {
        a.watch = watch::start(ask.at, len);
        if commit && a.watch == Watch::Kernel {
            watch::arm(ask.at, &a, ask.at, ask.at + len);
        }
    }
    a.runs.update(0, len, |_| page);
    states::fill(ask.at, ask.at + len, states::of(page.committed, page.protect));
    space.allocs.insert(ask.at, a);
    Ok(ask.at)
}

/// `MEM_COMMIT` of `[at, at + size)`, inside one allocation.
pub(crate) fn commit(space: &mut Space, at: usize, size: usize, protect: u32) -> Win<usize> {
    let (start, end) = pages(at, size).ok_or(ERROR_INVALID_PARAMETER)?;
    let base = match space.holding(start, end) {
        None => return Err(ERROR_INVALID_ADDRESS),
        Some((_, a)) if a.placeholder() => return Err(ERROR_INVALID_ADDRESS),
        Some((base, a)) if matches!(a.kind, Kind::View(_)) => {
            return crate::section::commit_view(space, base, start, end, protect);
        }
        Some((base, _)) => base,
    };
    if matches!(base_protection(protect), Some(PAGE_WRITECOPY | PAGE_EXECUTE_WRITECOPY)) {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let Some(a) = space.allocs.get_mut(&base) else { return Err(ERROR_INVALID_ADDRESS) };
    if a.watch == Watch::Kernel {
        watch::arm(base, a, start, end);
    }
    let page = Page::committed(protect);
    if let Err(e) = space::set_pages(start, end, page) {
        space::repaint(base, a, start, end);
        return Err(os_error(&e));
    }
    a.runs.update(start - base, end - base, |_| page);
    Ok(start)
}

pub(crate) fn free(at: usize, size: usize, kind: u32) -> Win<()> {
    let mut space = space::write();
    match kind {
        MEM_RELEASE => release(&mut space, at, size),
        MEM_DECOMMIT => decommit(&mut space, at, size),
        k if k == MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER => to_placeholder(&mut space, at, size),
        k if k == MEM_RELEASE | MEM_COALESCE_PLACEHOLDERS => coalesce(&mut space, at, size),
        _ => Err(ERROR_INVALID_PARAMETER),
    }
}

/// `MEM_RELEASE`: the allocation that starts at `at` goes.
pub(crate) fn release(space: &mut Space, at: usize, size: usize) -> Win<()> {
    if size != 0 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let len = match space.allocs.get(&at) {
        None => return Err(ERROR_INVALID_ADDRESS),
        Some(a) if matches!(a.kind, Kind::View(_)) => return Err(ERROR_INVALID_PARAMETER),
        Some(a) => a.size,
    };
    states::claim(at, at + len, 0);
    space.unlock_range(at, at + len);
    // Back to the kernel; or, a diagnostic, kept with no access (`quarantine`).
    let kept = quarantine::on();
    let gone = if kept { sys::map_anon(Place::Over(at), len, libc::PROT_NONE).map(|_| ()) } else { sys::unmap(at, len) };
    if let Err(e) = gone {
        if let Some(a) = space.allocs.get(&at) {
            space::repaint(at, a, at, at + len);
        }
        return Err(os_error(&e));
    }
    states::fill(at, at + len, 0);
    space.allocs.remove(&at);
    if kept {
        space.quarantine.keep(at, at + len);
    }
    Ok(())
}

fn decommit(space: &mut Space, at: usize, size: usize) -> Win<()> {
    let Some((base, a)) = space.find(at) else { return Err(ERROR_INVALID_ADDRESS) };
    let (start, end) = if size == 0 {
        if at != base {
            return Err(ERROR_INVALID_PARAMETER);
        }
        (base, base + a.size)
    } else {
        pages(at, size).ok_or(ERROR_INVALID_PARAMETER)?
    };
    if end > base + a.size {
        return Err(ERROR_INVALID_ADDRESS);
    }
    match a.kind {
        Kind::Private => {}
        Kind::Placeholder => return Err(ERROR_INVALID_ADDRESS),
        Kind::View(_) => return Err(ERROR_INVALID_PARAMETER),
    }
    let watched = a.watch == Watch::Kernel;
    if space.any_locked(start, end) {
        // SAFETY: our own pages; locked pages refuse MADV_DONTNEED.
        unsafe { libc::munlock(start as *const libc::c_void, end - start) };
        space.unlock_range(start, end);
    }
    states::claim(start, end, 0);
    let dropped = sys::advise(start, end - start, libc::MADV_DONTNEED).and_then(|()| sys::protect(start, end - start, libc::PROT_NONE));
    let Some(a) = space.allocs.get_mut(&base) else { return Err(ERROR_INVALID_ADDRESS) };
    if let Err(e) = dropped {
        space::repaint(base, a, start, end);
        return Err(os_error(&e));
    }
    states::fill(start, end, 0);
    // The pages are empty entries again: markers for when they come back.
    if watched && let Some(u) = sys::uffd() {
        let _ = u.protect(start, end - start);
    }
    a.runs.update(start - base, end - base, |_| Page::RESERVED);
    Ok(())
}

/// `MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER`: an allocation that replaced a
/// placeholder becomes one again; or part of a placeholder becomes a
/// placeholder of its own (a split).
fn to_placeholder(space: &mut Space, at: usize, size: usize) -> Win<()> {
    let Some((base, a)) = space.find(at) else { return Err(ERROR_INVALID_ADDRESS) };
    let (len, origin) = (a.size, a.origin);
    match a.kind {
        Kind::Private if origin != 0 && at == base && (size == 0 || size.next_multiple_of(PAGE) == len) => {
            states::claim(base, base + len, 0);
            space.unlock_range(base, base + len);
            if let Err(e) = sys::map_anon(Place::Over(base), len, libc::PROT_NONE) {
                if let Some(a) = space.allocs.get(&base) {
                    space::repaint(base, a, base, base + len);
                }
                return Err(os_error(&e));
            }
            states::fill(base, base + len, 0);
            let mut p = Alloc::new(len, Kind::Placeholder, PAGE_NOACCESS);
            p.origin = origin;
            space.allocs.insert(base, p);
            Ok(())
        }
        Kind::Placeholder => {
            let end = at.checked_add(size).ok_or(ERROR_INVALID_PARAMETER)?;
            let whole = at == base && end == base + len;
            if size == 0 || !at.is_multiple_of(PAGE) || !size.is_multiple_of(PAGE) || end > base + len || whole {
                return Err(ERROR_INVALID_PARAMETER);
            }
            space.allocs.remove(&base);
            for (s, e) in [(base, at), (at, end), (end, base + len)] {
                if s < e {
                    let mut p = Alloc::new(e - s, Kind::Placeholder, PAGE_NOACCESS);
                    p.origin = origin;
                    space.allocs.insert(s, p);
                }
            }
            Ok(())
        }
        _ => Err(ERROR_INVALID_PARAMETER),
    }
}

/// `MEM_RELEASE | MEM_COALESCE_PLACEHOLDERS`: placeholders of one
/// reservation that exactly cover `[at, at + size)` become one.
fn coalesce(space: &mut Space, at: usize, size: usize) -> Win<()> {
    let end = at.checked_add(size).filter(|_| size != 0).ok_or(ERROR_INVALID_PARAMETER)?;
    let origin = match space.allocs.get(&at) {
        Some(a) if a.placeholder() => a.origin,
        Some(_) => return Err(ERROR_INVALID_PARAMETER),
        None => return Err(ERROR_INVALID_ADDRESS),
    };
    let mut parts = Vec::new();
    let mut cursor = at;
    while cursor < end {
        match space.allocs.get(&cursor) {
            Some(a) if a.placeholder() && a.origin == origin && cursor + a.size <= end => {
                parts.push(cursor);
                cursor += a.size;
            }
            _ => return Err(ERROR_INVALID_PARAMETER),
        }
    }
    if parts.len() > 1 {
        for part in parts {
            space.allocs.remove(&part);
        }
        let mut joined = Alloc::new(size, Kind::Placeholder, PAGE_NOACCESS);
        joined.origin = origin;
        space.allocs.insert(at, joined);
    }
    Ok(())
}

/// `VirtualProtect`: the old protection of the first page.
pub(crate) fn protect(at: usize, size: usize, new: u32) -> Win<u32> {
    if size == 0 || !valid_protection(new) {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let (start, end) = pages(at, size).ok_or(ERROR_INVALID_PARAMETER)?;
    let mut space = space::write();
    let Some((base, a)) = space.find(start) else {
        if space.overlaps(start, end) {
            return Err(ERROR_INVALID_ADDRESS);
        }
        if space.quarantine.meets(start, end) {
            quarantine::refused("VirtualProtect", start, end);
            return Err(ERROR_INVALID_ADDRESS);
        }
        return foreign_protect(start, end, new);
    };
    if end > base + a.size || !a.runs.all(start - base, end - base, |p| p.committed) {
        return Err(ERROR_INVALID_ADDRESS);
    }
    match &a.kind {
        Kind::View(v) if !crate::section::allows(v, new) => return Err(ERROR_ACCESS_DENIED),
        Kind::View(_) => {}
        _ if matches!(base_protection(new), Some(PAGE_WRITECOPY | PAGE_EXECUTE_WRITECOPY)) => {
            return Err(ERROR_INVALID_PARAMETER);
        }
        _ => {}
    }
    let old = space::live(start, a.runs.at(start - base).2).protect;
    let page = Page::committed(new);
    let Some(a) = space.allocs.get_mut(&base) else { return Err(ERROR_INVALID_ADDRESS) };
    if let Err(e) = space::set_pages(start, end, page) {
        space::repaint(base, a, start, end);
        return Err(os_error(&e));
    }
    a.runs.update(start - base, end - base, |_| page);
    Ok(old)
}

/// `VirtualProtect` of memory this crate did not map (a library's, Rust's,
/// a stack): the kernel's protection changes, nothing else is kept.
/// shortcut: a guard there is no access, a fault there an access violation.
fn foreign_protect(start: usize, end: usize, new: u32) -> Win<u32> {
    let Some(v) = sys::vma_from(start).filter(|v| v.start <= start) else { return Err(ERROR_INVALID_ADDRESS) };
    let old = space::vma_protect(v);
    sys::protect(start, end - start, sys::linux_prot(new)).map_err(|e| match e.raw_os_error() {
        Some(libc::ENOMEM) => ERROR_INVALID_ADDRESS,
        _ => os_error(&e),
    })?;
    Ok(old)
}

/// The committed pages of `[start, end)` in our books, or the range wholly
/// outside them; `Err` if any page of ours there is not committed.
fn committed_or_foreign(space: &Space, start: usize, end: usize) -> Win<()> {
    match space.find(start) {
        Some((base, a)) if end <= base + a.size && a.runs.all(start - base, end - base, |p| p.committed) => Ok(()),
        Some(_) => Err(ERROR_INVALID_ADDRESS),
        None if space.overlaps(start, end) => Err(ERROR_INVALID_ADDRESS),
        None if space.quarantine.meets(start, end) => {
            quarantine::refused("VirtualLock or VirtualUnlock", start, end);
            Err(ERROR_INVALID_ADDRESS)
        }
        None => Ok(()),
    }
}

/// `VirtualLock`.
pub(crate) fn lock(at: usize, size: usize) -> Win<()> {
    let (start, end) = pages(at, size).ok_or(ERROR_INVALID_PARAMETER)?;
    let mut space = space::write();
    committed_or_foreign(&space, start, end)?;
    // SAFETY: committed pages (or memory of the process's own).
    if unsafe { libc::mlock(start as *const libc::c_void, end - start) } != 0 {
        const ERROR_WORKING_SET_QUOTA: u32 = 1453;
        return Err(match sys::errno() {
            libc::ENOMEM | libc::EAGAIN => ERROR_WORKING_SET_QUOTA,
            libc::EPERM => ERROR_ACCESS_DENIED,
            _ => ERROR_INVALID_ADDRESS,
        });
    }
    space.lock_range(start, end);
    Ok(())
}

/// `VirtualUnlock`: pages that were not locked are refused
/// (`ERROR_NOT_LOCKED`) and leave the working set, as on Windows; here they
/// are made the first the kernel reclaims (`MADV_COLD`), contents kept.
pub(crate) fn unlock(at: usize, size: usize) -> Win<()> {
    let (start, end) = pages(at, size).ok_or(ERROR_INVALID_PARAMETER)?;
    let mut space = space::write();
    committed_or_foreign(&space, start, end)?;
    let all = space.all_locked(start, end);
    if space.any_locked(start, end) {
        // SAFETY: our own committed pages.
        unsafe { libc::munlock(start as *const libc::c_void, end - start) };
        space.unlock_range(start, end);
    }
    if all {
        return Ok(());
    }
    let _ = sys::advise(start, end - start, libc::MADV_COLD);
    Err(ERROR_NOT_LOCKED)
}

/// The committed private pages `[start, end)`, all of one allocation (what
/// `MEM_RESET` and `DiscardVirtualMemory` take): whether watched.
fn private_committed(space: &Space, start: usize, end: usize) -> Win<bool> {
    match space.holding(start, end) {
        Some((base, a)) if matches!(a.kind, Kind::Private) && a.runs.all(start - base, end - base, |p| p.committed) => {
            Ok(a.watch == Watch::Kernel)
        }
        _ => Err(ERROR_INVALID_ADDRESS),
    }
}

/// Committed pages whose contents no longer matter (`MEM_RESET`,
/// `DiscardVirtualMemory`): given back to the kernel, still committed. A
/// write-watched page is dropped at once and armed again (a page freed
/// lazily and then read would count as written, `sys`); others lazily
/// (`MADV_FREE`).
fn discard_pages(start: usize, end: usize, watched: bool) -> Win<()> {
    let len = end - start;
    if watched {
        sys::advise(start, len, libc::MADV_DONTNEED).map_err(|e| os_error(&e))?;
        if let Some(u) = sys::uffd() {
            let _ = u.protect(start, len);
        }
        return Ok(());
    }
    sys::advise(start, len, libc::MADV_FREE)
        .or_else(|_| sys::advise(start, len, libc::MADV_DONTNEED))
        .map_err(|e| os_error(&e))
}

/// `MEM_RESET` (`undo`: `MEM_RESET_UNDO`).
/// shortcut: the undo says the contents are kept; pages the kernel took
/// meanwhile read as zeros.
fn reset(at: usize, size: usize, undo: bool) -> Win<usize> {
    let (start, end) = pages(at, size).ok_or(ERROR_INVALID_PARAMETER)?;
    let space = space::write();
    let watched = private_committed(&space, start, end)?;
    if !undo {
        discard_pages(start, end, watched)?;
    }
    Ok(start)
}

/// `DiscardVirtualMemory`.
pub(crate) fn discard(at: usize, size: usize) -> Win<()> {
    let (start, end) = pages(at, size).ok_or(ERROR_INVALID_PARAMETER)?;
    let space = space::write();
    let watched = private_committed(&space, start, end)?;
    discard_pages(start, end, watched)
}

/// `OfferVirtualMemory`/`ReclaimVirtualMemory`: offered pages are kept (the
/// kernel reclaims cold memory by itself), so a reclaim finds them intact.
pub(crate) fn offered(at: usize, size: usize) -> Win<()> {
    let (start, end) = pages(at, size).ok_or(ERROR_INVALID_PARAMETER)?;
    private_committed(&space::read(), start, end).map(|_| ())
}

/// The image flag of the allocation at `base` ([`crate::set_image`]).
pub(crate) fn set_image(base: usize, image: bool) -> bool {
    let mut space = space::write();
    match space.allocs.get_mut(&base) {
        Some(a) if matches!(a.kind, Kind::Private) => {
            a.image = image;
            true
        }
        _ => false,
    }
}
