//! Heaps: `GetProcessHeap`, `HeapCreate`, `HeapAlloc`… and `LocalFree`.
//!
//! The process heap is libc's `malloc`, block for block: memory other code
//! allocates with `malloc` (the other lots, the title's CRT as the host lot
//! serves it) may come back through `HeapFree(GetProcessHeap())` or
//! `LocalFree`, as on Windows where the CRT allocates from the process heap
//! (`windows-strings` frees its `HSTRING`s so). `HeapSize` there says the
//! block's usable size, which may exceed what was asked.
//!
//! A heap of `HeapCreate` keeps its blocks, each behind a 32-byte header in
//! a list, so that `HeapDestroy` frees them all, `HeapSize` is exact and
//! `HeapWalk` names them. `HeapLock` holds a heap's own lock, which its
//! allocations take too (re-entrant, as Windows'). shortcut: the process
//! heap's lock excludes nobody (`malloc` takes its own), and `HeapWalk`
//! names none of its blocks, honestly: no list of them is kept.

use std::cell::{Cell, UnsafeCell};
use std::ffi::c_void;
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};

use windows_sys::Win32::System::Memory::{HEAP_SUMMARY, PROCESS_HEAP_ENTRY};

use crate::sys::PAGE;
use crate::win::*;

const HEAP_ZERO_MEMORY: u32 = 0x8;
const HEAP_REALLOC_IN_PLACE_ONLY: u32 = 0x10;
const HEAP_CREATE_ENABLE_EXECUTE: u32 = 0x4_0000;
const PROCESS_HEAP_ENTRY_BUSY: u16 = 0x4;
const MAGIC: u64 = 0x5048_5855_4e52_4144;

/// A block's header, just below the address handed out (16-byte aligned).
#[repr(C)]
struct Block {
    prev: *mut Block,
    next: *mut Block,
    size: usize,
    heap: *const Heap,
}

const HEADER: usize = size_of::<Block>();
const _: () = assert!(HEADER.is_multiple_of(16));

/// A lock its owner may take again, held across calls (`HeapLock`).
struct Reentrant {
    state: Mutex<(u64, u32)>,
    free: Condvar,
}

fn thread_id() -> u64 {
    thread_local! {
        static ID: Cell<u64> = const { Cell::new(0) };
    }
    static NEXT: AtomicU64 = AtomicU64::new(1);
    ID.with(|id| {
        if id.get() == 0 {
            id.set(NEXT.fetch_add(1, Ordering::Relaxed));
        }
        id.get()
    })
}

impl Reentrant {
    const fn new() -> Reentrant {
        Reentrant { state: Mutex::new((0, 0)), free: Condvar::new() }
    }

    fn lock(&self) {
        let me = thread_id();
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        while s.0 != 0 && s.0 != me {
            s = self.free.wait(s).unwrap_or_else(|e| e.into_inner());
        }
        *s = (me, s.1 + 1);
    }

    fn unlock(&self) -> bool {
        let me = thread_id();
        let mut s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if s.0 != me || s.1 == 0 {
            return false;
        }
        s.1 -= 1;
        if s.1 == 0 {
            s.0 = 0;
            self.free.notify_one();
        }
        true
    }
}

struct Blocks {
    head: *mut Block,
    count: usize,
    bytes: usize,
}

pub(crate) struct Heap {
    magic: u64,
    exec: bool,
    /// The most it holds (0: grows).
    most: usize,
    lock: Reentrant,
    /// Under `lock`.
    blocks: UnsafeCell<Blocks>,
}

// SAFETY: `blocks` is only touched with `lock` held.
unsafe impl Sync for Heap {}
// SAFETY: as above.
unsafe impl Send for Heap {}

static PROCESS: Heap = Heap {
    magic: MAGIC,
    exec: false,
    most: 0,
    lock: Reentrant::new(),
    blocks: UnsafeCell::new(Blocks { head: null_mut(), count: 0, bytes: 0 }),
};

/// The heaps `HeapCreate` made, by address.
static HEAPS: Mutex<Vec<usize>> = Mutex::new(Vec::new());

pub(crate) fn process() -> usize {
    &raw const PROCESS as usize
}

/// The heap behind a handle; `None` for one that is not a live heap.
fn heap(h: usize) -> Option<&'static Heap> {
    if h == process() {
        return Some(&PROCESS);
    }
    let live = HEAPS.lock().unwrap_or_else(|e| e.into_inner()).contains(&h);
    // SAFETY: a heap made by `create` and not destroyed.
    live.then(|| unsafe { &*(h as *const Heap) }).filter(|heap| heap.magic == MAGIC)
}

