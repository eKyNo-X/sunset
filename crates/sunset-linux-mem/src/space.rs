//! The address space as Windows describes it: every allocation this crate
//! made (reservation, placeholder, view), each with its pages in runs of one
//! state, under one lock. `VirtualQuery` answers from here, not from the
//! kernel, because Linux keeps none of it: a reservation and a placeholder
//! are both `PROT_NONE` there, a decommitted page is a page with no access,
//! and two allocations side by side may be one kernel mapping.
//!
//! Memory this crate did not map (libraries, thread stacks, Rust's heap) is
//! described from the kernel's mappings ([`query`]): committed, with the
//! mapping's protection, as image, mapped or private memory.
//!
//! Lock rules: the kernel's mappings of our allocations change only with the
//! write lock held, so a reader sees them as described, and the page bytes
//! of [`crate::states`] (what the fault handler reads, lock-free) change with
//! them ([`set_pages`]). Nothing here touches the memory it describes while
//! holding the lock: copies to the caller's out-parameters happen after it is
//! let go. Lock order: this lock, then a section's commit bits; the handle
//! table of `sunset-linux-core` is never asked while this lock is held.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use windows_sys::Win32::System::Memory::MEMORY_BASIC_INFORMATION;

use crate::quarantine::Quarantine;
use crate::section::Section;
use crate::states;
use crate::sys::{self, GRANULE, PAGE, Place};
use crate::win::*;

/// One above the highest address Windows gives an application
/// (`lpMaximumApplicationAddress` + 1); Linux's own top (with four-level
/// page tables) is just below it.
pub(crate) const TOP: usize = 0x7fff_ffff_0000;

/// What a page is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Page {
    pub committed: bool,
    /// The Win32 protection, with its modifiers (`PAGE_GUARD`, the cache
    /// bits); 0 when reserved.
    pub protect: u32,
}

impl Page {
    pub(crate) const RESERVED: Page = Page { committed: false, protect: 0 };

    pub(crate) fn committed(protect: u32) -> Page {
        Page { committed: true, protect }
    }

    /// The protection the kernel gives the page.
    pub(crate) fn prot(self) -> i32 {
        if self.committed { sys::linux_prot(self.protect) } else { libc::PROT_NONE }
    }
}

/// The pages of an allocation, by offset: start → (end, state). The runs
/// cover the allocation and neighbours differ, so a run is what
/// `VirtualQuery` calls a region.
#[derive(Clone, Debug)]
pub(crate) struct Runs {
    map: BTreeMap<usize, (usize, Page)>,
}

impl Runs {
    pub(crate) fn new(len: usize, page: Page) -> Runs {
        Runs { map: BTreeMap::from([(0, (len, page))]) }
    }

    /// The run holding `off`: start, end and state.
    pub(crate) fn at(&self, off: usize) -> (usize, usize, Page) {
        let (&start, &(end, page)) = self.map.range(..=off).next_back().unwrap_or((&0, &(0, Page::RESERVED)));
        (start, end, page)
    }

    /// A run starts at `off` (inside the allocation).
    fn cut(&mut self, off: usize) {
        let (start, end, page) = self.at(off);
        if start < off && off < end {
            self.map.insert(start, (off, page));
            self.map.insert(off, (end, page));
        }
    }

    /// The pages of `[start, end)` become what `f` makes of their state.
    pub(crate) fn update(&mut self, start: usize, end: usize, mut f: impl FnMut(Page) -> Page) {
        if start >= end {
            return;
        }
        self.cut(start);
        self.cut(end);
        let keys: Vec<usize> = self.map.range(start..end).map(|(&k, _)| k).collect();
        for k in keys {
            if let Some(run) = self.map.get_mut(&k) {
                run.1 = f(run.1);
            }
        }
        self.merge(start, end);
    }

    /// Joins equal neighbours from the run before `start` to the run at `end`.
    fn merge(&mut self, start: usize, end: usize) {
        let mut at = self.map.range(..start).next_back().map_or(start, |(&k, _)| k);
        while let Some(&(run_end, page)) = self.map.get(&at) {
            match self.map.get(&run_end) {
                Some(&(next_end, next)) if next == page => {
                    self.map.remove(&run_end);
                    self.map.insert(at, (next_end, page));
                }
                _ if run_end > end => break,
                _ => at = run_end,
            }
        }
    }

