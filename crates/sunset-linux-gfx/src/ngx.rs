//! `_nvngx.dll`, NVIDIA's NGX core as a D3D12 program calls it, over the
//! driver's NGX for Vulkan (`libnvidia-ngx.so.1`) on the VkDevice native
//! vkd3d-proton made: DLSS Super Resolution for any caller of NGX's D3D12
//! API (post-merge's `sunset_gpu::dlss` loads `_nvngx.dll` with
//! `LoadLibraryW` and finds its seven functions with `GetProcAddress`;
//! larp/CNF-style callers and a Streamline-free path do the same). Nothing
//! here knows the engine: these are NGX's D3D12 semantics.
//!
//! - **Device**: `Init_ProjectID`'s `ID3D12Device` is vkd3d-proton's; its
//!   `ID3D12DXVKInteropDevice1` (`vkd3d_device_vkd3d_ext.idl`, table in
//!   declared order) gives the VkInstance, VkPhysicalDevice and VkDevice,
//!   and NGX is initialised on them (`NVSDK_NGX_VULKAN_Init_ProjectID_Ext`,
//!   signature read from its code: run `ngx-check/create-sr-02`).
//! - **Strings**: the caller's `wchar_t` is UTF-16 (Windows'), NGX's on
//!   Linux is 32 bits: the data path and `NVSDK_NGX_FeatureCommonInfo`'s
//!   path list are widened (copies kept for the process: NGX reads the
//!   model folder after init returns). The log callback is SysV on both
//!   sides and passed as it is.
//! - **Command lists**: `CreateFeature` and `EvaluateFeature` record into
//!   the D3D12 list's own VkCommandBuffer, between vkd3d-proton's
//!   `BeginVkCommandBufferInterop` (which ends any render pass and makes the
//!   list bind all its state again at its next draw or dispatch,
//!   `device_vkd3d_ext.c`) and `EndVkCommandBufferInterop`, asked again at
//!   every call (never kept). No layout is changed: resources are in the
//!   D3D12 state the caller put them in, whose Vulkan layout vkd3d-proton
//!   answers (`GetVulkanImageLayout`: an input in a read state is in the
//!   image's common layout, `GENERAL` for colour images, an output in
//!   `UNORDERED_ACCESS` is `GENERAL`; logged at each resource's first
//!   use). A global memory barrier (all commands, writes to reads and
//!   writes) is recorded before and after NGX's commands: D3D12 callers
//!   leave NGX's own hazards to NGX, which on Vulkan does not know what
//!   the D3D12 list did around it.
//! - **Parameters**: NGX's parameter object is a C++ interface (17 entries,
//!   declared order on this ABI: `Set` u64, f32, f64, u32, i32, D3D11,
//!   D3D12, pointer, the same eight `Get`, `Reset`; measured in
//!   `ngx-check`). The caller gets a wrapper of ours with that table: every
//!   entry is forwarded to NGX's object but `Set`/`Get` of a D3D12
//!   resource, kept in the wrapper by name (never dereferenced when set:
//!   a caller's layout probe may pass anything there). At `CreateFeature`
//!   and `EvaluateFeature` each such name is given to NGX as an
//!   `NVSDK_NGX_Resource_VK` (image view, image, subresource range, format,
//!   size; layout as kyty's `dlss.h` declares it, 56 bytes, asserted)
//!   through the pointer overload; a null resource stays a null pointer.
//!   NGX's capability callbacks (`DLSSOptimalSettingsCallback`,
//!   `DLSSGetStatsCallback`) are handed out as ours, which unwrap.
//! - **Views**: one per (resource, VkImage, format), its resource held
//!   (a COM reference) for the view's life so that neither can be freed and
//!   its handle reused under it; a view goes 64 evaluations after its last
//!   use, or when the last feature is released (NGX's contract: every list
//!   that used a feature has run by then).
//! - **Features**: Super Resolution (feature 1) and frame generation
//!   (feature 11, DLSS-G): NGX's Vulkan frame generation takes the same
//!   named inputs and outputs as its D3D12 one (`nvsdk_ngx_helpers_dlssg_vk.h`,
//!   SDK 310.9.16) and presents nothing itself: the caller generates into
//!   textures and presents them (post-merge's `sunset_gpu::dlssfg`). Its
//!   model (`libnvidia-ngx-dlssg.so.*`, NVIDIA's SDK) is searched where the
//!   SR one is. The one D3D12-only value, `DLSSG.BackbufferFormat` (a
//!   `DXGI_FORMAT`), is given to NGX as the matching `VkFormat` at
//!   `CreateFeature`. Ray Reconstruction (feature 13, `libnvidia-ngx-dlssd.so.*`)
//!   is passed to NGX as the others; its named guides are D3D12 resources
//!   like the rest. (An earlier note: a model NixOS breaks the signature of
//!   answered `FeatureNotSupported`; NGX's capability answer now says it.)
//! - **Descriptor heap**: with vkd3d-proton's `VK_EXT_descriptor_heap`
//!   path (its default on this driver since de580e7), DLSS's kernels write
//!   nothing once any application heap has been bound on the device, in an
//!   earlier submission too: Evaluate succeeds and the output keeps what it
//!   had (runs `ngx-check/dlss-07`, `dlss-09`: output cleared before each
//!   evaluation, still cleared after the sixth). A fresh command buffer
//!   for the interop (a vkd3d-proton patch,
//!   `tools/linux/vkd3d-proton/interop-sequence.patch`, build `lib-dlss`:
//!   the split logged at every NGX call in `dlss-12`, nothing written) and,
//!   on top of it, one command buffer per submission (`dlss-06`, same
//!   shape) do not change it. Supposed cause: NGX's CUDA kernels address
//!   textures by `vkGetImageViewHandleNVX` handles, which index the
//!   driver's own pool, while with heaps vkd3d-proton's own CUDA path uses
//!   heap indices (`vkGetDeviceCombinedImageSamplerIndexNVX`,
//!   `device_vkd3d_ext.c`). With `VKD3D_CONFIG=no_descriptor_heap`
//!   (descriptor buffers) DLSS is right (`dlss-08`). `Init` therefore
//!   refuses (`PlatformError`, said why) where the interop's enabled
//!   extensions list `VK_EXT_descriptor_heap`; `SUNSET_NGX_HEAP=1` tries
//!   anyway.
//! //! - **libnvidia-ml**: the SR model dlopens `libnvidia-ml.so.1` by soname
//!   and crashes where the loader does not find it (NixOS: nothing in a
//!   system folder). It is opened here first, by its full path, from the
//!   folder `libnvidia-ngx.so.1` was loaded from (`dladdr`), else
//!   `/run/opengl-driver/lib`: the model's dlopen then finds it loaded.
//!
//! `SUNSET_NGX`: the driver's NGX library (a file), else
//! `/run/opengl-driver/lib/libnvidia-ngx.so.1`, else the bare name; `off`
//! makes `Init` answer `PlatformError` (the caller then runs without DLSS).

use std::ffi::{CStr, CString, c_char, c_void};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed};
use std::sync::{Mutex, OnceLock};

use windows::Win32::Graphics::Direct3D12::{D3D12_RESOURCE_DIMENSION_TEXTURE2D, ID3D12Resource};
use windows_core::Interface;

use crate::dl::Library;

type Ptr = *mut c_void;

// NGX results (`nvsdk_ngx_defs.h`).
const NGX_SUCCESS: u32 = 1;
const NGX_FAIL: u32 = 0xBAD0_0000;
const NGX_FEATURE_NOT_SUPPORTED: u32 = 0xBAD0_0001;
const NGX_PLATFORM_ERROR: u32 = 0xBAD0_0002;
const NGX_INVALID_PARAMETER: u32 = 0xBAD0_0005;
const NGX_NOT_INITIALIZED: u32 = 0xBAD0_0007;
const FEATURE_SUPER_SAMPLING: i32 = 1;
const FEATURE_FRAME_GENERATION: i32 = 11;
/// Ray Reconstruction (`NVSDK_NGX_Feature_SuperSamplingDenoising`): its model is
/// `libnvidia-ngx-dlssd.so.*` (NVIDIA's SDK), searched where the SR one is.
const FEATURE_RAY_RECONSTRUCTION: i32 = 13;

