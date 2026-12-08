//! `api-ms-win-crt-heap`: the host allocator (16-byte aligned, and
//! `_aligned_*` memory is freeable by `free`, so either free works).

use std::ffi::c_void;
use std::sync::atomic::{AtomicI32, Ordering};

use super::{EINVAL, ENOMEM, exports, libc, set_errno};

static NEW_MODE: AtomicI32 = AtomicI32::new(0);

fn checked(p: *mut c_void) -> *mut c_void {
    if p.is_null() {
        set_errno(ENOMEM);
    }
    p
}

pub extern "win64" fn malloc(size: usize) -> *mut c_void {
    // SAFETY: plain allocation.
    checked(unsafe { libc::malloc(size.max(1)) })
}

pub extern "win64" fn calloc(count: usize, size: usize) -> *mut c_void {
    let (count, size) = if count == 0 || size == 0 {
        (1, 1)
    } else {
        (count, size)
    };
    // SAFETY: plain allocation (overflow gives null).
    checked(unsafe { libc::calloc(count, size) })
}

pub extern "win64" fn realloc(p: *mut c_void, size: usize) -> *mut c_void {
    if size == 0 && !p.is_null() {
        // The CRT frees on a zero size and returns null.
        // SAFETY: the title's own allocation.
        unsafe { libc::free(p) };
        return std::ptr::null_mut();
    }
    // SAFETY: null or the title's own allocation.
    checked(unsafe { libc::realloc(p, size.max(1)) })
}

pub extern "win64" fn free(p: *mut c_void) {
    if !p.is_null() {
        // SAFETY: the title's own allocation.
        unsafe { libc::free(p) };
    }
}

pub extern "win64" fn _recalloc(p: *mut c_void, count: usize, size: usize) -> *mut c_void {
    let Some(total) = count.checked_mul(size) else {
        set_errno(ENOMEM);
        return std::ptr::null_mut();
    };
    if total == 0 {
        return if p.is_null() {
            calloc(1, 1)
        } else {
            free(p);
            std::ptr::null_mut()
        };
    }
    let old = if p.is_null() {
        0
    } else {
        // SAFETY: the title's own allocation.
        unsafe { libc::malloc_size(p) }
    };
    let q = realloc(p, total);
    if !q.is_null() && total > old {
        // SAFETY: the new tail of the block just resized.
        unsafe { q.cast::<u8>().add(old).write_bytes(0, total - old) };
    }
    q
}

pub extern "win64" fn _msize(p: *mut c_void) -> usize {
    if p.is_null() {
        set_errno(EINVAL);
        return usize::MAX;
    }
    // SAFETY: the title's own allocation.
    unsafe { libc::malloc_size(p) }
}

pub extern "win64" fn _expand(_p: *mut c_void, _size: usize) -> *mut c_void {
    // Never grows in place.
    std::ptr::null_mut()
}

pub extern "win64" fn _aligned_malloc(size: usize, align: usize) -> *mut c_void {
    if !align.is_power_of_two() {
        set_errno(EINVAL);
        return std::ptr::null_mut();
    }
    let mut out = std::ptr::null_mut();
    // SAFETY: a valid out pointer; `align` is a power of two.
    let r = unsafe { libc::posix_memalign(&mut out, align.max(16), size.max(1)) };
    if r != 0 {
        set_errno(ENOMEM);
        return std::ptr::null_mut();
    }
    out
}

/// Blocks `_aligned_offset_malloc` handed out inside a larger block: the
/// pointer given and the block's start (plain `_aligned_malloc` blocks are
/// `posix_memalign`'s own and need no record).
static OFFSET_BLOCKS: std::sync::Mutex<Option<std::collections::HashMap<usize, usize>>> = std::sync::Mutex::new(None);
static OFFSET_COUNT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The start of the block behind an aligned pointer, and its usable bytes from the pointer on.
fn aligned_block(p: *mut c_void) -> (*mut c_void, usize) {
    let block = if OFFSET_COUNT.load(Ordering::Acquire) > 0 {
        OFFSET_BLOCKS.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|m| m.get(&(p as usize)).copied())
    } else {
        None
    };
    let block = block.map_or(p, |b| b as *mut c_void);
    // SAFETY: a live malloc'd block.
    let usable = unsafe { libc::malloc_size(block) } - (p as usize - block as usize);
    (block, usable)
}

pub extern "win64" fn _aligned_free(p: *mut c_void) {
    if p.is_null() {
        return;
    }
    if OFFSET_COUNT.load(Ordering::Acquire) > 0 {
        let block = OFFSET_BLOCKS.lock().unwrap_or_else(|e| e.into_inner()).as_mut().and_then(|m| m.remove(&(p as usize)));
        if let Some(block) = block {
            OFFSET_COUNT.fetch_sub(1, Ordering::AcqRel);
            free(block as *mut c_void);
            return;
        }
    }
    free(p);
}

/// `_aligned_offset_malloc`: `size` bytes whose byte at `offset` is aligned to `align`.
pub extern "win64" fn _aligned_offset_malloc(size: usize, align: usize, offset: usize) -> *mut c_void {
    if !align.is_power_of_two() || (size != 0 && offset >= size) {
        set_errno(EINVAL);
        return std::ptr::null_mut();
    }
    let align = align.max(std::mem::size_of::<usize>());
    let shift = (align - offset % align) % align;
    if shift == 0 {
        return _aligned_malloc(size, align);
    }
    let block = _aligned_malloc(size + align, align);
    if block.is_null() {
        return block;
    }
    let p = block as usize + shift;
    OFFSET_BLOCKS.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Default::default).insert(p, block as usize);
    OFFSET_COUNT.fetch_add(1, Ordering::AcqRel);
    p as *mut c_void
}

