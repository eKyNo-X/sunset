//! Direct3D 12 is native vkd3d-proton's (`libvkd3d-proton-d3d12.so` and its
//! core, `libvkd3d-proton-d3d12core.so`), loaded with `dlopen` from
//! `SUNSET_VKD3D` (their folder, or the d3d12 library itself), else
//! `SUNSET_LIB` or the executable's folder when both are there, else
//! wherever the dynamic loader finds them.
//!
//! The d3d12 library opens its core by bare name (`SONAME_D3D12CORE`,
//! `libs/d3d12/main.c:116`); the core is opened first, by its full path,
//! so that this finds it already loaded.
//!
//! vkd3d-proton's COM is the SysV ABI here (its `WINAPI`/`STDMETHODCALLTYPE`
//! are empty on Linux), which is what `extern "system"` means on this
//! target: Sunset's `windows` calls go through its vtables unchanged.
//!
//! Sunset's notes for vkd3d-proton on NVIDIA (docs/linux-proton.md): master
//! at or after 71cae091b (3.2.0 loses seven compute shaders), and
//! `VKD3D_DISABLE_EXTENSIONS=VK_NV_raw_access_chains` against the Xid 13/109
//! hangs. Environment variables are the launcher's to set: setting one here,
//! with other threads running, could race the C library's `getenv`.

#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::path::PathBuf;
use std::sync::OnceLock;

use windows::Win32::Foundation::E_NOINTERFACE;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL;
use windows::Win32::Graphics::Direct3D12::{D3D_ROOT_SIGNATURE_VERSION, D3D12_ROOT_SIGNATURE_DESC, D3D12_VERSIONED_ROOT_SIGNATURE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIAdapter;
use windows_core::{GUID, HRESULT, IUnknown, Interface};

use crate::dl::Library;

type CreateDevice = unsafe extern "system" fn(*mut c_void, D3D_FEATURE_LEVEL, *const GUID, *mut *mut c_void) -> HRESULT;
type GetDebugInterface = unsafe extern "system" fn(*const GUID, *mut *mut c_void) -> HRESULT;
type Serialize = unsafe extern "system" fn(*const D3D12_ROOT_SIGNATURE_DESC, D3D_ROOT_SIGNATURE_VERSION, *mut *mut c_void, *mut *mut c_void) -> HRESULT;
type SerializeVersioned = unsafe extern "system" fn(*const D3D12_VERSIONED_ROOT_SIGNATURE_DESC, *mut *mut c_void, *mut *mut c_void) -> HRESULT;
type Deserializer = unsafe extern "system" fn(*const c_void, usize, *const GUID, *mut *mut c_void) -> HRESULT;
type EnableExperimental = unsafe extern "system" fn(u32, *const GUID, *const c_void, *const u32) -> HRESULT;

struct Vkd3d {
    path: PathBuf,
    create_device: CreateDevice,
    get_debug_interface: GetDebugInterface,
    serialize: Serialize,
    serialize_versioned: SerializeVersioned,
    deserializer: Deserializer,
    versioned_deserializer: Deserializer,
    enable_experimental: Option<EnableExperimental>,
}

const D3D12: &str = "libvkd3d-proton-d3d12.so";
const CORE: &str = "libvkd3d-proton-d3d12core.so";

static VKD3D: OnceLock<Option<Vkd3d>> = OnceLock::new();

fn vkd3d() -> Option<&'static Vkd3d> {
    VKD3D
        .get_or_init(|| match load() {
            Ok(v) => {
                tracing::info!(library = %v.path.display(), "Direct3D 12 is native vkd3d-proton");
                Some(v)
            }
            Err(e) => {
                tracing::error!("vkd3d-proton could not be loaded: {e} (SUNSET_VKD3D names its folder or {D3D12})");
                None
            }
        })
        .as_ref()
}

/// The folder vkd3d-proton's two libraries are in, if a place was given or
/// they are beside the executable.
fn folder() -> Option<PathBuf> {
    if let Some(value) = std::env::var_os("SUNSET_VKD3D").filter(|v| !v.is_empty()) {
        let path = PathBuf::from(value);
        return Some(if path.is_dir() { path } else { path.parent().map(PathBuf::from).unwrap_or_default() });
    }
    [crate::dl::shared_dir(), crate::dl::exe_dir()].into_iter().flatten().find(|d| d.join(D3D12).is_file() && d.join(CORE).is_file())
}

