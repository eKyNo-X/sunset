//! DXGI on Linux: a small one of our own, over vkd3d-proton's swap chain.
//!
//! Native vkd3d-proton ships no DXGI. Its command queue makes swap chains
//! (`IDXGIVkSwapChainFactory`, `include/vkd3d_swapchain_factory.idl`) and
//! asks the caller for the Vulkan surface (`IDXGIVkSurfaceFactory`,
//! `libs/vkd3d/swapchain.c:1477`). Two ways were open: DXVK's native DXGI,
//! or this. This was taken because it reached a present sooner and fits
//! Sunset better:
//! - native vkd3d-proton ignores the adapter given to `D3D12CreateDevice`
//!   and leaves the device's LUID zero (`libs/d3d12core/main.c:685-708`),
//!   while Sunset finds its adapter again with
//!   `EnumAdapterByLuid(device.GetAdapterLuid())` for the vendor checks and
//!   the memory budget (`sunset_gpu::host`, `indirect`, `pipeline::library`):
//!   DXVK's adapters have LUIDs of their own, which would never match; here
//!   the adapter vkd3d-proton takes has LUID zero;
//! - a window here is a Win32 `HWND` with an SDL window behind it
//!   (`crate::window`); DXVK native takes the `HWND` to be the `SDL_Window*`
//!   itself;
//! - no second C++ library to build, ship and keep at the right commit.
//!
//! The present itself is vkd3d-proton's either way: DXVK's DXGI wraps the
//! same `IDXGIVkSwapChain` for a D3D12 queue.
//!
//! vkd3d-proton is built with one patch of ours (`tools/linux/vkd3d-proton/
//! window-extent.patch`): on Wayland it asks the surface factory
//! for the window's size ([`IDXGIVkSurfaceExtent`]) and stretches the back
//! buffer into it, where it would otherwise present at the back buffer's size.
//!
//! Interfaces: `IDXGIFactory5`, `IDXGIAdapter3`, `IDXGIOutput6` and
//! `IDXGISwapChain4` (`crate::dxgi::swapchain`), the ones Sunset uses
//! (`rg IDXGI crates/sunset-gpu`). Methods Sunset does not call answer
//! `DXGI_ERROR_UNSUPPORTED` or the plain value.

#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]
#![allow(clippy::too_many_arguments)]

pub mod swapchain;

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_NOTIMPL, E_POINTER, HANDLE, HMODULE, HWND, LUID, RECT};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows_core::{BOOL, GUID, HRESULT, IUnknown, IUnknownImpl, IUnknown_Vtbl, Interface, Ref, implement, interface};

// ---------------------------------------------------------------------------
// vkd3d-proton's interfaces (include/vkd3d_swapchain_factory.idl, 16ff748).
// ---------------------------------------------------------------------------

#[interface("1e7895a1-1bc3-4f9c-a670-290a4bc9581a")]
pub unsafe trait IDXGIVkSurfaceFactory: IUnknown {
    fn CreateSurface(&self, instance: *mut c_void, adapter: *mut c_void, surface: *mut u64) -> i32;
}

/// Ours, asked by the patched vkd3d-proton (`tools/linux/vkd3d-proton/window-extent.patch`)
/// where the surface has no size of its own (Wayland: `currentExtent` is
/// undefined, and vkd3d-proton 16ff748 took the back buffers' size,
/// `libs/vkd3d/swapchain.c:2088-2094`, "TODO: Can add extended interface to
/// query surface size"): the window's client size, so the back buffer is
/// stretched into the window as DXGI does. Without the patch nothing asks
/// and the picture is shown at the back buffers' size.
#[interface("0d4c7a32-5b39-4f6e-9d3b-8e4f1c2a6b70")]
pub unsafe trait IDXGIVkSurfaceExtent: IUnknown {
    fn GetSurfaceExtent(&self, width: *mut u32, height: *mut u32) -> HRESULT;
}

#[interface("e4a9059e-b569-46ab-8de7-501bd2bc7f7a")]
pub unsafe trait IDXGIVkSwapChain: IUnknown {
    fn GetDesc(&self, desc: *mut DXGI_SWAP_CHAIN_DESC1) -> HRESULT;
    fn GetAdapter(&self, riid: *const GUID, object: *mut *mut c_void) -> HRESULT;
    fn GetDevice(&self, riid: *const GUID, device: *mut *mut c_void) -> HRESULT;
    fn GetImage(&self, buffer: u32, riid: *const GUID, surface: *mut *mut c_void) -> HRESULT;
    fn GetImageIndex(&self) -> u32;
    fn GetFrameLatency(&self) -> u32;
    fn GetFrameLatencyEvent(&self) -> isize;
    fn ChangeProperties(&self, desc: *const DXGI_SWAP_CHAIN_DESC1, node_masks: *const u32, queues: *const *mut c_void) -> HRESULT;
    fn SetPresentRegion(&self, region: *const RECT) -> HRESULT;
    fn SetGammaControl(&self, count: u32, points: *const DXGI_RGB) -> HRESULT;
    fn SetFrameLatency(&self, latency: u32) -> HRESULT;
    fn Present(&self, interval: u32, flags: u32, parameters: *const DXGI_PRESENT_PARAMETERS) -> HRESULT;
    fn CheckColorSpaceSupport(&self, colour_space: DXGI_COLOR_SPACE_TYPE) -> u32;
    fn SetColorSpace(&self, colour_space: DXGI_COLOR_SPACE_TYPE) -> HRESULT;
    fn SetHDRMetaData(&self, metadata: *const VkHdrMetadata) -> HRESULT;
}

