//! The kernel graphics interface (`D3DKMT*`) has no counterpart under
//! Linux: opening an adapter fails with `STATUS_NOT_SUPPORTED`.
//! `sunset_gpu::rig` asks it only whether Windows' GPU scheduling is on,
//! and with `on_wine()` true on this build it does not ask at all.

#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use windows_sys::Wdk::Graphics::Direct3D::{D3DKMT_CLOSEADAPTER, D3DKMT_OPENADAPTERFROMLUID, D3DKMT_QUERYADAPTERINFO};
use windows_sys::Win32::Foundation::NTSTATUS;

const STATUS_SUCCESS: NTSTATUS = 0;
const STATUS_INVALID_PARAMETER: NTSTATUS = 0xc000_000d_u32 as i32;
const STATUS_NOT_SUPPORTED: NTSTATUS = 0xc000_00bb_u32 as i32;

#[unsafe(no_mangle)]
pub extern "system" fn D3DKMTOpenAdapterFromLuid(open: *mut D3DKMT_OPENADAPTERFROMLUID) -> NTSTATUS {
    if open.is_null() { STATUS_INVALID_PARAMETER } else { STATUS_NOT_SUPPORTED }
}

#[unsafe(no_mangle)]
pub extern "system" fn D3DKMTQueryAdapterInfo(query: *mut D3DKMT_QUERYADAPTERINFO) -> NTSTATUS {
    if query.is_null() { STATUS_INVALID_PARAMETER } else { STATUS_NOT_SUPPORTED }
}

#[unsafe(no_mangle)]
pub extern "system" fn D3DKMTCloseAdapter(close: *const D3DKMT_CLOSEADAPTER) -> NTSTATUS {
    if close.is_null() { STATUS_INVALID_PARAMETER } else { STATUS_SUCCESS }
}