fn load() -> Result<Vkd3d, String> {
    let (core, d3d12) = match folder() {
        Some(dir) => (Library::open(&dir.join(CORE))?, Library::open(&dir.join(D3D12))?),
        None => (Library::open(CORE.as_ref())?, Library::open(D3D12.as_ref())?),
    };
    // Native vkd3d-proton signals SetEventOnCompletion's HANDLE as an eventfd
    // (write() to it); sunset-linux-rt's events are table handles, so it would never
    // wake a waiter ("Failed to signal event", the title waiting forever on its
    // first frame). our vkd3d-proton patch (tools/linux/vkd3d-proton) lets us give it SetEvent instead.
    type SetSignal = unsafe extern "C" fn(Option<unsafe extern "C" fn(*mut core::ffi::c_void) -> i32>);
    unsafe extern "system" {
        fn SetEvent(handle: *mut core::ffi::c_void) -> i32;
    }
    unsafe extern "C" fn signal(handle: *mut core::ffi::c_void) -> i32 {
        // SAFETY: a Win32 event handle the application gave vkd3d-proton.
        unsafe { SetEvent(handle) }
    }
    // SAFETY: the export's prototype (tools/linux/vkd3d-proton/events.patch).
    match unsafe { core.func::<SetSignal>(c"vkd3d_darnux_set_event_signal") } {
        Some(set) => unsafe { set(Some(signal)) },
        None => tracing::warn!("this vkd3d-proton has no vkd3d_darnux_set_event_signal: fence events will not wake their waiters"),
    }
    std::mem::forget(core);
    let missing = |name: &str| format!("{} has no {name}", d3d12.path.display());
    // SAFETY: each type is the export's prototype (libs/d3d12/main.c, 16ff748).
    let v = unsafe {
        Vkd3d {
            path: d3d12.path.clone(),
            create_device: d3d12.func(c"D3D12CreateDevice").ok_or_else(|| missing("D3D12CreateDevice"))?,
            get_debug_interface: d3d12.func(c"D3D12GetDebugInterface").ok_or_else(|| missing("D3D12GetDebugInterface"))?,
            serialize: d3d12.func(c"D3D12SerializeRootSignature").ok_or_else(|| missing("D3D12SerializeRootSignature"))?,
            serialize_versioned: d3d12.func(c"D3D12SerializeVersionedRootSignature").ok_or_else(|| missing("D3D12SerializeVersionedRootSignature"))?,
            deserializer: d3d12.func(c"D3D12CreateRootSignatureDeserializer").ok_or_else(|| missing("D3D12CreateRootSignatureDeserializer"))?,
            versioned_deserializer: d3d12
                .func(c"D3D12CreateVersionedRootSignatureDeserializer")
                .ok_or_else(|| missing("D3D12CreateVersionedRootSignatureDeserializer"))?,
            enable_experimental: d3d12.func(c"D3D12EnableExperimentalFeatures"),
        }
    };
    std::mem::forget(d3d12);
    Ok(v)
}

/// The DXGI adapter `adapter` (an `IUnknown`) is, if it is ours and not the
/// first: native vkd3d-proton makes the device on its own choice whatever
/// adapter is given (`libs/d3d12core/main.c:685`), which DXGI's first is.
fn other_adapter(adapter: *mut c_void) -> Option<String> {
    // SAFETY: the caller's IUnknown, borrowed.
    let unknown = unsafe { IUnknown::from_raw_borrowed(&adapter) }?;
    let adapter: IDXGIAdapter = unknown.cast().ok()?;
    // SAFETY: a plain query on a live adapter.
    let desc = unsafe { adapter.GetDesc() }.ok()?;
    let first = crate::dxgi::luid(0);
    (desc.AdapterLuid.LowPart != first.LowPart || desc.AdapterLuid.HighPart != first.HighPart)
        .then(|| String::from_utf16_lossy(&desc.Description).trim_end_matches('\0').to_owned())
}