#[interface("785326d4-b77b-4826-ae70-8d08308ee6d1")]
pub unsafe trait IDXGIVkSwapChain1: IDXGIVkSwapChain {
    fn GetLastPresentCount(&self, count: *mut u64);
    fn GetFrameStatistics(&self, statistics: *mut VkFrameStatistics);
}

#[interface("e7d6c3ca-23a0-4e08-9f2f-ea5231df6633")]
pub unsafe trait IDXGIVkSwapChainFactory: IUnknown {
    fn CreateSwapChain(&self, surface_factory: *mut c_void, desc: *const DXGI_SWAP_CHAIN_DESC1, swap_chain: *mut *mut c_void) -> HRESULT;
}

/// `DXGI_VK_HDR_METADATA`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkHdrMetadata {
    pub kind: DXGI_HDR_METADATA_TYPE,
    pub hdr10: DXGI_HDR_METADATA_HDR10,
}

/// `DXGI_VK_FRAME_STATISTICS`.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct VkFrameStatistics {
    pub present_count: u64,
    pub present_qpc_time: u64,
}

const _: () = {
    assert!(size_of::<VkHdrMetadata>() == 4 + size_of::<DXGI_HDR_METADATA_HDR10>());
    assert!(size_of::<VkFrameStatistics>() == 16);
};

/// The surface vkd3d-proton presents to: the SDL window behind the `HWND`.
#[implement(IDXGIVkSurfaceFactory, IDXGIVkSurfaceExtent)]
pub struct SurfaceFactory {
    pub hwnd: usize,
}

impl IDXGIVkSurfaceExtent_Impl for SurfaceFactory_Impl {
    unsafe fn GetSurfaceExtent(&self, width: *mut u32, height: *mut u32) -> HRESULT {
        let Some(w) = crate::window::find(self.hwnd) else { return E_FAIL };
        let r = w.lock().rect;
        let (cx, cy) = ((r.right - r.left).max(0) as u32, (r.bottom - r.top).max(0) as u32);
        if width.is_null() || height.is_null() || cx == 0 || cy == 0 {
            return E_FAIL;
        }
        // SAFETY: vkd3d-proton's two outputs.
        unsafe {
            *width = cx;
            *height = cy;
        }
        HRESULT(0)
    }
}

impl IDXGIVkSurfaceFactory_Impl for SurfaceFactory_Impl {
    unsafe fn CreateSurface(&self, instance: *mut c_void, _adapter: *mut c_void, surface: *mut u64) -> i32 {
        const VK_ERROR_INITIALIZATION_FAILED: i32 = -3;
        let Some(window) = crate::window::sdl_window(self.hwnd) else {
            tracing::error!(hwnd = format_args!("{:#x}", self.hwnd), "a swap chain on a window with no SDL window");
            return VK_ERROR_INITIALIZATION_FAILED;
        };
        let Some(sdl) = crate::sdl::get() else { return VK_ERROR_INITIALIZATION_FAILED };
        // SAFETY: SDL_Vulkan_CreateSurface may be called from any thread
        // (SDL_vulkan.h); vkd3d-proton's instance has the window system's
        // surface extension (libs/d3d12core/main.c:589-591); the window was
        // made with SDL_WINDOW_VULKAN.
        if unsafe { (sdl.api.SDL_Vulkan_CreateSurface)(window as crate::sdl::Window, instance, std::ptr::null(), surface) } {
            tracing::info!(hwnd = format_args!("{:#x}", self.hwnd), "Vulkan surface made on the SDL window");
            0
        } else {
            tracing::error!(error = %sdl.api.error(), "SDL_Vulkan_CreateSurface failed");
            VK_ERROR_INITIALIZATION_FAILED
        }
    }
}

// ---------------------------------------------------------------------------
// Shared pieces.
// ---------------------------------------------------------------------------

/// `SetPrivateData`/`GetPrivateData` storage of one object.
#[derive(Default)]
pub struct PrivateData(Mutex<Vec<(GUID, Vec<u8>)>>);

impl PrivateData {
    fn set(&self, name: *const GUID, size: u32, data: *const c_void) -> windows_core::Result<()> {
        // SAFETY: the caller's GUID.
        let name = unsafe { name.as_ref() }.ok_or(windows_core::Error::from(E_POINTER))?;
        let mut all = self.0.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|(g, _)| g != name);
        if !data.is_null() && size > 0 {
            // SAFETY: the caller's `size` bytes.
            let bytes = unsafe { std::slice::from_raw_parts(data.cast::<u8>(), size as usize) }.to_vec();
            all.push((*name, bytes));
        }
        Ok(())
    }

    fn get(&self, name: *const GUID, size: *mut u32, data: *mut c_void) -> windows_core::Result<()> {
        // SAFETY: the caller's GUID and size.
        let (name, size) = unsafe { (name.as_ref(), size.as_mut()) };
        let (Some(name), Some(size)) = (name, size) else { return Err(E_POINTER.into()) };
        let all = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let Some((_, bytes)) = all.iter().find(|(g, _)| g == name) else {
            *size = 0;
            return Err(DXGI_ERROR_NOT_FOUND.into());
        };
        if data.is_null() {
            *size = bytes.len() as u32;
            return Ok(());
        }
        if (*size as usize) < bytes.len() {
            *size = bytes.len() as u32;
            return Err(DXGI_ERROR_MORE_DATA.into());
        }
        // SAFETY: the caller's buffer of `size` bytes.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), data.cast::<u8>(), bytes.len()) };
        *size = bytes.len() as u32;
        Ok(())
    }
}

