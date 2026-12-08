//! Game controllers: XInput on SDL3's gamepads, and the HID and SetupAPI
//! calls of `sunset_hle`'s gameinput module, which report no device.
//!
//! SDL opens each gamepad it sees (`SDL_EVENT_GAMEPAD_ADDED`, on SDL's
//! thread) into the first free XInput slot of four; `XInputGetState` reads
//! it (SDL's gamepad reads may come from any thread, `SDL_gamepad.h`).
//! SDL names buttons by place (south, east, west, north), which is the
//! Xbox layout's A, B, X, Y.
//!
//! HID: gameinput looks for PlayStation, Stadia and generic HID pads through
//! SetupAPI and `hid.dll`. The device list is empty here, so those paths
//! find nothing and the pads SDL knows come through XInput instead.
//! shortcut: SDL's own HID drivers already cover DualShock 4 and DualSense
//! (as gamepads), so nothing is lost but the controllers' extra features.

#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::Mutex;

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{HDEVINFO, SETUP_DI_GET_CLASS_DEVS_FLAGS, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA};
use windows_sys::Win32::Devices::HumanInterfaceDevice::{HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_REPORT_TYPE, HIDP_VALUE_CAPS, PHIDP_PREPARSED_DATA};
use windows_sys::Win32::Foundation::{HANDLE, HWND, NTSTATUS};
use windows_sys::Win32::UI::Input::XboxController::{XINPUT_GAMEPAD, XINPUT_STATE, XINPUT_VIBRATION};
use windows_sys::core::{BOOL, GUID, PCSTR, PCWSTR, PSTR};

use crate::sdl::{self, Api};

const ERROR_SUCCESS: u32 = 0;
const ERROR_BAD_ARGUMENTS: u32 = 160;
const ERROR_NO_MORE_ITEMS: u32 = 259;
const ERROR_DEVICE_NOT_CONNECTED: u32 = 1167;

/// One XInput slot: SDL's gamepad and joystick id, the last state read and
/// its packet number.
#[derive(Clone, Copy)]
struct Slot {
    pad: usize,
    id: u32,
    last: XINPUT_GAMEPAD,
    packet: u32,
}

static SLOTS: Mutex<[Option<Slot>; 4]> = Mutex::new([None; 4]);

/// SDL's gamepad arrivals and departures (SDL's thread).
pub fn gamepad_event(api: &Api, kind: u32, which: u32) {
    let mut slots = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
    if kind == sdl::EVENT_GAMEPAD_ADDED {
        if slots.iter().flatten().any(|s| s.id == which) {
            return;
        }
        let Some(free) = slots.iter().position(Option::is_none) else {
            tracing::info!(joystick = which, "a fifth gamepad: XInput has four slots");
            return;
        };
        // SAFETY: SDL's thread; an id from SDL's own event.
        let pad = unsafe { (api.SDL_OpenGamepad)(which) };
        if pad.is_null() {
            tracing::warn!(error = %api.error(), "SDL_OpenGamepad failed");
            return;
        }
        // SAFETY: an all-zero XINPUT_GAMEPAD is "nothing pressed".
        slots[free] = Some(Slot { pad: pad as usize, id: which, last: unsafe { std::mem::zeroed() }, packet: 0 });
        tracing::info!(slot = free, joystick = which, "gamepad connected");
    } else if let Some(at) = slots.iter().position(|s| s.is_some_and(|s| s.id == which)) {
        if let Some(slot) = slots[at].take() {
            // SAFETY: SDL's thread; the gamepad SDL_OpenGamepad gave.
            unsafe { (api.SDL_CloseGamepad)(slot.pad as *mut c_void) };
        }
        tracing::info!(slot = at, joystick = which, "gamepad disconnected");
    }
}

/// XInput's buttons, from SDL's (`SDL_GamepadButton` values).
const BUTTONS: [(i32, u16); 14] = [
    (11, 0x0001), // dpad up
    (12, 0x0002), // dpad down
    (13, 0x0004), // dpad left
    (14, 0x0008), // dpad right
    (6, 0x0010),  // start
    (4, 0x0020),  // back
    (7, 0x0040),  // left stick
    (8, 0x0080),  // right stick
    (9, 0x0100),  // left shoulder
    (10, 0x0200), // right shoulder
    (0, 0x1000),  // south: A
    (1, 0x2000),  // east: B
    (2, 0x4000),  // west: X
    (3, 0x8000),  // north: Y
];

/// SDL's Y axes grow downwards, XInput's upwards.
fn up(y: i16) -> i16 {
    if y == i16::MIN { i16::MAX } else { -y }
}

