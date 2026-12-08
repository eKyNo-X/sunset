//! Step 0 of native DLSS: does the driver's NGX Vulkan (`libnvidia-ngx.so.1`)
//! initialise, and make a feature, on the VkDevice native vkd3d-proton made?
//! D3D12 device on vkd3d-proton -> `ID3D12DXVKInteropDevice1` -> Vulkan
//! handles -> NGX's extension requirements, `Init_ProjectID_Ext`,
//! capability parameters, the parameter table's layout, then `CreateFeature`
//! for ray reconstruction (built into the driver) and SuperSampling on a
//! D3D12 list's Vulkan command buffer, which is then executed and waited.
//!
//! No NGX header is used: the signatures are the driver's exports as read
//! from their code (objdump, 620.73.04), the D3D12 ones in post-merge's
//! `sunset-gpu/src/dlss.rs`, and public-SDK recall where marked "supposed".
//!
//! ```text
//! SUNSET_LIB=<sunset-deps/lib> cargo run --example ngx_check -- <app-data folder> [ext|init|create]
//! ```
//! A GPU test: offline (NGX can start its updater), under the card lock.

extern crate sunset_linux_gfx;

use std::ffi::{CStr, c_char, c_void};
use std::io::Write;

use sunset_linux_gfx::dl::Library;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::core::{GUID, Interface};

macro_rules! say {
    ($($t:tt)*) => {{ println!($($t)*); let _ = std::io::stdout().flush(); }};
}

/// `ID3D12DXVKInteropDevice1` (vkd3d_device_vkd3d_ext.idl).
const IID_INTEROP1: GUID = GUID::from_u128(0x902d8115_59eb_4406_9518_fe00f991ee65);
// Its table (device_vkd3d_ext.c, d3d12_dxvk_interop_device_vtbl).
const GET_INSTANCE_EXTENSIONS: usize = 4;
const GET_DEVICE_EXTENSIONS: usize = 5;
const GET_VULKAN_HANDLES: usize = 7;
const BEGIN_VK_INTEROP: usize = 16;
const END_VK_INTEROP: usize = 17;

const NGX_VERSION_API: u32 = 0x15;
const FEATURE_SUPER_SAMPLING: i32 = 1;
/// `NVSDK_NGX_Feature_RayReconstruction` (supposed: SDK recall).
const FEATURE_RAY_RECONSTRUCTION: i32 = 13;
/// `NVSDK_NGX_Feature_FrameGeneration` (`nvsdk_ngx_defs.h`, SDK 310.9.16).
const FEATURE_FRAME_GENERATION: i32 = 11;
/// `VK_FORMAT_B8G8R8A8_UNORM`, the window's format here; `NGX_CHECK_FG_FORMAT` names another.
const VK_FORMAT_B8G8R8A8_UNORM: u32 = 44;
const PROJECT: &CStr = c"6e0c1f52-5b0a-4c1e-9d63-2f1a7c9b4d10";

type Ptr = *mut c_void;
type Gipa = unsafe extern "C" fn(Ptr, *const c_char) -> Ptr;
type LogCallback = unsafe extern "C" fn(*const c_char, u32, i32);

/// `NVSDK_NGX_FeatureCommonInfo` (post-merge's `CommonInfo`; paths are wchar_t, 32-bit here).
#[repr(C)]
struct CommonInfo {
    paths: *const *const u32,
    path_count: u32,
    internal: Ptr,
    log: Option<LogCallback>,
    log_level: u32,
    other_sinks_off: bool,
}

/// `NVSDK_NGX_FeatureDiscoveryInfo` with a project identifier (supposed:
/// SDK recall; the driver reads the feature at +4, checked against 0x12).
#[repr(C)]
struct DiscoveryInfo {
    version: u32,
    feature: i32,
    identifier_type: u32,
    project: *const c_char,
    engine: i32,
    engine_version: *const c_char,
    data_path: *const u32,
    info: *const CommonInfo,
}

/// `VkExtensionProperties`.
#[repr(C)]
struct ExtensionProperties {
    name: [c_char; 256],
    spec: u32,
}

/// `NVSDK_NGX_FeatureRequirement` (supposed).
#[repr(C)]
struct FeatureRequirement {
    supported: u32,
    min_hw_architecture: u32,
    min_os: [u8; 255],
}

