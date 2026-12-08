//! The Vulkan adapters behind DXGI's (`crate::dxgi`): names, PCI ids,
//! driver version, memory heaps and the memory budget
//! (`VK_EXT_memory_budget`, DXGI's `QueryVideoMemoryInfo`), from an
//! instance of our own on the loader (`libvulkan.so.1`, `SUNSET_VULKAN`).
//!
//! The order follows vkd3d-proton's own choice (`vkd3d_select_physical_device`,
//! `libs/vkd3d/device.c`, 16ff748): `VKD3D_VULKAN_DEVICE`'s index, else the
//! first discrete GPU (whose name contains `VKD3D_FILTER_DEVICE_NAME`, if
//! set), else the first integrated one. Native vkd3d-proton ignores the
//! adapter given to `D3D12CreateDevice` (`libs/d3d12core/main.c:685`), so
//! DXGI's first adapter must be the GPU it takes. CPU devices (llvmpipe)
//! are left out: no D3D12 device could be made on them, and Sunset skips
//! software adapters anyway. A GPU two drivers list twice (same device
//! UUID) is listed once.
//!
//! Struct layouts were checked against the Khronos headers in
//! vkd3d-proton's tree by a C program (2026-12-05); the assertions keep them.

use std::ffi::{CStr, c_char, c_void};
use std::sync::OnceLock;

type Instance = *mut c_void;
type Physical = *mut c_void;
type GetInstanceProcAddr = unsafe extern "C" fn(Instance, *const c_char) -> *mut c_void;

const STRUCTURE_APPLICATION_INFO: u32 = 0;
const STRUCTURE_INSTANCE_CREATE_INFO: u32 = 1;
const STRUCTURE_PROPERTIES_2: u32 = 1_000_059_001;
const STRUCTURE_MEMORY_PROPERTIES_2: u32 = 1_000_059_006;
const STRUCTURE_ID_PROPERTIES: u32 = 1_000_071_004;
const STRUCTURE_DRIVER_PROPERTIES: u32 = 1_000_196_000;
const STRUCTURE_MEMORY_BUDGET: u32 = 1_000_237_000;
const API_VERSION_1_3: u32 = 4_206_592;
const DEVICE_TYPE_INTEGRATED: u32 = 1;
const DEVICE_TYPE_DISCRETE: u32 = 2;
const DEVICE_TYPE_CPU: u32 = 4;
const HEAP_DEVICE_LOCAL: u32 = 1;

#[repr(C)]
struct ApplicationInfo {
    kind: u32,
    next: *const c_void,
    name: *const c_char,
    version: u32,
    engine: *const c_char,
    engine_version: u32,
    api_version: u32,
}

#[repr(C)]
struct InstanceCreateInfo {
    kind: u32,
    next: *const c_void,
    flags: u32,
    application: *const ApplicationInfo,
    layer_count: u32,
    layers: *const *const c_char,
    extension_count: u32,
    extensions: *const *const c_char,
}

#[repr(C)]
struct Properties {
    api_version: u32,
    driver_version: u32,
    vendor_id: u32,
    device_id: u32,
    device_type: u32,
    name: [c_char; 256],
    cache_uuid: [u8; 16],
    limits: [u64; 63],
    sparse: [u32; 5],
}

#[repr(C)]
struct Properties2 {
    kind: u32,
    next: *mut c_void,
    properties: Properties,
}

#[repr(C)]
struct IdProperties {
    kind: u32,
    next: *mut c_void,
    device_uuid: [u8; 16],
    driver_uuid: [u8; 16],
    luid: [u8; 8],
    node_mask: u32,
    luid_valid: u32,
}

