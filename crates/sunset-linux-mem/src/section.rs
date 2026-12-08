//! Sections (`CreateFileMappingW`) and their views (`MapViewOfFile{,3}`,
//! `UnmapViewOfFile{,2}`).
//!
//! A pagefile section is a memfd, a file's section a duplicate of the
//! file's descriptor (files are fd handles, `sunset-linux-core`); the section is a
//! table handle, and each view holds it, so it lives on after `CloseHandle`
//! while views remain, as on Windows.
//!
//! A view replaces a placeholder with one `mmap(MAP_SHARED | MAP_FIXED)`
//! over it, and goes back to a placeholder with one anonymous `PROT_NONE`
//! mapping over it (`MEM_PRESERVE_PLACEHOLDER`). Neither ever leaves the
//! range as plain read-write memory: Wine does (docs/linux-proton.md, Sunset
//! PR #390), mapping the section only after making the pages anonymous
//! read-write for a moment, and a title thread's write in that moment went
//! to memory thrown away a moment later. Here a thread that touches the
//! range meanwhile faults (as on Windows, where Sunset's handler waits for
//! the mapping) and its write is never lost.
//!
//! `SEC_RESERVE` pagefile sections keep a commit bit per page: a view's pages
//! are `PROT_NONE` (`MEM_RESERVE` to `VirtualQuery`) until `VirtualAlloc`
//! commits them through any view, which commits them for every view
//! (`xmem`'s `commit_shown` relies on that: "committed for one view is for
//! all").

use std::collections::BTreeMap;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::space::{self, Alloc, Kind, Page, Runs, Space, View, os_error};
use crate::sys::{self, GRANULE, PAGE, Place};
use crate::states;
use crate::win::*;

pub(crate) struct Section {
    pub id: u64,
    pub fd: OwnedFd,
    pub size: u64,
    /// The page protection it was made with (the most its views may have).
    pub protect: u32,
    /// `SEC_RESERVE` (pagefile sections only): pages are committed by views.
    pub reserve: bool,
    /// A file's pages (not the pagefile's).
    pub file: bool,
    /// A bit per page, committed (`reserve` sections).
    committed: Mutex<Vec<u64>>,
}

impl Section {
    /// Commits section pages `[first, last)`: the runs that were not yet.
    pub(crate) fn commit_pages(&self, first: usize, last: usize) -> Vec<(usize, usize)> {
        let mut bits = self.committed.lock().unwrap_or_else(|e| e.into_inner());
        let mut fresh: Vec<(usize, usize)> = Vec::new();
        for p in first..last {
            let (word, bit) = (p / 64, 1u64 << (p % 64));
            if word < bits.len() && bits[word] & bit == 0 {
                bits[word] |= bit;
                match fresh.last_mut() {
                    Some((_, end)) if *end == p => *end += 1,
                    _ => fresh.push((p, p + 1)),
                }
            }
        }
        fresh
    }

    /// The committed runs of section pages within `[first, last)`.
    pub(crate) fn committed_runs(&self, first: usize, last: usize) -> Vec<(usize, usize)> {
        let bits = self.committed.lock().unwrap_or_else(|e| e.into_inner());
        let mut runs: Vec<(usize, usize)> = Vec::new();
        for p in first..last {
            if bits.get(p / 64).is_some_and(|w| w >> (p % 64) & 1 != 0) {
                match runs.last_mut() {
                    Some((_, end)) if *end == p => *end += 1,
                    _ => runs.push((p, p + 1)),
                }
            }
        }
        runs
    }
}

/// Named sections (in this process: no other process shares them).
static NAMES: Mutex<BTreeMap<Vec<u16>, Weak<Section>>> = Mutex::new(BTreeMap::new());
static IDS: AtomicU64 = AtomicU64::new(1);

fn named(name: &[u16]) -> Option<Arc<Section>> {
    let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
    names.retain(|_, s| s.strong_count() > 0);
    names.get(name).and_then(Weak::upgrade)
}