fn succeeded(result: u32) -> bool {
    result & 0xFFF0_0000 != 0xBAD0_0000
}

// `ID3D12DXVKInteropDevice1`'s table (IUnknown, then the IDL's order).
const IID_INTEROP1: windows::core::GUID = windows::core::GUID::from_u128(0x902d8115_59eb_4406_9518_fe00f991ee65);
const RELEASE: usize = 2;
const ADD_REF: usize = 1;
const GET_DEVICE_EXTENSIONS: usize = 5;
const GET_VULKAN_HANDLES: usize = 7;
const GET_VULKAN_IMAGE_LAYOUT: usize = 9;
const GET_VULKAN_RESOURCE_INFO1: usize = 13;
const BEGIN_VK_INTEROP: usize = 16;
const END_VK_INTEROP: usize = 17;

// Vulkan (Khronos headers).
const STRUCTURE_MEMORY_BARRIER: u32 = 46;
const STRUCTURE_IMAGE_VIEW_CREATE_INFO: u32 = 15;
const STRUCTURE_IMAGE_VIEW_USAGE_CREATE_INFO: u32 = 1_000_117_002;
const VIEW_TYPE_2D: u32 = 1;
const ASPECT_COLOR: u32 = 1;
const ASPECT_DEPTH: u32 = 2;
const USAGE_SAMPLED: u32 = 0x4;
const USAGE_STORAGE: u32 = 0x8;
const STAGE_ALL_COMMANDS: u32 = 0x0001_0000;
const ACCESS_MEMORY_READ: u32 = 0x8000;
const ACCESS_MEMORY_WRITE: u32 = 0x1_0000;
const FORMAT_UNDEFINED: i32 = 0;

// D3D12 states the layouts are logged for.
const STATE_UNORDERED_ACCESS: u32 = 0x8;
const STATE_NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;

type Gipa = unsafe extern "C" fn(Ptr, *const c_char) -> Ptr;
type LogCallback = unsafe extern "C" fn(*const c_char, u32, i32);

/// `NVSDK_NGX_FeatureCommonInfo`, the caller's (UTF-16 paths).
#[repr(C)]
pub struct CommonInfo16 {
    pub paths: *const *const u16,
    pub path_count: u32,
    pub internal: Ptr,
    pub log: Option<LogCallback>,
    pub log_level: u32,
    pub other_sinks_off: bool,
}

/// The same, as NGX on Linux reads it (32-bit `wchar_t`).
#[repr(C)]
struct CommonInfo32 {
    paths: *const *const u32,
    path_count: u32,
    internal: Ptr,
    log: Option<LogCallback>,
    log_level: u32,
    other_sinks_off: bool,
}

/// `VkImageSubresourceRange`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct SubresourceRange {
    aspect: u32,
    base_mip: u32,
    mips: u32,
    base_layer: u32,
    layers: u32,
}

/// `NVSDK_NGX_Resource_VK` with its image view variant (kyty's `dlss.h`,
/// which declares NGX's header layout: view, image, range, format, width,
/// height, type 0 for an image view, read-write).
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct ResourceVk {
    view: u64,
    image: u64,
    range: SubresourceRange,
    format: i32,
    width: u32,
    height: u32,
    kind: i32,
    read_write: bool,
}
const _: () = assert!(size_of::<ResourceVk>() == 56);
const _: () = assert!(size_of::<CommonInfo32>() == 40);

/// `VkImageViewCreateInfo`.
#[repr(C)]
struct ImageViewCreateInfo {
    s_type: u32,
    next: *const c_void,
    flags: u32,
    image: u64,
    view_type: u32,
    format: i32,
    components: [u32; 4],
    range: SubresourceRange,
}

/// `VkImageViewUsageCreateInfo`.
#[repr(C)]
struct ImageViewUsageCreateInfo {
    s_type: u32,
    next: *const c_void,
    usage: u32,
}

/// `VkMemoryBarrier`.
#[repr(C)]
struct MemoryBarrier {
    s_type: u32,
    next: *const c_void,
    src: u32,
    dst: u32,
}

type CreateImageView = unsafe extern "C" fn(Ptr, *const ImageViewCreateInfo, *const c_void, *mut u64) -> i32;
type DestroyImageView = unsafe extern "C" fn(Ptr, u64, *const c_void);
type CmdPipelineBarrier =
    unsafe extern "C" fn(Ptr, u32, u32, u32, u32, *const MemoryBarrier, u32, *const c_void, u32, *const c_void);

// NGX for Vulkan's exports (signatures read from their code, 620.73.04, and
// kyty's `dlss.cpp`).
type VkInit = unsafe extern "C" fn(
    *const c_char,
    i32,
    *const c_char,
    *const u32,
    Ptr,
    Ptr,
    Ptr,
    Gipa,
    Ptr,
    u32,
    *const CommonInfo32,
) -> u32;
type VkShutdown1 = unsafe extern "C" fn(Ptr, *mut u32) -> u32;
type VkGetParams = unsafe extern "C" fn(*mut Ptr) -> u32;
type VkDestroyParams = unsafe extern "C" fn(Ptr) -> u32;
type VkCreate = unsafe extern "C" fn(Ptr, i32, Ptr, *mut Ptr) -> u32;
type VkEvaluate = unsafe extern "C" fn(Ptr, Ptr, Ptr, Ptr) -> u32;
type VkRelease = unsafe extern "C" fn(Ptr) -> u32;

/// The driver's NGX for Vulkan, loaded once.
struct Core {
    init: VkInit,
    shutdown1: VkShutdown1,
    capability: VkGetParams,
    allocate: VkGetParams,
    destroy: VkDestroyParams,
    create: VkCreate,
    evaluate: VkEvaluate,
    release: VkRelease,
    path: PathBuf,
}

static CORE: OnceLock<Result<Core, String>> = OnceLock::new();

unsafe extern "C" {
    fn dladdr(address: *const c_void, info: *mut DlInfo) -> i32;
}

/// `Dl_info`.
#[repr(C)]
struct DlInfo {
    file: *const c_char,
    base: Ptr,
    symbol: *const c_char,
    address: Ptr,
}

/// The folder of the shared object holding `address`.
fn folder_of(address: *const c_void) -> Option<PathBuf> {
    let mut info = DlInfo { file: std::ptr::null(), base: std::ptr::null_mut(), symbol: std::ptr::null(), address: std::ptr::null_mut() };
    // SAFETY: any address; dladdr only reads the loader's tables.
    if unsafe { dladdr(address, &mut info) } == 0 || info.file.is_null() {
        return None;
    }
    // SAFETY: the loader's terminated path of a loaded object.
    let file = unsafe { CStr::from_ptr(info.file) }.to_string_lossy().into_owned();
    let path = std::fs::canonicalize(&file).unwrap_or_else(|_| PathBuf::from(file));
    path.parent().map(Path::to_path_buf)
}

/// Opens `libnvidia-ml.so.1` by its full path before NGX loads a model
/// (module comment): from NGX's own folder, else `/run/opengl-driver/lib`.
fn open_nvml(ngx_folder: Option<&Path>) {
    if Library::loaded(c"libnvidia-ml.so.1").is_some() {
        return;
    }
    let mut tried = Vec::new();
    for dir in ngx_folder.into_iter().chain([Path::new("/run/opengl-driver/lib")]) {
        let path = dir.join("libnvidia-ml.so.1");
        match Library::open(&path) {
            Ok(_) => {
                tracing::debug!(path = %path.display(), "NGX: libnvidia-ml opened by its path for the DLSS model");
                return;
            }
            Err(e) => tried.push(e),
        }
    }
    tracing::warn!(tried = tried.join("; "), "NGX: libnvidia-ml.so.1 not found; the DLSS model may fail to load");
}