impl Heap {
    fn is_process(&self) -> bool {
        std::ptr::eq(self, &PROCESS)
    }

    /// A block of `size` bytes. Lock held.
    unsafe fn block(&self, size: usize, zero: bool) -> *mut c_void {
        // SAFETY: the lock is held (caller).
        let blocks = unsafe { &mut *self.blocks.get() };
        if self.most != 0 && blocks.bytes.saturating_add(size) > self.most {
            return null_mut();
        }
        let Some(total) = size.checked_add(HEADER) else { return null_mut() };
        let raw: *mut Block = if self.exec {
            // SAFETY: a new private mapping (zero-filled), freed by `unblock`.
            let p = unsafe {
                libc::mmap(
                    null_mut(),
                    total.next_multiple_of(PAGE),
                    libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
                    libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                    -1,
                    0,
                )
            };
            if p == libc::MAP_FAILED { null_mut() } else { p.cast() }
        } else if zero {
            // SAFETY: plain allocation.
            unsafe { libc::calloc(1, total) }.cast()
        } else {
            // SAFETY: plain allocation.
            unsafe { libc::malloc(total) }.cast()
        };
        if raw.is_null() {
            return null_mut();
        }
        // SAFETY: `raw` holds a header and `size` bytes.
        unsafe {
            raw.write(Block { prev: null_mut(), next: blocks.head, size, heap: self });
            if !blocks.head.is_null() {
                (*blocks.head).prev = raw;
            }
        }
        blocks.head = raw;
        blocks.count += 1;
        blocks.bytes += size;
        // SAFETY: just past the header.
        unsafe { raw.add(1).cast() }
    }

    /// The header of a block of this heap, or `None`.
    unsafe fn header(&self, p: *const c_void) -> Option<*mut Block> {
        // SAFETY: a block handed out by `block` has its header below it; a
        // pointer of another heap shows another owner (the caller's word).
        let b = unsafe { p.cast::<Block>().cast_mut().sub(1) };
        // SAFETY: as above.
        std::ptr::eq(unsafe { (*b).heap }, self).then_some(b)
    }

    /// Unlinks and frees a block. Lock held.
    unsafe fn unblock(&self, b: *mut Block) {
        // SAFETY: the lock is held (caller), and `b` is a block of this heap.
        unsafe {
            let blocks = &mut *self.blocks.get();
            let Block { prev, next, size, .. } = b.read();
            if prev.is_null() { blocks.head = next } else { (*prev).next = next }
            if !next.is_null() {
                (*next).prev = prev;
            }
            blocks.count -= 1;
            blocks.bytes -= size;
            if self.exec {
                libc::munmap(b.cast(), (size + HEADER).next_multiple_of(PAGE));
            } else {
                libc::free(b.cast());
            }
        }
    }
}

pub(crate) fn alloc(h: usize, flags: u32, size: usize) -> Win<*mut c_void> {
    let heap = heap(h).ok_or(ERROR_INVALID_HANDLE)?;
    let zero = flags & HEAP_ZERO_MEMORY != 0;
    let p = if heap.is_process() {
        // SAFETY: plain allocation.
        unsafe { if zero { libc::calloc(1, size.max(1)) } else { libc::malloc(size.max(1)) } }
    } else {
        heap.lock.lock();
        // SAFETY: the lock is held.
        let p = unsafe { heap.block(size, zero) };
        heap.lock.unlock();
        p
    };
    if p.is_null() { Err(ERROR_NOT_ENOUGH_MEMORY) } else { Ok(p) }
}

pub(crate) fn free(h: usize, p: *const c_void) -> Win<()> {
    let heap = heap(h).ok_or(ERROR_INVALID_HANDLE)?;
    if p.is_null() {
        return Ok(());
    }
    if heap.is_process() {
        // SAFETY: a block of the process heap: `malloc`'s.
        unsafe { libc::free(p.cast_mut()) };
        return Ok(());
    }
    heap.lock.lock();
    // SAFETY: the lock is held; `p` is the caller's block.
    let r = match unsafe { heap.header(p) } {
        Some(b) => {
            // SAFETY: a block of this heap, lock held.
            unsafe { heap.unblock(b) };
            Ok(())
        }
        None => Err(ERROR_INVALID_PARAMETER),
    };
    heap.lock.unlock();
    r
}

