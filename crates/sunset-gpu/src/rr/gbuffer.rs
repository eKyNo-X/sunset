//! Watches `OMSetRenderTargets` bindings to track the title's G-buffer pass at render size.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::*};
use std::sync::Mutex;

use super::Map;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Slot {
    resource: usize,
    view_format: u32,
    format: u32,
    width: u64,
    height: u32,
}

impl Slot {
    const EMPTY: Self = Self { resource: 0, view_format: 0, format: 0, width: 0, height: 0 };
}

pub(crate) const MAX_SLOTS: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Bound {
    pub frame: u64,
    pub dispatch_epoch: u64,
    pub slots: [usize; MAX_SLOTS],
    pub slot_count: usize,
    pub size: [u32; 2],
}

impl Bound {
    pub(crate) fn slot(&self, index: usize) -> Option<usize> {
        (index < self.slot_count && index < MAX_SLOTS).then_some(self.slots[index])
    }
}

const MAX_CACHED_SIZES: usize = 8;

struct SizeCache {
    entries: [Option<Bound>; MAX_CACHED_SIZES],
}

impl Default for SizeCache {
    fn default() -> Self {
        Self::new()
    }
}

impl SizeCache {
    const fn new() -> Self {
        Self { entries: [None; MAX_CACHED_SIZES] }
    }

    fn record(&mut self, bound: Bound) {
        if let Some(existing) = self.entries.iter_mut().flatten().find(|e| e.size == bound.size) {
            *existing = bound;
            return;
        }
        if let Some(empty) = self.entries.iter_mut().find(|e| e.is_none()) {
            *empty = Some(bound);
            return;
        }
        if let Some((oldest, _)) = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| e.map(|b| (i, (b.dispatch_epoch, b.frame))))
            .min_by_key(|&(_, key)| key)
        {
            self.entries[oldest] = Some(bound);
        }
    }

    fn latest_for_epoch(&self, render: [u32; 2], epoch: u64) -> Option<Bound> {
        self.entries
            .iter()
            .flatten()
            .copied()
            .find(|b| b.size == render && b.dispatch_epoch == epoch)
    }

    fn latest_for(&self, render: [u32; 2]) -> Option<Bound> {
        self.entries.iter().flatten().copied().find(|b| b.size == render)
    }

    fn latest(&self) -> Option<Bound> {
        self.entries
            .iter()
            .flatten()
            .copied()
            .max_by_key(|b| (b.dispatch_epoch, b.frame))
    }
}

static LATEST: Mutex<SizeCache> = Mutex::new(SizeCache::new());
static DISPATCH_EPOCH: AtomicU64 = AtomicU64::new(0);

pub(crate) fn dispatch_epoch() -> u64 {
    DISPATCH_EPOCH.load(Relaxed)
}

pub(crate) fn advance_dispatch_epoch() -> u64 {
    DISPATCH_EPOCH.fetch_add(1, Relaxed).wrapping_add(1)
}

pub(crate) fn latest() -> Option<Bound> {
    LATEST.lock().unwrap_or_else(|e| e.into_inner()).latest()
}

pub(crate) fn latest_for(render: [u32; 2]) -> Option<Bound> {
    LATEST.lock().unwrap_or_else(|e| e.into_inner()).latest_for(render)
}

pub(crate) fn latest_for_epoch(render: [u32; 2], epoch: u64) -> Option<Bound> {
    LATEST.lock().unwrap_or_else(|e| e.into_inner()).latest_for_epoch(render, epoch)
}

pub(crate) fn pass_key(formats: &[u32]) -> String {
    let formats: Vec<String> = formats.iter().map(|&f| if f == 0 { "_".to_owned() } else { f.to_string() }).collect();
    format!("pass:{}", formats.join("/"))
}

pub(crate) fn active() -> bool {
    super::asked()
}

fn fits(slots: &[Slot], map: &Map, has_depth: bool) -> Option<[u32; 2]> {
    if !has_depth || slots.len() != map.pass.len() {
        return None;
    }
    if !slots.iter().zip(&map.pass).all(|(s, &f)| (s.resource == 0 && f == 0) || (s.resource != 0 && s.view_format == f)) {
        return None;
    }
    let mut size: Option<[u32; 2]> = None;
    for (_, slot) in map.slots() {
        let s = slots.get(slot)?;
        if s.resource == 0 {
            return None;
        }
        let target = [u32::try_from(s.width).ok()?, s.height];
        if *size.get_or_insert(target) != target {
            return None;
        }
    }
    size
}