/// `CreateFileMappingW`: the section's handle, and whether a section of that
/// name was there already (then it is that one, `ERROR_ALREADY_EXISTS`).
pub(crate) fn create(file: usize, protect: u32, size: u64, name: Option<Vec<u16>>) -> Win<(usize, bool)> {
    let page = protect & 0xff;
    let sec = protect & !0xff;
    if !matches!(page, PAGE_READONLY | PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY) {
        return Err(ERROR_INVALID_PARAMETER);
    }
    const SEC_IMAGE: u32 = 0x100_0000;
    if sec & SEC_IMAGE != 0 {
        // Images are the loader's: they are mapped as private memory.
        return Err(ERROR_NOT_SUPPORTED);
    }
    if sec & SEC_COMMIT != 0 && sec & SEC_RESERVE != 0 {
        return Err(ERROR_INVALID_PARAMETER);
    }
    if let Some(name) = &name
        && let Some(existing) = named(name)
    {
        return Ok((sunset_linux_core::insert(existing, "section"), true));
    }
    const INVALID_HANDLE_VALUE: usize = usize::MAX;
    let (fd, size, reserve) = if file == INVALID_HANDLE_VALUE {
        // The pagefile.
        if size == 0 {
            return Err(ERROR_INVALID_PARAMETER);
        }
        (sys::memfd(size).map_err(|e| os_error(&e))?, size, sec & SEC_RESERVE != 0)
    } else {
        let Some(fd) = sunset_linux_core::handle_fd(file) else { return Err(ERROR_INVALID_HANDLE) };
        // SAFETY: a descriptor the caller holds a handle to; the copy is ours.
        let dup = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 0) };
        if dup < 0 {
            return Err(ERROR_INVALID_HANDLE);
        }
        // SAFETY: a new descriptor nobody else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(dup) };
        let len = sys::file_size(fd.as_raw_fd()).map_err(|e| os_error(&e))?;
        let size = if size == 0 { len } else { size };
        if size == 0 {
            return Err(ERROR_FILE_INVALID);
        }
        if size > len {
            // Windows grows the file to the section's size.
            // SAFETY: our own descriptor.
            if !writable(page) || unsafe { libc::ftruncate(fd.as_raw_fd(), size as libc::off_t) } != 0 {
                return Err(ERROR_NOT_ENOUGH_MEMORY);
            }
        }
        (fd, size, false)
    };
    let pages = usize::try_from(size.div_ceil(PAGE as u64)).map_err(|_| ERROR_NOT_ENOUGH_MEMORY)?;
    let section = Arc::new(Section {
        id: IDS.fetch_add(1, Ordering::Relaxed),
        fd,
        size,
        protect: page,
        reserve,
        file: file != INVALID_HANDLE_VALUE,
        committed: Mutex::new(if reserve { vec![0; pages.div_ceil(64)] } else { Vec::new() }),
    });
    let section = match name {
        Some(name) => {
            let mut names = NAMES.lock().unwrap_or_else(|e| e.into_inner());
            match names.get(&name).and_then(Weak::upgrade) {
                // Made by another thread meanwhile: that one.
                Some(theirs) => {
                    drop(names);
                    return Ok((sunset_linux_core::insert(theirs, "section"), true));
                }
                None => {
                    names.insert(name, Arc::downgrade(&section));
                    section
                }
            }
        }
        None => section,
    };
    Ok((sunset_linux_core::insert(section, "section"), false))
}

/// The protection a view of `access` (`FILE_MAP_*`) has, as Windows reads it.
pub(crate) fn access_protection(access: u32) -> u32 {
    let exec = access & FILE_MAP_EXECUTE != 0;
    match () {
        _ if access & FILE_MAP_WRITE != 0 => if exec { PAGE_EXECUTE_READWRITE } else { PAGE_READWRITE },
        _ if access & FILE_MAP_COPY != 0 => if exec { PAGE_EXECUTE_WRITECOPY } else { PAGE_WRITECOPY },
        _ if access & FILE_MAP_READ != 0 => if exec { PAGE_EXECUTE_READ } else { PAGE_READONLY },
        _ if exec => PAGE_EXECUTE,
        _ => PAGE_NOACCESS,
    }
}

/// Whether a section made with `section` lets a view have `view`.
fn section_allows(section: u32, view: u32) -> bool {
    let copy = matches!(view & 0xff, PAGE_WRITECOPY | PAGE_EXECUTE_WRITECOPY);
    let shared_write = writable(view) && !copy;
    (!shared_write || matches!(section, PAGE_READWRITE | PAGE_EXECUTE_READWRITE)) && (!executable(view) || executable(section))
}