/// Writes `object`, queried as `riid`, to `out`.
pub fn query<T: Interface>(object: &T, riid: *const GUID, out: *mut *mut c_void) -> windows_core::Result<()> {
    if out.is_null() || riid.is_null() {
        return Err(E_POINTER.into());
    }
    // SAFETY: a live interface, the caller's IID and out-pointer.
    unsafe { object.query(riid, out).ok() }
}

/// The LUID DXGI gives adapter `index`: zero for the one native
/// vkd3d-proton takes, which is what its devices report (see the module's notes).
pub fn luid(index: usize) -> LUID {
    if index == 0 { LUID { LowPart: 0, HighPart: 0 } } else { LUID { LowPart: 0x1000 + index as u32, HighPart: 0 } }
}

fn index_of_luid(l: &LUID) -> Option<usize> {
    let count = crate::vk::adapters().len();
    (0..count).find(|&i| {
        let m = luid(i);
        m.LowPart == l.LowPart && m.HighPart == l.HighPart
    })
}

fn wide_name<const N: usize>(text: &str) -> [u16; N] {
    let mut out = [0u16; N];
    for (i, c) in text.encode_utf16().take(N - 1).enumerate() {
        out[i] = c;
    }
    out
}

// ---------------------------------------------------------------------------
// The factory.
// ---------------------------------------------------------------------------

#[implement(IDXGIFactory5)]
pub struct Factory {
    flags: u32,
    association: AtomicUsize,
    private: PrivateData,
}

/// `CreateDXGIFactory{,1,2}`: a new factory as `riid`.
pub fn create_factory(flags: u32, riid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's out-pointer.
    unsafe { *out = std::ptr::null_mut() };
    let factory: IDXGIFactory5 = Factory { flags, association: AtomicUsize::new(0), private: PrivateData::default() }.into();
    match query(&factory, riid, out) {
        Ok(()) => HRESULT(0),
        Err(e) => e.code(),
    }
}

impl IDXGIObject_Impl for Factory_Impl {
    fn SetPrivateData(&self, name: *const GUID, size: u32, data: *const c_void) -> windows_core::Result<()> {
        self.private.set(name, size, data)
    }
    fn SetPrivateDataInterface(&self, _name: *const GUID, _unknown: Ref<IUnknown>) -> windows_core::Result<()> {
        Ok(())
    }
    fn GetPrivateData(&self, name: *const GUID, size: *mut u32, data: *mut c_void) -> windows_core::Result<()> {
        self.private.get(name, size, data)
    }
    fn GetParent(&self, _riid: *const GUID, _parent: *mut *mut c_void) -> windows_core::Result<()> {
        Err(E_NOINTERFACE_ERR.into())
    }
}

const E_NOINTERFACE_ERR: HRESULT = HRESULT(0x8000_4002_u32 as i32);

impl Factory_Impl {
    fn adapter(&self, index: usize) -> windows_core::Result<IDXGIAdapter3> {
        if index >= crate::vk::adapters().len() {
            return Err(DXGI_ERROR_NOT_FOUND.into());
        }
        let factory: IDXGIFactory5 = self.to_interface();
        Ok(Adapter { index, factory, private: PrivateData::default(), reservation: Mutex::new([0; 2]) }.into())
    }

    fn swap_chain(&self, device: Ref<IUnknown>, hwnd: HWND, desc: *const DXGI_SWAP_CHAIN_DESC1) -> windows_core::Result<IDXGISwapChain1> {
        let device = device.ok()?;
        // SAFETY: the caller's description.
        let desc = unsafe { desc.as_ref() }.ok_or(windows_core::Error::from(E_INVALIDARG))?;
        let factory: IDXGIFactory5 = self.to_interface();
        swapchain::create(factory, device, hwnd.0 as usize, desc)
    }
}

impl IDXGIFactory_Impl for Factory_Impl {
    fn EnumAdapters(&self, adapter: u32) -> windows_core::Result<IDXGIAdapter> {
        self.adapter(adapter as usize)?.cast()
    }
    fn MakeWindowAssociation(&self, window: HWND, _flags: DXGI_MWA_FLAGS) -> windows_core::Result<()> {
        // Alt+Enter and Print Screen are Sunset's own here (no exclusive full screen).
        self.association.store(window.0 as usize, Ordering::Relaxed);
        Ok(())
    }
    fn GetWindowAssociation(&self) -> windows_core::Result<HWND> {
        Ok(HWND(self.association.load(Ordering::Relaxed) as *mut c_void))
    }
    fn CreateSwapChain(&self, device: Ref<IUnknown>, desc: *const DXGI_SWAP_CHAIN_DESC, out: windows_core::OutRef<IDXGISwapChain>) -> HRESULT {
        // SAFETY: the caller's description.
        let Some(d) = (unsafe { desc.as_ref() }) else { return E_INVALIDARG };
        let desc1 = DXGI_SWAP_CHAIN_DESC1 {
            Width: d.BufferDesc.Width,
            Height: d.BufferDesc.Height,
            Format: d.BufferDesc.Format,
            Stereo: false.into(),
            SampleDesc: d.SampleDesc,
            BufferUsage: d.BufferUsage,
            BufferCount: d.BufferCount,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: d.SwapEffect,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: d.Flags,
        };
        match self.swap_chain(device, d.OutputWindow, &desc1).and_then(|s| s.cast::<IDXGISwapChain>()) {
            Ok(chain) => match out.write(Some(chain)) {
                Ok(()) => HRESULT(0),
                Err(e) => e.code(),
            },
            Err(e) => e.code(),
        }
    }
    fn CreateSoftwareAdapter(&self, _module: HMODULE) -> windows_core::Result<IDXGIAdapter> {
        Err(DXGI_ERROR_UNSUPPORTED.into())
    }
}