/// Inspects an `OMSetRenderTargets` binding with `(resource_address, rtv_view_format)` per slot.
pub(crate) fn bound(slots: &[(usize, u32)], depth_resource: usize, _depth_format: u32) {
    if !super::asked() {
        return;
    }
    let count = slots.len().min(MAX_SLOTS);
    let mut resolved = [Slot::EMPTY; MAX_SLOTS];
    for (dst, &(resource, view_format)) in resolved[..count].iter_mut().zip(&slots[..count]) {
        let Some(held) = crate::resource::held_texture(resource) else {
            continue;
        };
        let Some(host_tex) = crate::resource::host_copy_made(held.get()) else {
            continue;
        };
        // SAFETY: live host texture while `held` keeps the title resource referenced.
        let desc = unsafe { host_tex.texture.GetDesc() };
        *dst = Slot {
            resource,
            view_format: if view_format != 0 { view_format } else { desc.Format.0 as u32 },
            format: desc.Format.0 as u32,
            width: desc.Width,
            height: desc.Height,
        };
    }
    let frame = crate::queue::presented() + 1;
    let resolved_slice = &resolved[..count];
    let map = super::map();
    if let Some(size) = fits(resolved_slice, map, depth_resource != 0) {
        static LOGGED: AtomicBool = AtomicBool::new(false);
        if !LOGGED.swap(true, Relaxed) {
            let mut formats = [0u32; MAX_SLOTS];
            for (i, s) in resolved_slice.iter().enumerate() {
                formats[i] = if s.resource == 0 { 0 } else { s.view_format };
            }
            let key = pass_key(&formats[..count]);
            let slot_desc: Vec<(usize, u32, u32)> = resolved_slice
                .iter()
                .enumerate()
                .map(|(i, s)| (i, s.view_format, s.format))
                .collect();
            tracing::info!(pass = %key, ?size, slots = ?slot_desc, "Ray Reconstruction: G-buffer pass matched");
        }
        let mut slot_addrs = [0usize; MAX_SLOTS];
        for (i, s) in resolved_slice.iter().enumerate() {
            slot_addrs[i] = s.resource;
        }
        LATEST.lock().unwrap_or_else(|e| e.into_inner()).record(Bound {
            frame,
            dispatch_epoch: dispatch_epoch(),
            slots: slot_addrs,
            slot_count: count,
            size,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bound_with(frame: u64, dispatch_epoch: u64, addrs: &[usize], size: [u32; 2]) -> Bound {
        let mut slots = [0usize; MAX_SLOTS];
        let slot_count = addrs.len().min(MAX_SLOTS);
        slots[..slot_count].copy_from_slice(&addrs[..slot_count]);
        Bound { frame, dispatch_epoch, slots, slot_count, size }
    }

    #[test]
    fn auxiliary_pass_does_not_overwrite_main_render_size() {
        let mut cache = SizeCache::new();
        cache.record(bound_with(100, 1, &[1, 2, 3], [2560, 1440]));
        cache.record(bound_with(100, 1, &[9, 8, 7], [1024, 1024]));
        let main = cache.latest_for([2560, 1440]).expect("main render size must stay cached");
        assert_eq!(&main.slots[..main.slot_count], &[1, 2, 3]);
        assert_eq!(main.frame, 100);
    }

    #[test]
    fn latest_for_returns_none_when_only_other_size_exists() {
        let mut cache = SizeCache::new();
        cache.record(bound_with(100, 1, &[9, 8, 7], [1024, 1024]));
        assert!(cache.latest_for([2560, 1440]).is_none());
        assert_eq!(cache.latest().map(|b| b.size), Some([1024, 1024]));
    }

    #[test]
    fn same_size_new_frame_overwrites_old_frame_and_evicts_oldest_over_cap() {
        let mut cache = SizeCache::new();
        cache.record(bound_with(10, 1, &[1], [2560, 1440]));
        cache.record(bound_with(11, 2, &[2], [2560, 1440]));
        let updated = cache.latest_for([2560, 1440]).unwrap();
        assert_eq!(updated.frame, 11);
        assert_eq!(updated.dispatch_epoch, 2);
        assert_eq!(&updated.slots[..updated.slot_count], &[2]);

        for i in 1..=MAX_CACHED_SIZES {
            cache.record(bound_with(20 + i as u64, 10 + i as u64, &[i], [640 + i as u32, 480]));
        }
        assert!(cache.latest_for([2560, 1440]).is_none(), "oldest size must be evicted when cap is exceeded");
    }

    #[test]
    fn latest_for_epoch_matches_current_dispatch_epoch_strictly() {
        let mut cache = SizeCache::new();
        cache.record(bound_with(100, 5, &[1, 2], [1920, 1088]));
        assert!(cache.latest_for_epoch([1920, 1088], 6).is_none());
        assert!(cache.latest_for_epoch([1920, 1088], 5).is_some());
        cache.record(bound_with(100, 6, &[3, 4], [1920, 1088]));
        let matched = cache.latest_for_epoch([1920, 1088], 6).unwrap();
        assert_eq!(&matched.slots[..matched.slot_count], &[3, 4]);
    }
}
