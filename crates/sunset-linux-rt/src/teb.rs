//! The thread environment block title code reads at `gs:`, and what lives in
//! it: static TLS of the title images, `TlsAlloc` slots, fiber-local storage,
//! the last error.
//!
//! Title code reads `gs:[0x30]` (TEB self), `gs:[0x58]` (the static TLS
//! array, which `sunset-loader::tls` rewrites loads of), `gs:[0x60]` (PEB),
//! `gs:[0x08]`/`gs:[0x10]` (stack base and limit: `__chkstk` probes down to
//! the limit), `gs:[0x68]` (last error) and `gs:[0x1480]` (TLS slots). On
//! Linux x86-64 GS is free: glibc's thread pointer is FS, and neither Rust
//! nor the libraries we load touch GS, so each thread's base is set once,
//! when it gets its TEB, and stays (no swap at each call, unlike the macOS
//! port: its GS held libSystem's TSD, see Native-Victory-macOS
//! `docs/native-host.md`, "TEB and GS under Rosetta").
//!
//! A new thread inherits its creator's GS base (the kernel copies it at
//! `clone`), so every thread start we see sets its own (or zero), and a
//! thread that faults on `gs:` with no TEB of its own gets one from the
//! signal handler ([`adopt_in_signal`]). The blocks are therefore kept: a
//! released TEB goes back to a free list, never unmapped, so a thread that
//! inherited a stale base reads zeros rather than faulting.
//!
//! A thread's TEB is released once, by its owner, and a thread that has one
//! never gets a second. Runs 33, 37, 38, 40, 41, 42 and 45 (2026-12-05/06;
//! read in the cores of runs 42 and 45, the others ended the same way) broke
//! both rules: sunset-linux-host's audio threads zeroed their GS base
//! (`shed_inherited_gs`, written for threads without a TEB) though
//! [`install`] had given them one at their start, so their first `gs:` read
//! (the title's TLS callback at their end) made the signal handler install
//! a second one, which their end then released twice: by [`release`], then by
//! the exit key's destructor. The second release put the block on the free
//! list twice (linked to itself) and cut the live list at it. The next two
//! threads to start got the same block; the first to end zeroed the other's
//! TEB, and title code there read `gs:[0x58]` as 0 (`__dyn_tls_dtor`, an
//! access violation at start in five runs) or another thread's stack limit
//! (`__chkstk` probing down from it: run 41's "stack overflow"). So: a lost
//! GS base goes back to the thread's own TEB ([`adopt_in_signal`]), a release
//! clears the exit key, and [`release_block`] only takes a live TEB of the
//! calling thread.
//!
//! Offsets are Windows 10 x64's (`TEB` 0x1838 bytes, `ntdll!_TEB`). Ours sit
//! past them, from 0x1A00: the static TLS array (64 images) and bookkeeping.

use std::cell::Cell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::{CORE, Export, NT, sys, win64};

pub const TEB_SIZE: usize = 0x2000;
pub const STACK_BASE: usize = 0x08;
pub const STACK_LIMIT: usize = 0x10;
pub const SELF: usize = 0x30;
pub const PROCESS_ID: usize = 0x40;
pub const THREAD_ID: usize = 0x48;
pub const TLS_POINTER: usize = 0x58;
pub const PEB: usize = 0x60;
pub const LAST_ERROR: usize = 0x68;
pub const DEALLOCATION_STACK: usize = 0x1478;
pub const TLS_SLOTS: usize = 0x1480;
pub const TLS_EXPANSION: usize = 0x1780;
pub const FLS_DATA: usize = 0x17C8;
/// The static TLS array (`ThreadLocalStoragePointer` points here).
const MODULE_TLS: usize = 0x1A00;
pub const MAX_TLS_MODULES: usize = 64;
const MAGIC: usize = 0x1F00;
const OWNER: usize = 0x1F08;
const NEXT: usize = 0x1F10;
const PREV: usize = 0x1F18;
/// Where `ExitThread` jumps back to (eight words), for threads we start.
pub(crate) const EXIT_POINT: usize = 0x1F20;
/// Ours: whether `EXIT_POINT` is set.
pub(crate) const HAS_EXIT_POINT: usize = 0x1F60;
const TEB_MAGIC: usize = 0x4254_5445_534E_5553; // "SUNSETTB"

pub const TLS_MINIMUM_AVAILABLE: usize = 64;
pub const TLS_EXPANSION_SLOTS: usize = 1024;
const TLS_OUT_OF_INDEXES: u32 = u32::MAX;
const FLS_SLOTS: usize = 4080;

/// A spin lock that a signal handler may take (nothing that holds it faults).
struct Spin(AtomicBool);

struct SpinGuard<'a>(&'a Spin);

impl Spin {
    const fn new() -> Spin {
        Spin(AtomicBool::new(false))
    }

    fn lock(&self) -> SpinGuard<'_> {
        while self.0.swap(true, Ordering::Acquire) {
            std::hint::spin_loop();
        }
        SpinGuard(self)
    }
}

impl Drop for SpinGuard<'_> {
    fn drop(&mut self) {
        self.0.0.store(false, Ordering::Release);
    }
}