fn load_core() -> Result<Core, String> {
    let named = std::env::var_os("SUNSET_NGX").filter(|v| !v.is_empty());
    if named.as_deref().is_some_and(|v| v == "off") {
        return Err("SUNSET_NGX=off".to_owned());
    }
    let candidates: Vec<PathBuf> = match named {
        Some(v) => vec![PathBuf::from(v)],
        None => vec![PathBuf::from("/run/opengl-driver/lib/libnvidia-ngx.so.1"), PathBuf::from("libnvidia-ngx.so.1")],
    };
    let mut tried = Vec::new();
    let lib = candidates
        .iter()
        .find_map(|p| Library::open(p).map_err(|e| tried.push(e)).ok())
        .ok_or_else(|| format!("no NGX library ({})", tried.join("; ")))?;
    let f = |name: &CStr| lib.sym(name).ok_or_else(|| format!("{} has no {}", lib.path.display(), name.to_string_lossy()));
    let init = f(c"NVSDK_NGX_VULKAN_Init_ProjectID_Ext")?;
    let folder = folder_of(init);
    open_nvml(folder.as_deref());
    // SAFETY: the driver's exports, of the types above.
    let core = unsafe {
        Core {
            init: std::mem::transmute::<Ptr, VkInit>(init),
            shutdown1: std::mem::transmute::<Ptr, VkShutdown1>(f(c"NVSDK_NGX_VULKAN_Shutdown1")?),
            capability: std::mem::transmute::<Ptr, VkGetParams>(f(c"NVSDK_NGX_VULKAN_GetCapabilityParameters")?),
            allocate: std::mem::transmute::<Ptr, VkGetParams>(f(c"NVSDK_NGX_VULKAN_AllocateParameters")?),
            destroy: std::mem::transmute::<Ptr, VkDestroyParams>(f(c"NVSDK_NGX_VULKAN_DestroyParameters")?),
            create: std::mem::transmute::<Ptr, VkCreate>(f(c"NVSDK_NGX_VULKAN_CreateFeature")?),
            evaluate: std::mem::transmute::<Ptr, VkEvaluate>(f(c"NVSDK_NGX_VULKAN_EvaluateFeature")?),
            release: std::mem::transmute::<Ptr, VkRelease>(f(c"NVSDK_NGX_VULKAN_ReleaseFeature")?),
            path: folder.map_or_else(|| lib.path.clone(), |d| d.join(lib.path.file_name().unwrap_or_default())),
        }
    };
    Ok(core)
}

fn core() -> Result<&'static Core, &'static str> {
    CORE.get_or_init(load_core).as_ref().map_err(String::as_str)
}

/// Calls entry `i` of a COM object's table as `F`.
unsafe fn slot<F: Copy>(object: Ptr, i: usize) -> F {
    // SAFETY: the caller's live object and an index inside its table.
    unsafe { std::mem::transmute_copy(&(*(object as *const *const usize)).add(i).read()) }
}

fn add_ref(object: Ptr) {
    // SAFETY: IUnknown::AddRef of a live COM object.
    unsafe { slot::<unsafe extern "system" fn(Ptr) -> u32>(object, ADD_REF)(object) };
}

fn release(object: Ptr) {
    // SAFETY: IUnknown::Release of a COM object we hold a reference on.
    unsafe { slot::<unsafe extern "system" fn(Ptr) -> u32>(object, RELEASE)(object) };
}

/// A view of a caller's resource, the resource held.
struct View {
    resource: usize,
    image: u64,
    format: i32,
    read_write: bool,
    view: u64,
    last_use: u64,
}

/// The device NGX was initialised on.
struct Device {
    d3d12: usize,
    interop: usize,
    vk_device: usize,
    create_view: CreateImageView,
    destroy_view: DestroyImageView,
    barrier: CmdPipelineBarrier,
    views: Vec<View>,
    features: usize,
    evaluations: u64,
}

// SAFETY: COM and Vulkan handles, used under `DEVICE`'s lock.
unsafe impl Send for Device {}

static DEVICE: Mutex<Option<Device>> = Mutex::new(None);

fn device() -> std::sync::MutexGuard<'static, Option<Device>> {
    DEVICE.lock().unwrap_or_else(|e| e.into_inner())
}

/// A view goes this many evaluations after its last use.
const VIEW_AGE: u64 = 64;

impl Device {
    fn retire(&mut self, keep: impl Fn(&View) -> bool) {
        let (destroy, dev) = (self.destroy_view, self.vk_device as Ptr);
        self.views.retain(|v| {
            if keep(v) {
                return true;
            }
            // SAFETY: a view of ours on this device; no list still to run
            // uses it (module comment); then our reference on its resource.
            unsafe { destroy(dev, v.view, std::ptr::null()) };
            release(v.resource as Ptr);
            false
        });
    }

    /// The `NVSDK_NGX_Resource_VK` for `resource`, its view made if needed.
    fn describe(&mut self, name: &CStr, resource: Ptr, read_write: bool) -> Option<ResourceVk> {
        let interop = self.interop as Ptr;
        let (mut handle, mut offset, mut format) = (0u64, 0u64, FORMAT_UNDEFINED);
        // SAFETY: vkd3d-proton's interop entry, a resource of its device.
        let hr = unsafe {
            slot::<unsafe extern "system" fn(Ptr, Ptr, *mut u64, *mut u64, *mut i32) -> i32>(interop, GET_VULKAN_RESOURCE_INFO1)(
                interop,
                resource,
                &mut handle,
                &mut offset,
                &mut format,
            )
        };
        // SAFETY: the caller's live ID3D12Resource.
        let desc = unsafe { ID3D12Resource::from_raw_borrowed(&resource) }.map(|r| unsafe { r.GetDesc() });
        let Some(desc) = desc.filter(|d| d.Dimension == D3D12_RESOURCE_DIMENSION_TEXTURE2D) else {
            once_warn(&SAID_KIND, || format!("NGX: {} is not a 2D texture; given as no resource (said once)", name.to_string_lossy()));
            return None;
        };
        if hr < 0 || handle == 0 || format == FORMAT_UNDEFINED {
            once_warn(&SAID_INFO, || {
                format!(
                    "NGX: vkd3d-proton gave no image or format for {} ({hr:#x}, format {format}); given as no resource (said once)",
                    name.to_string_lossy()
                )
            });
            return None;
        }
        let aspect = if matches!(format, 124..=126 | 128..=130) { ASPECT_DEPTH } else { ASPECT_COLOR };
        let range = SubresourceRange { aspect, base_mip: 0, mips: 1, base_layer: 0, layers: 1 };
        let now = self.evaluations;
        let found = self
            .views
            .iter_mut()
            .find(|v| v.resource == resource as usize && v.image == handle && v.format == format && v.read_write == read_write);
        let view = match found {
            Some(v) => {
                v.last_use = now;
                v.view
            }
            None => {
                let usage = ImageViewUsageCreateInfo {
                    s_type: STRUCTURE_IMAGE_VIEW_USAGE_CREATE_INFO,
                    next: std::ptr::null(),
                    usage: if read_write { USAGE_STORAGE } else { USAGE_SAMPLED },
                };
                let info = ImageViewCreateInfo {
                    s_type: STRUCTURE_IMAGE_VIEW_CREATE_INFO,
                    next: (&raw const usage).cast(),
                    flags: 0,
                    image: handle,
                    view_type: VIEW_TYPE_2D,
                    format,
                    components: [0; 4],
                    range,
                };
                let mut view = 0u64;
                // SAFETY: vkCreateImageView on vkd3d-proton's device and image.
                let vr = unsafe { (self.create_view)(self.vk_device as Ptr, &info, std::ptr::null(), &mut view) };
                if vr != 0 || view == 0 {
                    once_warn(&SAID_VIEW, || format!("NGX: no image view for {} (VkResult {vr}); given as no resource (said once)", name.to_string_lossy()));
                    return None;
                }
                add_ref(resource);
                self.views.push(View { resource: resource as usize, image: handle, format, read_write, view, last_use: now });
                self.log_first_use(name, resource, desc.Format.0, format, read_write, [desc.Width as u32, desc.Height]);
                view
            }
        };
        Some(ResourceVk {
            view,
            image: handle,
            range,
            format,
            width: desc.Width as u32,
            height: desc.Height,
            kind: 0,
            read_write,
        })
    }