impl IDXGIFactory1_Impl for Factory_Impl {
    fn EnumAdapters1(&self, adapter: u32) -> windows_core::Result<IDXGIAdapter1> {
        self.adapter(adapter as usize)?.cast()
    }
    fn IsCurrent(&self) -> BOOL {
        true.into()
    }
}

impl IDXGIFactory2_Impl for Factory_Impl {
    fn IsWindowedStereoEnabled(&self) -> BOOL {
        false.into()
    }
    fn CreateSwapChainForHwnd(
        &self,
        device: Ref<IUnknown>,
        hwnd: HWND,
        desc: *const DXGI_SWAP_CHAIN_DESC1,
        _fullscreen: *const DXGI_SWAP_CHAIN_FULLSCREEN_DESC,
        _restrict: Ref<IDXGIOutput>,
    ) -> windows_core::Result<IDXGISwapChain1> {
        self.swap_chain(device, hwnd, desc)
    }
    fn CreateSwapChainForCoreWindow(&self, _device: Ref<IUnknown>, _window: Ref<IUnknown>, _desc: *const DXGI_SWAP_CHAIN_DESC1, _restrict: Ref<IDXGIOutput>) -> windows_core::Result<IDXGISwapChain1> {
        Err(DXGI_ERROR_INVALID_CALL.into())
    }
    fn GetSharedResourceAdapterLuid(&self, _resource: HANDLE) -> windows_core::Result<LUID> {
        Err(E_NOTIMPL.into())
    }
    fn RegisterStereoStatusWindow(&self, _window: HWND, _message: u32) -> windows_core::Result<u32> {
        Err(DXGI_ERROR_UNSUPPORTED.into())
    }
    fn RegisterStereoStatusEvent(&self, _event: HANDLE) -> windows_core::Result<u32> {
        Err(DXGI_ERROR_UNSUPPORTED.into())
    }
    fn UnregisterStereoStatus(&self, _cookie: u32) {}
    fn RegisterOcclusionStatusWindow(&self, _window: HWND, _message: u32) -> windows_core::Result<u32> {
        Err(DXGI_ERROR_UNSUPPORTED.into())
    }
    fn RegisterOcclusionStatusEvent(&self, _event: HANDLE) -> windows_core::Result<u32> {
        Err(DXGI_ERROR_UNSUPPORTED.into())
    }
    fn UnregisterOcclusionStatus(&self, _cookie: u32) {}
    fn CreateSwapChainForComposition(&self, _device: Ref<IUnknown>, _desc: *const DXGI_SWAP_CHAIN_DESC1, _restrict: Ref<IDXGIOutput>) -> windows_core::Result<IDXGISwapChain1> {
        Err(DXGI_ERROR_INVALID_CALL.into())
    }
}

impl IDXGIFactory3_Impl for Factory_Impl {
    fn GetCreationFlags(&self) -> DXGI_CREATE_FACTORY_FLAGS {
        DXGI_CREATE_FACTORY_FLAGS(self.flags)
    }
}

impl IDXGIFactory4_Impl for Factory_Impl {
    fn EnumAdapterByLuid(&self, luid: &LUID, riid: *const GUID, out: *mut *mut c_void) -> windows_core::Result<()> {
        let index = index_of_luid(luid).ok_or(windows_core::Error::from(DXGI_ERROR_NOT_FOUND))?;
        query(&self.adapter(index)?, riid, out)
    }
    fn EnumWarpAdapter(&self, _riid: *const GUID, _out: *mut *mut c_void) -> windows_core::Result<()> {
        // No software rasteriser behind D3D12 here (native vkd3d-proton
        // would make the device on the GPU whatever adapter is given).
        Err(DXGI_ERROR_NOT_FOUND.into())
    }
}

impl IDXGIFactory5_Impl for Factory_Impl {
    fn CheckFeatureSupport(&self, feature: DXGI_FEATURE, data: *mut c_void, size: u32) -> windows_core::Result<()> {
        if feature == DXGI_FEATURE_PRESENT_ALLOW_TEARING && size as usize == size_of::<BOOL>() && !data.is_null() {
            // vkd3d-proton presents interval 0 as IMMEDIATE, else MAILBOX,
            // else FIFO (libs/vkd3d/swapchain.c:2148-2157).
            // SAFETY: the caller's BOOL.
            unsafe { *data.cast::<BOOL>() = true.into() };
            return Ok(());
        }
        Err(DXGI_ERROR_UNSUPPORTED.into())
    }
}

// ---------------------------------------------------------------------------
// Adapters.
// ---------------------------------------------------------------------------

#[implement(IDXGIAdapter3)]
pub struct Adapter {
    index: usize,
    factory: IDXGIFactory5,
    private: PrivateData,
    reservation: Mutex<[u64; 2]>,
}

impl Adapter {
    fn info(&self) -> windows_core::Result<&'static crate::vk::Adapter> {
        crate::vk::adapters().get(self.index).ok_or(DXGI_ERROR_DEVICE_REMOVED.into())
    }

    fn desc1(&self) -> windows_core::Result<DXGI_ADAPTER_DESC1> {
        let a = self.info()?;
        let (dedicated, shared) = if a.discrete { (a.local_bytes, a.shared_bytes) } else { (0, a.local_bytes.max(a.shared_bytes)) };
        Ok(DXGI_ADAPTER_DESC1 {
            Description: wide_name(&a.name),
            VendorId: a.vendor_id,
            DeviceId: a.device_id,
            SubSysId: 0,
            Revision: 0,
            DedicatedVideoMemory: dedicated as usize,
            DedicatedSystemMemory: 0,
            SharedSystemMemory: shared as usize,
            AdapterLuid: luid(self.index),
            Flags: 0,
        })
    }
}

