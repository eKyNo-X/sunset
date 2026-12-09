// Sunset: Reflex on Linux without NVAPI. The layer's Reflex speaks NVAPI's three calls (set sleep mode, sleep,
// latency marker); natively there is no nvapi64.dll, so they go straight to vkd3d-proton's low latency device
// (`ID3DLowLatencyDevice`, VK_NV_low_latency2), as dxvk-nvapi does under Proton. NVAPI's marker kinds are
// VkLatencyMarkerNV's numbers (0 to 5). Included by reflex.rs (tools/sunset/hooks.py).

/// `ID3DLowLatencyDevice` (vkd3d-proton's include/vkd3d_device_vkd3d_ext.idl).
const IID_LOW_LATENCY_DEVICE: windows::core::GUID = windows::core::GUID::from_u128(0xf3112584_41f9_348d_a59b_00b7e1d285d6);

#[repr(C)]
struct LowLatencyVtbl {
    query_interface: usize,
    add_ref: usize,
    release: usize,
    supports_low_latency: unsafe extern "C" fn(*mut c_void) -> i32,
    latency_sleep: unsafe extern "C" fn(*mut c_void) -> i32,
    set_latency_sleep_mode: unsafe extern "C" fn(*mut c_void, i32, i32, u32) -> i32,
    set_latency_marker: unsafe extern "C" fn(*mut c_void, u64, u32) -> i32,
}

/// The low latency device's table.
unsafe fn sunset_vtbl(device: *mut c_void) -> &'static LowLatencyVtbl {
    // SAFETY: a COM object's first word is its table (the caller's device).
    unsafe { &**device.cast::<*const LowLatencyVtbl>() }
}

unsafe extern "C" fn sunset_set_sleep_mode(device: *mut c_void, mode: *mut SleepMode) -> i32 {
    // SAFETY: the low latency device and NVAPI's structure from `give`.
    unsafe {
        let m = &*mode;
        (sunset_vtbl(device).set_latency_sleep_mode)(device, i32::from(m.low_latency), i32::from(m.boost), m.minimum_interval_us)
    }
}

unsafe extern "C" fn sunset_sleep(device: *mut c_void) -> i32 {
    // SAFETY: the low latency device.
    unsafe { (sunset_vtbl(device).latency_sleep)(device) }
}

unsafe extern "C" fn sunset_marker(device: *mut c_void, marker: *mut Marker) -> i32 {
    // SAFETY: the low latency device and NVAPI's structure from `mark`.
    unsafe {
        let m = &*marker;
        (sunset_vtbl(device).set_latency_marker)(device, m.frame, m.kind)
    }
}

/// vkd3d-proton's low latency device of the host device, if the driver has VK_NV_low_latency2.
fn sunset_low_latency(host_device: &windows::Win32::Graphics::Direct3D12::ID3D12Device) -> Result<Api, String> {
    let mut device: *mut c_void = std::ptr::null_mut();
    // SAFETY: a live device's QueryInterface; the reference taken is kept for the process's life.
    let hr = unsafe { host_device.query(&IID_LOW_LATENCY_DEVICE, &mut device) };
    if hr.is_err() || device.is_null() {
        return Err("vkd3d-proton has no low latency device (ID3DLowLatencyDevice)".into());
    }
    // SAFETY: the interface just obtained.
    if unsafe { (sunset_vtbl(device).supports_low_latency)(device) } == 0 {
        return Err("the driver has no VK_NV_low_latency2".into());
    }
    tracing::info!("Reflex: natively through vkd3d-proton's low latency device (VK_NV_low_latency2), no NVAPI");
    Ok(Api { streamline: false, device: device as usize, set_sleep_mode: sunset_set_sleep_mode, sleep: sunset_sleep, marker: sunset_marker })
}