    /// A line for each of the first resources seen: formats, size and the
    /// Vulkan layout of the state such a parameter is given in.
    fn log_first_use(&self, name: &CStr, resource: Ptr, dxgi: i32, vk: i32, read_write: bool, size: [u32; 2]) {
        static SAID: AtomicU64 = AtomicU64::new(0);
        if SAID.fetch_add(1, Relaxed) >= 32 {
            return;
        }
        let interop = self.interop as Ptr;
        let state = if read_write { STATE_UNORDERED_ACCESS } else { STATE_NON_PIXEL_SHADER_RESOURCE };
        let mut layout = 0i32;
        // SAFETY: vkd3d-proton's interop entry, a resource of its device.
        unsafe {
            slot::<unsafe extern "system" fn(Ptr, Ptr, u32, *mut i32)>(interop, GET_VULKAN_IMAGE_LAYOUT)(interop, resource, state, &mut layout)
        };
        tracing::debug!(
            parameter = %name.to_string_lossy(),
            resource = format_args!("{resource:p}"),
            dxgi_format = dxgi,
            vk_format = vk,
            size = format_args!("{}x{}", size[0], size[1]),
            state = format_args!("{state:#x}"),
            vk_layout = layout,
            "NGX: a resource's first view"
        );
    }

    /// The list's VkCommandBuffer, a barrier recorded into it.
    fn begin(&self, list: Ptr) -> Option<Ptr> {
        let interop = self.interop as Ptr;
        let mut cmd = std::ptr::null_mut();
        // SAFETY: vkd3d-proton's interop entry on a list of its device.
        let hr = unsafe { slot::<unsafe extern "system" fn(Ptr, Ptr, *mut Ptr) -> i32>(interop, BEGIN_VK_INTEROP)(interop, list, &mut cmd) };
        if hr < 0 || cmd.is_null() {
            once_warn(&SAID_LIST, || format!("NGX: the list is not vkd3d-proton's ({hr:#x}); nothing recorded (said once)"));
            return None;
        }
        self.full_barrier(cmd);
        Some(cmd)
    }

    fn end(&self, list: Ptr, cmd: Ptr) {
        self.full_barrier(cmd);
        let interop = self.interop as Ptr;
        // SAFETY: as `begin`.
        unsafe { slot::<unsafe extern "system" fn(Ptr, Ptr) -> i32>(interop, END_VK_INTEROP)(interop, list) };
    }

    fn full_barrier(&self, cmd: Ptr) {
        let barrier = MemoryBarrier {
            s_type: STRUCTURE_MEMORY_BARRIER,
            next: std::ptr::null(),
            src: ACCESS_MEMORY_WRITE,
            dst: ACCESS_MEMORY_READ | ACCESS_MEMORY_WRITE,
        };
        // SAFETY: a recording command buffer of this device.
        unsafe {
            (self.barrier)(cmd, STAGE_ALL_COMMANDS, STAGE_ALL_COMMANDS, 0, 1, &barrier, 0, std::ptr::null(), 0, std::ptr::null())
        };
    }

    /// Gives NGX's object every D3D12 resource the caller set on `params`.
    fn translate(&mut self, params: &Params) {
        let mut set = params.resources.lock().unwrap_or_else(|e| e.into_inner());
        for entry in set.iter_mut() {
            let read_write = entry.name.to_bytes().windows(6).any(|w| w == b"Output");
            let described = if entry.resource == 0 { None } else { self.describe(&entry.name, entry.resource as Ptr, read_write) };
            let value: *const c_void = match described {
                Some(vk) => {
                    *entry.vk = vk;
                    (&raw const *entry.vk).cast()
                }
                None => std::ptr::null(),
            };
            // SAFETY: NGX's object, its pointer overload; the structure
            // lives in the wrapper, as long as NGX's object.
            unsafe { inner_set_ptr(params.inner, entry.name.as_ptr(), value) };
        }
    }
}

fn once_warn(flag: &AtomicBool, line: impl FnOnce() -> String) {
    if !flag.swap(true, Relaxed) {
        tracing::warn!("{}", line());
    }
}
static SAID_KIND: AtomicBool = AtomicBool::new(false);
static SAID_INFO: AtomicBool = AtomicBool::new(false);
static SAID_VIEW: AtomicBool = AtomicBool::new(false);
static SAID_LIST: AtomicBool = AtomicBool::new(false);

// The parameter object's table, declared order (module comment).
const SET_U32: usize = 3;
const SET_PTR: usize = 7;
const GET_U32: usize = 11;
const GET_I32: usize = 12;
const GET_PTR: usize = 15;

/// A D3D12 resource set by name, and the Vulkan description given for it.
struct Entry {
    name: CString,
    resource: usize,
    vk: Box<ResourceVk>,
}

/// The parameter object the caller gets: our table, NGX's object behind.
#[repr(C)]
struct Params {
    vtable: *const usize,
    inner: Ptr,
    /// From `GetCapabilityParameters`: features not run here read as not
    /// available.
    capability: bool,
    resources: Mutex<Vec<Entry>>,
}

fn table() -> *const usize {
    static TABLE: OnceLock<[usize; 17]> = OnceLock::new();
    TABLE
        .get_or_init(|| {
            [
                set_u64 as *const () as usize,
                set_f32 as *const () as usize,
                set_f64 as *const () as usize,
                set_u32 as *const () as usize,
                set_i32 as *const () as usize,
                set_d3d11 as *const () as usize,
                set_d3d12 as *const () as usize,
                set_ptr as *const () as usize,
                get_u64 as *const () as usize,
                get_f32 as *const () as usize,
                get_f64 as *const () as usize,
                get_u32 as *const () as usize,
                get_i32 as *const () as usize,
                get_d3d11 as *const () as usize,
                get_d3d12 as *const () as usize,
                get_ptr as *const () as usize,
                reset as *const () as usize,
            ]
        })
        .as_ptr()
}

/// Ours, or a caller's object of NGX's own (passed through as it is).
fn ours(p: Ptr) -> Option<&'static Params> {
    // SAFETY: a parameter object: a table pointer first.
    (!p.is_null() && unsafe { *(p as *const *const usize) } == table()).then(|| unsafe { &*(p as *const Params) })
}

/// NGX's object behind `p`.
fn inner(p: Ptr) -> Ptr {
    ours(p).map_or(p, |w| w.inner)
}

fn wrap(inner: Ptr, capability: bool) -> Ptr {
    Box::into_raw(Box::new(Params { vtable: table(), inner, capability, resources: Mutex::new(Vec::new()) })).cast()
}

unsafe fn inner_set_ptr(inner: Ptr, name: *const c_char, value: *const c_void) {
    // SAFETY: NGX's object and its pointer overload.
    unsafe { slot::<unsafe extern "C" fn(Ptr, *const c_char, *const c_void)>(inner, SET_PTR)(inner, name, value) };
}