/// Whether a page of view `v` may be given `new`.
pub(crate) fn allows(v: &View, new: u32) -> bool {
    let copy = matches!(new & 0xff, PAGE_WRITECOPY | PAGE_EXECUTE_WRITECOPY);
    (!copy || v.copy) && (!writable(new) || writable(v.most)) && (!executable(new) || executable(v.most))
}

/// What `MapViewOfFile3` is asked.
pub(crate) struct MapAsk {
    pub section: Arc<Section>,
    pub at: usize,
    pub offset: u64,
    pub size: usize,
    /// `MEM_REPLACE_PLACEHOLDER`: `at` is a placeholder exactly as long.
    pub replace: bool,
    pub protect: u32,
    pub lowest: usize,
    pub highest: usize,
    pub align: usize,
}

pub(crate) fn map_view(ask: MapAsk) -> Win<usize> {
    let section = ask.section;
    let Some(view_page) = base_protection(ask.protect) else { return Err(ERROR_INVALID_PARAMETER) };
    if !section_allows(section.protect, view_page) {
        return Err(ERROR_ACCESS_DENIED);
    }
    if !ask.offset.is_multiple_of(GRANULE as u64) {
        return Err(ERROR_MAPPED_ALIGNMENT);
    }
    let size = match ask.size {
        0 => section.size.checked_sub(ask.offset).filter(|&n| n > 0).and_then(|n| usize::try_from(n).ok()).ok_or(ERROR_INVALID_PARAMETER)?,
        n => n,
    };
    if ask.offset.checked_add(size as u64).is_none_or(|end| end > section.size) {
        return Err(ERROR_ACCESS_DENIED);
    }
    let len = size.checked_next_multiple_of(PAGE).ok_or(ERROR_INVALID_PARAMETER)?;
    let copy = matches!(view_page, PAGE_WRITECOPY | PAGE_EXECUTE_WRITECOPY);
    let mut space = space::write();
    // Where it goes; `ours`: a reservation made just for it, to undo.
    let (place, origin, ours) = if ask.replace {
        match space.allocs.get(&ask.at) {
            Some(a) if a.placeholder() && a.size == len => (Place::Over(ask.at), a.origin, false),
            _ => return Err(ERROR_INVALID_ADDRESS),
        }
    } else if ask.at != 0 {
        if !ask.at.is_multiple_of(GRANULE) {
            return Err(ERROR_MAPPED_ALIGNMENT);
        }
        if ask.at.checked_add(len).is_none_or(|end| end > space::TOP || space.overlaps(ask.at, end)) {
            return Err(ERROR_INVALID_ADDRESS);
        }
        space.quarantine.make_room(ask.at, ask.at + len);
        (Place::Exactly(ask.at), 0, false)
    } else if ask.lowest != 0 || ask.highest != 0 || ask.align > GRANULE {
        let align = ask.align.max(GRANULE);
        if !align.is_power_of_two() {
            return Err(ERROR_INVALID_PARAMETER);
        }
        let highest = if ask.highest == 0 { space::TOP - 1 } else { ask.highest };
        (Place::Over(crate::quarantine::reserve_in(&mut space, ask.lowest, highest, len, align, false)?), 0, true)
    } else {
        (Place::Over(sys::reserve_aligned(len, GRANULE).map_err(|e| os_error(&e))?), 0, true)
    };
    let first = (ask.offset / PAGE as u64) as usize;
    let committed = section.reserve.then(|| section.committed_runs(first, first + len / PAGE));
    let prot = if committed.is_some() { libc::PROT_NONE } else { sys::linux_prot(ask.protect) };
    let at = match sys::map_fd(place, len, prot, !copy, section.fd.as_raw_fd(), ask.offset) {
        Ok(at) => at,
        Err(e) => {
            match place {
                // A MAP_FIXED that fails may have dropped what was there.
                Place::Over(p) if !ours => {
                    let _ = sys::map_anon(Place::Over(p), len, libc::PROT_NONE);
                }
                Place::Over(p) => {
                    let _ = sys::unmap(p, len);
                }
                _ => {}
            }
            return Err(os_error(&e));
        }
    };
    let page = Page::committed(ask.protect);
    let mut runs = Runs::new(len, if committed.is_some() { Page::RESERVED } else { page });
    match &committed {
        None => states::fill(at, at + len, states::of(true, ask.protect)),
        Some(runs_of) => {
            for &(p0, p1) in runs_of {
                let (s, e) = ((p0 - first) * PAGE, (p1 - first) * PAGE);
                if space::set_pages(at + s, at + e, page).is_ok() {
                    runs.update(s, e, |_| page);
                }
            }
        }
    }
    let id = section.id;
    let mut a = Alloc::new(len, Kind::View(View { section, offset: ask.offset, most: ask.protect, copy }), ask.protect);
    a.origin = origin;
    a.runs = runs;
    space.allocs.insert(at, a);
    space.views.entry(id).or_default().insert(at);
    Ok(at)
}