#[repr(C)]
struct DriverProperties {
    kind: u32,
    next: *mut c_void,
    driver_id: u32,
    name: [c_char; 256],
    info: [c_char; 256],
    conformance: [u8; 4],
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Heap {
    size: u64,
    flags: u32,
}

#[repr(C)]
struct MemoryProperties {
    type_count: u32,
    types: [[u32; 2]; 32],
    heap_count: u32,
    heaps: [Heap; 16],
}

#[repr(C)]
struct MemoryProperties2 {
    kind: u32,
    next: *mut c_void,
    memory: MemoryProperties,
}

#[repr(C)]
struct MemoryBudget {
    kind: u32,
    next: *mut c_void,
    budget: [u64; 16],
    usage: [u64; 16],
}

#[repr(C)]
struct ExtensionProperties {
    name: [c_char; 256],
    version: u32,
}

const _: () = {
    assert!(size_of::<ApplicationInfo>() == 48);
    assert!(size_of::<InstanceCreateInfo>() == 64);
    assert!(size_of::<Properties>() == 824);
    assert!(std::mem::offset_of!(Properties, limits) == 296);
    assert!(size_of::<Properties2>() == 840);
    assert!(size_of::<IdProperties>() == 64);
    assert!(std::mem::offset_of!(IdProperties, luid_valid) == 60);
    assert!(size_of::<DriverProperties>() == 536);
    assert!(size_of::<MemoryProperties>() == 520);
    assert!(std::mem::offset_of!(MemoryProperties, heaps) == 264);
    assert!(size_of::<MemoryProperties2>() == 536);
    assert!(size_of::<MemoryBudget>() == 272);
    assert!(size_of::<ExtensionProperties>() == 260);
};

/// One GPU as DXGI describes it.
#[derive(Clone, Debug)]
pub struct Adapter {
    physical: usize,
    pub name: String,
    pub vendor_id: u32,
    pub device_id: u32,
    pub discrete: bool,
    pub driver_version: u32,
    pub driver_name: String,
    pub driver_info: String,
    pub uuid: [u8; 16],
    /// The largest device-local heap (a discrete card's memory).
    pub local_bytes: u64,
    /// The heaps that are not device-local (system memory the card reaches).
    pub shared_bytes: u64,
    pub has_budget: bool,
}

/// Our instance (never destroyed: the adapters stay valid for the process)
/// and what is asked of it after start.
struct Vulkan {
    get_memory2: unsafe extern "C" fn(Physical, *mut MemoryProperties2),
    adapters: Vec<Adapter>,
}

// SAFETY: a Vulkan instance and its physical devices may be used from any
// thread for these queries (externally synchronised only on destruction,
// which never happens).
unsafe impl Send for Vulkan {}
// SAFETY: as above.
unsafe impl Sync for Vulkan {}

static VULKAN: OnceLock<Option<Vulkan>> = OnceLock::new();

fn text(chars: &[c_char]) -> String {
    let bytes: Vec<u8> = chars.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn vulkan() -> Option<&'static Vulkan> {
    VULKAN
        .get_or_init(|| match open() {
            Ok(v) => Some(v),
            Err(e) => {
                tracing::error!("no Vulkan adapters for DXGI: {e} (SUNSET_VULKAN names libvulkan.so.1 or its folder)");
                None
            }
        })
        .as_ref()
}

/// The adapters, in DXGI's order (see the module's notes).
pub fn adapters() -> &'static [Adapter] {
    vulkan().map_or(&[], |v| v.adapters.as_slice())
}

/// (local budget, local usage, non-local budget, non-local usage) of
/// adapter `index`, in bytes.
pub fn budget(index: usize) -> Option<(u64, u64, u64, u64)> {
    let v = vulkan()?;
    let adapter = v.adapters.get(index)?;
    if !adapter.has_budget {
        return Some((adapter.local_bytes, 0, adapter.shared_bytes, 0));
    }
    let mut budget = MemoryBudget { kind: STRUCTURE_MEMORY_BUDGET, next: std::ptr::null_mut(), budget: [0; 16], usage: [0; 16] };
    // SAFETY: an all-zero MemoryProperties is valid output storage.
    let mut memory = MemoryProperties2 { kind: STRUCTURE_MEMORY_PROPERTIES_2, next: (&raw mut budget).cast(), memory: unsafe { std::mem::zeroed() } };
    // SAFETY: a physical device of our instance; structures chained as the
    // extension (supported by this device) says.
    unsafe { (v.get_memory2)(adapter.physical as Physical, &mut memory) };
    let heaps = &memory.memory.heaps[..(memory.memory.heap_count as usize).min(16)];
    let largest_local = heaps.iter().enumerate().filter(|(_, h)| h.flags & HEAP_DEVICE_LOCAL != 0).max_by_key(|(_, h)| h.size).map(|(i, _)| i);
    let (mut local, mut shared) = ((0, 0), (0, 0));
    for (i, h) in heaps.iter().enumerate() {
        if Some(i) == largest_local {
            local = (budget.budget[i], budget.usage[i]);
        } else if h.flags & HEAP_DEVICE_LOCAL == 0 {
            shared = (shared.0 + budget.budget[i], shared.1 + budget.usage[i]);
        }
    }
    Some((local.0, local.1, shared.0, shared.1))
}