/// The live TEBs (a list through `NEXT`/`PREV`), the static TLS templates
/// and the free TEBs, under one lock.
static LIVE: Spin = Spin::new();
static HEAD: AtomicUsize = AtomicUsize::new(0);
static FREE: AtomicUsize = AtomicUsize::new(0);

/// An image's static TLS, as its TLS directory gives it (relocated).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Template {
    /// The initial data each thread's block starts with.
    pub start: usize,
    pub end: usize,
    pub zero_fill: usize,
}

impl Template {
    fn len(&self) -> usize {
        self.end.saturating_sub(self.start) + self.zero_fill
    }

    fn mapped_len(&self) -> usize {
        self.len().max(1).next_multiple_of(sys::PAGE)
    }
}

struct Templates(std::cell::UnsafeCell<[Option<Template>; MAX_TLS_MODULES]>);

// SAFETY: only touched with `LIVE` held (see `templates`).
unsafe impl Sync for Templates {}

static TEMPLATES: Templates = Templates(std::cell::UnsafeCell::new([None; MAX_TLS_MODULES]));

/// The templates; only with [`LIVE`] held, which the guard proves.
#[allow(clippy::mut_from_ref)]
fn templates<'a>(_held: &'a SpinGuard<'_>) -> &'a mut [Option<Template>; MAX_TLS_MODULES] {
    // SAFETY: only read or written with `LIVE` held; one borrow per guard use.
    unsafe { &mut *TEMPLATES.0.get() }
}

thread_local! {
    /// This thread's TEB (0: none yet).
    static CURRENT: Cell<usize> = const { Cell::new(0) };
}

fn word(teb: usize, offset: usize) -> *mut usize {
    (teb + offset) as *mut usize
}

/// One thread's copy of an image's initial TLS data; 0 if out of memory.
fn alloc_block(t: &Template) -> usize {
    let block = sys::map(t.mapped_len());
    if block.is_null() {
        return 0;
    }
    let init = t.end.saturating_sub(t.start);
    if init > 0 {
        // SAFETY: the template's data is in its mapped image; the block is
        // at least `init` bytes.
        unsafe { std::ptr::copy_nonoverlapping(t.start as *const u8, block, init) };
    }
    block as usize
}

fn free_block(t: &Template, block: usize) {
    if block != 0 {
        // SAFETY: a block `alloc_block` mapped with this template's length.
        unsafe { sys::unmap(block as *mut u8, t.mapped_len()) };
    }
}

/// A zeroed TEB block: a free one, or a new mapping.
fn take_block(_held: &SpinGuard<'_>) -> usize {
    let free = FREE.load(Ordering::Relaxed);
    if free != 0 {
        // SAFETY: free TEBs are linked through `NEXT`, under `LIVE`.
        unsafe {
            FREE.store(*word(free, NEXT), Ordering::Relaxed);
            std::ptr::write_bytes(free as *mut u8, 0, TEB_SIZE);
        }
        return free;
    }
    sys::map(TEB_SIZE) as usize
}

/// Builds a TEB for the calling thread, whose stack is `low..high`, and
/// sets it as GS. Async-signal-safe (the signal handler adopts threads).
pub(crate) fn install(low: usize, high: usize) -> usize {
    let held = LIVE.lock();
    let teb = take_block(&held);
    if teb == 0 {
        return 0;
    }
    // SAFETY: a fresh, zeroed block of TEB_SIZE bytes, ours alone.
    unsafe {
        *word(teb, STACK_BASE) = high;
        *word(teb, STACK_LIMIT) = low;
        *word(teb, DEALLOCATION_STACK) = low;
        *word(teb, SELF) = teb;
        *word(teb, PROCESS_ID) = sys::getpid() as usize;
        *word(teb, THREAD_ID) = sys::gettid() as usize;
        *word(teb, TLS_POINTER) = teb + MODULE_TLS;
        *word(teb, PEB) = peb();
        *word(teb, MAGIC) = TEB_MAGIC;
        *word(teb, OWNER) = sys::gettid() as usize;
        for (i, t) in templates(&held).iter().enumerate() {
            if let Some(t) = t {
                *word(teb, MODULE_TLS + i * 8) = alloc_block(t);
            }
        }
        let head = HEAD.load(Ordering::Relaxed);
        *word(teb, NEXT) = head;
        if head != 0 {
            *word(head, PREV) = teb;
        }
        HEAD.store(teb, Ordering::Relaxed);
    }
    drop(held);
    sys::set_gs_base(teb);
    CURRENT.with(|c| c.set(teb));
    teb
}

/// Gives the calling thread's TEB back: its static TLS blocks, its slot
/// storage; GS becomes 0.
pub(crate) fn release() {
    let teb = CURRENT.with(|c| c.replace(0));
    if teb != 0 {
        forget_for_exit(teb);
        release_block(teb);
        sys::set_gs_base(0);
    }
}