/// `UnmapViewOfFile{,2}` of the view holding `at`; `preserve`: it becomes a
/// placeholder again.
pub(crate) fn unmap_view(at: usize, preserve: bool) -> Win<()> {
    let mut space = space::write();
    let Some((base, a)) = space.find(at) else { return Err(ERROR_INVALID_ADDRESS) };
    let Kind::View(v) = &a.kind else { return Err(ERROR_INVALID_ADDRESS) };
    let (len, id, origin) = (a.size, v.section.id, a.origin);
    states::claim(base, base + len, 0);
    space.unlock_range(base, base + len);
    // No placeholder left: back to the kernel; or, a diagnostic, kept with
    // no access (`quarantine`).
    let kept = !preserve && crate::quarantine::on();
    let done = if preserve || kept {
        sys::map_anon(Place::Over(base), len, libc::PROT_NONE).map(|_| ())
    } else {
        sys::unmap(base, len)
    };
    if let Err(e) = done {
        if let Some(a) = space.allocs.get(&base) {
            space::repaint(base, a, base, base + len);
        }
        return Err(os_error(&e));
    }
    states::fill(base, base + len, 0);
    if preserve {
        let mut p = Alloc::new(len, Kind::Placeholder, PAGE_NOACCESS);
        p.origin = if origin != 0 { origin } else { space.origin() };
        space.allocs.insert(base, p);
    } else {
        space.allocs.remove(&base);
        if kept {
            space.quarantine.keep(base, base + len);
        }
    }
    if let Some(set) = space.views.get_mut(&id) {
        set.remove(&base);
        if set.is_empty() {
            space.views.remove(&id);
        }
    }
    Ok(())
}

/// `MEM_COMMIT` over a view: for a `SEC_RESERVE` section the section's
/// pages become committed, in every view of them (with each view's own
/// protection); the asked range takes `protect`.
pub(crate) fn commit_view(space: &mut Space, base: usize, start: usize, end: usize, protect: u32) -> Win<usize> {
    let Some(Kind::View(v)) = space.allocs.get(&base).map(|a| &a.kind) else { return Err(ERROR_INVALID_ADDRESS) };
    if !allows(v, protect) {
        return Err(ERROR_ACCESS_DENIED);
    }
    let (section, offset) = (v.section.clone(), v.offset as usize);
    if section.reserve {
        let first = (offset + (start - base)) / PAGE;
        let fresh = section.commit_pages(first, first + (end - start) / PAGE);
        let others: Vec<usize> =
            space.views.get(&section.id).map(|set| set.iter().copied().filter(|&b| b != base).collect()).unwrap_or_default();
        for other in others {
            let Some(o) = space.allocs.get_mut(&other) else { continue };
            let Kind::View(ov) = &o.kind else { continue };
            let (o_first, o_pages) = (ov.offset as usize / PAGE, o.size / PAGE);
            let page = Page::committed(o.protect);
            for &(p0, p1) in &fresh {
                let (lo, hi) = (p0.max(o_first), p1.min(o_first + o_pages));
                if lo < hi {
                    let (s, e) = ((lo - o_first) * PAGE, (hi - o_first) * PAGE);
                    if space::set_pages(other + s, other + e, page).is_ok() {
                        o.runs.update(s, e, |_| page);
                    }
                }
            }
        }
    }
    let page = Page::committed(protect);
    let Some(a) = space.allocs.get_mut(&base) else { return Err(ERROR_INVALID_ADDRESS) };
    if let Err(e) = space::set_pages(start, end, page) {
        space::repaint(base, a, start, end);
        return Err(os_error(&e));
    }
    a.runs.update(start - base, end - base, |_| page);
    Ok(start)
}
