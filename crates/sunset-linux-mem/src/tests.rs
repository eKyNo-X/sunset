//! Win32-level tests: each calls the functions as Sunset and the title do,
//! and checks what Windows answers (what Sunset's xmem and GPU side read).
//! Sunset's own tests of these behaviours (`xmem.rs`, `watch.rs`, the
//! refresh tests) will not link until every lot lands; the ones they rest on
//! are rebuilt here against this crate alone.
//!
//! Faults: [`signals`] installs a SIGSEGV handler for this test process only
//! (tests run as threads of one process), which asks [`crate::fault`] as the
//! runtime lot's handler will, and otherwise stands in for Sunset's: it
//! waits for a page a test is remapping.

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::System::Memory::{
    HEAP_SUMMARY, MEM_ADDRESS_REQUIREMENTS, MEM_EXTENDED_PARAMETER, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS,
    MemExtendedParameterAddressRequirements,
};

use crate::fault::{Fault, on_access};
use crate::sys::{GRANULE, PAGE};
use crate::win::*;
use crate::*;

const ME: HANDLE = usize::MAX as HANDLE;

/// Tests run as threads of one process, and a range released may be taken
/// at once by another test's allocation: the tests that look at memory after
/// letting it go run alone ([`alone`]), the others side by side ([`beside`]).
static SERIAL: std::sync::RwLock<()> = std::sync::RwLock::new(());

fn alone() -> std::sync::RwLockWriteGuard<'static, ()> {
    SERIAL.write().unwrap_or_else(|e| e.into_inner())
}

fn beside() -> std::sync::RwLockReadGuard<'static, ()> {
    SERIAL.read().unwrap_or_else(|e| e.into_inner())
}
const PAGEFILE: HANDLE = usize::MAX as HANDLE;
const B: usize = GRANULE;

fn query(at: usize) -> MEMORY_BASIC_INFORMATION {
    // SAFETY: plain data.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    assert_eq!(VirtualQuery(at as *const c_void, &mut info, size_of_val(&info)), size_of_val(&info), "query {at:#x}");
    info
}

/// (BaseAddress, AllocationBase, AllocationProtect, RegionSize, State, Protect, Type).
fn region(at: usize) -> (usize, usize, u32, usize, u32, u32, u32) {
    let i = query(at);
    (i.BaseAddress as usize, i.AllocationBase as usize, i.AllocationProtect, i.RegionSize, i.State, i.Protect, i.Type)
}

/// No allocation of ours holds `at` any more (the kernel may have given the
/// range to someone else at once: a thread's stack, `malloc`).
fn gone(at: usize) -> bool {
    crate::space::read().find(at).is_none() && on_access(at, false) == Fault::NotOurs
}

/// Whether the kernel's write protection is here (userfaultfd, Linux 6.7):
/// the write-watch tests check exact pages and return early without it.
fn kernel_watch() -> bool {
    let there = crate::sys::uffd().is_some();
    if !there {
        eprintln!("no userfaultfd write protection here: write-watch test skipped");
    }
    there
}

fn alloc(at: usize, size: usize, kind: u32, protect: u32) -> usize {
    let p = VirtualAlloc(at as *const c_void, size, kind, protect) as usize;
    assert_ne!(p, 0, "VirtualAlloc({at:#x}, {size:#x}, {kind:#x}, {protect:#x}): error {}", sunset_linux_core::last_error());
    p
}

fn release(at: usize) {
    assert_ne!(VirtualFree(at as *mut c_void, 0, MEM_RELEASE), 0, "release {at:#x}: error {}", sunset_linux_core::last_error());
}

fn protect(at: usize, size: usize, new: u32) -> Result<u32, u32> {
    let mut old = 0;
    if VirtualProtect(at as *const c_void, size, new, &mut old) != 0 { Ok(old) } else { Err(sunset_linux_core::last_error()) }
}

fn placeholder(size: usize) -> usize {
    let p = VirtualAlloc2(ME, null(), size, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, null_mut(), 0) as usize;
    assert_ne!(p, 0, "placeholder: error {}", sunset_linux_core::last_error());
    p
}

fn split(at: usize, len: usize) -> bool {
    VirtualFree(at as *mut c_void, len, MEM_RELEASE | MEM_PRESERVE_PLACEHOLDER) != 0
}

fn section(size: usize, flags: u32) -> HANDLE {
    let h = CreateFileMappingW(PAGEFILE, null(), PAGE_READWRITE | flags, (size as u64 >> 32) as u32, size as u32, null());
    assert!(!h.is_null(), "section: error {}", sunset_linux_core::last_error());
    h
}

fn map_over(section: HANDLE, at: usize, offset: usize, len: usize) -> usize {
    MapViewOfFile3(section, ME, at as *const c_void, offset as u64, len, MEM_REPLACE_PLACEHOLDER, PAGE_READWRITE, null_mut(), 0).Value as usize
}

fn unmap(at: usize, preserve: bool) -> bool {
    let view = MEMORY_MAPPED_VIEW_ADDRESS { Value: at as *mut c_void };
    if preserve { UnmapViewOfFile2(ME, view, MEM_PRESERVE_PLACEHOLDER) != 0 } else { UnmapViewOfFile(view) != 0 }
}

fn close(h: HANDLE) {
    assert!(sunset_linux_core::close(h as usize));
}

/// The written pages of `[at, at + len)` (`reset`: and re-armed), at most `room`.
fn written(at: usize, len: usize, reset: bool, room: usize) -> Result<Vec<usize>, u32> {
    let mut found = vec![0usize; room];
    let (mut count, mut granularity) = (room, 0u32);
    let flags = if reset { WRITE_WATCH_FLAG_RESET } else { 0 };
    let r = GetWriteWatch(flags, at as *const c_void, len, found.as_mut_ptr().cast(), &mut count, &mut granularity);
    if r != 0 {
        return Err(sunset_linux_core::last_error());
    }
    assert_eq!(granularity as usize, PAGE);
    found.truncate(count);
    Ok(found)
}

fn poke(at: usize, value: u8) {
    // SAFETY: committed read-write memory of the test's own.
    unsafe { (at as *mut u8).write_volatile(value) };
}

fn peek(at: usize) -> u8 {
    // SAFETY: committed readable memory of the test's own.
    unsafe { (at as *const u8).read_volatile() }
}

/// The test process's SIGSEGV handler (this crate installs none outside its
/// tests): [`on_access`] first, as the runtime lot's handler; a `NotOurs` in
/// a range a test registered waits until the page is ours and accessible
/// again (what Sunset's handler does for a page being remapped); anything
/// else restores the default action, so the fault ends the process.
mod signals {
    use super::*;

    pub static GUARDS: AtomicU64 = AtomicU64::new(0);
    pub static WAITS: AtomicU64 = AtomicU64::new(0);
    static RANGE: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];

    extern "C" fn handler(_: libc::c_int, info: *mut libc::siginfo_t, context: *mut c_void) {
        // SAFETY: the kernel's siginfo and ucontext for this SIGSEGV.
        let (addr, write) = unsafe {
            let ctx = &*context.cast::<libc::ucontext_t>();
            ((*info).si_addr() as usize, ctx.uc_mcontext.gregs[libc::REG_ERR as usize] & 2 != 0)
        };
        match on_access(addr, write) {
            Fault::Guard => {
                GUARDS.fetch_add(1, Ordering::Relaxed);
            }
            Fault::Handled => {}
            Fault::NotOurs => {
                let (lo, hi) = (RANGE[0].load(Ordering::Acquire) as usize, RANGE[1].load(Ordering::Acquire) as usize);
                if (lo..hi).contains(&addr) {
                    WAITS.fetch_add(1, Ordering::Relaxed);
                    for _ in 0..50_000_000u64 {
                        if crate::states::allows(crate::states::get(addr), write) {
                            return;
                        }
                        std::hint::spin_loop();
                    }
                }
                // SAFETY: back to the default action: the fault, taken
                // again, ends the process (a test's failure, made loud).
                unsafe { libc::signal(libc::SIGSEGV, libc::SIG_DFL) };
            }
        }
    }

    pub fn install() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            // SAFETY: a handler for this test process; plain sigaction.
            unsafe {
                let mut sa: libc::sigaction = std::mem::zeroed();
                sa.sa_sigaction = handler as *const () as usize;
                sa.sa_flags = libc::SA_SIGINFO;
                libc::sigemptyset(&mut sa.sa_mask);
                assert_eq!(libc::sigaction(libc::SIGSEGV, &sa, null_mut()), 0);
            }
        });
    }

    /// Faults in `[lo, hi)` wait for the page (one range at a time).
    pub fn wait_in(lo: usize, hi: usize) {
        RANGE[1].store(0, Ordering::Release);
        RANGE[0].store(lo as u64, Ordering::Release);
        RANGE[1].store(hi as u64, Ordering::Release);
    }
}

#[test]
fn reservations_are_64k_aligned_and_regions_exact() {
    let _serial = alone();
    let a = alloc(0, 3 * PAGE + 1, MEM_RESERVE, PAGE_READWRITE);
    assert_eq!(a % B, 0);
    assert_eq!(region(a), (a, a, PAGE_READWRITE, 4 * PAGE, MEM_RESERVE, 0, MEM_PRIVATE));
    assert_eq!(region(a + 3 * PAGE + 7), (a + 3 * PAGE, a, PAGE_READWRITE, PAGE, MEM_RESERVE, 0, MEM_PRIVATE));
    assert_eq!(alloc(a + PAGE + 5, 10, MEM_COMMIT, PAGE_READONLY), a + PAGE, "a commit answers its first page");
    assert_eq!(region(a), (a, a, PAGE_READWRITE, PAGE, MEM_RESERVE, 0, MEM_PRIVATE));
    assert_eq!(region(a + PAGE), (a + PAGE, a, PAGE_READWRITE, PAGE, MEM_COMMIT, PAGE_READONLY, MEM_PRIVATE));
    assert_eq!(region(a + 2 * PAGE), (a + 2 * PAGE, a, PAGE_READWRITE, 2 * PAGE, MEM_RESERVE, 0, MEM_PRIVATE));
    assert_eq!(peek(a + PAGE), 0);
    alloc(a, 4 * PAGE, MEM_COMMIT, PAGE_READWRITE);
    assert_eq!(region(a + 2 * PAGE), (a + 2 * PAGE, a, PAGE_READWRITE, 2 * PAGE, MEM_COMMIT, PAGE_READWRITE, MEM_PRIVATE));
    poke(a + 3 * PAGE + 4095, 9);
    // The rest of the granule is not ours.
    assert_ne!(query(a + 4 * PAGE).AllocationBase as usize, a);
    release(a);
    assert!(gone(a));
}