macro_rules! forward_set {
    ($name:ident, $t:ty, $i:expr) => {
        unsafe extern "C" fn $name(this: *mut Params, name: *const c_char, value: $t) {
            // SAFETY: our wrapper; NGX's object's same entry.
            unsafe {
                let inner = (*this).inner;
                slot::<unsafe extern "C" fn(Ptr, *const c_char, $t)>(inner, $i)(inner, name, value)
            }
        }
    };
}
macro_rules! forward_get {
    ($name:ident, $t:ty, $i:expr) => {
        unsafe extern "C" fn $name(this: *const Params, name: *const c_char, out: *mut $t) -> u32 {
            // SAFETY: our wrapper; NGX's object's same entry.
            unsafe {
                let inner = (*this).inner;
                slot::<unsafe extern "C" fn(Ptr, *const c_char, *mut $t) -> u32>(inner, $i)(inner, name, out)
            }
        }
    };
}
forward_set!(set_u64, u64, 0);
forward_set!(set_f32, f32, 1);
forward_set!(set_f64, f64, 2);
forward_set!(set_u32, u32, 3);
forward_set!(set_i32, i32, 4);
forward_set!(set_d3d11, Ptr, 5);
forward_get!(get_u64, u64, 8);
forward_get!(get_f32, f32, 9);
forward_get!(get_f64, f64, 10);
forward_get!(get_d3d11, Ptr, 13);

/// `Set(name, ID3D12Resource*)`: kept by name, not dereferenced.
unsafe extern "C" fn set_d3d12(this: *mut Params, name: *const c_char, value: Ptr) {
    if name.is_null() {
        return;
    }
    // SAFETY: our wrapper and a terminated name.
    let (this, name) = unsafe { (&*this, CStr::from_ptr(name)) };
    let mut set = this.resources.lock().unwrap_or_else(|e| e.into_inner());
    match set.iter_mut().find(|e| e.name.as_c_str() == name) {
        Some(e) => e.resource = value as usize,
        None => set.push(Entry { name: name.to_owned(), resource: value as usize, vk: Box::default() }),
    }
}

/// `Set(name, void*)`: a pointer set by the caller replaces a resource of
/// the same name.
unsafe extern "C" fn set_ptr(this: *mut Params, name: *const c_char, value: Ptr) {
    // SAFETY: our wrapper and a terminated name.
    unsafe {
        if !name.is_null() {
            let name = CStr::from_ptr(name);
            (*this).resources.lock().unwrap_or_else(|e| e.into_inner()).retain(|e| e.name.as_c_str() != name);
        }
        inner_set_ptr((*this).inner, name, value)
    }
}

/// `Get(name, ID3D12Resource**)`: what the caller set.
unsafe extern "C" fn get_d3d12(this: *const Params, name: *const c_char, out: *mut Ptr) -> u32 {
    if name.is_null() || out.is_null() {
        return NGX_INVALID_PARAMETER;
    }
    // SAFETY: our wrapper, a terminated name, the caller's out pointer.
    unsafe {
        let name = CStr::from_ptr(name);
        let set = (*this).resources.lock().unwrap_or_else(|e| e.into_inner());
        match set.iter().find(|e| e.name.as_c_str() == name) {
            Some(e) => {
                out.write(e.resource as Ptr);
                NGX_SUCCESS
            }
            None => NGX_FAIL,
        }
    }
}

/// Capability names of features this layer does not run (none since Ray
/// Reconstruction runs: NGX's own answer is passed on, and says whether its
/// model was found and accepted).
fn not_run(_name: &CStr) -> bool {
    false
}

/// The `VkFormat` of a window format a D3D12 caller names for frame
/// generation (`DLSSG.BackbufferFormat`); none for a format not mapped.
fn vk_format_of_dxgi(dxgi: u32) -> Option<u32> {
    Some(match dxgi {
        2 => 109,  // R32G32B32A32_FLOAT
        10 => 97,  // R16G16B16A16_FLOAT
        24 => 64,  // R10G10B10A2_UNORM: A2B10G10R10_UNORM_PACK32
        26 => 122, // R11G11B10_FLOAT: B10G11R11_UFLOAT_PACK32
        28 => 37,  // R8G8B8A8_UNORM
        29 => 43,  // R8G8B8A8_UNORM_SRGB
        87 => 44,  // B8G8R8A8_UNORM
        91 => 50,  // B8G8R8A8_UNORM_SRGB
        _ => return None,
    })
}

/// Gives NGX's object behind `params` the window format as a `VkFormat`
/// (module comment, Features); false where the caller's is not mapped.
fn backbuffer_format_to_vk(params: Ptr) -> bool {
    const NAME: &CStr = c"DLSSG.BackbufferFormat";
    let inner = inner(params);
    let mut dxgi = 0u32;
    // SAFETY: NGX's object and its `Get`/`Set` u32 overloads.
    unsafe {
        if !succeeded(slot::<unsafe extern "C" fn(Ptr, *const c_char, *mut u32) -> u32>(inner, GET_U32)(inner, NAME.as_ptr(), &mut dxgi)) {
            return false;
        }
        let Some(vk) = vk_format_of_dxgi(dxgi) else {
            tracing::warn!(dxgi, "NGX: frame generation asked for a window format with no VkFormat here");
            return false;
        };
        slot::<unsafe extern "C" fn(Ptr, *const c_char, u32)>(inner, SET_U32)(inner, NAME.as_ptr(), vk);
        tracing::info!(dxgi, vk, "NGX: frame generation's window format given as a VkFormat");
    }
    true
}

unsafe extern "C" fn get_u32(this: *const Params, name: *const c_char, out: *mut u32) -> u32 {
    // SAFETY: our wrapper, a terminated name, the caller's out pointer.
    unsafe {
        if (*this).capability && !name.is_null() && !out.is_null() && not_run(CStr::from_ptr(name)) {
            out.write(0);
            return NGX_SUCCESS;
        }
        let inner = (*this).inner;
        slot::<unsafe extern "C" fn(Ptr, *const c_char, *mut u32) -> u32>(inner, GET_U32)(inner, name, out)
    }
}

unsafe extern "C" fn get_i32(this: *const Params, name: *const c_char, out: *mut i32) -> u32 {
    // SAFETY: as `get_u32`.
    unsafe {
        if (*this).capability && !name.is_null() && !out.is_null() && not_run(CStr::from_ptr(name)) {
            out.write(0);
            return NGX_SUCCESS;
        }
        let inner = (*this).inner;
        slot::<unsafe extern "C" fn(Ptr, *const c_char, *mut i32) -> u32>(inner, GET_I32)(inner, name, out)
    }
}

/// NGX's capability callbacks, called with NGX's own objects by ours.
static OPTIMAL_SETTINGS: AtomicUsize = AtomicUsize::new(0);
static GET_STATS: AtomicUsize = AtomicUsize::new(0);
type Callback = unsafe extern "C" fn(Ptr) -> u32;

unsafe extern "C" fn optimal_settings(p: Ptr) -> u32 {
    match OPTIMAL_SETTINGS.load(Relaxed) {
        0 => NGX_FAIL,
        // SAFETY: NGX's callback, kept by `get_ptr`.
        f => unsafe { std::mem::transmute::<usize, Callback>(f)(inner(p)) },
    }
}

unsafe extern "C" fn get_stats(p: Ptr) -> u32 {
    match GET_STATS.load(Relaxed) {
        0 => NGX_FAIL,
        // SAFETY: as `optimal_settings`.
        f => unsafe { std::mem::transmute::<usize, Callback>(f)(inner(p)) },
    }
}