    /// The runs over `[start, end)`, clipped to it.
    pub(crate) fn iter(&self, start: usize, end: usize) -> impl Iterator<Item = (usize, usize, Page)> + '_ {
        let first = self.map.range(..=start).next_back().map_or(start, |(&k, _)| k);
        self.map.range(first..end).map(move |(&s, &(e, page))| (s.max(start), e.min(end), page)).filter(|(s, e, _)| s < e)
    }

    pub(crate) fn all(&self, start: usize, end: usize, f: impl Fn(Page) -> bool) -> bool {
        self.iter(start, end).all(|(_, _, page)| f(page))
    }

    /// Bytes committed.
    pub(crate) fn committed(&self) -> usize {
        self.map.iter().filter(|(_, (_, p))| p.committed).map(|(&s, &(e, _))| e - s).sum()
    }
}

/// A view of a section.
pub(crate) struct View {
    pub section: Arc<Section>,
    pub offset: u64,
    /// The protection it was mapped with: the most its pages may be given.
    pub most: u32,
    /// Copy on write (a private mapping of the section).
    pub copy: bool,
}

pub(crate) enum Kind {
    /// `VirtualAlloc` memory (also a placeholder an allocation replaced).
    Private,
    /// A placeholder: address space only a view or an allocation can fill.
    Placeholder,
    View(View),
}

/// How an allocation's writes are watched (`MEM_WRITE_WATCH`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Watch {
    No,
    /// By the kernel: userfaultfd write protection, read by `PAGEMAP_SCAN`.
    Kernel,
    /// Not at all (no userfaultfd): every committed page counts as written.
    All,
}

pub(crate) struct Alloc {
    pub size: usize,
    pub kind: Kind,
    /// `AllocationProtect`.
    pub protect: u32,
    pub watch: Watch,
    /// The placeholder reservation this came from (its parts, the views and
    /// allocations that replaced them): only those join again. 0: none.
    pub origin: u64,
    /// A module's image (the loader's mapping of a PE file, [`crate::set_image`]).
    pub image: bool,
    pub runs: Runs,
}

impl Alloc {
    pub(crate) fn new(size: usize, kind: Kind, protect: u32) -> Alloc {
        Alloc { size, kind, protect, watch: Watch::No, origin: 0, image: false, runs: Runs::new(size, Page::RESERVED) }
    }

    /// `MEMORY_BASIC_INFORMATION::Type`.
    pub(crate) fn kind_type(&self) -> u32 {
        match self.kind {
            _ if self.image => MEM_IMAGE,
            Kind::View(_) => MEM_MAPPED,
            _ => MEM_PRIVATE,
        }
    }

    pub(crate) fn placeholder(&self) -> bool {
        matches!(self.kind, Kind::Placeholder)
    }
}

pub(crate) struct Space {
    pub allocs: BTreeMap<usize, Alloc>,
    /// The views of each section (by section id): their bases.
    pub views: BTreeMap<u64, BTreeSet<usize>>,
    /// `VirtualLock`ed ranges: start → end, disjoint.
    pub locked: BTreeMap<usize, usize>,
    /// Released ranges kept with no access (`SUNSET_MEM_QUARANTINE=1`).
    pub quarantine: Quarantine,
    origins: u64,
}

static SPACE: RwLock<Space> = RwLock::new(Space {
    allocs: BTreeMap::new(),
    views: BTreeMap::new(),
    locked: BTreeMap::new(),
    quarantine: Quarantine::new(),
    origins: 0,
});

pub(crate) fn read() -> RwLockReadGuard<'static, Space> {
    SPACE.read().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn write() -> RwLockWriteGuard<'static, Space> {
    SPACE.write().unwrap_or_else(|e| e.into_inner())
}

/// Pages `[start, end)` (whole pages of one allocation of ours) become
/// `page` in the kernel and in the page bytes, in the order that keeps the
/// bytes from ever allowing more than the kernel does: narrowed to what the
/// old and new states both allow, then `mprotect`, then the new value. The
/// caller updates the runs once this succeeds.
pub(crate) fn set_pages(start: usize, end: usize, page: Page) -> std::io::Result<()> {
    let byte = states::of(page.committed, page.protect);
    states::claim(start, end, byte);
    sys::protect(start, end - start, page.prot())?;
    states::fill(start, end, byte);
    Ok(())
}