impl IDXGIObject_Impl for Adapter_Impl {
    fn SetPrivateData(&self, name: *const GUID, size: u32, data: *const c_void) -> windows_core::Result<()> {
        self.private.set(name, size, data)
    }
    fn SetPrivateDataInterface(&self, _name: *const GUID, _unknown: Ref<IUnknown>) -> windows_core::Result<()> {
        Ok(())
    }
    fn GetPrivateData(&self, name: *const GUID, size: *mut u32, data: *mut c_void) -> windows_core::Result<()> {
        self.private.get(name, size, data)
    }
    fn GetParent(&self, riid: *const GUID, out: *mut *mut c_void) -> windows_core::Result<()> {
        query(&self.factory, riid, out)
    }
}

impl IDXGIAdapter_Impl for Adapter_Impl {
    fn EnumOutputs(&self, output: u32) -> windows_core::Result<IDXGIOutput> {
        // Every display is the first adapter's: Wayland does not say which
        // GPU scans out which output (here both screens are the card's).
        if self.index != 0 || output as usize >= crate::display::monitors().len() {
            return Err(DXGI_ERROR_NOT_FOUND.into());
        }
        let adapter: IDXGIAdapter3 = self.to_interface();
        let made: IDXGIOutput6 = Output { display: output as usize, adapter, private: PrivateData::default() }.into();
        made.cast()
    }
    fn GetDesc(&self) -> windows_core::Result<DXGI_ADAPTER_DESC> {
        let d = self.desc1()?;
        Ok(DXGI_ADAPTER_DESC {
            Description: d.Description,
            VendorId: d.VendorId,
            DeviceId: d.DeviceId,
            SubSysId: d.SubSysId,
            Revision: d.Revision,
            DedicatedVideoMemory: d.DedicatedVideoMemory,
            DedicatedSystemMemory: d.DedicatedSystemMemory,
            SharedSystemMemory: d.SharedSystemMemory,
            AdapterLuid: d.AdapterLuid,
        })
    }
    fn CheckInterfaceSupport(&self, name: *const GUID) -> windows_core::Result<i64> {
        // SAFETY: the caller's GUID.
        let name = unsafe { name.as_ref() }.ok_or(windows_core::Error::from(E_POINTER))?;
        if *name != IDXGIDevice::IID {
            return Err(DXGI_ERROR_UNSUPPORTED.into());
        }
        // The user-mode driver's version: Vulkan's, packed as Windows packs
        // four 16-bit parts (major, minor, patch, build).
        let v = self.info()?.driver_version;
        let (major, minor, patch, build) = if self.info()?.vendor_id == 0x10de {
            (v >> 22, (v >> 14) & 0xff, (v >> 6) & 0xff, v & 0x3f)
        } else {
            (v >> 22, (v >> 12) & 0x3ff, v & 0xfff, 0)
        };
        Ok(((u64::from(major) << 48) | (u64::from(minor) << 32) | (u64::from(patch) << 16) | u64::from(build)) as i64)
    }
}

impl IDXGIAdapter1_Impl for Adapter_Impl {
    fn GetDesc1(&self) -> windows_core::Result<DXGI_ADAPTER_DESC1> {
        self.desc1()
    }
}

impl IDXGIAdapter2_Impl for Adapter_Impl {
    fn GetDesc2(&self) -> windows_core::Result<DXGI_ADAPTER_DESC2> {
        let d = self.desc1()?;
        Ok(DXGI_ADAPTER_DESC2 {
            Description: d.Description,
            VendorId: d.VendorId,
            DeviceId: d.DeviceId,
            SubSysId: d.SubSysId,
            Revision: d.Revision,
            DedicatedVideoMemory: d.DedicatedVideoMemory,
            DedicatedSystemMemory: d.DedicatedSystemMemory,
            SharedSystemMemory: d.SharedSystemMemory,
            AdapterLuid: d.AdapterLuid,
            Flags: d.Flags,
            GraphicsPreemptionGranularity: DXGI_GRAPHICS_PREEMPTION_DMA_BUFFER_BOUNDARY,
            ComputePreemptionGranularity: DXGI_COMPUTE_PREEMPTION_DMA_BUFFER_BOUNDARY,
        })
    }
}

impl IDXGIAdapter3_Impl for Adapter_Impl {
    fn RegisterHardwareContentProtectionTeardownStatusEvent(&self, _event: HANDLE) -> windows_core::Result<u32> {
        Err(DXGI_ERROR_UNSUPPORTED.into())
    }
    fn UnregisterHardwareContentProtectionTeardownStatus(&self, _cookie: u32) {}
    /// The card's budget is Vulkan's heap budget less [`local_reserve`]: NVIDIA's Linux driver
    /// reports used + free with no headroom and pages nothing out, so a title filled to it leaves
    /// the driver none (NVRM poolAllocate NO_MEMORY, VA space asserts, device lost or Xid at
    /// <70 MB free in the 2026-12-06 runs).
    fn QueryVideoMemoryInfo(&self, node: u32, group: DXGI_MEMORY_SEGMENT_GROUP, info: *mut DXGI_QUERY_VIDEO_MEMORY_INFO) -> windows_core::Result<()> {
        // SAFETY: the caller's structure.
        let info = unsafe { info.as_mut() }.ok_or(windows_core::Error::from(E_INVALIDARG))?;
        if node != 0 {
            return Err(E_INVALIDARG.into());
        }
        let (local_budget, local_usage, shared_budget, shared_usage) = crate::vk::budget(self.index).ok_or(windows_core::Error::from(DXGI_ERROR_DEVICE_REMOVED))?;
        let reservation = self.reservation.lock().unwrap_or_else(|e| e.into_inner());
        let (budget, usage, reserved) = if group == DXGI_MEMORY_SEGMENT_GROUP_LOCAL {
            (local_budget.saturating_sub(local_reserve()), local_usage, reservation[0])
        } else {
            (shared_budget, shared_usage, reservation[1])
        };
        *info = DXGI_QUERY_VIDEO_MEMORY_INFO { Budget: budget, CurrentUsage: usage, AvailableForReservation: budget / 2, CurrentReservation: reserved };
        Ok(())
    }
    fn SetVideoMemoryReservation(&self, _node: u32, group: DXGI_MEMORY_SEGMENT_GROUP, reservation: u64) -> windows_core::Result<()> {
        let mut r = self.reservation.lock().unwrap_or_else(|e| e.into_inner());
        r[usize::from(group != DXGI_MEMORY_SEGMENT_GROUP_LOCAL)] = reservation;
        Ok(())
    }
    fn RegisterVideoMemoryBudgetChangeNotificationEvent(&self, _event: HANDLE) -> windows_core::Result<u32> {
        Ok(1)
    }
    fn UnregisterVideoMemoryBudgetChangeNotification(&self, _cookie: u32) {}
}