pub extern "win64" fn _aligned_offset_realloc(p: *mut c_void, size: usize, align: usize, offset: usize) -> *mut c_void {
    if p.is_null() {
        return _aligned_offset_malloc(size, align, offset);
    }
    if size == 0 {
        _aligned_free(p);
        return std::ptr::null_mut();
    }
    let q = _aligned_offset_malloc(size, align, offset);
    if !q.is_null() {
        let (_, usable) = aligned_block(p);
        // SAFETY: both are live blocks of at least the copied length.
        unsafe { std::ptr::copy_nonoverlapping(p.cast::<u8>(), q.cast::<u8>(), usable.min(size)) };
        _aligned_free(p);
    }
    q
}

pub extern "win64" fn _aligned_realloc(p: *mut c_void, size: usize, align: usize) -> *mut c_void {
    if p.is_null() {
        return _aligned_malloc(size, align);
    }
    if size == 0 {
        free(p);
        return std::ptr::null_mut();
    }
    let q = _aligned_malloc(size, align);
    if !q.is_null() {
        let (_, usable) = aligned_block(p);
        // SAFETY: both are live blocks of at least the copied length.
        unsafe { std::ptr::copy_nonoverlapping(p.cast::<u8>(), q.cast::<u8>(), usable.min(size)) };
        _aligned_free(p);
    }
    q
}

pub extern "win64" fn _aligned_msize(p: *mut c_void, _align: usize, _offset: usize) -> usize {
    if p.is_null() {
        set_errno(EINVAL);
        return usize::MAX;
    }
    aligned_block(p).1
}

pub extern "win64" fn _set_new_mode(mode: i32) -> i32 {
    if !(0..=1).contains(&mode) {
        set_errno(EINVAL);
        return -1;
    }
    NEW_MODE.swap(mode, Ordering::Relaxed)
}

pub extern "win64" fn _query_new_mode() -> i32 {
    NEW_MODE.load(Ordering::Relaxed)
}

/// No new-handler: `operator new` does not retry.
pub extern "win64" fn _callnewh(_size: usize) -> i32 {
    0
}

pub extern "win64" fn _set_new_handler(_handler: usize) -> usize {
    0
}

pub extern "win64" fn _get_heap_handle() -> usize {
    1
}

/// `_HEAPOK`.
pub extern "win64" fn _heapchk() -> i32 {
    -2
}

pub extern "win64" fn _heapmin() -> i32 {
    0
}

exports!(pub(super) fn lookup;
    malloc, calloc, realloc, free, _recalloc, _msize, _expand, _aligned_malloc, _aligned_free,
    _aligned_realloc, _aligned_msize, _aligned_offset_malloc, _aligned_offset_realloc, _set_new_mode, _query_new_mode, _callnewh,
    _set_new_handler, _get_heap_handle, _heapchk, _heapmin;
    "_malloc_base" => malloc, "_calloc_base" => calloc, "_realloc_base" => realloc,
    "_free_base" => free, "_msize_base" => _msize, "_recalloc_base" => _recalloc);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offset_alignment_puts_the_offset_on_the_boundary() {
        let p = _aligned_offset_malloc(100, 64, 8);
        assert!(!p.is_null());
        assert_eq!((p as usize + 8) % 64, 0);
        assert!(_aligned_msize(p, 64, 8) >= 100);
        let q = _aligned_offset_realloc(p, 200, 64, 8);
        assert_eq!((q as usize + 8) % 64, 0);
        _aligned_free(q);
        let plain = _aligned_malloc(10, 32);
        assert_eq!(plain as usize % 32, 0);
        _aligned_free(plain);
    }

    #[test]
    fn blocks_are_16_byte_aligned_and_resizable() {
        let p = malloc(100);
        assert_eq!(p as usize % 16, 0);
        assert!(_msize(p) >= 100);
        let p = realloc(p, 1000);
        assert!(_msize(p) >= 1000);
        assert!(realloc(p, 0).is_null());
        let z = calloc(4, 8);
        // SAFETY: 32 bytes were allocated.
        assert!(
            unsafe { std::slice::from_raw_parts(z.cast::<u8>(), 32) }
                .iter()
                .all(|&b| b == 0)
        );
        let z = _recalloc(z, 8, 8);
        // SAFETY: 64 bytes now.
        assert!(
            unsafe { std::slice::from_raw_parts(z.cast::<u8>(), 64) }
                .iter()
                .all(|&b| b == 0)
        );
        free(z);
        let a = _aligned_malloc(10, 256);
        assert_eq!(a as usize % 256, 0);
        let a = _aligned_realloc(a, 5000, 256);
        assert_eq!(a as usize % 256, 0);
        _aligned_free(a);
        assert!(_aligned_malloc(8, 3).is_null());
        assert_eq!(_set_new_mode(1), 0);
        assert_eq!(_set_new_mode(0), 1);
    }

    #[test]
    fn calloc_and_recalloc_handle_zero_counts_and_sizes() {
        let a = calloc(0, usize::MAX);
        assert!(!a.is_null());
        free(a);
        let b = calloc(usize::MAX, 0);
        assert!(!b.is_null());
        free(b);

        let p = calloc(4, 8);
        assert!(!p.is_null());
        assert!(_recalloc(p, 0, 8).is_null());
        let p = calloc(4, 8);
        assert!(!p.is_null());
        assert!(_recalloc(p, 4, 0).is_null());

        let z = _recalloc(std::ptr::null_mut(), 0, 8);
        assert!(!z.is_null());
        // SAFETY: one zeroed byte was allocated.
        assert_eq!(unsafe { z.cast::<u8>().read() }, 0);
        free(z);
    }
}