#[test]
fn decommitted_pages_come_back_zeroed() {
    let _serial = beside();
    let a = alloc(0, 8 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    poke(a + 2 * PAGE, 7);
    poke(a + 5 * PAGE, 7);
    assert_ne!(VirtualFree((a + 2 * PAGE) as *mut c_void, 3 * PAGE, MEM_DECOMMIT), 0);
    assert_eq!(region(a + 3 * PAGE), (a + 3 * PAGE, a, PAGE_READWRITE, 2 * PAGE, MEM_RESERVE, 0, MEM_PRIVATE));
    assert_eq!(peek(a + 5 * PAGE), 7, "pages after the range keep their bytes");
    alloc(a + 2 * PAGE, 3 * PAGE, MEM_COMMIT, PAGE_READWRITE);
    assert_eq!(peek(a + 2 * PAGE), 0);
    // Size 0 decommits all, from the base only.
    assert_eq!(VirtualFree((a + PAGE) as *mut c_void, 0, MEM_DECOMMIT), 0);
    assert_ne!(VirtualFree(a as *mut c_void, 0, MEM_DECOMMIT), 0);
    assert_eq!(query(a).RegionSize, 8 * PAGE);
    release(a);
}

#[test]
fn releases_and_protections_refuse_as_windows_does() {
    let _serial = alone();
    let a = alloc(0, 4 * PAGE, MEM_RESERVE, PAGE_READWRITE);
    alloc(a, 2 * PAGE, MEM_COMMIT, PAGE_READWRITE);
    assert_eq!(VirtualFree((a + PAGE) as *mut c_void, 0, MEM_RELEASE), 0);
    assert_eq!(sunset_linux_core::last_error(), ERROR_INVALID_ADDRESS);
    assert_eq!(VirtualFree(a as *mut c_void, PAGE, MEM_RELEASE), 0);
    assert_eq!(sunset_linux_core::last_error(), ERROR_INVALID_PARAMETER);
    assert_eq!(protect(a, PAGE, PAGE_READONLY), Ok(PAGE_READWRITE));
    assert_eq!(protect(a, 2 * PAGE, PAGE_EXECUTE_READ), Ok(PAGE_READONLY), "the first page's old protection");
    assert_eq!(protect(a + PAGE, 2 * PAGE, PAGE_READWRITE), Err(ERROR_INVALID_ADDRESS), "a reserved page in the range");
    assert_eq!(protect(a, PAGE, PAGE_GUARD), Err(ERROR_INVALID_PARAMETER), "no base protection");
    assert_eq!(protect(a, PAGE, PAGE_WRITECOPY), Err(ERROR_INVALID_PARAMETER), "private memory copies nothing");
    assert_eq!(VirtualAlloc((a + 4 * PAGE) as *const c_void, PAGE, MEM_COMMIT, PAGE_READWRITE), null_mut());
    let implicit = alloc(0, PAGE, MEM_COMMIT, PAGE_READWRITE);
    assert_eq!(region(implicit), (implicit, implicit, PAGE_READWRITE, PAGE, MEM_COMMIT, PAGE_READWRITE, MEM_PRIVATE), "a commit at no address reserves");
    release(implicit);
    assert_eq!(VirtualAlloc(a as *const c_void, PAGE, MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE), null_mut());
    release(a);
    assert_eq!(VirtualFree(a as *mut c_void, 0, MEM_RELEASE), 0);
}

/// `SUNSET_MEM_QUARANTINE=1` (here: for this thread's releases): released
/// memory keeps its addresses with no access, so no `mmap` of anyone lands
/// there; it is free in the books, named to the fault handler, refused to a
/// stale `VirtualProtect`, and given again when asked for by address.
#[test]
fn the_quarantine_keeps_released_memory_with_no_access() {
    let _serial = alone();
    crate::quarantine::FORCED.set(true);
    let kept = |start: usize, end: usize| {
        let v = crate::sys::vma_from(start).unwrap();
        v.start <= start && v.end >= end && v.flags & (crate::sys::VMA_READ | crate::sys::VMA_WRITE | crate::sys::VMA_EXEC) == 0
    };
    let a = alloc(0, 4 * B, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    poke(a + PAGE, 7);
    release(a);
    assert!(gone(a), "free in the books");
    assert_eq!((query(a).State, query(a + B).RegionSize), (MEM_FREE, 3 * B));
    assert!(kept(a, a + 4 * B), "still mapped, with no access");
    assert!(crate::fault::released(a + PAGE) && crate::fault::released(a + 4 * B - 1));
    assert_eq!(protect(a, PAGE, PAGE_READWRITE), Err(ERROR_INVALID_ADDRESS), "a stale VirtualProtect opens nothing");
    assert_eq!(VirtualLock(a as *const c_void, PAGE), 0);
    assert!(kept(a, a + 4 * B));
    // Asked for by address: given; what was not asked for stays kept.
    let b = alloc(a + B, B, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    assert_eq!((b, peek(b + PAGE)), (a + B, 0), "the address, and fresh pages");
    assert!(!crate::fault::released(b) && crate::fault::released(a) && crate::fault::released(a + 2 * B));
    assert_eq!(query(a).RegionSize, B, "free up to the new allocation");
    assert!(kept(a, a + B) && kept(a + 2 * B, a + 4 * B));
    release(b);
    assert!(crate::fault::released(b) && kept(a, a + 4 * B));
    // A view that is unmapped (no placeholder left) is kept as well.
    let s = section(2 * B, 0);
    let view = MapViewOfFile(s, FILE_MAP_WRITE, 0, 0, 0).Value as usize;
    assert_ne!(view, 0);
    poke(view, 1);
    assert!(unmap(view, false));
    assert!(crate::fault::released(view) && kept(view, view + 2 * B));
    assert_eq!(query(view).State, MEM_FREE);
    let again = MapViewOfFile3(s, ME, view as *const c_void, 0, 2 * B, 0, PAGE_READWRITE, null_mut(), 0).Value as usize;
    assert_eq!((again, peek(again)), (view, 1), "the view again at its address: the section's page");
    assert!(unmap(again, false));
    close(s);
    // A search in an address range finds room in what is kept there.
    let (mut req, mut param) = requirements(a, a + 4 * B - 1, 0);
    param.Anonymous2.Pointer = (&raw mut req).cast();
    let c = VirtualAlloc2(ME, null(), 4 * B, MEM_RESERVE, PAGE_READWRITE, &mut param, 1) as usize;
    assert_eq!(c, a, "error {}", sunset_linux_core::last_error());
    assert!(!crate::fault::released(a + 3 * B));
    crate::quarantine::FORCED.set(false);
    release(c);
    assert!(!crate::fault::released(a), "without the quarantine a release goes back to the kernel");
}

#[test]
fn the_titles_heap_takes_its_fixed_address() {
    let _serial = beside();
    if !kernel_watch() {
        return;
    }
    // `XMemVirtualAlloc` at 0x1_0000_0000, 24 GiB, write-watched.
    const AT: usize = 0x1_0000_0000;
    const SIZE: usize = 24 << 30;
    let a = alloc(AT, SIZE, MEM_RESERVE | MEM_WRITE_WATCH, PAGE_READWRITE);
    assert_eq!(a, AT);
    assert_eq!(region(AT + 5 * B), (AT + 5 * B, AT, PAGE_READWRITE, SIZE - 5 * B, MEM_RESERVE, 0, MEM_PRIVATE));
    assert_eq!(VirtualAlloc((AT + SIZE - B) as *const c_void, B, MEM_RESERVE, PAGE_READWRITE), null_mut());
    assert_eq!(sunset_linux_core::last_error(), ERROR_INVALID_ADDRESS);
    let top = AT + SIZE - 2 * B;
    alloc(top, B, MEM_COMMIT, PAGE_READWRITE);
    poke(top + 3 * PAGE, 1);
    assert_eq!(written(AT, SIZE, true, 16), Ok(vec![top + 3 * PAGE]));
    release(AT);
    // An unaligned address rounds down to the granularity.
    let b = alloc(AT + B + 123, PAGE, MEM_RESERVE, PAGE_READWRITE);
    assert_eq!(b, AT + B);
    assert_eq!(query(AT + B).RegionSize, 2 * PAGE, "from the rounded base to the page after the last byte");
    release(b);
}

#[test]
fn address_requirements_place_reservations() {
    let _serial = beside();
    let (lowest, highest, align) = (1usize << 38, (1usize << 39) - 1, 2usize << 20);
    let mut req = MEM_ADDRESS_REQUIREMENTS { LowestStartingAddress: lowest as *mut _, HighestEndingAddress: highest as *mut _, Alignment: align };
    let mut p = MEM_EXTENDED_PARAMETER::default();
    p.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    p.Anonymous2.Pointer = (&raw mut req).cast();
    let a = VirtualAlloc2(ME, null(), 3 << 20, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE, &mut p, 1) as usize;
    assert!(a >= lowest && a + (3 << 20) - 1 <= highest && a.is_multiple_of(align), "{a:#x}");
    poke(a, 1);
    let top = VirtualAlloc2(ME, null(), 3 << 20, MEM_RESERVE | MEM_TOP_DOWN, PAGE_READWRITE, &mut p, 1) as usize;
    assert_eq!(top, (highest + 1 - (3 << 20)) & !(align - 1), "from the top of the range (nothing else there)");
    // Requirements with an address of the caller's: refused.
    assert_eq!(VirtualAlloc2(ME, (lowest + align) as *const c_void, B, MEM_RESERVE, PAGE_READWRITE, &mut p, 1), null_mut());
    release(a);
    release(top);
}

fn requirements(lowest: usize, highest: usize, align: usize) -> (MEM_ADDRESS_REQUIREMENTS, MEM_EXTENDED_PARAMETER) {
    let req = MEM_ADDRESS_REQUIREMENTS { LowestStartingAddress: lowest as *mut _, HighestEndingAddress: highest as *mut _, Alignment: align };
    let mut p = MEM_EXTENDED_PARAMETER::default();
    p.Anonymous1._bitfield = MemExtendedParameterAddressRequirements as u64;
    (req, p)
}

/// xmem's reservations below 4 GiB (`reserve_low_spare`, `private_heap`):
/// from 0 or 64 KiB up to `u32::MAX`, from the bottom and from the top, and
/// committed and write-watched at once.
#[test]
fn reservations_below_4_gib() {
    let _serial = beside();
    for (lowest, kind) in [
        (0, MEM_RESERVE),
        (0x1_0000, MEM_RESERVE),
        (0x1_0000, MEM_RESERVE | MEM_TOP_DOWN),
        (0x1_0000, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH),
    ] {
        let (mut req, mut p) = requirements(lowest, u32::MAX as usize, 0);
        p.Anonymous2.Pointer = (&raw mut req).cast();
        let a = VirtualAlloc2(ME, null(), 8 << 20, kind, PAGE_READWRITE, &mut p, 1) as usize;
        assert!(a >= 0x1_0000 && a + (8 << 20) <= 1 << 32 && a.is_multiple_of(B), "{kind:#x}: {a:#x}, error {}", sunset_linux_core::last_error());
        if kind & MEM_COMMIT != 0 {
            poke(a + 5 * PAGE, 1);
            if kernel_watch() {
                assert_eq!(written(a, 8 << 20, true, 8), Ok(vec![a + 5 * PAGE]));
            }
        }
        release(a);
    }
}

/// What xmem's own search does (`first_fit` over `regions`): walk the
/// window with `VirtualQueryEx`, take the first free run that fits at a
/// multiple of 64 KiB, and reserve exactly there. A free region said so must
/// be reservable, with memory not ours (a raw `mmap`) and ours in the way.
#[test]
fn a_free_region_said_so_can_be_reserved() {
    let _serial = alone();
    let (lowest, highest) = ((1usize << 38) + (1 << 36), (1usize << 38) + (1 << 37) - 1);
    // In the way: ours at the window's start, a raw mapping after it.
    let ours = alloc(lowest, 3 * B, MEM_RESERVE, PAGE_READWRITE);
    let theirs = crate::sys::map_anon(crate::sys::Place::Exactly(lowest + 4 * B), 2 * PAGE, libc::PROT_READ).unwrap();
    let size = 2 * B;
    let mut at = lowest;
    let found = loop {
        assert!(at < highest, "no free run found");
        // SAFETY: plain data.
        let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
        assert_ne!(VirtualQueryEx(ME, at as *const c_void, &mut info, size_of_val(&info)), 0);
        let (start, end) = (info.BaseAddress as usize, info.BaseAddress as usize + info.RegionSize);
        assert!(start <= at && end > at);
        if info.State == MEM_FREE {
            let fit = start.next_multiple_of(B);
            if fit + size <= end {
                break fit;
            }
        } else {
            assert!(start >= lowest + 4 * B || info.AllocationBase as usize == ours, "{start:#x}");
        }
        at = end;
    };
    assert!(found >= lowest + 4 * B + 2 * PAGE, "{found:#x}: past both");
    let got = VirtualAlloc2(ME, found as *const c_void, size, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, PAGE_NOACCESS, null_mut(), 0) as usize;
    assert_eq!(got, found, "error {}", sunset_linux_core::last_error());
    release(got);
    release(ours);
    crate::sys::unmap(theirs, 2 * PAGE).unwrap();
}

/// `MEM_TOP_DOWN` with no range: as high as it fits below the top of the
/// address space, as Windows does, far from where the kernel puts the rest
/// (sunset-loader's `clzero_loops_far_apart_are_each_replaced` needs the two
/// out of a `jmp rel32`'s reach of each other).
#[test]
fn top_down_goes_as_high_as_it_fits() {
    let _serial = beside();
    let low = alloc(0, PAGE, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE);
    let high = alloc(0, PAGE, MEM_COMMIT | MEM_RESERVE | MEM_TOP_DOWN, PAGE_EXECUTE_READWRITE);
    assert!(high.abs_diff(low) > 1 << 32, "{low:#x} and {high:#x}");
    assert!(high > low && high + PAGE <= crate::space::TOP && high.is_multiple_of(B), "{high:#x}");
    // Nothing free above it could have held it (but a stack's room to grow).
    let mut at = high + PAGE;
    while at < crate::space::TOP {
        let i = query(at);
        let fits = i.State == MEM_FREE && (i.BaseAddress as usize).next_multiple_of(B) + PAGE <= at + i.RegionSize;
        let stack = crate::space::stack_zone().is_some_and(|(s, e)| at < e && at + i.RegionSize > s);
        assert!(!fits || stack || (i.BaseAddress as usize) < high + B, "free room above at {at:#x}+{:#x}", i.RegionSize);
        at += i.RegionSize;
    }
    poke(high, 0xc3);
    let big = alloc(0, 1 << 30, MEM_RESERVE | MEM_TOP_DOWN, PAGE_READWRITE);
    assert!(big.abs_diff(low) > 1 << 32 && big + (1 << 30) <= crate::space::TOP, "{big:#x}");
    release(low);
    release(high);
    release(big);
}

#[test]
fn placeholders_split_replace_and_join() {
    let _serial = alone();
    // xmem's `explicit_placeholder_reserves_splits_and_replaces`, and its
    // `one_placeholder`'s join.
    let base = placeholder(4 * B);
    assert_eq!(region(base), (base, base, PAGE_NOACCESS, 4 * B, MEM_RESERVE, 0, MEM_PRIVATE));
    assert_eq!(VirtualAlloc(base as *const c_void, B, MEM_COMMIT, PAGE_READWRITE), null_mut(), "a placeholder takes no commit");
    let rw = VirtualAlloc2(ME, null(), B, MEM_RESERVE | MEM_RESERVE_PLACEHOLDER, PAGE_READWRITE, null_mut(), 0);
    assert_eq!(rw, null_mut(), "a placeholder is PAGE_NOACCESS");
    assert!(!split(base, 4 * B), "a split of the whole placeholder fails harmlessly");
    assert!(split(base + B, B));
    for k in 0..4 {
        let (len, alloc_base) = match k {
            0 => (B, base),
            1 => (B, base + B),
            _ => (2 * B, base + 2 * B),
        };
        assert_eq!(region(base + k * B).1, alloc_base, "part {k}");
        assert_eq!(region(alloc_base).3, len);
    }
    let mid = VirtualAlloc2(ME, (base + B) as *const c_void, B, MEM_RESERVE | MEM_COMMIT | MEM_REPLACE_PLACEHOLDER, PAGE_READWRITE, null_mut(), 0) as usize;
    assert_eq!(mid, base + B);
    assert_eq!(region(mid), (mid, mid, PAGE_READWRITE, B, MEM_COMMIT, PAGE_READWRITE, MEM_PRIVATE));
    poke(mid + 77, 7);
    assert!(!split(mid, B / 2), "private memory is no placeholder to split");
    // Back to a placeholder, then the parts join again.
    assert!(split(mid, 0));
    assert_eq!(region(mid).4, MEM_RESERVE);
    let join = |at: usize, len: usize| VirtualFree(at as *mut c_void, len, MEM_RELEASE | MEM_COALESCE_PLACEHOLDERS) != 0;
    assert!(!join(base, 3 * B), "the joined range must end at a placeholder's end");
    assert!(join(base, 4 * B));
    assert_eq!(region(base + 3 * B), (base + 3 * B, base, PAGE_NOACCESS, B, MEM_RESERVE, 0, MEM_PRIVATE));
    // Placeholders of two reservations never join.
    let other = placeholder(B);
    if other == base + 4 * B {
        assert!(!join(base, 5 * B));
    }
    release(base);
    release(other);
    assert!(gone(base) && gone(base + 3 * B));
}

#[test]
fn views_replace_placeholders_and_become_them_again() {
    let _serial = beside();
    let s = section(4 * B, SEC_COMMIT);
    let base = placeholder(4 * B);
    assert_eq!(map_over(s, base, 0, B), 0, "a view smaller than the placeholder is refused");
    assert_eq!(region(base).3, 4 * B, "and changes nothing");
    for k in 1..4 {
        assert!(split(base + k * B, B) || k == 3);
    }
    for k in 0..4 {
        assert_eq!(map_over(s, base + k * B, (3 - k) * B, B), base + k * B, "view {k}");
    }
    assert_eq!(region(base + B), (base + B, base + B, PAGE_READWRITE, B, MEM_COMMIT, PAGE_READWRITE, MEM_MAPPED));
    poke(base + 3 * B + 5, 0x33);
    // A view of the whole section elsewhere sees the same pages.
    let all = MapViewOfFile(s, FILE_MAP_WRITE, 0, 0, 0).Value as usize;
    assert_ne!(all, 0);
    assert_eq!(all % B, 0);
    assert_eq!(peek(all + 5), 0x33, "section page 0 is shown at the fourth placeholder");
    poke(all + 2 * B + 1, 0x44);
    assert_eq!(peek(base + B + 1), 0x44);
    // Unmapped with MEM_PRESERVE_PLACEHOLDER: a placeholder again, of the same size.
    assert!(unmap(base + B + 100, true), "any address in the view");
    assert_eq!(region(base + B), (base + B, base + B, PAGE_NOACCESS, B, MEM_RESERVE, 0, MEM_PRIVATE));
    assert!(!unmap(base + B, true), "a placeholder is no view");
    assert_eq!(map_over(s, base + B, 2 * B, B), base + B);
    assert_eq!(peek(base + B + 1), 0x44, "pages mapped again hold what they held");
    // Closing the section leaves its views working.
    close(s);
    poke(base + 1, 9);
    assert_eq!(peek(all + 3 * B + 1), 9);
    assert!(unmap(all, false));
    for k in 0..4 {
        assert!(unmap(base + k * B, true));
    }
    let join = VirtualFree(base as *mut c_void, 4 * B, MEM_RELEASE | MEM_COALESCE_PLACEHOLDERS);
    assert_ne!(join, 0, "views of one placeholder give back parts that join");
    release(base);
}

#[test]
fn views_need_a_granular_offset_and_room_in_the_section() {
    let _serial = alone();
    let s = section(2 * B, 0);
    assert_eq!(MapViewOfFile(s, FILE_MAP_WRITE, 0, PAGE as u32, PAGE).Value, null_mut());
    assert_eq!(sunset_linux_core::last_error(), ERROR_MAPPED_ALIGNMENT);
    assert_eq!(MapViewOfFile(s, FILE_MAP_WRITE, 0, B as u32, 2 * B).Value, null_mut());
    assert_eq!(sunset_linux_core::last_error(), ERROR_ACCESS_DENIED);
    let tail = MapViewOfFile(s, FILE_MAP_READ, 0, B as u32, 0).Value as usize;
    assert_eq!(region(tail), (tail, tail, PAGE_READONLY, B, MEM_COMMIT, PAGE_READONLY, MEM_MAPPED));
    assert_eq!(protect(tail, PAGE, PAGE_READWRITE), Err(ERROR_ACCESS_DENIED), "a read-only view stays so");
    assert!(unmap(tail, false));
    assert!(gone(tail));
    close(s);
}

#[test]
fn sec_reserve_pages_committed_through_one_view_are_for_all() {
    let _serial = beside();
    // xmem's `commit_shown`: "committed for one view is for all".
    let s = section(4 * B, SEC_RESERVE);
    let v1 = MapViewOfFile(s, FILE_MAP_WRITE, 0, 0, 0).Value as usize;
    let v2 = MapViewOfFile(s, FILE_MAP_WRITE, 0, B as u32, 2 * B).Value as usize;
    assert_eq!(region(v1), (v1, v1, PAGE_READWRITE, 4 * B, MEM_RESERVE, 0, MEM_MAPPED));
    assert_eq!(on_access(v1, true), Fault::NotOurs, "an uncommitted page of a view is an access violation");
    assert_eq!(alloc(v1 + B + PAGE, PAGE, MEM_COMMIT, PAGE_READWRITE), v1 + B + PAGE);
    assert_eq!(region(v2), (v2, v2, PAGE_READWRITE, PAGE, MEM_RESERVE, 0, MEM_MAPPED));
    assert_eq!(region(v2 + PAGE), (v2 + PAGE, v2, PAGE_READWRITE, PAGE, MEM_COMMIT, PAGE_READWRITE, MEM_MAPPED));
    poke(v2 + PAGE + 3, 0x5a);
    assert_eq!(peek(v1 + B + PAGE + 3), 0x5a);
    // A view mapped later shows the committed page committed.
    let v3 = MapViewOfFile(s, FILE_MAP_READ, 0, B as u32, B).Value as usize;
    assert_eq!(region(v3 + PAGE).4, MEM_COMMIT);
    assert_eq!(peek(v3 + PAGE + 3), 0x5a);
    for v in [v1, v2, v3] {
        assert!(unmap(v, false));
    }
    close(s);
}

#[test]
fn file_sections_map_the_file_and_names_are_shared() {
    let _serial = beside();
    use std::io::{Read, Seek};
    use std::os::fd::AsRawFd;
    let path = std::env::temp_dir().join(format!("sunset-linux-mem-test-{}", std::process::id()));
    let mut file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(true).open(&path).unwrap();
    std::fs::remove_file(&path).unwrap();
    let h = sunset_linux_core::fd_handle(file.as_raw_fd()) as HANDLE;
    let s = CreateFileMappingW(h, null(), PAGE_READWRITE, 0, (2 * B) as u32, null());
    assert!(!s.is_null(), "error {}", sunset_linux_core::last_error());
    assert_eq!(file.metadata().unwrap().len(), 2 * B as u64, "the file grows to the section");
    let v = MapViewOfFile(s, FILE_MAP_WRITE, 0, B as u32, B).Value as usize;
    poke(v + 10, b'x');
    let mut byte = [0u8];
    file.seek(std::io::SeekFrom::Start((B + 10) as u64)).unwrap();
    file.read_exact(&mut byte).unwrap();
    assert_eq!(&byte, b"x");
    assert!(unmap(v, false));
    close(s);
    // A name already made: that section, ERROR_ALREADY_EXISTS.
    let name: Vec<u16> = "sunset-linux-mem-test-name\0".encode_utf16().collect();
    let a = CreateFileMappingW(PAGEFILE, null(), PAGE_READWRITE, 0, B as u32, name.as_ptr());
    assert_eq!(sunset_linux_core::last_error(), 0);
    let b = CreateFileMappingW(PAGEFILE, null(), PAGE_READWRITE, 0, B as u32, name.as_ptr());
    assert_eq!(sunset_linux_core::last_error(), ERROR_ALREADY_EXISTS);
    let (va, vb) = (MapViewOfFile(a, FILE_MAP_WRITE, 0, 0, 0).Value as usize, MapViewOfFile(b, FILE_MAP_WRITE, 0, 0, 0).Value as usize);
    poke(va, 3);
    assert_eq!(peek(vb), 3);
    assert!(unmap(va, false) && unmap(vb, false));
    close(a);
    close(b);
}

#[test]
fn write_watch_names_the_pages_written() {
    let _serial = beside();
    if !kernel_watch() {
        return;
    }
    let a = alloc(0, 64 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE);
    assert_eq!(peek(a + 9 * PAGE), 0);
    assert_eq!(written(a, 64 * PAGE, false, 64), Ok(vec![]), "nothing written, a read is no write");
    for p in [3, 7, 8, 40] {
        poke(a + p * PAGE + 100, 0x5a);
    }
    let pages = |list: &[usize]| list.iter().map(|p| a + p * PAGE).collect::<Vec<_>>();
    assert_eq!(written(a, 64 * PAGE, false, 64), Ok(pages(&[3, 7, 8, 40])));
    assert_eq!(written(a, 64 * PAGE, true, 64), Ok(pages(&[3, 7, 8, 40])), "a find leaves them written");
    assert_eq!(written(a, 64 * PAGE, true, 64), Ok(vec![]));
    poke(a + 7 * PAGE, 1);
    assert_eq!(written(a, 64 * PAGE, true, 64), Ok(pages(&[7])));
    // A short answer room: the first pages, and only those re-armed.
    for p in [1, 2, 3, 4, 6, 8] {
        poke(a + p * PAGE, 1);
    }
    assert_eq!(written(a, 64 * PAGE, true, 3), Ok(pages(&[1, 2, 3])));
    assert_eq!(written(a, 64 * PAGE, true, 64), Ok(pages(&[4, 6, 8])));
    poke(a + 5 * PAGE, 1);
    assert_eq!(ResetWriteWatch(a as *const c_void, 64 * PAGE), 0);
    assert_eq!(written(a, 64 * PAGE, false, 64), Ok(vec![]));
    // A range inside the allocation, not page-aligned.
    poke(a + 10 * PAGE, 1);
    assert_eq!(written(a + 10 * PAGE + 9, 10, false, 4), Ok(pages(&[10])));
    release(a);
}

#[test]
fn write_watch_refuses_memory_not_watched() {
    let _serial = beside();
    let plain = alloc(0, 4 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    assert_eq!(written(plain, PAGE, false, 4), Err(ERROR_INVALID_PARAMETER));
    let mut stack = [0u8; 64];
    assert_ne!(ResetWriteWatch(stack.as_mut_ptr().cast(), stack.len()), 0, "xmem's heaps_and_hysteresis_are_answered");
    let watched = alloc(0, 4 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE);
    assert_eq!(written(watched, 5 * PAGE, false, 4), Err(ERROR_INVALID_PARAMETER), "past the allocation");
    let (mut count, mut g) = (0usize, 0u32);
    let r = GetWriteWatch(0, watched as *const c_void, PAGE, [0usize; 1].as_mut_ptr().cast(), &mut count, &mut g);
    assert_eq!((r, count), (0, 0), "no room: nothing said, still a watched range (watch.rs's res_probe_page): error {}", sunset_linux_core::last_error());
    release(plain);
    release(watched);
}

#[test]
fn reserved_pages_of_watched_memory_are_never_named() {
    let _serial = beside();
    if !kernel_watch() {
        return;
    }
    let a = alloc(0, 64 * PAGE, MEM_RESERVE | MEM_WRITE_WATCH, PAGE_READWRITE);
    alloc(a + 10 * PAGE, 10 * PAGE, MEM_COMMIT, PAGE_READWRITE);
    poke(a + 12 * PAGE, 1);
    assert_eq!(written(a, 64 * PAGE, true, 64), Ok(vec![a + 12 * PAGE]));
    // Decommitted and committed again: a read is still no write.
    assert_ne!(VirtualFree((a + 10 * PAGE) as *mut c_void, 10 * PAGE, MEM_DECOMMIT), 0);
    alloc(a + 10 * PAGE, 10 * PAGE, MEM_COMMIT, PAGE_READWRITE);
    assert_eq!(peek(a + 15 * PAGE), 0);
    assert_eq!(written(a, 64 * PAGE, true, 64), Ok(vec![]));
    poke(a + 16 * PAGE, 1);
    // Committing again what is committed keeps what was written.
    alloc(a + 10 * PAGE, 10 * PAGE, MEM_COMMIT, PAGE_READWRITE);
    assert_eq!(written(a, 64 * PAGE, true, 64), Ok(vec![a + 16 * PAGE]));
    release(a);
}

#[test]
fn write_watch_sees_through_protections_and_kernel_writes() {
    let _serial = beside();
    if !kernel_watch() {
        return;
    }
    let a = alloc(0, 8 * PAGE, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE);
    protect(a, 8 * PAGE, PAGE_READONLY).unwrap();
    protect(a, 8 * PAGE, PAGE_READWRITE).unwrap();
    poke(a + 2 * PAGE, 1);
    let one = [7u8; 1];
    assert_ne!(WriteProcessMemory(ME, (a + 5 * PAGE) as *const c_void, one.as_ptr().cast(), 1, null_mut()), 0);
    assert_eq!(written(a, 8 * PAGE, true, 8), Ok(vec![a + 2 * PAGE, a + 5 * PAGE]));
    // MEM_RESET and a discard keep the pages committed and say nothing written.
    poke(a + 3 * PAGE, 1);
    assert_eq!(DiscardVirtualMemory((a + 3 * PAGE) as *mut c_void, PAGE), 0);
    assert_eq!(VirtualAlloc(a as *const c_void, PAGE, MEM_RESET, PAGE_NOACCESS) as usize, a);
    assert_eq!(region(a).4, MEM_COMMIT);
    assert_eq!(written(a, 8 * PAGE, true, 8), Ok(vec![]));
    release(a);
}

/// The kernel names the 4 KiB written, at a range's ends too: what the
/// refresh test `unchanged_ranges_are_known` (sunset-gpu host.rs) rests on,
/// for title memory that is watched (its views half is
/// `a_read_only_view_is_reopened_by_its_owner`).
#[test]
fn unchanged_ranges_are_known() {
    let _serial = beside();
    if !kernel_watch() {
        return;
    }
    let region = alloc(0, 8 * B, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE);
    // SAFETY: the test's own memory.
    unsafe { std::ptr::write_bytes(region as *mut u8, 1, 8 * B) };
    assert_eq!(ResetWriteWatch(region as *const c_void, 8 * B), 0);
    // Ends in the middle of pages.
    let (at, len) = (region + 500, 5 * B);
    let asked = |what: &str| {
        let found = written(at, len, true, 1024).unwrap();
        assert!(found.iter().all(|&p| p >= region && p < at + len), "{what}: {found:x?}");
        found
    };
    assert_eq!(asked("taken"), vec![]);
    poke(region + 600, 1);
    assert_eq!(asked("written at its start"), vec![region], "the 4 KiB, not the block");
    assert_eq!(asked("taken again"), vec![]);
    poke(region + 5 * B + 600, 1);
    assert_eq!(asked("written on its last page"), vec![region + 5 * B]);
    poke(region + 7 * B, 1);
    assert_eq!(asked("written past it"), vec![]);
    assert_eq!(written(region, 8 * B, true, 8), Ok(vec![region + 7 * B]));
    release(region);
}

#[test]
fn a_guard_page_is_guarded_once() {
    let _serial = beside();
    let a = alloc(0, 2 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    assert_eq!(protect(a, PAGE, PAGE_READWRITE | PAGE_GUARD), Ok(PAGE_READWRITE));
    assert_eq!(region(a), (a, a, PAGE_READWRITE, PAGE, MEM_COMMIT, PAGE_READWRITE | PAGE_GUARD, MEM_PRIVATE));
    assert_eq!(on_access(a + 8, false), Fault::Guard);
    assert_eq!(region(a), (a, a, PAGE_READWRITE, 2 * PAGE, MEM_COMMIT, PAGE_READWRITE, MEM_PRIVATE), "the guard went, one region again");
    assert_eq!(peek(a + 8), 0, "accessible now");
    assert_eq!(on_access(a + 8, false), Fault::Handled, "a fault from before: run again");
    // Guarding again, through VirtualProtect, which says the guard.
    assert_eq!(protect(a, 2 * PAGE, PAGE_READONLY | PAGE_GUARD), Ok(PAGE_READWRITE));
    assert_eq!(protect(a, PAGE, PAGE_READONLY | PAGE_GUARD), Ok(PAGE_READONLY | PAGE_GUARD));
    assert_eq!(on_access(a + PAGE, true), Fault::Guard, "a write takes the guard as a read does");
    assert_eq!(on_access(a + PAGE, true), Fault::NotOurs, "then the read-only page refuses the write");
    assert_eq!(region(a).5, PAGE_READONLY | PAGE_GUARD, "the other page keeps its guard");
    release(a);
}

#[test]
fn faults_not_ours_are_said_so() {
    let _serial = alone();
    assert_eq!(on_access(0, false), Fault::NotOurs, "also forgets this thread's earlier answers");
    assert_eq!(on_access(usize::MAX - 5, true), Fault::NotOurs);
    let a = alloc(0, 4 * PAGE, MEM_RESERVE, PAGE_READWRITE);
    assert_eq!(on_access(a, false), Fault::NotOurs, "a reserved page");
    alloc(a, PAGE, MEM_COMMIT, PAGE_READONLY);
    assert_eq!(on_access(a, true), Fault::NotOurs, "a write to a read-only page");
    alloc(a + PAGE, PAGE, MEM_COMMIT, PAGE_NOACCESS);
    assert_eq!(on_access(a + PAGE, false), Fault::NotOurs);
    alloc(a + 2 * PAGE, PAGE, MEM_COMMIT, PAGE_READWRITE);
    // An allowed access (stale): run again, but not forever.
    let answers: Vec<Fault> = (0..5).map(|_| on_access(a + 2 * PAGE, true)).collect();
    assert_eq!(answers[..3], [Fault::Handled; 3]);
    assert_eq!(answers[3], Fault::NotOurs, "{answers:?}");
    release(a);
    assert!(gone(a + 2 * PAGE), "released");
}

#[test]
fn the_fault_path_never_waits_for_the_map() {
    let _serial = beside();
    let a = alloc(0, 2 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE | PAGE_GUARD);
    let held = crate::space::write();
    let answer = std::thread::scope(|s| s.spawn(|| on_access(a, false)).join().unwrap());
    assert_eq!(answer, Fault::Guard, "a guard is taken with the map held by another thread");
    // A guard page a writer is changing: the access runs again.
    crate::states::claim(a + PAGE, a + 2 * PAGE, crate::states::of(true, PAGE_READONLY));
    let answer = std::thread::scope(|s| s.spawn(|| on_access(a + PAGE, false)).join().unwrap());
    assert_eq!(answer, Fault::Handled);
    crate::states::fill(a + PAGE, a + 2 * PAGE, crate::states::of(true, PAGE_READWRITE | PAGE_GUARD));
    drop(held);
    assert_eq!(on_access(a + PAGE, false), Fault::Guard);
    release(a);
}

#[test]
fn a_real_guard_fault_goes_through_the_handler() {
    let _serial = beside();
    signals::install();
    let a = alloc(0, 2 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    protect(a + PAGE, PAGE, PAGE_READWRITE | PAGE_GUARD).unwrap();
    let before = signals::GUARDS.load(Ordering::Relaxed);
    poke(a + PAGE + 1, 5);
    assert_eq!(peek(a + PAGE + 1), 5);
    assert!(signals::GUARDS.load(Ordering::Relaxed) > before);
    assert_eq!(region(a + PAGE).5, PAGE_READWRITE);
    release(a);
}

/// The views half of `unchanged_ranges_are_known`: a view Sunset's copies
/// left read-only; a write faults as an access violation (Sunset's handler
/// notes the block written and gives write access back), and writes after
/// that do not fault.
#[test]
fn a_read_only_view_is_reopened_by_its_owner() {
    let _serial = beside();
    let s = section(B, 0);
    let v = MapViewOfFile(s, FILE_MAP_WRITE, 0, 0, 0).Value as usize;
    poke(v, 1);
    assert_eq!(protect(v, B, PAGE_READONLY), Ok(PAGE_READWRITE));
    assert_eq!(on_access(v + 600, true), Fault::NotOurs);
    assert_eq!(peek(v), 1, "reads go on");
    assert_eq!(protect(v, B, PAGE_READWRITE), Ok(PAGE_READONLY));
    assert_eq!(on_access(v + 600, true), Fault::Handled, "the write that faulted runs again");
    poke(v + 600, 2);
    assert!(unmap(v, false));
    close(s);
}

/// xmem's `a_title_thread_goes_on_using_the_rest_of_a_view`, as xmem calls
/// this crate for it: a thread reads and writes the first page of a view
/// while the view's other pages are unmapped and mapped again one by one
/// (each time the whole view goes back to a placeholder, which is split, and
/// its other parts are mapped again). The thread may fault meanwhile (and
/// wait, as Sunset's handler makes it), but no write of its is ever lost:
/// the range is never plain memory between the unmapping and the mapping.
#[test]
fn a_title_thread_goes_on_using_the_rest_of_a_view() {
    let _serial = beside();
    signals::install();
    let s = section(4 * B, SEC_COMMIT);
    for _ in 0..50 {
        let a = placeholder(4 * B);
        assert_eq!(map_over(s, a, 0, 4 * B), a);
        poke_u64(a, 0);
        signals::wait_in(a, a + B);
        let stop = AtomicBool::new(false);
        std::thread::scope(|scope| {
            let title = scope.spawn(|| {
                let mut n = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    assert_eq!(peek_u64(a), n, "a write of the title's was lost");
                    n += 1;
                    poke_u64(a, n);
                }
                n
            });
            while !title.is_finished() && peek_u64(a) < 100 {}
            // The views, as xmem keeps them: (base, length).
            let mut views = vec![(a, 4 * B)];
            for page in [3, 2, 1] {
                let at = a + page * B;
                let k = views.iter().position(|&(v, len)| v <= at && at < v + len).unwrap();
                let (v, len) = views.remove(k);
                assert!(unmap(v, true));
                assert!(len == B || split(at, B), "split at page {page}");
                if at > v {
                    assert_eq!(map_over(s, v, v - a, at - v), v);
                    views.push((v, at - v));
                }
                if at + B < v + len {
                    assert_eq!(map_over(s, at + B, at + B - a, v + len - at - B), at + B);
                    views.push((at + B, v + len - at - B));
                }
                assert_eq!(map_over(s, at, page * B, B), at);
                views.push((at, B));
            }
            stop.store(true, Ordering::Relaxed);
            let n = title.join().expect("the title's thread");
            assert!(n > 0);
            assert_eq!(peek_u64(a), n);
            for (v, _) in views {
                assert!(unmap(v, true));
            }
        });
        signals::wait_in(0, 0);
        release_placeholders(a, 4 * B);
    }
    close(s);
}

fn poke_u64(at: usize, v: u64) {
    // SAFETY: committed read-write memory of the test's own.
    unsafe { (at as *mut u64).write_volatile(v) };
}

fn peek_u64(at: usize) -> u64 {
    // SAFETY: committed readable memory of the test's own.
    unsafe { (at as *const u64).read_volatile() }
}

/// Releases every placeholder in `[at, at + len)`.
fn release_placeholders(at: usize, len: usize) {
    let mut p = at;
    while p < at + len {
        let i = query(p);
        assert_eq!(i.AllocationBase as usize, p);
        release(p);
        p += i.RegionSize;
    }
}

#[test]
fn pages_mapped_again_hold_what_they_held() {
    let _serial = alone();
    let s = section(2 * B, SEC_COMMIT);
    let a = placeholder(2 * B);
    assert_eq!(map_over(s, a, 0, 2 * B), a);
    poke(a + B + 9, 0x77);
    assert!(unmap(a, true));
    let b = placeholder(2 * B);
    assert_eq!(map_over(s, b, 0, 2 * B), b);
    assert_eq!(peek(b + B + 9), 0x77);
    assert!(unmap(b, false), "unmapped without preserving: the range is free");
    assert!(gone(b));
    release(a);
    close(s);
}

#[test]
fn process_memory_copies_fail_cleanly() {
    let _serial = alone();
    let a = alloc(0, 4 * PAGE, MEM_RESERVE, PAGE_READWRITE);
    alloc(a, 2 * PAGE, MEM_COMMIT, PAGE_READWRITE);
    poke(a + 2 * PAGE - 1, 0xab);
    let mut buf = vec![0u8; 3 * PAGE];
    let mut n = usize::MAX;
    assert_eq!(ReadProcessMemory(ME, a as *const c_void, buf.as_mut_ptr().cast(), 3 * PAGE, &mut n), 0);
    assert_eq!((sunset_linux_core::last_error(), n), (ERROR_PARTIAL_COPY, 2 * PAGE));
    assert_eq!(buf[2 * PAGE - 1], 0xab);
    assert_ne!(ReadProcessMemory(ME, a as *const c_void, buf.as_mut_ptr().cast(), 2 * PAGE, &mut n), 0);
    protect(a + PAGE, PAGE, PAGE_READONLY).unwrap();
    assert_eq!(WriteProcessMemory(ME, a as *const c_void, buf.as_ptr().cast(), 2 * PAGE, &mut n), 0);
    assert_eq!(n, PAGE, "stopped at the read-only page");
    assert!(NtWriteVirtualMemory(ME, (a + PAGE) as *mut c_void, buf.as_ptr().cast(), 8, null_mut()) < 0);
    assert_eq!(NtWriteVirtualMemory(ME, a as *mut c_void, buf.as_ptr().cast(), 8, null_mut()), STATUS_SUCCESS);
    protect(a, PAGE, PAGE_READWRITE | PAGE_GUARD).unwrap();
    assert_eq!(ReadProcessMemory(ME, a as *const c_void, buf.as_mut_ptr().cast(), 8, null_mut()), 0);
    assert_eq!(region(a).5, PAGE_READWRITE | PAGE_GUARD, "a probe keeps the guard");
    assert_eq!(ReadProcessMemory(null_mut(), a as *const c_void, buf.as_mut_ptr().cast(), 8, null_mut()), 0);
    assert_eq!(sunset_linux_core::last_error(), ERROR_INVALID_HANDLE);
    release(a);
    assert!(gone(a));
}

fn nt_region(at: usize) -> Result<(usize, u32, u32, usize, usize), i32> {
    let mut out = [0usize; 6];
    let mut got = 0;
    let status = NtQueryVirtualMemory(ME, at as *const c_void, 7, out.as_mut_ptr().cast(), size_of_val(&out), &mut got);
    if status < 0 {
        return Err(status);
    }
    assert_eq!(got, 48);
    Ok((out[0], out[1] as u32, (out[1] >> 32) as u32, out[2], out[3]))
}

#[test]
fn nt_query_virtual_memory_tells_placeholders() {
    let _serial = alone();
    const PLACEHOLDER: u32 = 1 << 8;
    let p = placeholder(2 * B);
    assert_eq!(nt_region(p + B), Ok((p, PAGE_NOACCESS, 1 | PLACEHOLDER, 2 * B, 0)));
    let a = alloc(0, 4 * PAGE, MEM_RESERVE | MEM_WRITE_WATCH, PAGE_READWRITE);
    alloc(a, PAGE, MEM_COMMIT, PAGE_READWRITE);
    let (base, _, kind, size, committed) = nt_region(a).unwrap();
    assert_eq!((base, kind & PLACEHOLDER, kind & 1, size, committed), (a, 0, 1, 4 * PAGE, PAGE));
    release(a);
    assert!(gone(a));
    // Free memory: no region (an address past everything mapped).
    assert_eq!(nt_region(crate::space::TOP - PAGE), Err(STATUS_INVALID_ADDRESS));
    let mut basic = [0u8; 48];
    assert_eq!(NtQueryVirtualMemory(ME, p as *const c_void, 0, basic.as_mut_ptr().cast(), 48, null_mut()), 0);
    assert_eq!(usize::from_ne_bytes(basic[8..16].try_into().unwrap()), p);
    assert_eq!(NtQueryVirtualMemory(ME, p as *const c_void, 5, basic.as_mut_ptr().cast(), 48, null_mut()), STATUS_INVALID_INFO_CLASS);
    release(p);
}

#[test]
fn memory_not_ours_is_described_from_the_kernel() {
    let _serial = beside();
    let local = 5u64;
    let stack = region(&raw const local as usize);
    assert_eq!((stack.4, stack.5, stack.6), (MEM_COMMIT, PAGE_READWRITE, MEM_PRIVATE));
    let code = region(memory_not_ours_is_described_from_the_kernel as *const () as usize);
    assert_eq!((code.4, code.5, code.6), (MEM_COMMIT, PAGE_EXECUTE_READ, MEM_IMAGE));
    assert!(code.0 + code.3 > memory_not_ours_is_described_from_the_kernel as *const () as usize);
    // (Another test may hold it: any state, but an answer for that page.)
    let low = query(0x10000);
    assert!(low.BaseAddress as usize == 0x10000 && low.RegionSize > 0);
    // SAFETY: plain data.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    assert_eq!(VirtualQuery(crate::space::TOP as *const c_void, &mut info, size_of_val(&info)), 0);
    assert_eq!(VirtualQuery(0x10000 as *const c_void, &mut info, 8), 0, "room too small");
    // VirtualProtect of memory mapped by someone else: the kernel's.
    let foreign = crate::sys::map_anon(crate::sys::Place::Anywhere, 2 * PAGE, libc::PROT_READ | libc::PROT_WRITE).unwrap();
    assert_eq!(protect(foreign, PAGE, PAGE_READONLY), Ok(PAGE_READWRITE));
    assert_eq!(region(foreign).5, PAGE_READONLY);
    assert_eq!(protect(foreign, PAGE, PAGE_READWRITE), Ok(PAGE_READONLY));
    crate::sys::unmap(foreign, 2 * PAGE).unwrap();
}

#[test]
fn images_say_so() {
    let _serial = beside();
    let a = alloc(0, 4 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    assert!(set_image(a, true));
    assert_eq!(region(a).6, MEM_IMAGE);
    assert!(!set_image(a + PAGE, true), "only at an allocation's base");
    assert_eq!(protect(a, PAGE, PAGE_EXECUTE_READ), Ok(PAGE_READWRITE));
    release(a);
}

#[test]
fn working_set_answers() {
    let _serial = beside();
    let a = alloc(0, 2 * PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    poke(a, 1);
    let mut entries = [[a, 0usize], [a + PAGE, 0]];
    assert_ne!(K32QueryWorkingSetEx(ME, entries.as_mut_ptr().cast(), 32), 0);
    assert_eq!(entries[0][1] & 1, 1, "touched: in memory");
    assert_eq!(entries[0][1] >> 4 & 0x7ff, PAGE_READWRITE as usize);
    assert_eq!(entries[1][1] & 1, 0, "never touched");
    assert_ne!(VirtualLock(a as *const c_void, PAGE), 0);
    assert_ne!(K32QueryWorkingSetEx(ME, entries.as_mut_ptr().cast(), 16), 0);
    assert_eq!(entries[0][1] >> 22 & 1, 1, "locked");
    assert_ne!(VirtualUnlock(a as *const c_void, PAGE), 0);
    assert_eq!(VirtualUnlock(a as *const c_void, PAGE), 0);
    assert_eq!(sunset_linux_core::last_error(), ERROR_NOT_LOCKED);
    assert_ne!(K32EmptyWorkingSet(ME), 0);
    let (mut least, mut most, mut flags) = (0, 0, 0);
    assert_ne!(SetProcessWorkingSetSizeEx(ME, 1 << 30, 2 << 30, 0x1 | 0x8), 0);
    assert_ne!(GetProcessWorkingSetSizeEx(ME, &mut least, &mut most, &mut flags), 0);
    assert_eq!((least, most, flags), (1 << 30, 2 << 30, 0x9));
    release(a);
}

#[test]
fn heaps_answer_through_the_win32_names() {
    let _serial = beside();
    let h = HeapCreate(0, 0, 0);
    let p = HeapAlloc(h, 0x8, 40);
    assert!(!p.is_null());
    let count = GetProcessHeaps(0, null_mut());
    assert!(count >= 2);
    // (Other tests make and destroy heaps meanwhile: room to spare.)
    let mut all = vec![null_mut(); count as usize + 64];
    let count = (GetProcessHeaps(all.len() as u32, all.as_mut_ptr()) as usize).min(all.len());
    assert!(all[..count].contains(&h) && all[..count].contains(&GetProcessHeap()));
    assert_ne!(HeapLock(h), 0);
    // SAFETY: plain data.
    let mut entry = unsafe { std::mem::zeroed() };
    assert_ne!(HeapWalk(h, &mut entry), 0);
    assert_eq!((entry.lpData, entry.cbData), (p, 40));
    assert_eq!(HeapWalk(h, &mut entry), 0);
    assert_eq!(sunset_linux_core::last_error(), ERROR_NO_MORE_ITEMS);
    assert_ne!(HeapUnlock(h), 0);
    // SAFETY: plain data.
    let mut s: HEAP_SUMMARY = unsafe { std::mem::zeroed() };
    s.cb = size_of::<HEAP_SUMMARY>() as u32;
    assert_ne!(HeapSummary(GetProcessHeap(), 0, &mut s), 0);
    assert!(s.cbCommitted >= s.cbAllocated);
    assert_ne!(HeapSetInformation(null_mut(), 3, null(), 0), 0);
    assert_ne!(HeapFree(h, 0, p), 0);
    assert_ne!(HeapDestroy(h), 0);
    let q = HeapAlloc(GetProcessHeap(), 0, 16);
    assert!(LocalFree(q).is_null());
}

/// Each symbol has exactly windows-sys' signature (Sunset's own declaration
/// for the two `Nt` functions, which windows-sys does not have).
#[test]
fn signatures_match_windows_sys() {
    let _serial = beside();
    use windows_sys::Win32::Foundation as f;
    use windows_sys::Win32::System::Diagnostics::Debug as d;
    use windows_sys::Win32::System::Memory as m;
    use windows_sys::Win32::System::ProcessStatus as p;
    fn same<F>(_: F, _: F) {}
    same::<unsafe extern "system" fn(_, _, _, _) -> _>(m::VirtualAlloc, crate::VirtualAlloc);
    same::<unsafe extern "system" fn(_, _, _, _, _, _, _) -> _>(m::VirtualAlloc2, crate::VirtualAlloc2);
    same::<unsafe extern "system" fn(_, _, _) -> _>(m::VirtualFree, crate::VirtualFree);
    same::<unsafe extern "system" fn(_, _, _, _) -> _>(m::VirtualProtect, crate::VirtualProtect);
    same::<unsafe extern "system" fn(_, _, _) -> _>(m::VirtualQuery, crate::VirtualQuery);
    same::<unsafe extern "system" fn(_, _, _, _) -> _>(m::VirtualQueryEx, crate::VirtualQueryEx);
    same::<unsafe extern "system" fn(_, _) -> _>(m::VirtualLock, crate::VirtualLock);
    same::<unsafe extern "system" fn(_) -> _>(m::HeapDestroy, crate::HeapDestroy);
    same::<unsafe extern "system" fn(_, _) -> _>(m::VirtualUnlock, crate::VirtualUnlock);
    same::<unsafe extern "system" fn(_, _) -> _>(m::DiscardVirtualMemory, crate::DiscardVirtualMemory);
    same::<unsafe extern "system" fn(_, _, _) -> _>(d::FlushInstructionCache, crate::FlushInstructionCache);
    same::<unsafe extern "system" fn(_, _, _, _, _, _) -> _>(m::CreateFileMappingW, crate::CreateFileMappingW);
    same::<unsafe extern "system" fn(_, _, _, _, _) -> _>(m::MapViewOfFile, crate::MapViewOfFile);
    same::<unsafe extern "system" fn(_, _, _, _, _, _, _, _, _) -> _>(m::MapViewOfFile3, crate::MapViewOfFile3);
    same::<unsafe extern "system" fn(_) -> _>(m::UnmapViewOfFile, crate::UnmapViewOfFile);
    same::<unsafe extern "system" fn(_, _, _) -> _>(m::UnmapViewOfFile2, crate::UnmapViewOfFile2);
    same::<unsafe extern "system" fn(_, _, _, _, _, _) -> _>(m::GetWriteWatch, crate::GetWriteWatch);
    same::<unsafe extern "system" fn(_, _) -> _>(m::ResetWriteWatch, crate::ResetWriteWatch);
    same::<unsafe extern "system" fn() -> _>(m::GetProcessHeap, crate::GetProcessHeap);
    same::<unsafe extern "system" fn(_, _) -> _>(m::GetProcessHeaps, crate::GetProcessHeaps);
    same::<unsafe extern "system" fn(_, _, _) -> _>(m::HeapCreate, crate::HeapCreate);
    same::<unsafe extern "system" fn(_, _, _) -> _>(m::HeapAlloc, crate::HeapAlloc);
    same::<unsafe extern "system" fn(_, _, _) -> _>(m::HeapFree, crate::HeapFree);
    same::<unsafe extern "system" fn(_) -> _>(m::HeapLock, crate::HeapLock);
    same::<unsafe extern "system" fn(_) -> _>(m::HeapUnlock, crate::HeapUnlock);
    same::<unsafe extern "system" fn(_, _) -> _>(m::HeapWalk, crate::HeapWalk);
    same::<unsafe extern "system" fn(_, _, _) -> _>(m::HeapSummary, crate::HeapSummary);
    same::<unsafe extern "system" fn(_, _, _, _) -> _>(m::HeapSetInformation, crate::HeapSetInformation);
    same::<unsafe extern "system" fn(_) -> _>(f::LocalFree, crate::LocalFree);
    same::<unsafe extern "system" fn(_, _, _, _) -> _>(m::GetProcessWorkingSetSizeEx, crate::GetProcessWorkingSetSizeEx);
    same::<unsafe extern "system" fn(_, _, _, _) -> _>(m::SetProcessWorkingSetSizeEx, crate::SetProcessWorkingSetSizeEx);
    same::<unsafe extern "system" fn(_, _, _) -> _>(p::K32QueryWorkingSetEx, crate::K32QueryWorkingSetEx);
    same::<unsafe extern "system" fn(_) -> _>(p::K32EmptyWorkingSet, crate::K32EmptyWorkingSet);
    same::<unsafe extern "system" fn(_, _, _, _, _) -> _>(d::ReadProcessMemory, crate::ReadProcessMemory);
    same::<unsafe extern "system" fn(_, _, _, _, _) -> _>(d::WriteProcessMemory, crate::WriteProcessMemory);
    type NtQuery = unsafe extern "system" fn(*mut c_void, *const c_void, u32, *mut c_void, usize, *mut usize) -> i32;
    type NtWrite = unsafe extern "system" fn(*mut c_void, *mut c_void, *const c_void, usize, *mut usize) -> i32;
    let _: NtQuery = crate::NtQueryVirtualMemory;
    let _: NtWrite = crate::NtWriteVirtualMemory;
}

#[test]
fn the_title_calls_through_win64_entry_points() {
    let _serial = beside();
    let list = guest_exports();
    assert!(list.iter().all(|(dll, name, f)| *dll == dll.to_ascii_lowercase() && !name.is_empty() && *f != 0));
    let find = |dll: &str, name: &str| list.iter().find(|(d, n, _)| *d == dll && *n == name).map(|&(_, _, f)| f);
    for name in ["VirtualAlloc", "VirtualFree", "VirtualQuery", "MapViewOfFile3", "GetWriteWatch", "HeapAlloc", "LocalAlloc"] {
        assert!(find("kernel32.dll", name).is_some(), "{name}");
    }
    assert!(find("api-ms-win-core-memory-*", "VirtualAlloc2").is_some());
    type Alloc = extern "win64" fn(*const c_void, usize, u32, u32) -> *mut c_void;
    type Free = extern "win64" fn(*mut c_void, usize, u32) -> i32;
    // SAFETY: the entry points' own types (win64, as the title calls them).
    let (alloc, free): (Alloc, Free) = unsafe {
        (
            std::mem::transmute::<usize, Alloc>(find("kernel32.dll", "VirtualAlloc").unwrap()),
            std::mem::transmute::<usize, Free>(find("kernel32.dll", "VirtualFree").unwrap()),
        )
    };
    let p = alloc(null(), PAGE, MEM_RESERVE | MEM_COMMIT, PAGE_READWRITE);
    assert!(!p.is_null());
    poke(p as usize, 1);
    assert_ne!(free(p, 0, MEM_RELEASE), 0);
}

/// Threads that reserve, commit, protect, query and release at once leave
/// the books and the kernel agreeing (each byte written where committed).
#[test]
fn concurrent_callers_keep_the_books_true() {
    let _serial = beside();
    std::thread::scope(|s| {
        for t in 0..8u8 {
            s.spawn(move || {
                for round in 0..200usize {
                    let a = alloc(0, 16 * PAGE, MEM_RESERVE | if round % 2 == 0 { MEM_WRITE_WATCH } else { 0 }, PAGE_READWRITE);
                    let k = round % 16;
                    alloc(a + k * PAGE, PAGE, MEM_COMMIT, PAGE_READWRITE);
                    poke(a + k * PAGE, t);
                    assert_eq!(region(a + k * PAGE), (a + k * PAGE, a, PAGE_READWRITE, PAGE, MEM_COMMIT, PAGE_READWRITE, MEM_PRIVATE));
                    assert_eq!(protect(a + k * PAGE, PAGE, PAGE_READONLY), Ok(PAGE_READWRITE));
                    assert_eq!(peek(a + k * PAGE), t);
                    release(a);
                }
            });
        }
    });
}

/// What one `GetWriteWatch(WRITE_WATCH_FLAG_RESET)` costs over 1, 4 and
/// 16 GiB of committed, touched, write-watched memory, with about 2,000
/// pages written since the last one by 8 threads. "busy": the writers keep
/// running on their cores between rounds (as the title's threads do, so the
/// re-arming's TLB flushes reach busy cores); "idle": they sleep. "find": the
/// same answer without re-arming (`flags` 0), timed on the other rounds (so
/// no timed reset comes just after a find, which warms the page tables).
/// Run: `dcargo test --release --offline -p sunset-linux-mem write_watch_cost -- --ignored --nocapture`.
#[test]
#[ignore = "benchmark"]
fn write_watch_cost() {
    let _serial = alone();
    const WRITERS: usize = 8;
    const DIRTY: usize = 2000;
    const ROUNDS: usize = 40;
    let available = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|m| m.lines().find(|l| l.starts_with("MemAvailable:")).and_then(|l| l.split_whitespace().nth(1)?.parse::<usize>().ok()))
        .map_or(0, |kib| kib << 10);
    let stats = |mut v: Vec<f64>| {
        v.sort_by(f64::total_cmp);
        (v[v.len() / 2], v[0], v[v.len() - 1])
    };
    for gib in [1usize, 4, 16] {
        let size = gib << 30;
        let a = alloc(0, size, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE);
        // Touched with writes where memory allows; else read (the zero page,
        // the same page-table walk for the scan).
        let write_touch = available > size + (4 << 30);
        let t = std::time::Instant::now();
        for p in (a..a + size).step_by(PAGE) {
            if write_touch {
                poke(p, 1)
            } else {
                let _ = peek(p);
            }
        }
        let touch = t.elapsed();
        assert_eq!(ResetWriteWatch(a as *const c_void, size), 0);
        let pages = size / PAGE;
        let mut found = vec![0usize; pages.min(1 << 20)];
        for busy in [true, false] {
            let go = AtomicU64::new(0);
            let done = AtomicU64::new(0);
            let stop = AtomicBool::new(false);
            let (mut reset, mut find, mut counts) = (Vec::new(), Vec::new(), Vec::new());
            std::thread::scope(|s| {
                for w in 0..WRITERS {
                    let (go, done, stop) = (&go, &done, &stop);
                    s.spawn(move || {
                        let mut seen = 0;
                        let mut x = 0x9e37_79b9_7f4a_7c15u64 ^ (w as u64 + 1);
                        while !stop.load(Ordering::Relaxed) {
                            let round = go.load(Ordering::Acquire);
                            if round == seen {
                                if busy {
                                    // On its core, reading (no write): as a title thread.
                                    let _ = peek(a + (x as usize % pages) * PAGE);
                                    std::hint::spin_loop();
                                } else {
                                    std::thread::sleep(std::time::Duration::from_micros(200));
                                }
                                continue;
                            }
                            seen = round;
                            for _ in 0..DIRTY / WRITERS {
                                x ^= x << 13;
                                x ^= x >> 7;
                                x ^= x << 17;
                                poke(a + (x as usize % pages) * PAGE + 64, round as u8);
                            }
                            done.fetch_add(1, Ordering::AcqRel);
                        }
                    });
                }
                let mut ask = |flags: u32| {
                    let (mut count, mut granularity) = (found.len(), 0);
                    let t = std::time::Instant::now();
                    let r = GetWriteWatch(flags, a as *const c_void, size, found.as_mut_ptr().cast(), &mut count, &mut granularity);
                    let e = t.elapsed().as_secs_f64() * 1e6;
                    assert_eq!(r, 0);
                    (e, count)
                };
                for round in 1..=ROUNDS as u64 {
                    go.store(round, Ordering::Release);
                    while done.load(Ordering::Acquire) < round * WRITERS as u64 {
                        std::hint::spin_loop();
                    }
                    if !busy {
                        // Let the writers fall asleep.
                        std::thread::sleep(std::time::Duration::from_millis(2));
                    }
                    if round % 2 == 0 {
                        find.push(ask(0).0);
                        ask(WRITE_WATCH_FLAG_RESET);
                    } else {
                        let (us, count) = ask(WRITE_WATCH_FLAG_RESET);
                        reset.push(us);
                        counts.push(count as f64);
                    }
                }
                stop.store(true, Ordering::Relaxed);
            });
            let (r, rmin, rmax) = stats(reset);
            let (f, _, _) = stats(find);
            let (c, cmin, cmax) = stats(counts);
            println!(
                "write watch, {gib:>2} GiB ({} touched in {:.1} s), {WRITERS} writers {}: GetWriteWatch(RESET) median {r:.0} us (min {rmin:.0}, max {rmax:.0}), find only median {f:.0} us; pages found median {c} (min {cmin}, max {cmax})",
                if write_touch { "written" } else { "read" },
                touch.as_secs_f64(),
                if busy { "busy" } else { "idle" },
            );
        }
        release(a);
    }
}

/// A frame as Sunset asks it downtown (`sunset-gpu` askfast.rs, measured on
/// Windows: 455 calls over two 1 GiB write-watched reservations, about 2,000
/// pages of 4 KiB written a frame): here the 455 calls split both
/// reservations between them (each page asked once a frame, the most
/// walking such a frame can do), while 8 threads write the pages and keep
/// their cores busy. Said: the frame's calls with the reset, and the same
/// calls without it (`SUNSET_ASK_FAST=1` asks so on the submitting thread
/// and resets on a helper). Then a reservation mostly reserved: 1 GiB
/// committed of 16, asked whole and asked committed part alone.
/// Run: `dcargo test --release --offline -p sunset-linux-mem write_watch_frame_cost -- --ignored --nocapture`.
#[test]
#[ignore = "benchmark"]
fn write_watch_frame_cost() {
    let _serial = alone();
    const WRITERS: usize = 8;
    const DIRTY: usize = 2000;
    const CALLS: usize = 455;
    const FRAMES: usize = 30;
    const GIB: usize = 1 << 30;
    let heaps = [0, 1].map(|_| alloc(0, GIB, MEM_RESERVE | MEM_COMMIT | MEM_WRITE_WATCH, PAGE_READWRITE));
    for h in heaps {
        for p in (h..h + GIB).step_by(PAGE) {
            poke(p, 1);
        }
        assert_eq!(ResetWriteWatch(h as *const c_void, GIB), 0);
    }
    // The calls' ranges: each heap cut in CALLS / 2 pieces of whole 64 KiB.
    let per = CALLS / 2;
    let piece = (GIB / per).next_multiple_of(B);
    let ranges: Vec<(usize, usize)> =
        heaps.iter().flat_map(|&h| (0..per).map(move |k| (h + k * piece, (piece).min(GIB.saturating_sub(k * piece))))).filter(|r| r.1 > 0).collect();
    let mut found = vec![0usize; piece / PAGE];
    let go = AtomicU64::new(0);
    let done = AtomicU64::new(0);
    let stop = AtomicBool::new(false);
    let (mut with_reset, mut find_only, mut pages) = (Vec::new(), Vec::new(), Vec::new());
    std::thread::scope(|s| {
        for w in 0..WRITERS {
            let (go, done, stop) = (&go, &done, &stop);
            s.spawn(move || {
                let mut seen = 0;
                let mut x = 0x2545_f491_4f6c_dd1du64 ^ (w as u64 + 1);
                while !stop.load(Ordering::Relaxed) {
                    let round = go.load(Ordering::Acquire);
                    if round == seen {
                        let _ = peek(heaps[w % 2] + (x as usize % (GIB / PAGE)) * PAGE);
                        std::hint::spin_loop();
                        continue;
                    }
                    seen = round;
                    for _ in 0..DIRTY / WRITERS {
                        x ^= x << 13;
                        x ^= x >> 7;
                        x ^= x << 17;
                        poke(heaps[(x >> 40) as usize % 2] + (x as usize % (GIB / PAGE)) * PAGE + 8, round as u8);
                    }
                    done.fetch_add(1, Ordering::AcqRel);
                }
            });
        }
        let mut frame = |flags: u32| {
            let t = std::time::Instant::now();
            let mut n = 0;
            for &(at, len) in &ranges {
                let (mut count, mut granularity) = (found.len(), 0);
                assert_eq!(GetWriteWatch(flags, at as *const c_void, len, found.as_mut_ptr().cast(), &mut count, &mut granularity), 0);
                n += count;
            }
            (t.elapsed().as_secs_f64() * 1e3, n)
        };
        for round in 1..=2 * FRAMES as u64 {
            go.store(round, Ordering::Release);
            while done.load(Ordering::Acquire) < round * WRITERS as u64 {
                std::hint::spin_loop();
            }
            if round % 2 == 0 {
                find_only.push(frame(0).0);
                frame(WRITE_WATCH_FLAG_RESET);
            } else {
                let (ms, n) = frame(WRITE_WATCH_FLAG_RESET);
                with_reset.push(ms);
                pages.push(n);
            }
        }
        stop.store(true, Ordering::Relaxed);
    });
    let median = |mut v: Vec<f64>| {
        v.sort_by(f64::total_cmp);
        v[v.len() / 2]
    };
    pages.sort();
    println!(
        "write watch frame, {} calls over 2 x 1 GiB, {WRITERS} busy writers: with the reset {:.2} ms a frame (median), without {:.2} ms; pages found a frame median {}",
        ranges.len(),
        median(with_reset),
        median(find_only),
        pages[pages.len() / 2]
    );
    for h in heaps {
        release(h);
    }
    // Mostly reserved: the walk skips what has no page tables.
    let big = alloc(0, 16 * GIB, MEM_RESERVE | MEM_WRITE_WATCH, PAGE_READWRITE);
    let part = big + 7 * GIB;
    alloc(part, GIB, MEM_COMMIT, PAGE_READWRITE);
    for p in (part..part + GIB).step_by(PAGE) {
        poke(p, 1);
    }
    assert_eq!(ResetWriteWatch(big as *const c_void, 16 * GIB), 0);
    let mut room = vec![0usize; 4096];
    let mut time = |at: usize, len: usize| {
        let mut best = f64::MAX;
        for k in 0..20usize {
            for d in 0..DIRTY {
                poke(part + (d * 7919 + k * 13) % (GIB / PAGE) * PAGE, 2);
            }
            let (mut count, mut granularity) = (room.len(), 0);
            let t = std::time::Instant::now();
            assert_eq!(GetWriteWatch(WRITE_WATCH_FLAG_RESET, at as *const c_void, len, room.as_mut_ptr().cast(), &mut count, &mut granularity), 0);
            best = best.min(t.elapsed().as_secs_f64() * 1e6);
        }
        best
    };
    let committed = time(part, GIB);
    let whole = time(big, 16 * GIB);
    println!("write watch, 1 GiB committed of a 16 GiB reservation (no other threads): asked whole {whole:.0} us, its committed part alone {committed:.0} us (best of 20)");
    release(big);
}