#[unsafe(no_mangle)]
pub extern "system" fn D3D12CreateDevice(adapter: *mut c_void, level: D3D_FEATURE_LEVEL, riid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    let Some(v) = vkd3d() else { return E_NOINTERFACE };
    if let Some(name) = other_adapter(adapter) {
        tracing::warn!(asked = %name, "native vkd3d-proton makes the device on its own choice of GPU (VKD3D_VULKAN_DEVICE or VKD3D_FILTER_DEVICE_NAME pick it), not on the adapter asked for");
    }
    // SAFETY: vkd3d-proton's export, with the caller's arguments.
    let hr = unsafe { (v.create_device)(adapter, level, riid, out) };
    if hr.is_err() {
        tracing::warn!(hr = format_args!("{:#010x}", hr.0), level = format_args!("{:#x}", level.0), "D3D12CreateDevice (vkd3d-proton) failed");
    }
    hr
}

#[unsafe(no_mangle)]
pub extern "system" fn D3D12GetDebugInterface(riid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    let Some(v) = vkd3d() else { return E_NOINTERFACE };
    // SAFETY: vkd3d-proton's export, with the caller's arguments.
    unsafe { (v.get_debug_interface)(riid, out) }
}

#[unsafe(no_mangle)]
pub extern "system" fn D3D12SerializeVersionedRootSignature(desc: *const D3D12_VERSIONED_ROOT_SIGNATURE_DESC, blob: *mut *mut c_void, error: *mut *mut c_void) -> HRESULT {
    let Some(v) = vkd3d() else { return E_NOINTERFACE };
    // SAFETY: vkd3d-proton's export, with the caller's arguments.
    unsafe { (v.serialize_versioned)(desc, blob, error) }
}

#[unsafe(no_mangle)]
pub extern "system" fn D3D12CreateVersionedRootSignatureDeserializer(data: *const c_void, size: usize, riid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    let Some(v) = vkd3d() else { return E_NOINTERFACE };
    // SAFETY: vkd3d-proton's export, with the caller's arguments.
    unsafe { (v.versioned_deserializer)(data, size, riid, out) }
}

/// `D3D12SerializeRootSignature` as the `windows` crate declares it: post-merge's
/// sunset-gpu calls it for its own passes (`planes`, `sharpen`, `host`).
#[unsafe(no_mangle)]
pub extern "system" fn D3D12SerializeRootSignature(desc: *const D3D12_ROOT_SIGNATURE_DESC, version: D3D_ROOT_SIGNATURE_VERSION, blob: *mut *mut c_void, error: *mut *mut c_void) -> HRESULT {
    serialize_root_signature(desc, version, blob, error)
}

/// `d3d12.dll!D3D12SerializeRootSignature`, for Sunset's `GetProcAddress`
/// (`sunset_gpu::root`).
pub extern "system" fn serialize_root_signature(desc: *const D3D12_ROOT_SIGNATURE_DESC, version: D3D_ROOT_SIGNATURE_VERSION, blob: *mut *mut c_void, error: *mut *mut c_void) -> HRESULT {
    let Some(v) = vkd3d() else { return E_NOINTERFACE };
    // SAFETY: vkd3d-proton's export, with the caller's arguments.
    unsafe { (v.serialize)(desc, version, blob, error) }
}

/// `d3d12.dll!D3D12CreateRootSignatureDeserializer` (`sunset_gpu::root`).
pub extern "system" fn create_root_signature_deserializer(data: *const c_void, size: usize, riid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    let Some(v) = vkd3d() else { return E_NOINTERFACE };
    // SAFETY: vkd3d-proton's export, with the caller's arguments.
    unsafe { (v.deserializer)(data, size, riid, out) }
}

/// `d3d12.dll!D3D12EnableExperimentalFeatures`.
pub extern "system" fn enable_experimental_features(count: u32, iids: *const GUID, configurations: *const c_void, sizes: *const u32) -> HRESULT {
    match vkd3d().and_then(|v| v.enable_experimental) {
        // SAFETY: vkd3d-proton's export, with the caller's arguments.
        Some(f) => unsafe { f(count, iids, configurations, sizes) },
        None => E_NOINTERFACE,
    }
}
