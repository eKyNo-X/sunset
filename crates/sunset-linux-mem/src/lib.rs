//! Sunset Linux memory (lot "mémoire"): the Win32 virtual memory API on Linux,
//! for Sunset's own calls (`#[unsafe(no_mangle)] extern "system"` symbols,
//! [`api`]) and for the title's (`extern "win64"`, [`guest_exports`]).
//!
//! Why its own address-space books ([`space`]): what Sunset reads of
//! Windows' memory manager has no Linux counterpart. `xmem` splits and joins
//! placeholders and maps physical pages as views over them; the GPU side
//! walks `VirtualQuery` regions by allocation base and type to know which
//! title memory is a view, a placeholder or write-watched private memory;
//! the title asks for fixed addresses (its 24 GiB heap at 0x1_0000_0000) at
//! Windows' 64 KiB granularity. All of it is kept here, and the kernel is
//! told only what changes access: `mmap` (`MAP_FIXED_NOREPLACE`,
//! `MAP_NORESERVE`), `mprotect`, `madvise`, memfd for sections.
//!
//! Why userfaultfd for `MEM_WRITE_WATCH` ([`watch`]): Sunset asks every
//! frame which pages the title wrote; Windows answers in about 3.5 ms a
//! frame, Wine in 49.5 ms (each first write a signal and an `mprotect`).
//! The kernel's asynchronous write protection, read by `PAGEMAP_SCAN`,
//! answers without a signal or a thread (figures in `watch`).
//!
//! Why no lock in the fault path ([`fault`]): the runtime lot's SIGSEGV
//! handler asks [`fault::on_access`] about every fault, Sunset's hot guard
//! faults included; it reads a byte per page ([`states`]) with two atomic
//! loads.
//!
//! A diagnostic ([`quarantine`], `SUNSET_MEM_QUARANTINE=1`, off by default):
//! released memory keeps its addresses with no access, so an access through
//! a pointer kept past the release faults at once and is named.
//!
//! Needs Linux 6.7 (`UFFD_FEATURE_WP_ASYNC`, `PAGEMAP_SCAN`; without them
//! write-watched memory reports every committed page as written) and,
//! better, 6.11 (`PROCMAP_QUERY`; without it `VirtualQuery` of memory not
//! ours reads `/proc/self/maps`). The title maps about 100,000 single-page
//! views, each a kernel mapping: `vm.max_map_count` must allow it, as for
//! Proton (said once at the first allocation when it is low).

pub mod api;
pub mod fault;
mod guest;
mod heap;
mod quarantine;
mod section;
mod space;
mod states;
mod sys;
mod virt;
mod watch;
mod win;

#[cfg(test)]
mod tests;

pub use api::*;

/// The title-facing (`extern "win64"`) entry points this crate implements,
/// as `(dll pattern, name, address)`; a trailing `*` in the pattern matches a
/// prefix (API sets). `sunset_linux_core::exports` merges every crate's list.
pub fn guest_exports() -> &'static [(&'static str, &'static str, usize)] {
    static LIST: std::sync::LazyLock<Vec<(&'static str, &'static str, usize)>> = std::sync::LazyLock::new(guest::exports);
    &LIST
}

/// Marks the allocation that starts at `base` (made by [`VirtualAlloc`]) as
/// a module's image, or not: `VirtualQuery` then says `MEM_IMAGE` for it, as
/// Windows does for a DLL. For the loader, which maps PE files through this
/// crate. False if no private allocation starts there.
pub fn set_image(base: usize, image: bool) -> bool {
    virt::set_image(base, image)
}
