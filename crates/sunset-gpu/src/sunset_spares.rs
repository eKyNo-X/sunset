//! Sunset: how many empty texture heaps a pool keeps while the card is over
//! its target (`crate::cardmem::spare_blocks`). Upstream keeps 2 there, and
//! an empty heap past them goes back to the driver at once; with the title's
//! textures in heaps (`crate::texheap::title_textures_in_heaps`) a late read
//! of a texture the title freed then lands in a heap given back (pj-04: read
//! 17 s after, Xid 13). Sunset keeps 16 (1 GiB a pool): with them, 0 crashes
//! in 11 boat drives and a user session (2026-12-09).

pub(crate) const SPARES_TIGHT: usize = 16;

pub(crate) fn tight() -> usize {
    SPARES_TIGHT.min(crate::cardmem::SPARES_ROOM)
}

/// Empty heaps of ours (`crate::heaps`) a kind keeps before giving one back to the driver. Upstream keeps one:
/// in a streaming burst (2.5 GB in 5 s of DirectStorage reads, each landing through upload memory) heaps of
/// upload memory are made and released over and over, and every vkAllocateMemory / vkFreeMemory waits on the
/// driver's global lock, where the storage workers and the title's threads then queue (dg-05, perf dg-08 and
/// nc-02, 2026-12-10). System-memory kinds keep 4 (512 MiB); the card keeps 1, as upstream.
pub(crate) fn heap_spares(kind: usize) -> usize {
    if kind == crate::heaps::Kind::Card as usize { 1 } else { 4 }
}