unsafe extern "C" fn get_ptr(this: *const Params, name: *const c_char, out: *mut Ptr) -> u32 {
    // SAFETY: our wrapper; NGX's object's same entry; the caller's out.
    unsafe {
        let inner = (*this).inner;
        let result = slot::<unsafe extern "C" fn(Ptr, *const c_char, *mut Ptr) -> u32>(inner, GET_PTR)(inner, name, out);
        if succeeded(result) && !name.is_null() && !out.is_null() && !(*out).is_null() {
            let (kept, ours): (&AtomicUsize, Callback) = match CStr::from_ptr(name).to_bytes() {
                b"DLSSOptimalSettingsCallback" => (&OPTIMAL_SETTINGS, optimal_settings),
                b"DLSSGetStatsCallback" => (&GET_STATS, get_stats),
                _ => return result,
            };
            kept.store(*out as usize, Relaxed);
            out.write(ours as *const () as Ptr);
        }
        result
    }
}

unsafe extern "C" fn reset(this: *mut Params) {
    // SAFETY: our wrapper; NGX's object's `Reset`.
    unsafe {
        (*this).resources.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let inner = (*this).inner;
        slot::<unsafe extern "C" fn(Ptr)>(inner, 16)(inner)
    }
}

fn widen(s: *const u16) -> Vec<u32> {
    let mut out = Vec::new();
    if !s.is_null() {
        // SAFETY: the caller's terminated UTF-16 string.
        let units = unsafe { (0..).map(|i| *s.add(i)).take_while(|&c| c != 0).collect::<Vec<u16>>() };
        out.extend(char::decode_utf16(units).map(|c| c.unwrap_or('\u{FFFD}') as u32));
    }
    out.push(0);
    out
}

/// Whether vkd3d-proton enabled `VK_EXT_descriptor_heap` on its device
/// (its interop's enabled-extension list).
fn uses_descriptor_heap(interop: Ptr) -> bool {
    type Exts = unsafe extern "system" fn(Ptr, *mut u32, *mut *const c_char) -> i32;
    // SAFETY: the interop entry, called for the count then the names.
    unsafe {
        let f: Exts = slot(interop, GET_DEVICE_EXTENSIONS);
        let mut n = 0u32;
        f(interop, &mut n, std::ptr::null_mut());
        let mut names = vec![std::ptr::null::<c_char>(); n as usize];
        f(interop, &mut n, names.as_mut_ptr());
        names.iter().take(n as usize).any(|&p| !p.is_null() && CStr::from_ptr(p) == c"VK_EXT_descriptor_heap")
    }
}

// --- The exports (`nvsdk_ngx.h`, `__cdecl`: SysV here, as the caller's
// `extern "C"` pointers are).

/// `NVSDK_NGX_D3D12_Init_ProjectID(project, engine, engine version, data
/// path, device, version, info)`.
pub unsafe extern "C" fn init_project_id(
    project: *const c_char,
    engine: i32,
    engine_version: *const c_char,
    data_path: *const u16,
    d3d12: Ptr,
    version: u32,
    info: *const CommonInfo16,
) -> u32 {
    if project.is_null() || d3d12.is_null() {
        return NGX_INVALID_PARAMETER;
    }
    let core = match core() {
        Ok(c) => c,
        Err(why) => {
            tracing::info!(why, "NGX: not there");
            return NGX_PLATFORM_ERROR;
        }
    };
    let mut interop: Ptr = std::ptr::null_mut();
    // SAFETY: IUnknown::QueryInterface of the caller's device.
    let hr = unsafe {
        slot::<unsafe extern "system" fn(Ptr, *const windows::core::GUID, *mut Ptr) -> i32>(d3d12, 0)(d3d12, &IID_INTEROP1, &mut interop)
    };
    if hr < 0 || interop.is_null() {
        tracing::warn!(hr = format_args!("{hr:#x}"), "NGX: the D3D12 device is not vkd3d-proton's (no ID3D12DXVKInteropDevice1)");
        return NGX_PLATFORM_ERROR;
    }
    if uses_descriptor_heap(interop) && std::env::var_os("SUNSET_NGX_HEAP").is_none_or(|v| v != "1") {
        tracing::warn!(
            "NGX: vkd3d-proton runs VK_EXT_descriptor_heap on this device: DLSS's kernels then write nothing (measured: \
             runs ngx-check/dlss-07, dlss-09); DLSS needs VKD3D_CONFIG=no_descriptor_heap (SUNSET_NGX_HEAP=1 tries anyway)"
        );
        release(interop);
        return NGX_PLATFORM_ERROR;
    }
    let (mut instance, mut physical, mut vk_device) = (std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: the interop entry, three out pointers.
    unsafe {
        slot::<unsafe extern "system" fn(Ptr, *mut Ptr, *mut Ptr, *mut Ptr) -> i32>(interop, GET_VULKAN_HANDLES)(
            interop,
            &mut instance,
            &mut physical,
            &mut vk_device,
        )
    };
    let Some(vulkan) = Library::loaded(c"libvulkan.so.1") else {
        release(interop);
        return NGX_PLATFORM_ERROR;
    };
    // SAFETY: the loader's export.
    let Some(gipa) = (unsafe { vulkan.func::<Gipa>(c"vkGetInstanceProcAddr") }) else {
        release(interop);
        return NGX_PLATFORM_ERROR;
    };
    // SAFETY: Vulkan's loader functions on vkd3d-proton's live handles.
    let (gdpa, create_view, destroy_view, barrier) = unsafe {
        let gdpa = gipa(instance, c"vkGetDeviceProcAddr".as_ptr());
        let get: unsafe extern "C" fn(Ptr, *const c_char) -> Ptr = std::mem::transmute(gdpa);
        (
            gdpa,
            get(vk_device, c"vkCreateImageView".as_ptr()),
            get(vk_device, c"vkDestroyImageView".as_ptr()),
            get(vk_device, c"vkCmdPipelineBarrier".as_ptr()),
        )
    };
    if [gdpa, create_view, destroy_view, barrier].iter().any(|p| p.is_null()) {
        release(interop);
        return NGX_PLATFORM_ERROR;
    }
    // Widened strings and information, kept for the process (module comment).
    let data = Box::leak(widen(data_path).into_boxed_slice());
    let info32: Option<&'static CommonInfo32> = (!info.is_null()).then(|| {
        // SAFETY: the caller's information block.
        let info = unsafe { &*info };
        let paths: Vec<*const u32> = (0..info.path_count as usize)
            // SAFETY: `path_count` strings at `paths`.
            .map(|i| Box::leak(widen(unsafe { *info.paths.add(i) }).into_boxed_slice()).as_ptr() as *const u32)
            .collect();
        let paths = Box::leak(paths.into_boxed_slice());
        &*Box::leak(Box::new(CommonInfo32 {
            paths: if paths.is_empty() { std::ptr::null() } else { paths.as_ptr() },
            path_count: paths.len() as u32,
            internal: info.internal,
            log: info.log,
            log_level: info.log_level,
            other_sinks_off: info.other_sinks_off,
        }))
    });
    // SAFETY: NGX's export with the caller's strings, vkd3d-proton's handles
    // and information kept alive.
    let result = unsafe {
        (core.init)(
            project,
            engine,
            engine_version,
            data.as_ptr(),
            instance,
            physical,
            vk_device,
            gipa,
            gdpa,
            version,
            info32.map_or(std::ptr::null(), |i| i as *const _),
        )
    };
    tracing::info!(
        result = format_args!("{result:#x}"),
        ngx = %core.path.display(),
        paths = info32.map_or(0, |i| i.path_count),
        "NGX: initialised on vkd3d-proton's VkDevice (the driver's NGX for Vulkan, as _nvngx.dll)"
    );
    if !succeeded(result) {
        release(interop);
        return result;
    }
    // SAFETY: Vulkan entry points of these types.
    let device_state = unsafe {
        Device {
            d3d12: d3d12 as usize,
            interop: interop as usize,
            vk_device: vk_device as usize,
            create_view: std::mem::transmute::<Ptr, CreateImageView>(create_view),
            destroy_view: std::mem::transmute::<Ptr, DestroyImageView>(destroy_view),
            barrier: std::mem::transmute::<Ptr, CmdPipelineBarrier>(barrier),
            views: Vec::new(),
            features: 0,
            evaluations: 0,
        }
    };
    if let Some(mut old) = device().replace(device_state) {
        old.retire(|_| false);
        release(old.interop as Ptr);
    }
    result
}