fn trigger(t: i16) -> u8 {
    (i32::from(t.max(0)) * 255 / 32767) as u8
}

fn read(api: &Api, pad: *mut c_void) -> XINPUT_GAMEPAD {
    // SAFETY: an open gamepad; SDL's gamepad reads are thread-safe.
    unsafe {
        let mut buttons = 0u16;
        for (button, flag) in BUTTONS {
            if (api.SDL_GetGamepadButton)(pad, button) {
                buttons |= flag;
            }
        }
        let axis = |a| (api.SDL_GetGamepadAxis)(pad, a);
        XINPUT_GAMEPAD {
            wButtons: buttons,
            bLeftTrigger: trigger(axis(4)),
            bRightTrigger: trigger(axis(5)),
            sThumbLX: axis(0),
            sThumbLY: up(axis(1)),
            sThumbRX: axis(2),
            sThumbRY: up(axis(3)),
        }
    }
}

fn same(a: &XINPUT_GAMEPAD, b: &XINPUT_GAMEPAD) -> bool {
    (a.wButtons, a.bLeftTrigger, a.bRightTrigger, a.sThumbLX, a.sThumbLY, a.sThumbRX, a.sThumbRY)
        == (b.wButtons, b.bLeftTrigger, b.bRightTrigger, b.sThumbLX, b.sThumbLY, b.sThumbRX, b.sThumbRY)
}

#[unsafe(no_mangle)]
pub extern "system" fn XInputGetState(user: u32, state: *mut XINPUT_STATE) -> u32 {
    if user >= 4 || state.is_null() {
        return ERROR_BAD_ARGUMENTS;
    }
    let Some(sdl) = sdl::get() else { return ERROR_DEVICE_NOT_CONNECTED };
    let mut slots = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(slot) = slots[user as usize].as_mut() else { return ERROR_DEVICE_NOT_CONNECTED };
    let now = read(&sdl.api, slot.pad as *mut c_void);
    if !same(&now, &slot.last) {
        slot.packet = slot.packet.wrapping_add(1);
        slot.last = now;
    }
    // SAFETY: the caller's state.
    unsafe { *state = XINPUT_STATE { dwPacketNumber: slot.packet, Gamepad: now } };
    ERROR_SUCCESS
}

#[unsafe(no_mangle)]
pub extern "system" fn XInputSetState(user: u32, vibration: *const XINPUT_VIBRATION) -> u32 {
    if user >= 4 || vibration.is_null() {
        return ERROR_BAD_ARGUMENTS;
    }
    let Some(sdl) = sdl::get() else { return ERROR_DEVICE_NOT_CONNECTED };
    let slots = SLOTS.lock().unwrap_or_else(|e| e.into_inner());
    let Some(slot) = slots[user as usize] else { return ERROR_DEVICE_NOT_CONNECTED };
    // SAFETY: the caller's vibration; an open gamepad. XInput's motors keep
    // turning until told otherwise: a long rumble, renewed by each call.
    unsafe {
        let v = &*vibration;
        (sdl.api.SDL_RumbleGamepad)(slot.pad as *mut c_void, v.wLeftMotorSpeed, v.wRightMotorSpeed, 60_000);
    }
    ERROR_SUCCESS
}

const HIDP_STATUS_INVALID_PREPARSED_DATA: NTSTATUS = 0xc011_0001_u32 as i32;