/// The page bytes of `[start, end)` of the allocation at `base` say what its
/// runs say again (after a kernel call that failed half way).
pub(crate) fn repaint(base: usize, a: &Alloc, start: usize, end: usize) {
    for (s, e, p) in a.runs.iter(start - base, end - base) {
        states::fill(base + s, base + e, states::of(p.committed, p.protect));
    }
}

/// The page at `at`, whose run says `p`, as it is now: a guard the fault
/// handler took (in the page bytes alone, as it may not touch the runs) is
/// gone.
pub(crate) fn live(at: usize, p: Page) -> Page {
    if p.committed && p.protect & PAGE_GUARD != 0 && states::get(at) & states::GUARD == 0 {
        Page { protect: p.protect & !PAGE_GUARD, ..p }
    } else {
        p
    }
}

/// The region `VirtualQuery` names at `page` of the allocation at `base`:
/// its end and state. Runs with guards are read page by page (the handler
/// may have taken some), so a run whose guard went joins its neighbours.
pub(crate) fn region(base: usize, a: &Alloc, page: usize) -> (usize, Page) {
    let guarded = |p: Page| p.committed && p.protect & PAGE_GUARD != 0;
    let first = live(page, a.runs.at(page - base).2);
    let mut end = page;
    for (s, e, p) in a.runs.iter(page - base, a.size) {
        if guarded(p) {
            let mut at = base + s;
            while at < base + e && live(at, p) == first {
                at += PAGE;
            }
            if at < base + e {
                return (at, first);
            }
        } else if p != first {
            return (base + s, first);
        }
        end = base + e;
    }
    (end, first)
}

impl Space {
    /// The allocation holding `at`.
    pub(crate) fn find(&self, at: usize) -> Option<(usize, &Alloc)> {
        let (&base, a) = self.allocs.range(..=at).next_back()?;
        (at - base < a.size).then_some((base, a))
    }

    /// The base of the first allocation above `at`.
    pub(crate) fn next_above(&self, at: usize) -> Option<usize> {
        self.allocs.range(at.saturating_add(1)..).next().map(|(&b, _)| b)
    }

    /// Whether any allocation meets `[start, end)`.
    pub(crate) fn overlaps(&self, start: usize, end: usize) -> bool {
        self.find(start).is_some() || self.allocs.range(start..end).next().is_some()
    }

    /// A new placeholder family.
    pub(crate) fn origin(&mut self) -> u64 {
        self.origins += 1;
        self.origins
    }

    /// The allocation at `start`, which must hold `[start, end)` whole.
    pub(crate) fn holding(&self, start: usize, end: usize) -> Option<(usize, &Alloc)> {
        self.find(start).filter(|(base, a)| end <= base + a.size)
    }

    /// `VirtualLock`ed: adds `[start, end)`.
    pub(crate) fn lock_range(&mut self, start: usize, end: usize) {
        let (mut start, mut end) = (start, end);
        let touching: Vec<(usize, usize)> =
            self.locked.range(..=end).filter(|&(_, &e)| e >= start).map(|(&s, &e)| (s, e)).collect();
        for (s, e) in touching {
            self.locked.remove(&s);
            start = start.min(s);
            end = end.max(e);
        }
        self.locked.insert(start, end);
    }

    /// No longer locked: `[start, end)`.
    pub(crate) fn unlock_range(&mut self, start: usize, end: usize) {
        let touching: Vec<(usize, usize)> =
            self.locked.range(..end).filter(|&(_, &e)| e > start).map(|(&s, &e)| (s, e)).collect();
        for (s, e) in touching {
            self.locked.remove(&s);
            if s < start {
                self.locked.insert(s, start);
            }
            if e > end {
                self.locked.insert(end, e);
            }
        }
    }

    /// Whether all of `[start, end)` is locked.
    pub(crate) fn all_locked(&self, start: usize, end: usize) -> bool {
        let mut at = start;
        for (&s, &e) in self.locked.range(..end) {
            if e <= at {
                continue;
            }
            if s > at {
                return false;
            }
            at = e;
            if at >= end {
                return true;
            }
        }
        at >= end
    }