/// Whether `teb` is a live TEB the calling thread owns (a free block is
/// zeroed, and one taken again has its new thread's id). Async-signal-safe.
///
/// # Safety
/// `teb` is a TEB block (they are never unmapped).
unsafe fn is_own(teb: usize) -> bool {
    // SAFETY: forwarded from the caller.
    unsafe { *word(teb, MAGIC) == TEB_MAGIC && *word(teb, OWNER) == sys::gettid() as usize }
}

/// Gives `teb` back if it is a live TEB of the calling thread, and does
/// nothing otherwise: a block released twice would be on the free list twice
/// and the live list would end at it (the module's notes).
fn release_block(teb: usize) {
    let held = LIVE.lock();
    // SAFETY: a TEB block; then the links and blocks of a live TEB, under `LIVE`.
    let (expansion, fls) = unsafe {
        if !is_own(teb) {
            return;
        }
        let kept = (*word(teb, TLS_EXPANSION), *word(teb, FLS_DATA));
        for (i, t) in templates(&held).iter().enumerate() {
            if let Some(t) = t {
                free_block(t, *word(teb, MODULE_TLS + i * 8));
            }
        }
        let (next, prev) = (*word(teb, NEXT), *word(teb, PREV));
        if prev != 0 {
            *word(prev, NEXT) = next;
        } else {
            HEAD.store(next, Ordering::Relaxed);
        }
        if next != 0 {
            *word(next, PREV) = prev;
        }
        std::ptr::write_bytes(teb as *mut u8, 0, TEB_SIZE);
        *word(teb, NEXT) = FREE.load(Ordering::Relaxed);
        FREE.store(teb, Ordering::Relaxed);
        kept
    };
    drop(held);
    // SAFETY: the slot storage of the TEB just released, which nothing reads any more.
    unsafe {
        if expansion != 0 {
            sys::unmap(expansion as *mut u8, TLS_EXPANSION_SLOTS * 8);
        }
        if fls != 0 {
            sys::unmap(fls as *mut u8, (FLS_SLOTS * 8).next_multiple_of(sys::PAGE));
        }
    }
}