/// `NVSDK_NGX_D3D12_Shutdown1(device)`: NGX's for the device; views and the
/// interop interface let go.
pub unsafe extern "C" fn shutdown1(d3d12: Ptr) -> u32 {
    let Ok(core) = core() else { return NGX_NOT_INITIALIZED };
    let mut slot = device();
    let Some(mut dev) = slot.take_if(|d| d3d12.is_null() || d.d3d12 == d3d12 as usize) else {
        return NGX_NOT_INITIALIZED;
    };
    let mut out = 0u32;
    // SAFETY: NGX's export on the device it was initialised on.
    let result = unsafe { (core.shutdown1)(dev.vk_device as Ptr, &mut out) };
    dev.retire(|_| false);
    release(dev.interop as Ptr);
    result
}

/// `NVSDK_NGX_D3D12_Shutdown()`.
pub unsafe extern "C" fn shutdown() -> u32 {
    // SAFETY: as `shutdown1`, for any device.
    unsafe { shutdown1(std::ptr::null_mut()) }
}

fn params_from(get: VkGetParams, out: *mut Ptr, capability: bool) -> u32 {
    if out.is_null() {
        return NGX_INVALID_PARAMETER;
    }
    let mut p = std::ptr::null_mut();
    // SAFETY: NGX's export; it writes its object's pointer.
    let result = unsafe { get(&mut p) };
    if succeeded(result) && !p.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { out.write(wrap(p, capability)) };
    }
    result
}

/// `NVSDK_NGX_D3D12_GetCapabilityParameters(out)`.
pub unsafe extern "C" fn get_capability_parameters(out: *mut Ptr) -> u32 {
    match core() {
        Ok(core) => params_from(core.capability, out, true),
        Err(_) => NGX_NOT_INITIALIZED,
    }
}

/// `NVSDK_NGX_D3D12_AllocateParameters(out)`.
pub unsafe extern "C" fn allocate_parameters(out: *mut Ptr) -> u32 {
    match core() {
        Ok(core) => params_from(core.allocate, out, false),
        Err(_) => NGX_NOT_INITIALIZED,
    }
}

/// `NVSDK_NGX_D3D12_DestroyParameters(params)`.
pub unsafe extern "C" fn destroy_parameters(params: Ptr) -> u32 {
    let Ok(core) = core() else { return NGX_NOT_INITIALIZED };
    if params.is_null() {
        return NGX_INVALID_PARAMETER;
    }
    if ours(params).is_none() {
        // SAFETY: an object of NGX's own.
        return unsafe { (core.destroy)(params) };
    }
    // SAFETY: a wrapper from `wrap`, destroyed once by its caller.
    let wrapper = unsafe { Box::from_raw(params as *mut Params) };
    // SAFETY: NGX's object behind it.
    unsafe { (core.destroy)(wrapper.inner) }
}

/// `NVSDK_NGX_D3D12_CreateFeature(list, feature, params, handle)`.
pub unsafe extern "C" fn create_feature(list: Ptr, feature: i32, params: Ptr, handle: *mut Ptr) -> u32 {
    let Ok(core) = core() else { return NGX_NOT_INITIALIZED };
    if feature != FEATURE_SUPER_SAMPLING && feature != FEATURE_FRAME_GENERATION && feature != FEATURE_RAY_RECONSTRUCTION {
        tracing::info!(feature, "NGX: a feature other than Super Resolution, Ray Reconstruction or frame generation asked for; not run on this layer");
        return NGX_FEATURE_NOT_SUPPORTED;
    }
    if list.is_null() || params.is_null() || handle.is_null() {
        return NGX_INVALID_PARAMETER;
    }
    if feature == FEATURE_FRAME_GENERATION && !backbuffer_format_to_vk(params) {
        return NGX_INVALID_PARAMETER;
    }
    let mut slot = device();
    let Some(dev) = slot.as_mut() else { return NGX_NOT_INITIALIZED };
    if let Some(w) = ours(params) {
        dev.translate(w);
    }
    let Some(cmd) = dev.begin(list) else { return NGX_PLATFORM_ERROR };
    // SAFETY: NGX's export on the list's recording command buffer.
    let result = unsafe { (core.create)(cmd, feature, inner(params), handle) };
    dev.end(list, cmd);
    if succeeded(result) {
        dev.features += 1;
    }
    tracing::debug!(result = format_args!("{result:#x}"), features = dev.features, "NGX: CreateFeature on the list's VkCommandBuffer");
    result
}

/// `NVSDK_NGX_D3D12_EvaluateFeature(list, handle, params, progress)`.
pub unsafe extern "C" fn evaluate_feature(list: Ptr, handle: Ptr, params: Ptr, progress: Ptr) -> u32 {
    let Ok(core) = core() else { return NGX_NOT_INITIALIZED };
    if list.is_null() || handle.is_null() || params.is_null() {
        return NGX_INVALID_PARAMETER;
    }
    let mut slot = device();
    let Some(dev) = slot.as_mut() else { return NGX_NOT_INITIALIZED };
    dev.evaluations += 1;
    let now = dev.evaluations;
    dev.retire(|v| v.last_use + VIEW_AGE >= now);
    if let Some(w) = ours(params) {
        dev.translate(w);
    }
    let Some(cmd) = dev.begin(list) else { return NGX_PLATFORM_ERROR };
    // SAFETY: NGX's export on the list's recording command buffer.
    let result = unsafe { (core.evaluate)(cmd, handle, inner(params), progress) };
    dev.end(list, cmd);
    if !succeeded(result) {
        static SAID: AtomicBool = AtomicBool::new(false);
        if !SAID.swap(true, Relaxed) {
            tracing::warn!(result = format_args!("{result:#x}"), "NGX: EvaluateFeature failed (said once)");
        }
    }
    result
}

/// `NVSDK_NGX_D3D12_EvaluateFeature_C`: the same, its progress callback a C
/// one (not called by NGX for Super Resolution); none is passed.
pub unsafe extern "C" fn evaluate_feature_c(list: Ptr, handle: Ptr, params: Ptr, _progress: Ptr) -> u32 {
    // SAFETY: as `evaluate_feature`.
    unsafe { evaluate_feature(list, handle, params, std::ptr::null_mut()) }
}

/// `NVSDK_NGX_D3D12_ReleaseFeature(handle)`: with the last feature, every
/// view goes (module comment).
pub unsafe extern "C" fn release_feature(handle: Ptr) -> u32 {
    let Ok(core) = core() else { return NGX_NOT_INITIALIZED };
    if handle.is_null() {
        return NGX_INVALID_PARAMETER;
    }
    let mut slot = device();
    // SAFETY: NGX's export with its handle.
    let result = unsafe { (core.release)(handle) };
    if let Some(dev) = slot.as_mut()
        && succeeded(result)
    {
        dev.features = dev.features.saturating_sub(1);
        if dev.features == 0 {
            dev.retire(|_| false);
        }
    }
    result
}