#[unsafe(no_mangle)]
pub extern "system" fn HidD_GetHidGuid(guid: *mut GUID) {
    if !guid.is_null() {
        // SAFETY: the caller's GUID. GUID_DEVINTERFACE_HID.
        unsafe { *guid = GUID::from_u128(0x4d1e55b2_f16f_11cf_88cb_001111000030) };
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn HidD_GetAttributes(_device: HANDLE, _attributes: *mut HIDD_ATTRIBUTES) -> bool {
    false
}

#[unsafe(no_mangle)]
pub extern "system" fn HidD_GetFeature(_device: HANDLE, _report: *mut c_void, _length: u32) -> bool {
    false
}

#[unsafe(no_mangle)]
pub extern "system" fn HidD_GetPreparsedData(_device: HANDLE, _data: *mut PHIDP_PREPARSED_DATA) -> bool {
    false
}

#[unsafe(no_mangle)]
pub extern "system" fn HidD_FreePreparsedData(_data: PHIDP_PREPARSED_DATA) -> bool {
    true
}

#[unsafe(no_mangle)]
pub extern "system" fn HidD_GetProductString(_device: HANDLE, _buffer: *mut c_void, _length: u32) -> bool {
    false
}

#[unsafe(no_mangle)]
pub extern "system" fn HidD_GetSerialNumberString(_device: HANDLE, _buffer: *mut c_void, _length: u32) -> bool {
    false
}

#[unsafe(no_mangle)]
pub extern "system" fn HidP_GetCaps(_data: PHIDP_PREPARSED_DATA, _caps: *mut HIDP_CAPS) -> NTSTATUS {
    HIDP_STATUS_INVALID_PREPARSED_DATA
}

#[unsafe(no_mangle)]
pub extern "system" fn HidP_GetUsages(
    _kind: HIDP_REPORT_TYPE,
    _page: u16,
    _collection: u16,
    _usages: *mut u16,
    _length: *mut u32,
    _data: PHIDP_PREPARSED_DATA,
    _report: PSTR,
    _report_length: u32,
) -> NTSTATUS {
    HIDP_STATUS_INVALID_PREPARSED_DATA
}

#[unsafe(no_mangle)]
pub extern "system" fn HidP_GetUsageValue(
    _kind: HIDP_REPORT_TYPE,
    _page: u16,
    _collection: u16,
    _usage: u16,
    _value: *mut u32,
    _data: PHIDP_PREPARSED_DATA,
    _report: PCSTR,
    _report_length: u32,
) -> NTSTATUS {
    HIDP_STATUS_INVALID_PREPARSED_DATA
}

#[unsafe(no_mangle)]
pub extern "system" fn HidP_GetValueCaps(_kind: HIDP_REPORT_TYPE, _caps: *mut HIDP_VALUE_CAPS, _length: *mut u16, _data: PHIDP_PREPARSED_DATA) -> NTSTATUS {
    HIDP_STATUS_INVALID_PREPARSED_DATA
}

#[unsafe(no_mangle)]
pub extern "system" fn HidP_MaxUsageListLength(_kind: HIDP_REPORT_TYPE, _page: u16, _data: PHIDP_PREPARSED_DATA) -> u32 {
    0
}

/// The one (empty) device list SetupAPI hands out.
const EMPTY_LIST: HDEVINFO = 0x00de_0000;

#[unsafe(no_mangle)]
pub extern "system" fn SetupDiGetClassDevsW(_class: *const GUID, _enumerator: PCWSTR, _parent: HWND, _flags: SETUP_DI_GET_CLASS_DEVS_FLAGS) -> HDEVINFO {
    EMPTY_LIST
}

#[unsafe(no_mangle)]
pub extern "system" fn SetupDiEnumDeviceInterfaces(
    _list: HDEVINFO,
    _device: *const SP_DEVINFO_DATA,
    _class: *const GUID,
    _index: u32,
    _data: *mut SP_DEVICE_INTERFACE_DATA,
) -> BOOL {
    sunset_linux_core::set_last_error(ERROR_NO_MORE_ITEMS);
    0
}

#[unsafe(no_mangle)]
pub extern "system" fn SetupDiGetDeviceInterfaceDetailW(
    _list: HDEVINFO,
    _interface: *const SP_DEVICE_INTERFACE_DATA,
    _detail: *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    _size: u32,
    _required: *mut u32,
    _device: *mut SP_DEVINFO_DATA,
) -> BOOL {
    sunset_linux_core::set_last_error(ERROR_NO_MORE_ITEMS);
    0
}

#[unsafe(no_mangle)]
pub extern "system" fn SetupDiDestroyDeviceInfoList(list: HDEVINFO) -> BOOL {
    BOOL::from(list == EMPTY_LIST)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axes_and_triggers_take_xinput_s_ranges() {
        assert_eq!(up(i16::MIN), i16::MAX);
        assert_eq!(up(i16::MAX), -i16::MAX);
        assert_eq!(up(0), 0);
        assert_eq!(trigger(32767), 255);
        assert_eq!(trigger(0), 0);
        assert_eq!(trigger(-5), 0);
    }

    #[test]
    fn the_device_list_is_empty() {
        let list = SetupDiGetClassDevsW(std::ptr::null(), std::ptr::null(), std::ptr::null_mut(), 0);
        assert_eq!(SetupDiEnumDeviceInterfaces(list, std::ptr::null(), std::ptr::null(), 0, std::ptr::null_mut()), 0);
        assert_eq!(sunset_linux_core::last_error(), ERROR_NO_MORE_ITEMS);
        assert_eq!(SetupDiDestroyDeviceInfoList(list), 1);
        assert_eq!(XInputGetState(4, std::ptr::null_mut()), ERROR_BAD_ARGUMENTS);
    }
}