fn open() -> Result<Vulkan, String> {
    // The loader SDL or vkd3d-proton already opened, if one did: one loader
    // per process.
    let library = match crate::dl::Library::loaded(c"libvulkan.so.1") {
        Some(library) => library,
        None => crate::dl::find("SUNSET_VULKAN", &["libvulkan.so.1", "libvulkan.so"])?,
    };
    // SAFETY: the loader's entry point, of this type.
    let gipa: GetInstanceProcAddr = unsafe { library.func(c"vkGetInstanceProcAddr") }.ok_or("libvulkan has no vkGetInstanceProcAddr")?;
    std::mem::forget(library);
    let proc_ = |instance: Instance, name: &CStr| -> Result<*mut c_void, String> {
        // SAFETY: a NUL-terminated name; null instance for global functions.
        let f = unsafe { gipa(instance, name.as_ptr()) };
        if f.is_null() { Err(format!("no {}", name.to_string_lossy())) } else { Ok(f) }
    };
    type CreateInstance = unsafe extern "C" fn(*const InstanceCreateInfo, *const c_void, *mut Instance) -> i32;
    type Enumerate = unsafe extern "C" fn(Instance, *mut u32, *mut Physical) -> i32;
    type Extensions = unsafe extern "C" fn(Physical, *const c_char, *mut u32, *mut ExtensionProperties) -> i32;
    // SAFETY: each pointer is the named function, transmuted to its prototype.
    unsafe {
        let create: CreateInstance = std::mem::transmute(proc_(std::ptr::null_mut(), c"vkCreateInstance")?);
        let app = ApplicationInfo {
            kind: STRUCTURE_APPLICATION_INFO,
            next: std::ptr::null(),
            name: c"sunset-linux-dxgi".as_ptr(),
            version: 1,
            engine: c"sunset".as_ptr(),
            engine_version: 1,
            api_version: API_VERSION_1_3,
        };
        let info = InstanceCreateInfo {
            kind: STRUCTURE_INSTANCE_CREATE_INFO,
            next: std::ptr::null(),
            flags: 0,
            application: &app,
            layer_count: 0,
            layers: std::ptr::null(),
            extension_count: 0,
            extensions: std::ptr::null(),
        };
        let mut instance: Instance = std::ptr::null_mut();
        let result = create(&info, std::ptr::null(), &mut instance);
        if result != 0 {
            return Err(format!("vkCreateInstance: {result}"));
        }
        let enumerate: Enumerate = std::mem::transmute(proc_(instance, c"vkEnumeratePhysicalDevices")?);
        let get_properties2: unsafe extern "C" fn(Physical, *mut Properties2) = std::mem::transmute(proc_(instance, c"vkGetPhysicalDeviceProperties2")?);
        let get_memory2: unsafe extern "C" fn(Physical, *mut MemoryProperties2) = std::mem::transmute(proc_(instance, c"vkGetPhysicalDeviceMemoryProperties2")?);
        let extensions: Extensions = std::mem::transmute(proc_(instance, c"vkEnumerateDeviceExtensionProperties")?);
        let mut count = 0u32;
        enumerate(instance, &mut count, std::ptr::null_mut());
        let mut physicals = vec![std::ptr::null_mut(); count as usize];
        enumerate(instance, &mut count, physicals.as_mut_ptr());
        physicals.truncate(count as usize);
        let mut found: Vec<(Adapter, u32)> = Vec::new();
        for &physical in &physicals {
            let mut driver: DriverProperties = std::mem::zeroed();
            driver.kind = STRUCTURE_DRIVER_PROPERTIES;
            let mut id: IdProperties = std::mem::zeroed();
            id.kind = STRUCTURE_ID_PROPERTIES;
            id.next = (&raw mut driver).cast();
            let mut props: Properties2 = std::mem::zeroed();
            props.kind = STRUCTURE_PROPERTIES_2;
            props.next = (&raw mut id).cast();
            get_properties2(physical, &mut props);
            let p = &props.properties;
            let mut memory: MemoryProperties2 = std::mem::zeroed();
            memory.kind = STRUCTURE_MEMORY_PROPERTIES_2;
            get_memory2(physical, &mut memory);
            let heaps = &memory.memory.heaps[..(memory.memory.heap_count as usize).min(16)];
            let local_bytes = heaps.iter().filter(|h| h.flags & HEAP_DEVICE_LOCAL != 0).map(|h| h.size).max().unwrap_or(0);
            let shared_bytes = heaps.iter().filter(|h| h.flags & HEAP_DEVICE_LOCAL == 0).map(|h| h.size).sum();
            let mut n = 0u32;
            extensions(physical, std::ptr::null(), &mut n, std::ptr::null_mut());
            let mut list: Vec<ExtensionProperties> = (0..n).map(|_| std::mem::zeroed()).collect();
            extensions(physical, std::ptr::null(), &mut n, list.as_mut_ptr());
            let has_budget = list.iter().take(n as usize).any(|e| text(&e.name) == "VK_EXT_memory_budget");
            let adapter = Adapter {
                physical: physical as usize,
                name: text(&p.name),
                vendor_id: p.vendor_id,
                device_id: p.device_id,
                discrete: p.device_type == DEVICE_TYPE_DISCRETE,
                driver_version: p.driver_version,
                driver_name: text(&driver.name),
                driver_info: text(&driver.info),
                uuid: id.device_uuid,
                local_bytes,
                shared_bytes,
                has_budget,
            };
            found.push((adapter, p.device_type));
        }
        let ordered = order(found, std::env::var("VKD3D_VULKAN_DEVICE").ok().and_then(|v| v.parse().ok()), std::env::var("VKD3D_FILTER_DEVICE_NAME").ok());
        tracing::info!(adapters = ?ordered.iter().map(|a| (&a.name, a.local_bytes >> 20)).collect::<Vec<_>>(), "Vulkan adapters for DXGI (first: the one vkd3d-proton takes)");
        Ok(Vulkan { get_memory2, adapters: ordered })
    }
}