// ---------------------------------------------------------------------------
// Outputs: SDL's displays.
// ---------------------------------------------------------------------------

#[implement(IDXGIOutput6)]
pub struct Output {
    display: usize,
    adapter: IDXGIAdapter3,
    private: PrivateData,
}

/// The output for `hwnd`'s display, for `GetContainingOutput`.
pub fn output_for_window(adapter: IDXGIAdapter3, hwnd: usize) -> windows_core::Result<IDXGIOutput> {
    let monitor = crate::display::MonitorFromWindow(hwnd as _, 2) as usize; // MONITOR_DEFAULTTONEAREST
    let display = monitor.checked_sub(0x0065_0000).filter(|&i| i < crate::display::monitors().len()).ok_or(windows_core::Error::from(DXGI_ERROR_NOT_FOUND))?;
    let made: IDXGIOutput6 = Output { display, adapter, private: PrivateData::default() }.into();
    made.cast()
}

impl Output {
    fn display(&self) -> windows_core::Result<crate::sdl::Display> {
        crate::display::monitors().into_iter().nth(self.display).ok_or(DXGI_ERROR_NOT_FOUND.into())
    }

    fn mode(&self, format: DXGI_FORMAT) -> windows_core::Result<DXGI_MODE_DESC> {
        let d = self.display()?;
        let hz = if d.refresh_hz > 0.0 { d.refresh_hz } else { 60.0 };
        Ok(DXGI_MODE_DESC {
            Width: d.width.max(d.bounds.w) as u32,
            Height: d.height.max(d.bounds.h) as u32,
            RefreshRate: DXGI_RATIONAL { Numerator: (hz * 1000.0).round() as u32, Denominator: 1000 },
            Format: if format == DXGI_FORMAT_UNKNOWN { DXGI_FORMAT_R8G8B8A8_UNORM } else { format },
            ScanlineOrdering: DXGI_MODE_SCANLINE_ORDER_PROGRESSIVE,
            Scaling: DXGI_MODE_SCALING_UNSPECIFIED,
        })
    }

    fn desc(&self) -> windows_core::Result<DXGI_OUTPUT_DESC> {
        let d = self.display()?;
        Ok(DXGI_OUTPUT_DESC {
            DeviceName: wide_name(&format!(r"\\.\DISPLAY{}", self.display + 1)),
            DesktopCoordinates: RECT { left: d.bounds.x, top: d.bounds.y, right: d.bounds.x + d.bounds.w, bottom: d.bounds.y + d.bounds.h },
            AttachedToDesktop: true.into(),
            Rotation: DXGI_MODE_ROTATION_IDENTITY,
            Monitor: HMONITOR((0x0065_0000 + self.display) as *mut c_void),
        })
    }
}

/// When the next refresh of a `hz` display starts, counted from `epoch`:
/// no vertical blank is visible to a Wayland client, so the next multiple of
/// the period stands in for it.
fn next_vblank(epoch: Instant, now: Instant, hz: f32) -> Instant {
    let period = Duration::from_secs_f64(1.0 / f64::from(if hz > 0.0 { hz } else { 60.0 }));
    let since = now.duration_since(epoch);
    let periods = (since.as_secs_f64() / period.as_secs_f64()).floor() as u32 + 1;
    epoch + period * periods
}

impl IDXGIObject_Impl for Output_Impl {
    fn SetPrivateData(&self, name: *const GUID, size: u32, data: *const c_void) -> windows_core::Result<()> {
        self.private.set(name, size, data)
    }
    fn SetPrivateDataInterface(&self, _name: *const GUID, _unknown: Ref<IUnknown>) -> windows_core::Result<()> {
        Ok(())
    }
    fn GetPrivateData(&self, name: *const GUID, size: *mut u32, data: *mut c_void) -> windows_core::Result<()> {
        self.private.get(name, size, data)
    }
    fn GetParent(&self, riid: *const GUID, out: *mut *mut c_void) -> windows_core::Result<()> {
        query(&self.adapter, riid, out)
    }
}