pub(crate) fn realloc(h: usize, flags: u32, p: *const c_void, size: usize) -> Win<*mut c_void> {
    let heap = heap(h).ok_or(ERROR_INVALID_HANDLE)?;
    if p.is_null() {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let zero = flags & HEAP_ZERO_MEMORY != 0;
    let in_place = flags & HEAP_REALLOC_IN_PLACE_ONLY != 0;
    if heap.is_process() {
        // SAFETY: a block of `malloc`.
        let had = unsafe { libc::malloc_usable_size(p.cast_mut()) };
        if in_place {
            return if size <= had { Ok(p.cast_mut()) } else { Err(ERROR_NOT_ENOUGH_MEMORY) };
        }
        // SAFETY: as above.
        let q = unsafe { libc::realloc(p.cast_mut(), size.max(1)) };
        if q.is_null() {
            return Err(ERROR_NOT_ENOUGH_MEMORY);
        }
        if zero && size > had {
            // SAFETY: the grown part of the new block.
            unsafe { q.cast::<u8>().add(had).write_bytes(0, size - had) };
        }
        return Ok(q);
    }
    heap.lock.lock();
    // SAFETY: lock held; `p` is the caller's block.
    let r = unsafe {
        match heap.header(p) {
            None => Err(ERROR_INVALID_PARAMETER),
            Some(b) => {
                let old = (*b).size;
                if size <= old || in_place {
                    if size <= old {
                        let blocks = &mut *heap.blocks.get();
                        blocks.bytes = blocks.bytes - old + size;
                        (*b).size = size;
                        Ok(p.cast_mut())
                    } else {
                        Err(ERROR_NOT_ENOUGH_MEMORY)
                    }
                } else {
                    let q = heap.block(size, false);
                    if q.is_null() {
                        Err(ERROR_NOT_ENOUGH_MEMORY)
                    } else {
                        std::ptr::copy_nonoverlapping(p.cast::<u8>(), q.cast::<u8>(), old);
                        if zero {
                            q.cast::<u8>().add(old).write_bytes(0, size - old);
                        }
                        heap.unblock(b);
                        Ok(q)
                    }
                }
            }
        }
    };
    heap.lock.unlock();
    r
}

pub(crate) fn size(h: usize, p: *const c_void) -> Win<usize> {
    let heap = heap(h).ok_or(ERROR_INVALID_HANDLE)?;
    if p.is_null() {
        return Err(ERROR_INVALID_PARAMETER);
    }
    if heap.is_process() {
        // SAFETY: a block of `malloc`.
        return Ok(unsafe { libc::malloc_usable_size(p.cast_mut()) });
    }
    heap.lock.lock();
    // SAFETY: lock held; `p` is the caller's block.
    let r = unsafe { heap.header(p).map(|b| (*b).size).ok_or(ERROR_INVALID_PARAMETER) };
    heap.lock.unlock();
    r
}

pub(crate) fn create(flags: u32, _initial: usize, most: usize) -> usize {
    let heap = Box::new(Heap {
        magic: MAGIC,
        exec: flags & HEAP_CREATE_ENABLE_EXECUTE != 0,
        most,
        lock: Reentrant::new(),
        blocks: UnsafeCell::new(Blocks { head: null_mut(), count: 0, bytes: 0 }),
    });
    let at = Box::into_raw(heap) as usize;
    HEAPS.lock().unwrap_or_else(|e| e.into_inner()).push(at);
    at
}

pub(crate) fn destroy(h: usize) -> Win<()> {
    if h == process() {
        return Err(ERROR_INVALID_PARAMETER);
    }
    let heap = heap(h).ok_or(ERROR_INVALID_HANDLE)?;
    HEAPS.lock().unwrap_or_else(|e| e.into_inner()).retain(|&x| x != h);
    heap.lock.lock();
    // SAFETY: lock held; every block is this heap's.
    unsafe {
        while !(*heap.blocks.get()).head.is_null() {
            heap.unblock((*heap.blocks.get()).head);
        }
    }
    heap.lock.unlock();
    // SAFETY: made by `create`, no longer listed: nobody finds it again.
    drop(unsafe { Box::from_raw(h as *mut Heap) });
    Ok(())
}

pub(crate) fn lock(h: usize) -> Win<()> {
    heap(h).ok_or(ERROR_INVALID_HANDLE)?.lock.lock();
    Ok(())
}

pub(crate) fn unlock(h: usize) -> Win<()> {
    if heap(h).ok_or(ERROR_INVALID_HANDLE)?.lock.unlock() { Ok(()) } else { Err(ERROR_NOT_LOCKED) }
}

/// `HeapWalk`: the block after the one `entry` names (the first for a null
/// `lpData`).
pub(crate) fn walk(h: usize, entry: &mut PROCESS_HEAP_ENTRY) -> Win<()> {
    let heap = heap(h).ok_or(ERROR_INVALID_HANDLE)?;
    if heap.is_process() {
        return Err(ERROR_NO_MORE_ITEMS);
    }
    heap.lock.lock();
    // SAFETY: lock held; a non-null `lpData` is a block this walk named.
    let next = unsafe {
        if entry.lpData.is_null() {
            Some((*heap.blocks.get()).head)
        } else {
            heap.header(entry.lpData).map(|b| (*b).next)
        }
    };
    let r = match next {
        None => Err(ERROR_INVALID_PARAMETER),
        Some(b) if b.is_null() => Err(ERROR_NO_MORE_ITEMS),
        Some(b) => {
            // SAFETY: a block of this heap, lock held.
            unsafe {
                entry.lpData = b.add(1).cast();
                entry.cbData = (*b).size.min(u32::MAX as usize) as u32;
            }
            entry.cbOverhead = HEADER as u8;
            entry.iRegionIndex = 0;
            entry.wFlags = PROCESS_HEAP_ENTRY_BUSY;
            Ok(())
        }
    };
    heap.lock.unlock();
    r
}

pub(crate) fn summary(h: usize, out: &mut HEAP_SUMMARY) -> Win<()> {
    let heap = heap(h).ok_or(ERROR_INVALID_HANDLE)?;
    let (allocated, committed) = if heap.is_process() {
        // SAFETY: a plain query of the allocator.
        let m = unsafe { libc::mallinfo2() };
        (m.uordblks, m.arena + m.hblkhd)
    } else {
        heap.lock.lock();
        // SAFETY: lock held.
        let b = unsafe { &*heap.blocks.get() };
        let r = (b.bytes, b.bytes + b.count * HEADER);
        heap.lock.unlock();
        r
    };
    out.cbAllocated = allocated;
    out.cbCommitted = committed;
    out.cbReserved = committed;
    out.cbMaxReserve = if heap.most != 0 { heap.most } else { committed };
    Ok(())
}

/// The process heap and every heap made, at most `room` of them into `out`;
/// how many there are.
pub(crate) fn heaps(out: *mut *mut c_void, room: usize) -> usize {
    let made = HEAPS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let all: Vec<usize> = std::iter::once(process()).chain(made).collect();
    if !out.is_null() && room >= all.len() {
        for (k, &h) in all.iter().enumerate() {
            // SAFETY: the caller's room for `room` handles.
            unsafe { out.add(k).write(h as *mut c_void) };
        }
    }
    all.len()
}

/// `HeapSetInformation`: the classes Windows knows are taken;
/// `HeapOptimizeResources` gives the allocator's free memory back.
pub(crate) fn set_information(class: i32) -> Win<()> {
    const COMPATIBILITY: i32 = 0;
    const TERMINATE_ON_CORRUPTION: i32 = 1;
    const OPTIMIZE_RESOURCES: i32 = 3;
    match class {
        COMPATIBILITY | TERMINATE_ON_CORRUPTION => Ok(()),
        OPTIMIZE_RESOURCES => {
            // SAFETY: a plain request to the allocator.
            unsafe { libc::malloc_trim(0) };
            Ok(())
        }
        _ => Err(ERROR_INVALID_PARAMETER),
    }
}

/// `LocalAlloc`/`GlobalAlloc` (fixed or movable: the block itself either
/// way, which `LocalLock` returns): `malloc`'s.
pub(crate) fn local_alloc(flags: u32, size: usize) -> *mut c_void {
    const ZEROINIT: u32 = 0x40;
    // SAFETY: plain allocation.
    unsafe { if flags & ZEROINIT != 0 { libc::calloc(1, size.max(1)) } else { libc::malloc(size.max(1)) } }
}

/// `LocalFree`/`GlobalFree`: null when freed.
pub(crate) fn local_free(p: *mut c_void) -> *mut c_void {
    if !p.is_null() {
        // SAFETY: a block of `malloc` (`LocalAlloc`'s, or another lot's).
        unsafe { libc::free(p) };
    }
    null_mut()
}

pub(crate) fn local_realloc(p: *mut c_void, size: usize, flags: u32) -> *mut c_void {
    const ZEROINIT: u32 = 0x40;
    if p.is_null() {
        return local_alloc(flags, size);
    }
    // SAFETY: a block of `malloc`.
    let had = unsafe { libc::malloc_usable_size(p) };
    // SAFETY: as above.
    let q = unsafe { libc::realloc(p, size.max(1)) };
    if !q.is_null() && flags & ZEROINIT != 0 && size > had {
        // SAFETY: the grown part of the new block.
        unsafe { q.cast::<u8>().add(had).write_bytes(0, size - had) };
    }
    q
}

pub(crate) fn local_size(p: *mut c_void) -> usize {
    if p.is_null() {
        return 0;
    }
    // SAFETY: a block of `malloc`.
    unsafe { libc::malloc_usable_size(p) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_made_heap_keeps_sizes_and_frees_all_on_destroy() {
        let h = create(0, 0, 0);
        let a = alloc(h, HEAP_ZERO_MEMORY, 100).unwrap();
        let b = alloc(h, 0, 7).unwrap();
        assert_eq!(a as usize % 16, 0);
        // SAFETY: 100 zeroed bytes.
        assert!(unsafe { std::slice::from_raw_parts(a.cast::<u8>(), 100) }.iter().all(|&x| x == 0));
        assert_eq!(size(h, a), Ok(100));
        assert_eq!(size(h, b), Ok(7));
        let a = realloc(h, HEAP_ZERO_MEMORY, a, 300).unwrap();
        assert_eq!(size(h, a), Ok(300));
        // SAFETY: plain data; zero is the start of a walk.
        let mut entry: PROCESS_HEAP_ENTRY = unsafe { std::mem::zeroed() };
        let mut seen = Vec::new();
        while walk(h, &mut entry).is_ok() {
            seen.push((entry.lpData as usize, entry.cbData));
        }
        seen.sort();
        let mut want = vec![(a as usize, 300), (b as usize, 7)];
        want.sort();
        assert_eq!(seen, want);
        // SAFETY: plain data.
        let mut s: HEAP_SUMMARY = unsafe { std::mem::zeroed() };
        summary(h, &mut s).unwrap();
        assert_eq!(s.cbAllocated, 307);
        assert_eq!(free(h, b), Ok(()));
        assert!(destroy(h).is_ok());
        assert_eq!(alloc(h, 0, 1), Err(ERROR_INVALID_HANDLE), "a destroyed heap is no heap");
    }

    #[test]
    fn a_heap_with_a_limit_refuses_past_it() {
        let h = create(0, 0, 4096);
        let a = alloc(h, 0, 3000).unwrap();
        assert_eq!(alloc(h, 0, 3000), Err(ERROR_NOT_ENOUGH_MEMORY));
        free(h, a).unwrap();
        assert!(alloc(h, 0, 3000).is_ok());
        destroy(h).unwrap();
    }

    #[test]
    fn the_process_heap_is_mallocs() {
        let p = alloc(process(), 0, 64).unwrap();
        assert!(size(process(), p).unwrap() >= 64);
        // A block of the process heap goes back through LocalFree too.
        assert!(local_free(p).is_null());
        let q = local_alloc(0x40, 32);
        // SAFETY: 32 zeroed bytes.
        assert!(unsafe { std::slice::from_raw_parts(q.cast::<u8>(), 32) }.iter().all(|&x| x == 0));
        free(process(), q).unwrap();
        assert!(destroy(process()).is_err());
    }

    #[test]
    fn heap_lock_is_reentrant_and_excludes_others() {
        let h = create(0, 0, 0);
        lock(h).unwrap();
        lock(h).unwrap();
        let p = alloc(h, 0, 8).unwrap();
        let other = std::thread::spawn(move || {
            let t = std::time::Instant::now();
            let q = alloc(h, 0, 8).unwrap() as usize;
            (t.elapsed(), q)
        });
        std::thread::sleep(std::time::Duration::from_millis(50));
        unlock(h).unwrap();
        unlock(h).unwrap();
        let (waited, q) = other.join().unwrap();
        assert!(waited >= std::time::Duration::from_millis(40), "{waited:?}");
        assert_eq!(unlock(h), Err(ERROR_NOT_LOCKED));
        free(h, p).unwrap();
        free(h, q as *const c_void).unwrap();
        destroy(h).unwrap();
    }
}