/// DXGI's order: vkd3d-proton's pick first, then the rest as Vulkan lists
/// them; CPU devices and repeated UUIDs left out.
fn order(found: Vec<(Adapter, u32)>, index: Option<usize>, filter: Option<String>) -> Vec<Adapter> {
    let picked = index.filter(|&i| i < found.len()).or_else(|| {
        let passes = |a: &Adapter| filter.as_deref().is_none_or(|f| a.name.contains(f));
        found
            .iter()
            .position(|(a, t)| *t == DEVICE_TYPE_DISCRETE && passes(a))
            .or_else(|| found.iter().position(|(a, t)| *t == DEVICE_TYPE_INTEGRATED && passes(a)))
    });
    let mut ordered: Vec<Adapter> = Vec::new();
    let mut take = |(a, t): &(Adapter, u32)| {
        if *t != DEVICE_TYPE_CPU && !ordered.iter().any(|o| o.uuid == a.uuid) {
            ordered.push(a.clone());
        }
    };
    if let Some(i) = picked {
        take(&found[i]);
    }
    for entry in &found {
        take(entry);
    }
    ordered
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gpu(name: &str, uuid: u8) -> Adapter {
        Adapter {
            physical: 0,
            name: name.into(),
            vendor_id: 0,
            device_id: 0,
            discrete: false,
            driver_version: 0,
            driver_name: String::new(),
            driver_info: String::new(),
            uuid: [uuid; 16],
            local_bytes: 0,
            shared_bytes: 0,
            has_budget: false,
        }
    }

    /// As on this PC (2026-12-05): an iGPU listed twice by two drivers, a
    /// discrete card after it, llvmpipe last; vkd3d-proton takes the card.
    #[test]
    fn the_card_vkd3d_takes_comes_first() {
        let found = vec![
            (gpu("Intel", 1), DEVICE_TYPE_INTEGRATED),
            (gpu("Intel", 1), DEVICE_TYPE_INTEGRATED),
            (gpu("NVIDIA", 2), DEVICE_TYPE_DISCRETE),
            (gpu("llvmpipe", 3), DEVICE_TYPE_CPU),
        ];
        let names = |v: Vec<Adapter>| v.into_iter().map(|a| a.name).collect::<Vec<_>>();
        assert_eq!(names(order(found.clone(), None, None)), ["NVIDIA", "Intel"]);
        assert_eq!(names(order(found.clone(), Some(0), None)), ["Intel", "NVIDIA"], "VKD3D_VULKAN_DEVICE");
        assert_eq!(names(order(found, None, Some("Intel".into()))), ["Intel", "NVIDIA"], "VKD3D_FILTER_DEVICE_NAME");
    }
}