impl IDXGIOutput_Impl for Output_Impl {
    fn GetDesc(&self) -> windows_core::Result<DXGI_OUTPUT_DESC> {
        self.desc()
    }
    fn GetDisplayModeList(&self, format: DXGI_FORMAT, _flags: DXGI_ENUM_MODES, count: *mut u32, desc: *mut DXGI_MODE_DESC) -> windows_core::Result<()> {
        // SAFETY: the caller's count, and its array of `*count` modes.
        unsafe {
            let count = count.as_mut().ok_or(windows_core::Error::from(E_POINTER))?;
            if desc.is_null() {
                *count = 1;
                return Ok(());
            }
            if *count < 1 {
                return Err(DXGI_ERROR_MORE_DATA.into());
            }
            *desc = self.mode(format)?;
            *count = 1;
        }
        Ok(())
    }
    fn FindClosestMatchingMode(&self, wanted: *const DXGI_MODE_DESC, closest: *mut DXGI_MODE_DESC, _device: Ref<IUnknown>) -> windows_core::Result<()> {
        // SAFETY: the caller's modes.
        unsafe {
            let format = wanted.as_ref().map_or(DXGI_FORMAT_UNKNOWN, |w| w.Format);
            *closest.as_mut().ok_or(windows_core::Error::from(E_POINTER))? = self.mode(format)?;
        }
        Ok(())
    }
    fn WaitForVBlank(&self) -> windows_core::Result<()> {
        static EPOCH: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        let epoch = *EPOCH.get_or_init(Instant::now);
        let hz = self.display()?.refresh_hz;
        let now = Instant::now();
        std::thread::sleep(next_vblank(epoch, now, hz).saturating_duration_since(now));
        Ok(())
    }
    fn TakeOwnership(&self, _device: Ref<IUnknown>, _exclusive: BOOL) -> windows_core::Result<()> {
        Err(DXGI_ERROR_UNSUPPORTED.into())
    }
    fn ReleaseOwnership(&self) {}
    fn GetGammaControlCapabilities(&self, _caps: *mut DXGI_GAMMA_CONTROL_CAPABILITIES) -> windows_core::Result<()> {
        Err(DXGI_ERROR_NOT_CURRENTLY_AVAILABLE.into())
    }
    fn SetGammaControl(&self, _array: *const DXGI_GAMMA_CONTROL) -> windows_core::Result<()> {
        Err(DXGI_ERROR_NOT_CURRENTLY_AVAILABLE.into())
    }
    fn GetGammaControl(&self, _array: *mut DXGI_GAMMA_CONTROL) -> windows_core::Result<()> {
        Err(DXGI_ERROR_NOT_CURRENTLY_AVAILABLE.into())
    }
    fn SetDisplaySurface(&self, _surface: Ref<IDXGISurface>) -> windows_core::Result<()> {
        Err(DXGI_ERROR_UNSUPPORTED.into())
    }
    fn GetDisplaySurfaceData(&self, _destination: Ref<IDXGISurface>) -> windows_core::Result<()> {
        Err(DXGI_ERROR_UNSUPPORTED.into())
    }
    fn GetFrameStatistics(&self, _stats: *mut DXGI_FRAME_STATISTICS) -> windows_core::Result<()> {
        Err(DXGI_ERROR_FRAME_STATISTICS_DISJOINT.into())
    }
}

impl IDXGIOutput1_Impl for Output_Impl {
    fn GetDisplayModeList1(&self, format: DXGI_FORMAT, _flags: DXGI_ENUM_MODES, count: *mut u32, desc: *mut DXGI_MODE_DESC1) -> windows_core::Result<()> {
        // SAFETY: the caller's count, and its array of `*count` modes.
        unsafe {
            let count = count.as_mut().ok_or(windows_core::Error::from(E_POINTER))?;
            if desc.is_null() {
                *count = 1;
                return Ok(());
            }
            if *count < 1 {
                return Err(DXGI_ERROR_MORE_DATA.into());
            }
            let m = self.mode(format)?;
            *desc = DXGI_MODE_DESC1 {
                Width: m.Width,
                Height: m.Height,
                RefreshRate: m.RefreshRate,
                Format: m.Format,
                ScanlineOrdering: m.ScanlineOrdering,
                Scaling: m.Scaling,
                Stereo: false.into(),
            };
            *count = 1;
        }
        Ok(())
    }
    fn FindClosestMatchingMode1(&self, wanted: *const DXGI_MODE_DESC1, closest: *mut DXGI_MODE_DESC1, _device: Ref<IUnknown>) -> windows_core::Result<()> {
        // SAFETY: the caller's modes.
        unsafe {
            let format = wanted.as_ref().map_or(DXGI_FORMAT_UNKNOWN, |w| w.Format);
            let m = self.mode(format)?;
            *closest.as_mut().ok_or(windows_core::Error::from(E_POINTER))? = DXGI_MODE_DESC1 {
                Width: m.Width,
                Height: m.Height,
                RefreshRate: m.RefreshRate,
                Format: m.Format,
                ScanlineOrdering: m.ScanlineOrdering,
                Scaling: m.Scaling,
                Stereo: false.into(),
            };
        }
        Ok(())
    }
    fn GetDisplaySurfaceData1(&self, _destination: Ref<IDXGIResource>) -> windows_core::Result<()> {
        Err(DXGI_ERROR_UNSUPPORTED.into())
    }
    fn DuplicateOutput(&self, _device: Ref<IUnknown>) -> windows_core::Result<IDXGIOutputDuplication> {
        Err(DXGI_ERROR_UNSUPPORTED.into())
    }
}

impl IDXGIOutput2_Impl for Output_Impl {
    fn SupportsOverlays(&self) -> BOOL {
        false.into()
    }
}

impl IDXGIOutput3_Impl for Output_Impl {
    fn CheckOverlaySupport(&self, _format: DXGI_FORMAT, _device: Ref<IUnknown>) -> windows_core::Result<u32> {
        Err(DXGI_ERROR_UNSUPPORTED.into())
    }
}