/// sunset-linux-gfx hands vkd3d-proton sunset-linux-rt's `SetEvent`; this check links
/// without sunset-linux-rt and waits its fence with a null event (a blocking wait).
#[unsafe(no_mangle)]
extern "system" fn SetEvent(_handle: Ptr) -> i32 {
    0
}

unsafe extern "C" fn ngx_log(message: *const c_char, level: u32, feature: i32) {
    if !message.is_null() {
        // SAFETY: NGX passes a terminated string valid for the call.
        let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
        say!("  [ngx l{level} f{feature}] {}", text.trim_end());
    }
}

fn wide32(s: &str) -> Vec<u32> {
    s.chars().map(|c| c as u32).chain(Some(0)).collect()
}

fn code(r: u32) -> String {
    let name = match r {
        1 => "Success",
        0xBAD0_0000 => "Fail",
        0xBAD0_0001 => "FeatureNotSupported",
        0xBAD0_0002 => "PlatformError",
        0xBAD0_0003 => "FeatureAlreadyExists",
        0xBAD0_0004 => "FeatureNotFound",
        0xBAD0_0005 => "InvalidParameter",
        0xBAD0_0007 => "NotInitialized",
        0xBAD0_000A => "MissingInput",
        0xBAD0_000B => "UnableToInitializeFeature",
        0xBAD0_000C => "OutOfDate",
        0xBAD0_000D => "OutOfGPUMemory",
        0xBAD0_000F => "UnableToWriteToAppDataPath",
        0xBAD0_0010 => "UnsupportedParameter",
        0xBAD0_0011 => "Denied",
        0xBAD0_0012 => "NotImplemented",
        _ => "?",
    };
    format!("{r:#x} ({name}, names supposed)")
}

fn ok(r: u32) -> bool {
    r & 0xFFF0_0000 != 0xBAD0_0000
}

/// An NGX parameter object, called through its table: Itanium places
/// overloads in declared order (post-merge's second `LAYOUTS` entry).
struct Map(Ptr);
const SET_U64: usize = 0;
const SET_F32: usize = 1;
const SET_U32: usize = 3;
const SET_I32: usize = 4;
const SET_PTR: usize = 7;
const GET_U64: usize = 8;
const GET_F32: usize = 9;
const GET_U32: usize = 11;
const GET_I32: usize = 12;
const GET_PTR: usize = 15;

impl Map {
    fn slot(&self, i: usize) -> usize {
        // SAFETY: a live NGX parameter object; its table has 17 entries.
        unsafe { (*(self.0 as *const *const usize)).add(i).read() }
    }
    fn set_u32(&self, i: usize, name: &CStr, v: u32) {
        // SAFETY: an integer overload of `Set` (u32 or i32: same registers).
        let f: unsafe extern "C" fn(Ptr, *const c_char, u32) = unsafe { std::mem::transmute(self.slot(i)) };
        unsafe { f(self.0, name.as_ptr(), v) }
    }
    fn set_u64(&self, i: usize, name: &CStr, v: u64) {
        // SAFETY: a 64-bit `Set` overload (u64 or pointer).
        let f: unsafe extern "C" fn(Ptr, *const c_char, u64) = unsafe { std::mem::transmute(self.slot(i)) };
        unsafe { f(self.0, name.as_ptr(), v) }
    }
    fn set_f32(&self, name: &CStr, v: f32) {
        // SAFETY: `Set(const char*, float)`.
        let f: unsafe extern "C" fn(Ptr, *const c_char, f32) = unsafe { std::mem::transmute(self.slot(SET_F32)) };
        unsafe { f(self.0, name.as_ptr(), v) }
    }
    /// A `Get` overload into eight bytes: (result, value).
    fn get(&self, i: usize, name: &CStr) -> (u32, u64) {
        let mut out = 0u64;
        // SAFETY: every `Get` overload writes at most eight bytes.
        let f: unsafe extern "C" fn(Ptr, *const c_char, *mut u64) -> u32 = unsafe { std::mem::transmute(self.slot(i)) };
        let r = unsafe { f(self.0, name.as_ptr(), &mut out) };
        (r, out)
    }
}

struct Ngx {
    lib: Library,
}

impl Ngx {
    fn f<F: Copy>(&self, name: &CStr) -> F {
        // SAFETY: the caller names the export's type (module comment).
        unsafe { self.lib.func::<F>(name) }.unwrap_or_else(|| panic!("libnvidia-ngx has no {name:?}"))
    }
}

