//! The memory lot's allocator and fault hook, as the module system and the
//! signal handler use them.
//!
//! Images are mapped with `sunset_linux_mem::VirtualAlloc` and protected with its
//! `VirtualProtect`, then marked as images (`sunset_linux_mem::set_image`), so that
//! `VirtualQuery` and `VirtualProtect` know them as Windows' do (Sunset's
//! `write_sites` and `console_insn` patch title code through them, and the
//! GPU side reads `MEM_IMAGE`).

use std::ffi::c_void;

pub const PAGE_NOACCESS: u32 = 0x01;
pub const PAGE_READONLY: u32 = 0x02;
pub const PAGE_READWRITE: u32 = 0x04;
pub const PAGE_EXECUTE_READ: u32 = 0x20;
pub const PAGE_EXECUTE_READWRITE: u32 = 0x40;
const MEM_COMMIT: u32 = 0x1000;
const MEM_RESERVE: u32 = 0x2000;
const MEM_RELEASE: u32 = 0x8000;

/// Reserves and commits `len` bytes at exactly `at`, or anywhere for `None`.
pub fn alloc(at: Option<usize>, len: usize, protect: u32) -> Option<usize> {
    let p = sunset_linux_mem::VirtualAlloc(at.unwrap_or(0) as *const c_void, len, MEM_COMMIT | MEM_RESERVE, protect) as usize;
    if p == 0 || at.is_some_and(|a| a != p) {
        if p != 0 {
            sunset_linux_mem::VirtualFree(p as *mut c_void, 0, MEM_RELEASE);
        }
        return None;
    }
    Some(p)
}

/// As [`alloc`], placed as high as it fits (`MEM_TOP_DOWN`): where Windows keeps
/// its system DLLs, away from the title's own preferred bases.
pub fn alloc_high(len: usize, protect: u32) -> Option<usize> {
    const MEM_TOP_DOWN: u32 = 0x0010_0000;
    let p = sunset_linux_mem::VirtualAlloc(std::ptr::null(), len, MEM_COMMIT | MEM_RESERVE | MEM_TOP_DOWN, protect) as usize;
    (p != 0).then_some(p)
}

/// Marks an allocation as a module's image (`MEM_IMAGE` to `VirtualQuery`).
pub fn mark_image(base: usize) {
    sunset_linux_mem::set_image(base, true);
}

/// Changes the protection of `[at, at + len)`.
pub fn protect(at: usize, len: usize, protect: u32) -> bool {
    let mut old = 0;
    sunset_linux_mem::VirtualProtect(at as *const c_void, len, protect, &mut old) != 0
}

/// Releases an allocation made by [`alloc`].
///
/// # Safety
/// Nothing uses `[at, at + len)` any more.
pub unsafe fn release(at: usize, _len: usize) {
    sunset_linux_mem::VirtualFree(at as *mut c_void, 0, MEM_RELEASE);
}

/// What the memory lot says about a fault.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// Not the memory lot's: dispatch it as an access violation.
    NotOurs,
    /// A guard page, now cleared: dispatch `STATUS_GUARD_PAGE_VIOLATION`.
    Guard,
    /// Dealt with (or changing meanwhile): run the instruction again.
    Handled,
}

/// Whether `address` is memory released earlier that the memory lot keeps
/// with no access (`SUNSET_MEM_QUARANTINE=1`, its `quarantine.rs`): the
/// signal handler names such an access. Async-signal-safe.
pub fn released(address: usize) -> bool {
    sunset_linux_mem::fault::released(address)
}

/// Called first by the signal handler for each access fault
/// (`sunset_linux_mem::fault::on_access`, async-signal-safe).
pub fn on_access(address: usize, write: bool) -> Fault {
    match sunset_linux_mem::fault::on_access(address, write) {
        sunset_linux_mem::fault::Fault::NotOurs => Fault::NotOurs,
        sunset_linux_mem::fault::Fault::Guard => Fault::Guard,
        sunset_linux_mem::fault::Fault::Handled => Fault::Handled,
    }
}
