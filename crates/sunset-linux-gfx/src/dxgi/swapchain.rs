//! `IDXGISwapChain4` over vkd3d-proton's `IDXGIVkSwapChain`: vkd3d-proton
//! owns the Vulkan swap chain, the back buffers (`ID3D12Resource`s), the
//! present thread and the frame latency; this maps DXGI's calls onto it and
//! keeps what DXGI reports (the description, the window, the present count).
//!
//! Exclusive full screen is not done (`SetFullscreenState(TRUE)` answers
//! `DXGI_ERROR_NOT_CURRENTLY_AVAILABLE`, as DXGI does when it cannot):
//! Sunset itself goes borderless instead (`sunset_hle`'s lifecycle module,
//! "Exclusive full screen is not used").
//!
//! The frame latency object (`GetFrameLatencyWaitableObject`) is the file
//! descriptor vkd3d-proton gives (an eventfd it signals per frame,
//! `libs/vkd3d/swapchain.c:715-746`), as a `sunset_linux_core` fd handle; waiting
//! on it belongs to sunset-linux-rt's waits (poll, then read the count).

#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]
#![allow(clippy::too_many_arguments)]

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::Foundation::{E_INVALIDARG, E_POINTER, HANDLE, HWND};
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows_core::{BOOL, GUID, HRESULT, IUnknown, Interface, Ref, implement};

use super::{IDXGIVkSurfaceFactory, IDXGIVkSwapChain, IDXGIVkSwapChain1, IDXGIVkSwapChainFactory, PrivateData, SurfaceFactory, VkFrameStatistics, VkHdrMetadata, query};

#[implement(IDXGISwapChain4)]
pub struct SwapChain {
    factory: IDXGIFactory5,
    chain: IDXGIVkSwapChain,
    chain1: Option<IDXGIVkSwapChain1>,
    hwnd: usize,
    desc: Mutex<DXGI_SWAP_CHAIN_DESC1>,
    presents: AtomicU32,
    source: Mutex<(u32, u32)>,
    background: Mutex<DXGI_RGBA>,
    private: PrivateData,
}

/// The client size of `hwnd` (a zero width or height in a description means it).
fn client_size(hwnd: usize) -> (u32, u32) {
    let mut r = windows_sys::Win32::Foundation::RECT { left: 0, top: 0, right: 0, bottom: 0 };
    crate::window::GetClientRect(hwnd as _, &mut r);
    ((r.right - r.left).max(1) as u32, (r.bottom - r.top).max(1) as u32)
}

/// A swap chain for `hwnd` on the vkd3d-proton queue `device`.
pub fn create(factory: IDXGIFactory5, device: &IUnknown, hwnd: usize, desc: &DXGI_SWAP_CHAIN_DESC1) -> windows_core::Result<IDXGISwapChain1> {
    if crate::window::find(hwnd).is_none() {
        return Err(DXGI_ERROR_INVALID_CALL.into());
    }
    let swap_factory: IDXGIVkSwapChainFactory = device.cast().inspect_err(|e| {
        tracing::error!(error = %e, "the swap chain's device is not a vkd3d-proton command queue");
    })?;
    let mut d = *desc;
    if d.Width == 0 || d.Height == 0 {
        let (w, h) = client_size(hwnd);
        if d.Width == 0 {
            d.Width = w;
        }
        if d.Height == 0 {
            d.Height = h;
        }
    }
    if d.BufferCount < 2 || d.BufferCount > 16 {
        return Err(DXGI_ERROR_INVALID_CALL.into());
    }
    let surface: IDXGIVkSurfaceFactory = SurfaceFactory { hwnd }.into();
    let mut raw = std::ptr::null_mut();
    // SAFETY: vkd3d-proton's factory; our surface factory (used during the
    // call only, libs/vkd3d/swapchain.c:3843-3870); the description lives
    // through the call.
    unsafe { swap_factory.CreateSwapChain(surface.as_raw(), &d, &mut raw) }.ok().inspect_err(|e| {
        tracing::error!(error = %e, width = d.Width, height = d.Height, format = d.Format.0, buffers = d.BufferCount, "vkd3d-proton refused the swap chain");
    })?;
    // SAFETY: the reference CreateSwapChain returned.
    let chain = unsafe { IDXGIVkSwapChain::from_raw(raw) };
    let chain1 = chain.cast::<IDXGIVkSwapChain1>().ok();
    tracing::info!(hwnd = format_args!("{hwnd:#x}"), width = d.Width, height = d.Height, format = d.Format.0, buffers = d.BufferCount, "swap chain made (vkd3d-proton)");
    let made: IDXGISwapChain4 = SwapChain {
        factory,
        chain,
        chain1,
        hwnd,
        desc: Mutex::new(d),
        presents: AtomicU32::new(0),
        source: Mutex::new((d.Width, d.Height)),
        background: Mutex::new(DXGI_RGBA::default()),
        private: PrivateData::default(),
    }
    .into();
    made.cast()
}