/// Calls the interop table's entry `i` as `F`.
unsafe fn slot<F: Copy>(object: Ptr, i: usize) -> F {
    // SAFETY: the caller's object and index from vkd3d's table.
    unsafe { std::mem::transmute_copy(&(*(object as *const *const usize)).add(i).read()) }
}

fn names(list: &[*const c_char]) -> Vec<String> {
    // SAFETY: vkd3d's terminated extension names.
    list.iter().map(|&p| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()).collect()
}

fn main() {
    let dir = std::env::args().nth(1).expect("app-data folder");
    let stage = std::env::args().nth(2).unwrap_or_else(|| "create".into());
    let stage = match stage.as_str() {
        "ext" => 0,
        "init" => 1,
        _ => 2,
    };
    // vkd3d-proton opens libvulkan.so.1 by soname: ours first, by path, so that it is the one.
    if let Some(d) = sunset_linux_gfx::dl::shared_dir() {
        let _ = Library::open(&d.join("libvulkan.so.1")).map(std::mem::forget);
    }
    // SAFETY: D3D12 objects made and used as the API says; raw calls into
    // vkd3d's interop table and NGX's exports with the types above.
    unsafe {
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).expect("D3D12CreateDevice");
        let device = device.unwrap();
        let mut interop: Ptr = std::ptr::null_mut();
        let hr = device.query(&IID_INTEROP1, &mut interop);
        say!("interop1 QueryInterface: {:#x}", hr.0);
        assert!(!interop.is_null());
        type Exts = unsafe extern "system" fn(Ptr, *mut u32, *mut *const c_char) -> i32;
        let list = |i: usize| {
            let f: Exts = slot(interop, i);
            let mut n = 0u32;
            f(interop, &mut n, std::ptr::null_mut());
            let mut v = vec![std::ptr::null(); n as usize];
            f(interop, &mut n, v.as_mut_ptr());
            names(&v)
        };
        let vk_instance_exts = list(GET_INSTANCE_EXTENSIONS);
        let vk_device_exts = list(GET_DEVICE_EXTENSIONS);
        say!("vkd3d instance extensions ({}): {}", vk_instance_exts.len(), vk_instance_exts.join(" "));
        say!("vkd3d device extensions: {}", vk_device_exts.len());
        let handles: unsafe extern "system" fn(Ptr, *mut Ptr, *mut Ptr, *mut Ptr) -> i32 = slot(interop, GET_VULKAN_HANDLES);
        let (mut inst, mut pd, mut dev) = (std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
        say!("GetVulkanHandles: {:#x} instance {inst:p}", handles(interop, &mut inst, &mut pd, &mut dev));
        say!("  physical {pd:p} device {dev:p}");
        let vulkan = Library::loaded(c"libvulkan.so.1").expect("libvulkan.so.1 loaded by vkd3d");
        let gipa: Gipa = vulkan.func(c"vkGetInstanceProcAddr").unwrap();
        let gdpa = gipa(inst, c"vkGetDeviceProcAddr".as_ptr());
        // What the physical device offers, to tell "not enabled" from "not there".
        type Enum = unsafe extern "C" fn(Ptr, *const c_char, *mut u32, *mut ExtensionProperties) -> i32;
        let enumerate: Enum = std::mem::transmute(gipa(inst, c"vkEnumerateDeviceExtensionProperties".as_ptr()));
        let mut n = 0;
        enumerate(pd, std::ptr::null(), &mut n, std::ptr::null_mut());
        let mut offered: Vec<ExtensionProperties> = (0..n).map(|_| std::mem::zeroed()).collect();
        enumerate(pd, std::ptr::null(), &mut n, offered.as_mut_ptr());
        let offered: Vec<String> = offered.iter().map(|e| CStr::from_ptr(e.name.as_ptr()).to_string_lossy().into_owned()).collect();
        let check = |what: &str, ext: &str| {
            let enabled = vk_device_exts.iter().chain(&vk_instance_exts).any(|e| e == ext);
            let there = offered.iter().any(|e| e == ext);
            say!("  {what} {ext}: {}", if enabled { "ENABLED by vkd3d" } else if there { "MISSING (offered by the GPU, not enabled)" } else { "MISSING (not offered)" });
        };

        let path = std::env::var("SUNSET_NGX").unwrap_or_else(|_| "/run/opengl-driver/lib/libnvidia-ngx.so.1".into());
        let ngx = Ngx { lib: Library::open(path.as_ref()).expect("libnvidia-ngx") };
        say!("NGX: {path}");
        type Required = unsafe extern "C" fn(*mut u32, *mut *const *const c_char, *mut u32, *mut *const *const c_char) -> u32;
        let (mut ni, mut li, mut nd, mut ld) = (0u32, std::ptr::null(), 0u32, std::ptr::null());
        let r = ngx.f::<Required>(c"NVSDK_NGX_VULKAN_RequiredExtensions")(&mut ni, &mut li, &mut nd, &mut ld);
        say!("RequiredExtensions: {}", code(r));
        for e in names(std::slice::from_raw_parts(li, ni as usize)) {
            check("instance", &e);
        }
        for e in names(std::slice::from_raw_parts(ld, nd as usize)) {
            check("device", &e);
        }
        let data = wide32(&dir);
        // SUNSET_NGX_MODEL_DIR: a folder holding the SR model (libnvidia-ngx-dlss.so.*, as NVIDIA ships it: NGX checks its
        // signature, so never a patchelf'd copy), searched as post-merge passes SUNSET_DLSS_PATH.
        let model = std::env::var("SUNSET_NGX_MODEL_DIR").ok().filter(|p| !p.trim().is_empty()).map(|p| wide32(&p));
        let model_paths: Vec<*const u32> = model.iter().map(|w| w.as_ptr()).collect();
        if let Ok(p) = std::env::var("SUNSET_NGX_MODEL_DIR") {
            say!("model folder: {p}");
        }
        let info = CommonInfo {
            paths: if model_paths.is_empty() { std::ptr::null() } else { model_paths.as_ptr() },
            path_count: model_paths.len() as u32,
            internal: std::ptr::null_mut(),
            log: Some(ngx_log),
            log_level: 2,
            other_sinks_off: false,
        };
        type DevReq = unsafe extern "C" fn(Ptr, Ptr, *const DiscoveryInfo, *mut u32, *mut *const ExtensionProperties) -> u32;
        type InstReq = unsafe extern "C" fn(*const DiscoveryInfo, *mut u32, *mut *const ExtensionProperties) -> u32;
        type FeatReq = unsafe extern "C" fn(Ptr, Ptr, *const DiscoveryInfo, *mut FeatureRequirement) -> u32;
        for feature in [FEATURE_SUPER_SAMPLING, FEATURE_RAY_RECONSTRUCTION, FEATURE_FRAME_GENERATION] {
            let d = DiscoveryInfo { version: NGX_VERSION_API, feature, identifier_type: 1, project: PROJECT.as_ptr(), engine: 0, engine_version: c"1.0".as_ptr(), data_path: data.as_ptr(), info: &info };
            let (mut n, mut p) = (0u32, std::ptr::null());
            let r = ngx.f::<InstReq>(c"NVSDK_NGX_VULKAN_GetFeatureInstanceExtensionRequirements")(&d, &mut n, &mut p);
            say!("feature {feature}: instance requirements {} count {n}", code(r));
            let (mut n, mut p) = (0u32, std::ptr::null());
            let r = ngx.f::<DevReq>(c"NVSDK_NGX_VULKAN_GetFeatureDeviceExtensionRequirements")(inst, pd, &d, &mut n, &mut p);
            say!("feature {feature}: device requirements {} count {n}", code(r));
            if ok(r) && !p.is_null() {
                for e in std::slice::from_raw_parts(p, n as usize) {
                    check("feature device", &CStr::from_ptr(e.name.as_ptr()).to_string_lossy());
                }
            }
            let mut req: FeatureRequirement = std::mem::zeroed();
            let r = ngx.f::<FeatReq>(c"NVSDK_NGX_VULKAN_GetFeatureRequirements")(inst, pd, &d, &mut req);
            say!("feature {feature}: requirements {} supported {} min arch {:#x}", code(r), req.supported, req.min_hw_architecture);
        }
        if stage < 1 {
            return;
        }

        // Init_ProjectID_Ext(project, engine, engine version, data path, instance,
        // physical, device, gipa, gdpa, version, info): read from its code.
        type Init = unsafe extern "C" fn(*const c_char, i32, *const c_char, *const u32, Ptr, Ptr, Ptr, Gipa, Ptr, u32, *const CommonInfo) -> u32;
        say!("Init_ProjectID_Ext ...");
        let r = ngx.f::<Init>(c"NVSDK_NGX_VULKAN_Init_ProjectID_Ext")(PROJECT.as_ptr(), 0, c"1.0".as_ptr(), data.as_ptr(), inst, pd, dev, gipa, gdpa, NGX_VERSION_API, &info);
        say!("Init_ProjectID_Ext on vkd3d's device: {}", code(r));
        if !ok(r) {
            return;
        }
        type GetParams = unsafe extern "C" fn(*mut Ptr) -> u32;
        type Destroy = unsafe extern "C" fn(Ptr) -> u32;
        let allocate = ngx.f::<GetParams>(c"NVSDK_NGX_VULKAN_AllocateParameters");
        let destroy = ngx.f::<Destroy>(c"NVSDK_NGX_VULKAN_DestroyParameters");
        // Layout probe: set then get, each kind, on a map of our own.
        let mut p = std::ptr::null_mut();
        say!("AllocateParameters: {}", code(allocate(&mut p)));
        let m = Map(p);
        m.set_u32(SET_U32, c"probe.u32", 0x1234_5678);
        m.set_u32(SET_I32, c"probe.i32", (-7i32) as u32);
        m.set_f32(c"probe.f32", 2.5);
        m.set_u64(SET_U64, c"probe.u64", 0x1122_3344_5566_7788);
        m.set_u64(SET_PTR, c"probe.ptr", 0xdead_beef_0000);
        let probes = [
            ("u32 3/11", m.get(GET_U32, c"probe.u32"), 0x1234_5678u64),
            ("i32 4/12", m.get(GET_I32, c"probe.i32"), (-7i32) as u32 as u64),
            ("f32 1/9", m.get(GET_F32, c"probe.f32"), 2.5f32.to_bits() as u64),
            ("u64 0/8", m.get(GET_U64, c"probe.u64"), 0x1122_3344_5566_7788),
            ("ptr 7/15", m.get(GET_PTR, c"probe.ptr"), 0xdead_beef_0000),
        ];
        for (what, (r, v), want) in probes {
            let v = if what.starts_with("u64") || what.starts_with("ptr") { v } else { v & 0xFFFF_FFFF };
            say!("layout probe {what}: {} value {v:#x} {}", code(r), if v == want { "MATCH" } else { "differs" });
        }
        say!("layout probe missing name: {}", code(m.get(GET_U32, c"probe.none").0));
        destroy(p);

        let mut caps = std::ptr::null_mut();
        let r = ngx.f::<GetParams>(c"NVSDK_NGX_VULKAN_GetCapabilityParameters")(&mut caps);
        say!("GetCapabilityParameters: {}", code(r));
        if ok(r) && !caps.is_null() {
            let c = Map(caps);
            for name in [
                c"SuperSampling.Available",
                c"SuperSampling.NeedsUpdatedDriver",
                c"SuperSampling.FeatureInitResult",
                c"SuperSamplingDenoising.Available",
                c"SuperSamplingDenoising.NeedsUpdatedDriver",
                c"SuperSamplingDenoising.FeatureInitResult",
                c"SuperSamplingDenoising.MinDriverVersionMajor",
                c"SuperSamplingDenoising.MinDriverVersionMinor",
                c"FrameGeneration.Available",
                c"FrameGeneration.NeedsUpdatedDriver",
                c"FrameGeneration.FeatureInitResult",
                c"FrameGeneration.MinDriverVersionMajor",
                c"FrameGeneration.MinDriverVersionMinor",
                c"DLSSG.MultiFrameCountMax",
            ] {
                let (r, v) = c.get(GET_I32, name);
                say!("  {}: {} -> {:#x}", name.to_string_lossy(), code(r), v as u32);
            }
            destroy(caps);
        }

        type Create = unsafe extern "C" fn(Ptr, i32, Ptr, *mut Ptr) -> u32;
        type Release = unsafe extern "C" fn(Ptr) -> u32;
        // Shutdown1(device, out): Shutdown passes a local int's address in that place (read); its meaning is supposed.
        type Shutdown1 = unsafe extern "C" fn(Ptr, *mut u32) -> u32;
        if stage >= 2 {
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
            let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let cl: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
            let begin: unsafe extern "system" fn(Ptr, Ptr, *mut Ptr) -> i32 = slot(interop, BEGIN_VK_INTEROP);
            let end: unsafe extern "system" fn(Ptr, Ptr) -> i32 = slot(interop, END_VK_INTEROP);
            let mut cmd = std::ptr::null_mut();
            say!("BeginVkCommandBufferInterop: {:#x} cmd {cmd:p}", begin(interop, cl.as_raw(), &mut cmd));
            let create = ngx.f::<Create>(c"NVSDK_NGX_VULKAN_CreateFeature");
            let mut made = Vec::new();
            for feature in [FEATURE_RAY_RECONSTRUCTION, FEATURE_SUPER_SAMPLING, FEATURE_FRAME_GENERATION] {
                let mut p = std::ptr::null_mut();
                allocate(&mut p);
                let m = Map(p);
                if feature == FEATURE_FRAME_GENERATION {
                    // NGX_VK_CREATE_DLSSG (nvsdk_ngx_helpers_dlssg_vk.h): node masks, the window's size and format;
                    // the render size as the D3D12 caller (sunset-gpu dlssfg.rs) gives it.
                    let format = std::env::var("NGX_CHECK_FG_FORMAT").ok().and_then(|v| v.parse().ok()).unwrap_or(VK_FORMAT_B8G8R8A8_UNORM);
                    for (n, v) in [(c"CreationNodeMask", 1), (c"VisibilityNodeMask", 1), (c"Width", 1920), (c"Height", 1080), (c"DLSSG.BackbufferFormat", format), (c"DLSSG.InternalWidth", 1280), (c"DLSSG.InternalHeight", 720), (c"DLSSG.DynamicResolution", 0)] {
                        m.set_u32(SET_U32, n, v);
                    }
                    let mut h = std::ptr::null_mut();
                    say!("CreateFeature({feature}) format {format} ...");
                    let r = create(cmd, feature, p, &mut h);
                    say!("CreateFeature({feature}) on vkd3d's command buffer: {} handle {h:p}", code(r));
                    made.push((ok(r) && !h.is_null()).then_some(h).map(|h| (h, p)).unwrap_or((std::ptr::null_mut(), p)));
                    continue;
                }
                for (n, v) in [(c"CreationNodeMask", 1), (c"VisibilityNodeMask", 1), (c"Width", 1280), (c"Height", 720), (c"OutWidth", 1920), (c"OutHeight", 1080)] {
                    m.set_u32(SET_U32, n, v);
                }
                // MaxQuality; IsHDR | MVLowRes; RR: DLUnified, unpacked roughness, linear depth (values supposed).
                for (n, v) in [(c"PerfQualityValue", 2), (c"DLSS.Feature.Create.Flags", 3), (c"DLSS.Enable.Output.Subrects", 0), (c"DLSS.Denoise.Mode", 1), (c"DLSS.Roughness.Mode", 0), (c"DLSS.Use.HW.Depth", 0)] {
                    m.set_u32(SET_I32, n, v);
                }
                let mut h = std::ptr::null_mut();
                say!("CreateFeature({feature}) ...");
                let r = create(cmd, feature, p, &mut h);
                say!("CreateFeature({feature}) on vkd3d's command buffer: {} handle {h:p}", code(r));
                made.push((ok(r) && !h.is_null()).then_some(h).map(|h| (h, p)).unwrap_or((std::ptr::null_mut(), p)));
            }
            say!("EndVkCommandBufferInterop: {:#x}", end(interop, cl.as_raw()));
            cl.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(cl.cast().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, windows::Win32::Foundation::HANDLE::default()).unwrap();
            say!("list executed and waited; device removed reason {:?}", device.GetDeviceRemovedReason());
            let release = ngx.f::<Release>(c"NVSDK_NGX_VULKAN_ReleaseFeature");
            for (h, p) in made {
                if !h.is_null() {
                    say!("ReleaseFeature: {}", code(release(h)));
                }
                say!("DestroyParameters: {}", code(destroy(p)));
            }
        }
        let mut out = 0u32;
        say!("Shutdown1: {} out {out}", code(ngx.f::<Shutdown1>(c"NVSDK_NGX_VULKAN_Shutdown1")(dev, &mut out)));
        let release: unsafe extern "system" fn(Ptr) -> u32 = slot(interop, 2);
        release(interop);
        say!("done");
    }
}