impl IDXGIOutput4_Impl for Output_Impl {
    fn CheckOverlayColorSpaceSupport(&self, _format: DXGI_FORMAT, _colour_space: DXGI_COLOR_SPACE_TYPE, _device: Ref<IUnknown>) -> windows_core::Result<u32> {
        Err(DXGI_ERROR_UNSUPPORTED.into())
    }
}

impl IDXGIOutput5_Impl for Output_Impl {
    fn DuplicateOutput1(&self, _device: Ref<IUnknown>, _flags: u32, _count: u32, _formats: *const DXGI_FORMAT) -> windows_core::Result<IDXGIOutputDuplication> {
        Err(DXGI_ERROR_UNSUPPORTED.into())
    }
}

impl IDXGIOutput6_Impl for Output_Impl {
    fn GetDesc1(&self) -> windows_core::Result<DXGI_OUTPUT_DESC1> {
        let d = self.desc()?;
        // An SDR display in sRGB/BT.709: no HDR metadata reaches us here.
        Ok(DXGI_OUTPUT_DESC1 {
            DeviceName: d.DeviceName,
            DesktopCoordinates: d.DesktopCoordinates,
            AttachedToDesktop: d.AttachedToDesktop,
            Rotation: d.Rotation,
            Monitor: d.Monitor,
            BitsPerColor: 8,
            ColorSpace: DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709,
            RedPrimary: [0.640, 0.330],
            GreenPrimary: [0.300, 0.600],
            BluePrimary: [0.150, 0.060],
            WhitePoint: [0.3127, 0.3290],
            MinLuminance: 0.5,
            MaxLuminance: 270.0,
            MaxFullFrameLuminance: 270.0,
        })
    }
    fn CheckHardwareCompositionSupport(&self) -> windows_core::Result<u32> {
        Ok(0)
    }
}

/// `dxgi.dll!CreateDXGIFactory`, for lookups by name (no symbol of that name is defined here).
pub extern "system" fn create_factory_0(riid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    create_factory(0, riid, out)
}

#[unsafe(no_mangle)]
pub extern "system" fn CreateDXGIFactory1(riid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    create_factory(0, riid, out)
}

#[unsafe(no_mangle)]
pub extern "system" fn CreateDXGIFactory2(flags: DXGI_CREATE_FACTORY_FLAGS, riid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    create_factory(flags.0, riid, out)
}

/// Bytes of the card's memory kept out of the budget DXGI reports (`SUNSET_VRAM_RESERVE_MB`,
/// default 1024; 0 reports the driver's figure as it is). Windows' budget leaves headroom of its
/// own and pages out the rest; NVIDIA's Linux driver does neither.
fn local_reserve() -> u64 {
    static RESERVE: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *RESERVE.get_or_init(|| {
        let mb = std::env::var("SUNSET_VRAM_RESERVE_MB").ok().and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(1024);
        tracing::info!(mb, "DXGI: card memory kept out of the reported budget (SUNSET_VRAM_RESERVE_MB)");
        mb << 20
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The factory answers every interface Sunset asks of it; there is no
    /// WARP adapter.
    #[test]
    fn the_factory_answers_its_interfaces() {
        let mut raw = std::ptr::null_mut();
        assert_eq!(CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0), &IDXGIFactory4::IID, &mut raw), HRESULT(0));
        // SAFETY: a factory we just made, as IDXGIFactory4.
        let factory = unsafe { IDXGIFactory4::from_raw(raw) };
        for iid in [IDXGIFactory::IID, IDXGIFactory1::IID, IDXGIFactory2::IID, IDXGIFactory5::IID, IDXGIObject::IID] {
            let mut other = std::ptr::null_mut();
            // SAFETY: a QueryInterface on our factory.
            assert_eq!(unsafe { factory.query(&iid, &mut other) }, HRESULT(0));
            // SAFETY: the reference the query gave.
            drop(unsafe { IUnknown::from_raw(other) });
        }
        // SAFETY: a plain call on our factory.
        assert!(unsafe { factory.EnumWarpAdapter::<IDXGIAdapter>() }.is_err());
    }

    /// The first adapter is the one native vkd3d-proton takes, with LUID
    /// zero, as its devices report.
    #[test]
    #[ignore = "needs Vulkan (SUNSET_VULKAN or libvulkan.so.1 on the loader path) and a GPU"]
    fn adapters_come_from_vulkan_and_the_first_has_luid_zero() {
        let factory: IDXGIFactory4 = {
            let mut raw = std::ptr::null_mut();
            assert_eq!(CreateDXGIFactory1(&IDXGIFactory4::IID, &mut raw), HRESULT(0));
            // SAFETY: as above.
            unsafe { IDXGIFactory4::from_raw(raw) }
        };
        // SAFETY: plain calls on our factory.
        unsafe {
            let first: IDXGIAdapter1 = factory.EnumAdapterByLuid(LUID::default()).unwrap();
            let desc = first.GetDesc1().unwrap();
            assert_eq!((desc.AdapterLuid.LowPart, desc.AdapterLuid.HighPart), (0, 0));
            let name = String::from_utf16_lossy(&desc.Description);
            println!("adapter 0: {} ({} MiB)", name.trim_end_matches('\0'), desc.DedicatedVideoMemory >> 20);
            assert!(factory.EnumAdapters1(crate::vk::adapters().len() as u32).is_err());
        }
    }

    #[test]
    fn vertical_blanks_fall_on_the_period() {
        let epoch = Instant::now();
        let at = next_vblank(epoch, epoch + Duration::from_millis(20), 60.0);
        let since = at.duration_since(epoch).as_secs_f64();
        assert!((since - 2.0 / 60.0).abs() < 1e-6, "{since}");
    }
}