impl SwapChain {
    fn desc(&self) -> DXGI_SWAP_CHAIN_DESC1 {
        *self.desc.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn present(&self, interval: u32, flags: DXGI_PRESENT, parameters: *const DXGI_PRESENT_PARAMETERS) -> HRESULT {
        if flags.0 & DXGI_PRESENT_TEST.0 != 0 {
            let minimized = crate::window::find(self.hwnd).is_some_and(|w| w.lock().minimized);
            return if minimized { HRESULT(0x087a_0001) } else { HRESULT(0) }; // DXGI_STATUS_OCCLUDED
        }
        // SAFETY: our live vkd3d-proton swap chain; the caller's parameters.
        let hr = unsafe { self.chain.Present(interval, flags.0, parameters) };
        if hr.is_ok() {
            self.presents.fetch_add(1, Ordering::Relaxed);
        }
        hr
    }

    fn resize(&self, count: u32, width: u32, height: u32, format: DXGI_FORMAT, flags: u32, masks: *const u32, queues: *const *mut c_void) -> windows_core::Result<()> {
        let mut d = self.desc();
        if count != 0 {
            d.BufferCount = count;
        }
        let (w, h) = if width == 0 || height == 0 { client_size(self.hwnd) } else { (width, height) };
        d.Width = if width == 0 { w } else { width };
        d.Height = if height == 0 { h } else { height };
        if format != DXGI_FORMAT_UNKNOWN {
            d.Format = format;
        }
        d.Flags = flags;
        // SAFETY: our live swap chain; the description lives through the call.
        unsafe { self.chain.ChangeProperties(&d, masks, queues) }.ok()?;
        *self.desc.lock().unwrap_or_else(|e| e.into_inner()) = d;
        *self.source.lock().unwrap_or_else(|e| e.into_inner()) = (d.Width, d.Height);
        tracing::info!(width = d.Width, height = d.Height, format = d.Format.0, buffers = d.BufferCount, "swap chain resized");
        Ok(())
    }
}

impl IDXGIObject_Impl for SwapChain_Impl {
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

impl IDXGIDeviceSubObject_Impl for SwapChain_Impl {
    fn GetDevice(&self, riid: *const GUID, out: *mut *mut c_void) -> windows_core::Result<()> {
        // SAFETY: our live swap chain; the caller's IID and out-pointer.
        unsafe { self.chain.GetDevice(riid, out) }.ok()
    }
}

impl IDXGISwapChain_Impl for SwapChain_Impl {
    fn Present(&self, interval: u32, flags: DXGI_PRESENT) -> HRESULT {
        self.present(interval, flags, std::ptr::null())
    }
    fn GetBuffer(&self, buffer: u32, riid: *const GUID, out: *mut *mut c_void) -> windows_core::Result<()> {
        if out.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: our live swap chain; the caller's IID and out-pointer.
        unsafe { self.chain.GetImage(buffer, riid, out) }.ok()
    }
    fn SetFullscreenState(&self, fullscreen: BOOL, _target: Ref<IDXGIOutput>) -> windows_core::Result<()> {
        if fullscreen.as_bool() {
            return Err(DXGI_ERROR_NOT_CURRENTLY_AVAILABLE.into());
        }
        Ok(())
    }
    fn GetFullscreenState(&self, fullscreen: *mut BOOL, target: windows_core::OutRef<IDXGIOutput>) -> windows_core::Result<()> {
        if !fullscreen.is_null() {
            // SAFETY: the caller's BOOL.
            unsafe { *fullscreen = false.into() };
        }
        if !target.is_null() {
            target.write(None)?;
        }
        Ok(())
    }
    fn GetDesc(&self) -> windows_core::Result<DXGI_SWAP_CHAIN_DESC> {
        let d = self.desc();
        Ok(DXGI_SWAP_CHAIN_DESC {
            BufferDesc: DXGI_MODE_DESC {
                Width: d.Width,
                Height: d.Height,
                RefreshRate: DXGI_RATIONAL { Numerator: 0, Denominator: 0 },
                Format: d.Format,
                ScanlineOrdering: DXGI_MODE_SCANLINE_ORDER_UNSPECIFIED,
                Scaling: DXGI_MODE_SCALING_UNSPECIFIED,
            },
            SampleDesc: d.SampleDesc,
            BufferUsage: d.BufferUsage,
            BufferCount: d.BufferCount,
            OutputWindow: HWND(self.hwnd as *mut c_void),
            Windowed: true.into(),
            SwapEffect: d.SwapEffect,
            Flags: d.Flags,
        })
    }
    fn ResizeBuffers(&self, count: u32, width: u32, height: u32, format: DXGI_FORMAT, flags: &DXGI_SWAP_CHAIN_FLAG) -> windows_core::Result<()> {
        self.resize(count, width, height, format, flags.0 as u32, std::ptr::null(), std::ptr::null())
    }
    fn ResizeTarget(&self, mode: *const DXGI_MODE_DESC) -> windows_core::Result<()> {
        // SAFETY: the caller's mode.
        let mode = unsafe { mode.as_ref() }.ok_or(windows_core::Error::from(E_INVALIDARG))?;
        if mode.Width > 0 && mode.Height > 0 {
            crate::window::SetWindowPos(self.hwnd as _, std::ptr::null_mut(), 0, 0, mode.Width as i32, mode.Height as i32, 0x0002 | 0x0004 | 0x0010);
        }
        Ok(())
    }
    fn GetContainingOutput(&self) -> windows_core::Result<IDXGIOutput> {
        // SAFETY: our live swap chain's device; vkd3d-proton native has no
        // adapter behind it, so the first adapter (the one it takes) stands in.
        let factory: IDXGIFactory1 = self.factory.cast()?;
        // SAFETY: a plain call on our factory.
        let adapter: IDXGIAdapter3 = unsafe { factory.EnumAdapters1(0) }?.cast()?;
        super::output_for_window(adapter, self.hwnd)
    }
    fn GetFrameStatistics(&self, stats: *mut DXGI_FRAME_STATISTICS) -> windows_core::Result<()> {
        // SAFETY: the caller's structure.
        let stats = unsafe { stats.as_mut() }.ok_or(windows_core::Error::from(E_INVALIDARG))?;
        let Some(chain1) = &self.chain1 else { return Err(DXGI_ERROR_FRAME_STATISTICS_DISJOINT.into()) };
        let mut s = VkFrameStatistics::default();
        // SAFETY: our live swap chain; a structure of ours.
        unsafe { chain1.GetFrameStatistics(&mut s) };
        if s.present_count == 0 {
            return Err(DXGI_ERROR_FRAME_STATISTICS_DISJOINT.into());
        }
        *stats = DXGI_FRAME_STATISTICS {
            PresentCount: s.present_count as u32,
            PresentRefreshCount: 0,
            SyncRefreshCount: 0,
            SyncQPCTime: s.present_qpc_time as i64,
            SyncGPUTime: 0,
        };
        Ok(())
    }
    fn GetLastPresentCount(&self) -> windows_core::Result<u32> {
        match &self.chain1 {
            Some(chain1) => {
                let mut count = 0u64;
                // SAFETY: our live swap chain; a counter of ours.
                unsafe { chain1.GetLastPresentCount(&mut count) };
                Ok(count as u32)
            }
            None => Ok(self.presents.load(Ordering::Relaxed)),
        }
    }
}

impl IDXGISwapChain1_Impl for SwapChain_Impl {
    fn GetDesc1(&self) -> windows_core::Result<DXGI_SWAP_CHAIN_DESC1> {
        Ok(self.desc())
    }
    fn GetFullscreenDesc(&self) -> windows_core::Result<DXGI_SWAP_CHAIN_FULLSCREEN_DESC> {
        Ok(DXGI_SWAP_CHAIN_FULLSCREEN_DESC { Windowed: true.into(), ..Default::default() })
    }
    fn GetHwnd(&self) -> windows_core::Result<HWND> {
        Ok(HWND(self.hwnd as *mut c_void))
    }
    fn GetCoreWindow(&self, _riid: *const GUID, _out: *mut *mut c_void) -> windows_core::Result<()> {
        Err(DXGI_ERROR_INVALID_CALL.into())
    }
    fn Present1(&self, interval: u32, flags: DXGI_PRESENT, parameters: *const DXGI_PRESENT_PARAMETERS) -> HRESULT {
        self.present(interval, flags, parameters)
    }
    fn IsTemporaryMonoSupported(&self) -> BOOL {
        false.into()
    }
    fn GetRestrictToOutput(&self) -> windows_core::Result<IDXGIOutput> {
        Err(DXGI_ERROR_NOT_FOUND.into())
    }
    fn SetBackgroundColor(&self, colour: *const DXGI_RGBA) -> windows_core::Result<()> {
        // SAFETY: the caller's colour.
        let colour = unsafe { colour.as_ref() }.ok_or(windows_core::Error::from(E_INVALIDARG))?;
        *self.background.lock().unwrap_or_else(|e| e.into_inner()) = *colour;
        Ok(())
    }
    fn GetBackgroundColor(&self) -> windows_core::Result<DXGI_RGBA> {
        Ok(*self.background.lock().unwrap_or_else(|e| e.into_inner()))
    }
    fn SetRotation(&self, rotation: DXGI_MODE_ROTATION) -> windows_core::Result<()> {
        if rotation == DXGI_MODE_ROTATION_IDENTITY { Ok(()) } else { Err(DXGI_ERROR_UNSUPPORTED.into()) }
    }
    fn GetRotation(&self) -> windows_core::Result<DXGI_MODE_ROTATION> {
        Ok(DXGI_MODE_ROTATION_IDENTITY)
    }
}

impl IDXGISwapChain2_Impl for SwapChain_Impl {
    fn SetSourceSize(&self, width: u32, height: u32) -> windows_core::Result<()> {
        let d = self.desc();
        if width == 0 || height == 0 || width > d.Width || height > d.Height {
            return Err(E_INVALIDARG.into());
        }
        *self.source.lock().unwrap_or_else(|e| e.into_inner()) = (width, height);
        Ok(())
    }
    fn GetSourceSize(&self, width: *mut u32, height: *mut u32) -> windows_core::Result<()> {
        let (w, h) = *self.source.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the caller's outputs.
        unsafe {
            *width.as_mut().ok_or(windows_core::Error::from(E_INVALIDARG))? = w;
            *height.as_mut().ok_or(windows_core::Error::from(E_INVALIDARG))? = h;
        }
        Ok(())
    }
    fn SetMaximumFrameLatency(&self, latency: u32) -> windows_core::Result<()> {
        // SAFETY: our live swap chain.
        unsafe { self.chain.SetFrameLatency(latency) }.ok()
    }
    fn GetMaximumFrameLatency(&self) -> windows_core::Result<u32> {
        // SAFETY: our live swap chain.
        Ok(unsafe { self.chain.GetFrameLatency() })
    }
    fn GetFrameLatencyWaitableObject(&self) -> HANDLE {
        // SAFETY: our live swap chain; the descriptor it returns is a new one (dup).
        let fd = unsafe { self.chain.GetFrameLatencyEvent() };
        if fd <= 0 {
            return HANDLE(std::ptr::null_mut());
        }
        HANDLE(sunset_linux_core::fd_handle(fd as i32) as *mut c_void)
    }
    fn SetMatrixTransform(&self, _matrix: *const DXGI_MATRIX_3X2_F) -> windows_core::Result<()> {
        Err(DXGI_ERROR_INVALID_CALL.into())
    }
    fn GetMatrixTransform(&self, _matrix: *mut DXGI_MATRIX_3X2_F) -> windows_core::Result<()> {
        Err(DXGI_ERROR_INVALID_CALL.into())
    }
}

impl IDXGISwapChain3_Impl for SwapChain_Impl {
    fn GetCurrentBackBufferIndex(&self) -> u32 {
        // SAFETY: our live swap chain.
        unsafe { self.chain.GetImageIndex() }
    }
    fn CheckColorSpaceSupport(&self, colour_space: DXGI_COLOR_SPACE_TYPE) -> windows_core::Result<u32> {
        // SAFETY: our live swap chain.
        Ok(unsafe { self.chain.CheckColorSpaceSupport(colour_space) })
    }
    fn SetColorSpace1(&self, colour_space: DXGI_COLOR_SPACE_TYPE) -> windows_core::Result<()> {
        // SAFETY: our live swap chain.
        unsafe { self.chain.SetColorSpace(colour_space) }.ok()
    }
    fn ResizeBuffers1(
        &self,
        count: u32,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
        flags: &DXGI_SWAP_CHAIN_FLAG,
        masks: *const u32,
        queues: *const Option<IUnknown>,
    ) -> windows_core::Result<()> {
        // Option<IUnknown> is a nullable interface pointer: the same array.
        self.resize(count, width, height, format, flags.0 as u32, masks, queues.cast())
    }
}

impl IDXGISwapChain4_Impl for SwapChain_Impl {
    fn SetHDRMetaData(&self, kind: DXGI_HDR_METADATA_TYPE, size: u32, data: *const c_void) -> windows_core::Result<()> {
        let mut metadata = VkHdrMetadata { kind, ..Default::default() };
        if kind == DXGI_HDR_METADATA_TYPE_HDR10 {
            if data.is_null() || (size as usize) < size_of::<DXGI_HDR_METADATA_HDR10>() {
                return Err(E_INVALIDARG.into());
            }
            // SAFETY: the caller's HDR10 metadata, of the size checked.
            metadata.hdr10 = unsafe { *data.cast::<DXGI_HDR_METADATA_HDR10>() };
        } else if kind != DXGI_HDR_METADATA_TYPE_NONE {
            return Err(E_INVALIDARG.into());
        }
        // SAFETY: our live swap chain; a structure of ours.
        unsafe { self.chain.SetHDRMetaData(&metadata) }.ok()
    }
}