    /// Whether any of `[start, end)` is locked.
    pub(crate) fn any_locked(&self, start: usize, end: usize) -> bool {
        self.locked.range(..end).any(|(_, &e)| e > start)
    }
}

/// `VirtualQuery` of `at`.
pub(crate) fn query(space: &Space, at: usize) -> Win<MEMORY_BASIC_INFORMATION> {
    if at >= TOP {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let page = at & !(PAGE - 1);
    if let Some((base, a)) = space.find(at) {
        let (end, p) = region(base, a, page);
        return Ok(MEMORY_BASIC_INFORMATION {
            BaseAddress: page as *mut _,
            AllocationBase: base as *mut _,
            AllocationProtect: a.protect,
            PartitionId: 0,
            RegionSize: end - page,
            State: if p.committed { MEM_COMMIT } else { MEM_RESERVE },
            Protect: if p.committed { p.protect } else { 0 },
            Type: a.kind_type(),
        });
    }
    let ours_above = space.next_above(at).unwrap_or(TOP);
    // Released and kept with no access: free, as Windows says of it.
    if let Some((_, kept_end)) = space.quarantine.holding(page) {
        return Ok(MEMORY_BASIC_INFORMATION {
            BaseAddress: page as *mut _,
            AllocationBase: std::ptr::null_mut(),
            AllocationProtect: 0,
            PartitionId: 0,
            RegionSize: kept_end.min(ours_above).min(TOP) - page,
            State: MEM_FREE,
            Protect: PAGE_NOACCESS,
            Type: 0,
        });
    }
    Ok(match sys::vma_from(page) {
        Some(v) if v.start <= page => {
            let protect = vma_protect(v);
            let committed = protect != PAGE_NOACCESS;
            MEMORY_BASIC_INFORMATION {
                BaseAddress: page as *mut _,
                AllocationBase: v.start as *mut _,
                AllocationProtect: protect,
                PartitionId: 0,
                RegionSize: v.end.min(ours_above).min(TOP) - page,
                State: if committed { MEM_COMMIT } else { MEM_RESERVE },
                Protect: if committed { protect } else { 0 },
                Type: if !v.file {
                    if v.flags & sys::VMA_SHARED != 0 { MEM_MAPPED } else { MEM_PRIVATE }
                } else if v.flags & sys::VMA_SHARED != 0 {
                    MEM_MAPPED
                } else {
                    MEM_IMAGE
                },
            }
        }
        next => MEMORY_BASIC_INFORMATION {
            BaseAddress: page as *mut _,
            AllocationBase: std::ptr::null_mut(),
            AllocationProtect: 0,
            PartitionId: 0,
            RegionSize: next.map_or(TOP, |v| v.start).min(ours_above).min(TOP) - page,
            State: MEM_FREE,
            Protect: PAGE_NOACCESS,
            Type: 0,
        },
    })
}

/// The Win32 protection of a kernel mapping.
pub(crate) fn vma_protect(v: sys::Vma) -> u32 {
    let (r, w, x) = (v.flags & sys::VMA_READ != 0, v.flags & sys::VMA_WRITE != 0, v.flags & sys::VMA_EXEC != 0);
    match (r || w, w, x) {
        (_, true, true) => PAGE_EXECUTE_READWRITE,
        (_, true, false) => PAGE_READWRITE,
        (true, false, true) => PAGE_EXECUTE_READ,
        (false, false, true) => PAGE_EXECUTE,
        (true, false, false) => PAGE_READONLY,
        (false, false, false) => PAGE_NOACCESS,
    }
}

/// Where the main thread's stack may grow: from its top down by its limit
/// (`RLIMIT_STACK`, 128 MiB at least, as the kernel keeps its own mappings
/// below it), with the kernel's 1 MiB guard gap. Nothing is placed there:
/// the stack would fault when it grows into it. Read once (the stack's top
/// never moves).
pub(crate) fn stack_zone() -> Option<(usize, usize)> {
    static ZONE: std::sync::OnceLock<Option<(usize, usize)>> = std::sync::OnceLock::new();
    *ZONE.get_or_init(|| {
        let maps = std::fs::read_to_string("/proc/self/maps").ok()?;
        let line = maps.lines().find(|l| l.ends_with("[stack]"))?;
        let top = usize::from_str_radix(line.split(['-', ' ']).nth(1)?, 16).ok()?;
        // SAFETY: plain data the call fills.
        let mut limit: libc::rlimit = unsafe { std::mem::zeroed() };
        // SAFETY: `limit` is writable.
        let most = if unsafe { libc::getrlimit(libc::RLIMIT_STACK, &mut limit) } == 0 && limit.rlim_cur != libc::RLIM_INFINITY {
            limit.rlim_cur as usize
        } else {
            1 << 30
        };
        Some((top.saturating_sub((most + (1 << 20)).max(128 << 20)), top))
    })
}

/// The first thing that takes addresses at or above `at`: a kernel mapping
/// or the main stack's room to grow, as (start, end).
fn taken_from(at: usize) -> Option<(usize, usize)> {
    let mapping = sys::vma_from(at).map(|v| (v.start, v.end));
    let stack = stack_zone().filter(|&(_, end)| end > at);
    match (mapping, stack) {
        (Some(m), Some(s)) => Some(if s.0 < m.0 { s } else { m }),
        (m, s) => m.or(s),
    }
}

/// A free place for `len` bytes at a multiple of `align` within
/// `[lowest, highest]` (`highest` inclusive), the lowest one or, `top_down`,
/// the highest, as the kernel's mappings stand now.
pub(crate) fn find_room(lowest: usize, highest: usize, len: usize, align: usize, top_down: bool) -> Option<usize> {
    let limit = highest.saturating_add(1).min(TOP);
    let up = |a: usize| a.checked_next_multiple_of(align);
    let mut cursor = up(lowest.max(lowest_mappable()))?;
    let mut best = None;
    loop {
        let Some(end) = cursor.checked_add(len).filter(|&end| end <= limit) else { return best };
        match taken_from(cursor) {
            Some((start, taken_end)) if start < end => match up(taken_end) {
                Some(next) => cursor = next,
                None => return best,
            },
            next => {
                if !top_down {
                    return Some(cursor);
                }
                let gap_end = next.map_or(limit, |(start, _)| start.min(limit));
                best = Some((gap_end - len) & !(align - 1));
                match next.and_then(|(_, taken_end)| up(taken_end)).filter(|&n| n < limit) {
                    Some(n) => cursor = n,
                    None => return best,
                }
            }
        }
    }
}

/// Reserves `len` bytes as high as they fit below the top of the address
/// space (`MEM_TOP_DOWN` with no address range): Windows puts such memory
/// just under 0x7fff_ffff_0000, the kernel's own choice would be beside
/// everything else (below `mmap_base`), and Sunset's loader wants the two
/// far apart (a stub region out of `jmp rel32` reach of the first). The
/// search walks the kernel's mappings upward, so windows near the top are
/// tried first: few mappings live there.
pub(crate) fn reserve_top(len: usize, align: usize) -> Win<usize> {
    for window in [16usize << 30, 1 << 40, 16 << 40] {
        if let Ok(at) = reserve_in(TOP.saturating_sub(window), TOP - 1, len, align, true) {
            return Ok(at);
        }
    }
    reserve_in(0, TOP - 1, len, align, true)
}

/// The lowest address the kernel maps for us (`vm.mmap_min_addr`, 64 KiB
/// at least: Windows never gives the first 64 KiB either), on a granule.
fn lowest_mappable() -> usize {
    static AT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *AT.get_or_init(|| {
        let min = std::fs::read_to_string("/proc/sys/vm/mmap_min_addr").ok().and_then(|s| s.trim().parse::<usize>().ok());
        min.unwrap_or(0).max(GRANULE).next_multiple_of(GRANULE)
    })
}

/// Reserves `len` bytes (no access) in `[lowest, highest]` at a multiple of
/// `align`: the place [`find_room`] finds, tried again further on if another
/// thread's mapping took it meanwhile.
pub(crate) fn reserve_in(lowest: usize, highest: usize, len: usize, align: usize, top_down: bool) -> Win<usize> {
    let (mut lowest, mut highest) = (lowest, highest);
    for _ in 0..16 {
        let at = find_room(lowest, highest, len, align, top_down).ok_or(ERROR_NOT_ENOUGH_MEMORY)?;
        match sys::map_anon(Place::Exactly(at), len, libc::PROT_NONE) {
            Ok(at) => return Ok(at),
            Err(e) if e.raw_os_error() == Some(libc::EEXIST) => {
                if top_down {
                    highest = (at + len).checked_sub(align + 1).ok_or(ERROR_NOT_ENOUGH_MEMORY)?;
                } else {
                    lowest = at + align;
                }
            }
            Err(e) => return Err(os_error(&e)),
        }
    }
    Err(ERROR_NOT_ENOUGH_MEMORY)
}

/// The Win32 error of a failed kernel call.
pub(crate) fn os_error(e: &std::io::Error) -> u32 {
    match e.raw_os_error() {
        Some(libc::ENOMEM) => ERROR_NOT_ENOUGH_MEMORY,
        Some(libc::EEXIST) => ERROR_INVALID_ADDRESS,
        Some(libc::EACCES) | Some(libc::EPERM) => ERROR_ACCESS_DENIED,
        Some(libc::EFAULT) => ERROR_NOACCESS,
        _ => ERROR_INVALID_PARAMETER,
    }
}

/// `[at, at + size)` widened to whole pages; `None` if it wraps or is empty.
pub(crate) fn pages(at: usize, size: usize) -> Option<(usize, usize)> {
    let start = at & !(PAGE - 1);
    let end = at.checked_add(size)?.checked_next_multiple_of(PAGE)?;
    (start < end).then_some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rw() -> Page {
        Page::committed(PAGE_READWRITE)
    }

    #[test]
    fn runs_split_and_join_again() {
        let mut runs = Runs::new(16 * PAGE, Page::RESERVED);
        runs.update(4 * PAGE, 8 * PAGE, |_| rw());
        assert_eq!(runs.at(5 * PAGE), (4 * PAGE, 8 * PAGE, rw()));
        assert_eq!(runs.at(0), (0, 4 * PAGE, Page::RESERVED));
        assert_eq!(runs.at(12 * PAGE), (8 * PAGE, 16 * PAGE, Page::RESERVED));
        runs.update(8 * PAGE, 12 * PAGE, |_| rw());
        assert_eq!(runs.at(4 * PAGE), (4 * PAGE, 12 * PAGE, rw()), "neighbours alike are one run");
        runs.update(0, 16 * PAGE, |_| Page::RESERVED);
        assert_eq!(runs.at(9 * PAGE), (0, 16 * PAGE, Page::RESERVED));
        assert_eq!(runs.map.len(), 1);
    }

    #[test]
    fn runs_iterate_clipped() {
        let mut runs = Runs::new(8 * PAGE, Page::RESERVED);
        runs.update(2 * PAGE, 3 * PAGE, |_| rw());
        let all: Vec<_> = runs.iter(PAGE, 7 * PAGE).collect();
        assert_eq!(all, [(PAGE, 2 * PAGE, Page::RESERVED), (2 * PAGE, 3 * PAGE, rw()), (3 * PAGE, 7 * PAGE, Page::RESERVED)]);
        assert_eq!(runs.committed(), PAGE);
        assert!(runs.all(2 * PAGE, 3 * PAGE, |p| p.committed));
        assert!(!runs.all(2 * PAGE, 4 * PAGE, |p| p.committed));
    }

    #[test]
    fn locked_ranges_join_and_split() {
        let mut s =
            Space { allocs: BTreeMap::new(), views: BTreeMap::new(), locked: BTreeMap::new(), quarantine: Quarantine::new(), origins: 0 };
        s.lock_range(0x1000, 0x3000);
        s.lock_range(0x3000, 0x5000);
        assert!(s.all_locked(0x1000, 0x5000));
        s.unlock_range(0x2000, 0x3000);
        assert!(!s.all_locked(0x1000, 0x5000));
        assert!(s.all_locked(0x3000, 0x5000) && s.all_locked(0x1000, 0x2000));
        assert!(s.any_locked(0x1800, 0x2800) && !s.any_locked(0x2000, 0x3000));
    }
}