/// Calls `f` with each live TEB, under the lock (`f` must not take it).
fn each_live(mut f: impl FnMut(usize, &SpinGuard<'_>)) {
    let held = LIVE.lock();
    let mut teb = HEAD.load(Ordering::Relaxed);
    while teb != 0 {
        f(teb, &held);
        // SAFETY: live TEBs are linked through `NEXT`, under `LIVE`.
        teb = unsafe { *word(teb, NEXT) };
    }
}

/// The calling thread's TEB, if it has one.
pub fn current_if_any() -> Option<usize> {
    let teb = CURRENT.with(Cell::get);
    (teb != 0).then_some(teb)
}

/// The calling thread's TEB, made if it has none (a thread we did not start:
/// the main thread, a library's).
pub fn current() -> usize {
    if let Some(teb) = current_if_any() {
        return teb;
    }
    crate::init();
    let (low, high) = sys::stack_bounds();
    let teb = install(low, high);
    remember_for_exit(teb);
    tracing::debug!(tid = sys::gettid(), "a thread we did not start gets a TEB");
    teb
}

/// The key whose destructor gives back the TEB of a thread we did not start.
static EXIT_KEY: AtomicUsize = AtomicUsize::new(0);

extern "C" fn adopted_thread_ends(teb: *mut libc::c_void) {
    if !teb.is_null() {
        let teb = teb as usize;
        if CURRENT.with(Cell::get) == teb {
            CURRENT.with(|c| c.set(0));
        }
        // The block is another thread's as soon as it is free: this thread's
        // GS leaves it first.
        if sys::gs_base() == teb {
            sys::set_gs_base(0);
        }
        release_block(teb);
    }
}

/// Creates the exit key; called once by [`crate::init`], outside any signal.
pub(crate) fn install_exit_key() {
    let mut key: libc::pthread_key_t = 0;
    // SAFETY: a valid out pointer and destructor.
    if unsafe { libc::pthread_key_create(&mut key, Some(adopted_thread_ends)) } == 0 {
        EXIT_KEY.store(key as usize + 1, Ordering::Release);
    }
}

fn remember_for_exit(teb: usize) {
    let key = EXIT_KEY.load(Ordering::Acquire);
    if key != 0 && teb != 0 {
        // SAFETY: a key we created; glibc writes the first block's slot.
        unsafe { libc::pthread_setspecific((key - 1) as libc::pthread_key_t, teb as *const libc::c_void) };
    }
}

/// `teb` is released by its thread's own end ([`release`]): the exit key
/// must not hand it to [`adopted_thread_ends`] afterwards.
fn forget_for_exit(teb: usize) {
    let key = EXIT_KEY.load(Ordering::Acquire);
    if key != 0 {
        let key = (key - 1) as libc::pthread_key_t;
        // SAFETY: a key we created, read and cleared on its own thread.
        unsafe {
            if libc::pthread_getspecific(key) as usize == teb {
                libc::pthread_setspecific(key, std::ptr::null());
            }
        }
    }
}

/// Whether the calling thread's GS base is a TEB of its own. Async-signal-safe.
pub(crate) fn gs_is_own_teb() -> bool {
    let base = sys::gs_base();
    if base == 0 {
        return false;
    }
    // SAFETY: TEB blocks are never unmapped; any other base was set by
    // someone else, and we only read it if it looks like ours.
    base == CURRENT.with(Cell::get) && unsafe { *word(base, MAGIC) } == TEB_MAGIC
}

/// From the signal handler: the faulting thread reads `gs:` while its GS
/// base is not a TEB of its own (0, or a base inherited from its creator).
/// A thread that has a TEB gets its GS base back on it (something zeroed or
/// replaced it: never a second TEB, see the module's notes); a thread that
/// has none gets one.
pub(crate) fn adopt_in_signal() -> bool {
    let own = CURRENT.with(Cell::get);
    // SAFETY: what this thread's `CURRENT` holds is a TEB block.
    if own != 0 && unsafe { is_own(own) } {
        sys::set_gs_base(own);
        return true;
    }
    let (low, high) = sys::stack_bounds();
    let teb = install(low, high);
    remember_for_exit(teb);
    teb != 0
}

/// The calling thread's stack bounds as its TEB has them: (low, high).
pub fn stack_limits() -> (usize, usize) {
    match current_if_any() {
        // SAFETY: this thread's TEB.
        Some(teb) => unsafe { (*word(teb, DEALLOCATION_STACK), *word(teb, STACK_BASE)) },
        None => sys::stack_bounds(),
    }
}

/// Gives an image's static TLS an index, and a block to every live thread
/// (Windows has done so for DLLs loaded late since Vista); threads started
/// later get theirs at their start. `None` when all 64 are taken.
pub fn register_tls(template: Template) -> Option<u32> {
    let held = LIVE.lock();
    let all = templates(&held);
    let index = all.iter().position(Option::is_none)?;
    all[index] = Some(template);
    let mut teb = HEAD.load(Ordering::Relaxed);
    while teb != 0 {
        // SAFETY: a live TEB, under `LIVE`.
        unsafe {
            *word(teb, MODULE_TLS + index * 8) = alloc_block(&template);
            teb = *word(teb, NEXT);
        }
    }
    Some(index as u32)
}

/// The index is free again (the image is unmapped): every thread's block for
/// it goes.
pub fn unregister_tls(index: u32) {
    let index = index as usize;
    if index >= MAX_TLS_MODULES {
        return;
    }
    let held = LIVE.lock();
    let Some(t) = templates(&held)[index].take() else { return };
    let mut teb = HEAD.load(Ordering::Relaxed);
    while teb != 0 {
        // SAFETY: a live TEB, under `LIVE`.
        unsafe {
            let slot = word(teb, MODULE_TLS + index * 8);
            free_block(&t, *slot);
            *slot = 0;
            teb = *word(teb, NEXT);
        }
    }
}

/// The calling thread's block of the image with TLS index `index`.
pub fn tls_block(index: u32) -> usize {
    let teb = current();
    // SAFETY: inside this thread's TEB.
    unsafe { *word(teb, MODULE_TLS + (index as usize % MAX_TLS_MODULES) * 8) }
}

const PEB_SIZE: usize = 0x1000;
const PEB_IMAGE_BASE: usize = 0x10;
const PEB_LDR: usize = 0x18;
const PEB_PARAMETERS: usize = 0x20;
const PEB_PROCESS_HEAP: usize = 0x30;
const PEB_PROCESSORS: usize = 0xB8;
const PEB_OS_MAJOR: usize = 0x118;
const PEB_OS_MINOR: usize = 0x11C;
const PEB_OS_BUILD: usize = 0x120;
const PEB_OS_PLATFORM: usize = 0x124;
/// Ours, in the PEB's page: an empty loader list and process parameters.
const LDR_AT: usize = 0x400;
const PARAMETERS_AT: usize = 0x800;

static PEB_BLOCK: AtomicUsize = AtomicUsize::new(0);

/// The process's PEB: one block for every thread. Its loader lists are empty
/// (code that walks them finds no module) and its parameters zero.
pub fn peb() -> usize {
    let p = PEB_BLOCK.load(Ordering::Acquire);
    if p != 0 {
        return p;
    }
    let fresh = sys::map(PEB_SIZE) as usize;
    // SAFETY: a fresh zeroed page.
    unsafe {
        *word(fresh, PEB_LDR) = fresh + LDR_AT;
        *word(fresh, PEB_PARAMETERS) = fresh + PARAMETERS_AT;
        // PEB_LDR_DATA: Length, Initialized, then three empty LIST_ENTRY heads.
        *((fresh + LDR_AT) as *mut u32) = 0x58;
        *((fresh + LDR_AT + 4) as *mut u8) = 1;
        for head in [0x10, 0x20, 0x30] {
            let at = fresh + LDR_AT + head;
            *word(at, 0) = at;
            *word(at, 8) = at;
        }
        // RTL_USER_PROCESS_PARAMETERS: MaximumLength, Length.
        *((fresh + PARAMETERS_AT) as *mut u32) = 0x400;
        *((fresh + PARAMETERS_AT + 4) as *mut u32) = 0x400;
        *((fresh + PEB_PROCESSORS) as *mut u32) = sys::cpu_count() as u32;
        *((fresh + PEB_OS_MAJOR) as *mut u32) = 10;
        *((fresh + PEB_OS_MINOR) as *mut u32) = 0;
        *((fresh + PEB_OS_BUILD) as *mut u16) = 19041;
        *((fresh + PEB_OS_PLATFORM) as *mut u32) = 2;
    }
    match PEB_BLOCK.compare_exchange(0, fresh, Ordering::AcqRel, Ordering::Acquire) {
        Ok(_) => fresh,
        Err(winner) => {
            // SAFETY: ours, never shared.
            unsafe { sys::unmap(fresh as *mut u8, PEB_SIZE) };
            winner
        }
    }
}

/// `PEB.ImageBaseAddress`: the title's executable.
pub fn set_image_base(base: usize) {
    // SAFETY: inside the PEB.
    unsafe { *word(peb(), PEB_IMAGE_BASE) = base };
}

/// `PEB.ProcessHeap`, for the crate that implements the heap.
pub fn set_process_heap(heap: usize) {
    // SAFETY: inside the PEB.
    unsafe { *word(peb(), PEB_PROCESS_HEAP) = heap };
}

/// The executable's own static TLS block on this thread, the ELF `PT_TLS`
/// segment (Rust's std keeps its per-thread state there): what MSVC's
/// `_tls_used` directory describes on Windows, which `sunset-loader`'s
/// thread notices save and put back around title code.
pub fn executable_tls_block() -> Option<(*mut u8, usize)> {
    struct Found(Option<(*mut u8, usize)>);
    unsafe extern "C" fn first(info: *mut libc::dl_phdr_info, _: usize, data: *mut libc::c_void) -> i32 {
        // SAFETY: the dynamic linker's record of the first object, which is
        // the executable, and our out pointer.
        unsafe {
            let info = &*info;
            let found = &mut *(data as *mut Found);
            for i in 0..info.dlpi_phnum as usize {
                let ph = &*info.dlpi_phdr.add(i);
                if ph.p_type == libc::PT_TLS && !info.dlpi_tls_data.is_null() {
                    found.0 = Some((info.dlpi_tls_data.cast(), ph.p_memsz as usize));
                }
            }
        }
        1 // the executable only
    }
    let mut found = Found(None);
    // SAFETY: a callback that only reads its record.
    unsafe { libc::dl_iterate_phdr(Some(first), (&mut found as *mut Found).cast()) };
    found.0
}

/// The last error, in sunset-linux-core (what Sunset's `GetLastError` reads) and in
/// the TEB (what title code reading `gs:[0x68]` sees).
pub fn set_last_error(code: u32) {
    sunset_linux_core::set_last_error(code);
    if let Some(teb) = current_if_any() {
        // SAFETY: this thread's TEB.
        unsafe { *((teb + LAST_ERROR) as *mut u32) = code };
    }
}

extern "system" fn get_last_error() -> u32 {
    sunset_linux_core::last_error()
}

extern "system" fn set_last_error_api(code: u32) {
    set_last_error(code)
}

// `TlsAlloc` slots: 64 in the TEB, 1024 more behind `TlsExpansionSlots`.

static TLS_USED: Mutex<[u64; (TLS_MINIMUM_AVAILABLE + TLS_EXPANSION_SLOTS) / 64]> =
    Mutex::new([0; (TLS_MINIMUM_AVAILABLE + TLS_EXPANSION_SLOTS) / 64]);

#[unsafe(no_mangle)]
pub extern "system" fn TlsAlloc() -> u32 {
    let mut used = TLS_USED.lock().unwrap_or_else(|e| e.into_inner());
    for (w, bits) in used.iter_mut().enumerate() {
        if *bits != u64::MAX {
            let bit = bits.trailing_ones() as usize;
            *bits |= 1 << bit;
            return (w * 64 + bit) as u32;
        }
    }
    set_last_error(sunset_linux_core::error::NOT_ENOUGH_MEMORY);
    TLS_OUT_OF_INDEXES
}

/// The slot of index `i` in `teb`, or null for an expansion slot not yet
/// allocated (`grow`: allocate it).
fn tls_slot(teb: usize, i: usize, grow: bool) -> *mut usize {
    if i < TLS_MINIMUM_AVAILABLE {
        return word(teb, TLS_SLOTS + i * 8);
    }
    // SAFETY: this thread's TEB.
    let mut expansion = unsafe { *word(teb, TLS_EXPANSION) };
    if expansion == 0 {
        if !grow {
            return std::ptr::null_mut();
        }
        expansion = sys::map(TLS_EXPANSION_SLOTS * 8) as usize;
        if expansion == 0 {
            return std::ptr::null_mut();
        }
        // SAFETY: as above.
        unsafe { *word(teb, TLS_EXPANSION) = expansion };
    }
    (expansion + (i - TLS_MINIMUM_AVAILABLE) * 8) as *mut usize
}

#[unsafe(no_mangle)]
pub extern "system" fn TlsFree(index: u32) -> i32 {
    let i = index as usize;
    {
        let mut used = TLS_USED.lock().unwrap_or_else(|e| e.into_inner());
        if i >= TLS_MINIMUM_AVAILABLE + TLS_EXPANSION_SLOTS || used[i / 64] & 1 << (i % 64) == 0 {
            set_last_error(sunset_linux_core::error::INVALID_PARAMETER);
            return 0;
        }
        used[i / 64] &= !(1 << (i % 64));
    }
    // A slot handed out again reads 0 on every thread, as on Windows.
    each_live(|teb, _| {
        let slot = tls_slot(teb, i, false);
        if !slot.is_null() {
            // SAFETY: a slot of a live TEB, under `LIVE`.
            unsafe { *slot = 0 };
        }
    });
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn TlsGetValue(index: u32) -> usize {
    let i = index as usize;
    if i >= TLS_MINIMUM_AVAILABLE + TLS_EXPANSION_SLOTS {
        set_last_error(sunset_linux_core::error::INVALID_PARAMETER);
        return 0;
    }
    let slot = tls_slot(current(), i, false);
    // Windows clears the last error on success: callers test it on a 0.
    set_last_error(0);
    if slot.is_null() {
        0
    } else {
        // SAFETY: a slot of this thread's TEB.
        unsafe { *slot }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn TlsSetValue(index: u32, value: usize) -> i32 {
    let i = index as usize;
    if i >= TLS_MINIMUM_AVAILABLE + TLS_EXPANSION_SLOTS {
        set_last_error(sunset_linux_core::error::INVALID_PARAMETER);
        return 0;
    }
    let slot = tls_slot(current(), i, true);
    if slot.is_null() {
        set_last_error(sunset_linux_core::error::NOT_ENOUGH_MEMORY);
        return 0;
    }
    // SAFETY: a slot of this thread's TEB.
    unsafe { *slot = value };
    1
}

// Fiber-local storage: one fiber per thread here, so per-thread values with
// a destructor callback (`PFLS_CALLBACK_FUNCTION`, the title's: win64).

struct FlsTable {
    used: Vec<bool>,
    callbacks: Vec<usize>,
}

static FLS: Mutex<FlsTable> = Mutex::new(FlsTable { used: Vec::new(), callbacks: Vec::new() });

fn fls_values(teb: usize, grow: bool) -> *mut usize {
    // SAFETY: a TEB.
    let mut values = unsafe { *word(teb, FLS_DATA) };
    if values == 0 && grow {
        values = sys::map((FLS_SLOTS * 8).next_multiple_of(sys::PAGE)) as usize;
        // SAFETY: as above.
        unsafe { *word(teb, FLS_DATA) = values };
    }
    values as *mut usize
}

type FlsCallback = unsafe extern "win64" fn(usize);

pub extern "system" fn FlsAlloc(callback: usize) -> u32 {
    let mut fls = FLS.lock().unwrap_or_else(|e| e.into_inner());
    if fls.used.is_empty() {
        fls.used = vec![false; FLS_SLOTS];
        fls.callbacks = vec![0; FLS_SLOTS];
    }
    match fls.used.iter().position(|u| !u) {
        Some(i) => {
            fls.used[i] = true;
            fls.callbacks[i] = callback;
            i as u32
        }
        None => {
            set_last_error(sunset_linux_core::error::NOT_ENOUGH_MEMORY);
            u32::MAX
        }
    }
}

pub extern "system" fn FlsFree(index: u32) -> i32 {
    let i = index as usize;
    let callback = {
        let mut fls = FLS.lock().unwrap_or_else(|e| e.into_inner());
        if i >= fls.used.len() || !fls.used[i] {
            set_last_error(sunset_linux_core::error::INVALID_PARAMETER);
            return 0;
        }
        fls.used[i] = false;
        std::mem::take(&mut fls.callbacks[i])
    };
    let mut pending = Vec::new();
    each_live(|teb, _| {
        let values = fls_values(teb, false);
        if !values.is_null() {
            // SAFETY: a live TEB's values, under `LIVE`.
            unsafe {
                let value = std::mem::take(&mut *values.add(i));
                if value != 0 {
                    pending.push(value);
                }
            }
        }
    });
    if callback != 0 {
        for value in pending {
            // SAFETY: the title's callback for its own value.
            unsafe { std::mem::transmute::<usize, FlsCallback>(callback)(value) };
        }
    }
    1
}

pub extern "system" fn FlsGetValue(index: u32) -> usize {
    let i = index as usize;
    if i >= FLS_SLOTS {
        set_last_error(sunset_linux_core::error::INVALID_PARAMETER);
        return 0;
    }
    let values = fls_values(current(), false);
    set_last_error(0);
    if values.is_null() {
        0
    } else {
        // SAFETY: this thread's values.
        unsafe { *values.add(i) }
    }
}

pub extern "system" fn FlsGetValue2(index: u32) -> usize {
    let values = fls_values(current(), false);
    if values.is_null() || index as usize >= FLS_SLOTS {
        0
    } else {
        // SAFETY: this thread's values.
        unsafe { *values.add(index as usize) }
    }
}

pub extern "system" fn FlsSetValue(index: u32, value: usize) -> i32 {
    let i = index as usize;
    if i >= FLS_SLOTS {
        set_last_error(sunset_linux_core::error::INVALID_PARAMETER);
        return 0;
    }
    let values = fls_values(current(), true);
    if values.is_null() {
        set_last_error(sunset_linux_core::error::NOT_ENOUGH_MEMORY);
        return 0;
    }
    // SAFETY: this thread's values.
    unsafe { *values.add(i) = value };
    1
}

/// A thread ends: its fiber-local values go to their callbacks, as Windows
/// does before `DLL_THREAD_DETACH`.
pub(crate) fn fls_thread_ends() {
    let Some(teb) = current_if_any() else { return };
    let values = fls_values(teb, false);
    if values.is_null() {
        return;
    }
    let callbacks = FLS.lock().unwrap_or_else(|e| e.into_inner()).callbacks.clone();
    for (i, &callback) in callbacks.iter().enumerate() {
        // SAFETY: this thread's values.
        let value = unsafe { std::mem::take(&mut *values.add(i)) };
        if value != 0 && callback != 0 {
            // SAFETY: the title's callback for its own value.
            unsafe { std::mem::transmute::<usize, FlsCallback>(callback)(value) };
        }
    }
}

/// `IsThreadAFiber`: never (no fibers here).
extern "system" fn is_thread_a_fiber() -> i32 {
    0
}

/// `NtCurrentTeb`'s export form.
extern "system" fn nt_current_teb() -> usize {
    current()
}

pub(crate) fn exports() -> Vec<Export> {
    vec![
        (NT, "RtlGetLastWin32Error", win64!(get_last_error; fn() -> u32)),
        (NT, "RtlSetLastWin32Error", win64!(set_last_error_api; fn(code: u32))),
        (CORE, "TlsAlloc", win64!(TlsAlloc; fn() -> u32)),
        (CORE, "TlsFree", win64!(TlsFree; fn(i: u32) -> i32)),
        (CORE, "TlsGetValue", win64!(TlsGetValue; fn(i: u32) -> usize)),
        (CORE, "TlsGetValue2", win64!(TlsGetValue; fn(i: u32) -> usize)),
        (CORE, "TlsSetValue", win64!(TlsSetValue; fn(i: u32, v: usize) -> i32)),
        (CORE, "FlsAlloc", win64!(FlsAlloc; fn(c: usize) -> u32)),
        (CORE, "FlsFree", win64!(FlsFree; fn(i: u32) -> i32)),
        (CORE, "FlsGetValue", win64!(FlsGetValue; fn(i: u32) -> usize)),
        (CORE, "FlsGetValue2", win64!(FlsGetValue2; fn(i: u32) -> usize)),
        (CORE, "FlsSetValue", win64!(FlsSetValue; fn(i: u32, v: usize) -> i32)),
        (CORE, "IsThreadAFiber", win64!(is_thread_a_fiber; fn() -> i32)),
        (NT, "NtCurrentTeb", win64!(nt_current_teb; fn() -> usize)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gs(offset: usize) -> usize {
        let v: usize;
        // SAFETY: reads a word of this thread's TEB.
        unsafe { std::arch::asm!("mov {}, gs:[{}]", out(reg) v, in(reg) offset, options(nostack, readonly)) };
        v
    }

    #[test]
    fn title_code_finds_its_teb_at_gs() {
        std::thread::spawn(|| {
            let teb = current();
            assert_eq!(gs(SELF), teb);
            assert_eq!(gs(THREAD_ID), sys::gettid() as usize);
            assert_eq!(gs(PEB), peb());
            let (low, high) = (gs(STACK_LIMIT), gs(STACK_BASE));
            let here = &teb as *const usize as usize;
            assert!(low < here && here < high, "{low:#x} {here:#x} {high:#x}");
        })
        .join()
        .unwrap();
    }

    #[test]
    fn static_tls_reaches_live_and_new_threads() {
        let init = [7u8, 8, 9, 10];
        let template = Template { start: init.as_ptr() as usize, end: init.as_ptr() as usize + 4, zero_fill: 4 };
        let here = current();
        let index = register_tls(template).unwrap();
        let block = tls_block(index);
        // SAFETY: the block holds the template's 8 bytes.
        assert_eq!(unsafe { std::slice::from_raw_parts(block as *const u8, 8) }, [7, 8, 9, 10, 0, 0, 0, 0]);
        // The array title code reads through gs:[0x58].
        assert_eq!(gs(TLS_POINTER), here + MODULE_TLS);
        std::thread::spawn(move || {
            current();
            let theirs = tls_block(index);
            assert_ne!(theirs, block, "each thread has its own copy");
            // SAFETY: as above.
            assert_eq!(unsafe { *(theirs as *const u8) }, 7);
        })
        .join()
        .unwrap();
        unregister_tls(index);
        assert_eq!(tls_block(index), 0);
    }

    #[test]
    fn tls_slots_are_per_thread_and_cleared_when_freed() {
        let a = TlsAlloc();
        let far: Vec<u32> = (0..70).map(|_| TlsAlloc()).collect();
        let b = *far.last().unwrap();
        assert!(b as usize >= TLS_MINIMUM_AVAILABLE, "an expansion slot: {b}");
        assert_eq!(TlsSetValue(a, 11), 1);
        assert_eq!(TlsSetValue(b, 22), 1);
        assert_eq!((TlsGetValue(a), TlsGetValue(b)), (11, 22));
        std::thread::spawn(move || assert_eq!((TlsGetValue(a), TlsGetValue(b)), (0, 0))).join().unwrap();
        assert_eq!(TlsFree(a), 1);
        assert_eq!(TlsFree(a), 0, "freed twice");
        for i in far {
            TlsFree(i);
        }
        let again = TlsAlloc();
        assert_eq!(TlsGetValue(again), 0, "a slot handed out again reads 0");
        TlsFree(again);
    }

    #[test]
    fn fls_values_go_to_their_callback() {
        use std::sync::atomic::AtomicUsize;
        static SEEN: AtomicUsize = AtomicUsize::new(0);
        extern "win64" fn callback(value: usize) {
            SEEN.fetch_add(value, Ordering::SeqCst);
        }
        let i = FlsAlloc(callback as *const () as usize);
        assert_eq!(FlsSetValue(i, 5), 1);
        assert_eq!(FlsGetValue(i), 5);
        assert_eq!(FlsFree(i), 1);
        assert_eq!(SEEN.load(Ordering::SeqCst), 5);
    }

    #[test]
    fn the_executable_has_a_static_tls_block_on_each_thread() {
        let (a, len) = executable_tls_block().unwrap();
        assert!(len > 0);
        let b = std::thread::spawn(|| executable_tls_block().unwrap().0 as usize).join().unwrap();
        assert_ne!(a as usize, b);
    }

    /// The live list holds each TEB once, the calling thread's among them,
    /// and the free list each free block once. A block released twice breaks
    /// it for good: the live list is cut there (older TEBs are no longer on
    /// it) and the block is free while a thread starts on it.
    fn lists_are_sound() -> bool {
        let mine = current();
        let mut seen = Vec::with_capacity(8192);
        let _held = LIVE.lock();
        let mut found = false;
        for (head, live) in [(HEAD.load(Ordering::Relaxed), true), (FREE.load(Ordering::Relaxed), false)] {
            let mut teb = head;
            while teb != 0 {
                // SAFETY: TEB blocks linked through `NEXT`, under `LIVE`.
                let magic = unsafe { *word(teb, MAGIC) } == TEB_MAGIC;
                if seen.len() == seen.capacity() || seen.contains(&teb) || magic != live {
                    return false;
                }
                seen.push(teb);
                found |= live && teb == mine;
                // SAFETY: as above.
                teb = unsafe { *word(teb, NEXT) };
            }
        }
        found
    }

    /// Threads alive together each read their own TEB at `gs:`: what a block
    /// on the free list twice breaks (two threads then start on it).
    fn threads_alive_together_have_their_own_tebs() {
        let gate = std::sync::Arc::new(std::sync::Barrier::new(4));
        let all: Vec<_> = (0..4)
            .map(|_| {
                let gate = gate.clone();
                std::thread::spawn(move || {
                    let teb = current();
                    gate.wait();
                    (teb, gs(SELF), gs(THREAD_ID), sys::gettid() as usize)
                })
            })
            .collect();
        let all: Vec<_> = all.into_iter().map(|t| t.join().unwrap()).collect();
        for (i, a) in all.iter().enumerate() {
            assert_eq!((a.1, a.2), (a.0, a.3), "its own TEB at gs:");
            assert!(all[i + 1..].iter().all(|b| b.0 != a.0), "one TEB for two threads: {all:x?}");
        }
    }

    /// What sunset-linux-host's audio threads did (the module's notes): a
    /// thread that has a TEB zeroes its GS base. Its next `gs:` read is on
    /// the same TEB (not a second one), and its end gives it back once.
    #[test]
    fn a_lost_gs_base_goes_back_to_the_threads_own_teb() {
        crate::init();
        std::thread::spawn(|| {
            let teb = current();
            sys::set_gs_base(0);
            // The read faults; the signal handler puts the base back.
            assert_eq!(gs(SELF), teb);
            assert_eq!((current(), sys::gs_base()), (teb, teb));
        })
        .join()
        .unwrap();
        assert!(lists_are_sound(), "the thread's end left the TEB lists broken");
        threads_alive_together_have_their_own_tebs();
    }

    /// A TEB the exit key remembers (a thread that got it late), given back
    /// by the thread's own end, is not given back again by the key.
    #[test]
    fn a_teb_is_given_back_once() {
        crate::init();
        std::thread::spawn(|| {
            release();
            let teb = current();
            assert_eq!(gs(SELF), teb);
        })
        .join()
        .unwrap();
        assert!(lists_are_sound(), "the thread's end left the TEB lists broken");
        threads_alive_together_have_their_own_tebs();
    }
}