// The SDK's C functions on a parameter object (`nvsdk_ngx.h`'s
// `NVSDK_NGX_Parameter_*`), through its table: ours or NGX's.
macro_rules! c_set {
    ($name:ident, $t:ty, $i:expr) => {
        unsafe extern "C" fn $name(p: Ptr, name: *const c_char, value: $t) {
            if !p.is_null() {
                // SAFETY: a parameter object and its table's entry.
                unsafe { slot::<unsafe extern "C" fn(Ptr, *const c_char, $t)>(p, $i)(p, name, value) }
            }
        }
    };
}
macro_rules! c_get {
    ($name:ident, $t:ty, $i:expr) => {
        unsafe extern "C" fn $name(p: Ptr, name: *const c_char, out: *mut $t) -> u32 {
            if p.is_null() {
                return NGX_INVALID_PARAMETER;
            }
            // SAFETY: a parameter object and its table's entry.
            unsafe { slot::<unsafe extern "C" fn(Ptr, *const c_char, *mut $t) -> u32>(p, $i)(p, name, out) }
        }
    };
}
c_set!(c_set_ull, u64, 0);
c_set!(c_set_f, f32, 1);
c_set!(c_set_d, f64, 2);
c_set!(c_set_ui, u32, 3);
c_set!(c_set_i, i32, 4);
c_set!(c_set_d3d11, Ptr, 5);
c_set!(c_set_d3d12, Ptr, 6);
c_set!(c_set_ptr, Ptr, 7);
c_get!(c_get_ull, u64, 8);
c_get!(c_get_f, f32, 9);
c_get!(c_get_d, f64, 10);
c_get!(c_get_ui, u32, 11);
c_get!(c_get_i, i32, 12);
c_get!(c_get_d3d11, Ptr, 13);
c_get!(c_get_d3d12, Ptr, 14);
c_get!(c_get_ptr, Ptr, 15);

/// `_nvngx.dll`'s entry points for `crate::host_exports` (System V).
pub fn exports() -> Vec<(&'static str, &'static str, usize)> {
    let list: [(&'static str, usize); 28] = [
        ("NVSDK_NGX_D3D12_Init_ProjectID", init_project_id as *const () as usize),
        ("NVSDK_NGX_D3D12_Shutdown", shutdown as *const () as usize),
        ("NVSDK_NGX_D3D12_Shutdown1", shutdown1 as *const () as usize),
        ("NVSDK_NGX_D3D12_GetCapabilityParameters", get_capability_parameters as *const () as usize),
        ("NVSDK_NGX_D3D12_AllocateParameters", allocate_parameters as *const () as usize),
        ("NVSDK_NGX_D3D12_DestroyParameters", destroy_parameters as *const () as usize),
        ("NVSDK_NGX_D3D12_CreateFeature", create_feature as *const () as usize),
        ("NVSDK_NGX_D3D12_EvaluateFeature", evaluate_feature as *const () as usize),
        ("NVSDK_NGX_D3D12_EvaluateFeature_C", evaluate_feature_c as *const () as usize),
        ("NVSDK_NGX_D3D12_ReleaseFeature", release_feature as *const () as usize),
        ("NVSDK_NGX_Parameter_SetULL", c_set_ull as *const () as usize),
        ("NVSDK_NGX_Parameter_SetF", c_set_f as *const () as usize),
        ("NVSDK_NGX_Parameter_SetD", c_set_d as *const () as usize),
        ("NVSDK_NGX_Parameter_SetUI", c_set_ui as *const () as usize),
        ("NVSDK_NGX_Parameter_SetI", c_set_i as *const () as usize),
        ("NVSDK_NGX_Parameter_SetD3d11Resource", c_set_d3d11 as *const () as usize),
        ("NVSDK_NGX_Parameter_SetD3d12Resource", c_set_d3d12 as *const () as usize),
        ("NVSDK_NGX_Parameter_SetVoidPointer", c_set_ptr as *const () as usize),
        ("NVSDK_NGX_Parameter_GetULL", c_get_ull as *const () as usize),
        ("NVSDK_NGX_Parameter_GetF", c_get_f as *const () as usize),
        ("NVSDK_NGX_Parameter_GetD", c_get_d as *const () as usize),
        ("NVSDK_NGX_Parameter_GetUI", c_get_ui as *const () as usize),
        ("NVSDK_NGX_Parameter_GetI", c_get_i as *const () as usize),
        ("NVSDK_NGX_Parameter_GetD3d11Resource", c_get_d3d11 as *const () as usize),
        ("NVSDK_NGX_Parameter_GetD3d12Resource", c_get_d3d12 as *const () as usize),
        ("NVSDK_NGX_Parameter_GetVoidPointer", c_get_ptr as *const () as usize),
        // The SDK's older entry points, bound by name by some callers.
        ("NVSDK_NGX_D3D12_Init_with_ProjectID", init_with_project_id as *const () as usize),
        ("NVSDK_NGX_D3D12_GetParameters", get_parameters as *const () as usize),
    ];
    list.into_iter().map(|(name, address)| ("_nvngx.dll", name, address)).collect()
}

/// `NVSDK_NGX_D3D12_Init_with_ProjectID(project, engine, engine version,
/// data path, device, info, version)`: the SDK header's inline order, in
/// case a caller binds it by name.
unsafe extern "C" fn init_with_project_id(
    project: *const c_char,
    engine: i32,
    engine_version: *const c_char,
    data_path: *const u16,
    d3d12: Ptr,
    info: *const CommonInfo16,
    version: u32,
) -> u32 {
    // SAFETY: the same arguments in `Init_ProjectID`'s order.
    unsafe { init_project_id(project, engine, engine_version, data_path, d3d12, version, info) }
}

/// `NVSDK_NGX_D3D12_GetParameters(out)` (deprecated): a map of the
/// capabilities, never destroyed by the caller, kept for the process.
unsafe extern "C" fn get_parameters(out: *mut Ptr) -> u32 {
    static KEPT: AtomicUsize = AtomicUsize::new(0);
    if out.is_null() {
        return NGX_INVALID_PARAMETER;
    }
    if KEPT.load(Relaxed) == 0 {
        let mut p = std::ptr::null_mut();
        // SAFETY: as `get_capability_parameters`.
        let result = unsafe { get_capability_parameters(&mut p) };
        if !succeeded(result) {
            return result;
        }
        if KEPT.compare_exchange(0, p as usize, Relaxed, Relaxed).is_err() {
            // SAFETY: ours, just made and not handed out.
            unsafe { destroy_parameters(p) };
        }
    }
    // SAFETY: the caller's out pointer.
    unsafe { out.write(KEPT.load(Relaxed) as Ptr) };
    NGX_SUCCESS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layouts() {
        assert_eq!(std::mem::offset_of!(ResourceVk, format), 36);
        assert_eq!(std::mem::offset_of!(ResourceVk, kind), 48);
        assert_eq!(std::mem::offset_of!(ResourceVk, read_write), 52);
        assert_eq!(std::mem::offset_of!(CommonInfo32, log), 24);
        assert_eq!(std::mem::offset_of!(CommonInfo16, other_sinks_off), 36);
    }

    #[test]
    fn widened() {
        let s: Vec<u16> = "/a/é😀".encode_utf16().chain(Some(0)).collect();
        assert_eq!(widen(s.as_ptr()), "/a/é😀".chars().map(|c| c as u32).chain(Some(0)).collect::<Vec<_>>());
        assert_eq!(widen(std::ptr::null()), vec![0]);
    }

    #[test]
    fn capability_names() {
        assert!(!not_run(c"FrameGeneration.Available"));
        assert!(!not_run(c"SuperSamplingDenoising.Available"));
        assert!(!not_run(c"SuperSampling.Available"));
    }

    #[test]
    fn window_formats() {
        assert_eq!(vk_format_of_dxgi(87), Some(44));
        assert_eq!(vk_format_of_dxgi(28), Some(37));
        assert_eq!(vk_format_of_dxgi(10), Some(97));
        assert_eq!(vk_format_of_dxgi(0), None);
    }
}
