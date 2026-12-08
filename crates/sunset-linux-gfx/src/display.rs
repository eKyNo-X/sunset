//! Monitors, screen metrics and DPI, from SDL's displays (`crate::sdl`,
//! read once and again when SDL says they changed).
//!
//! The primary monitor is SDL's primary display, or the one whose name
//! contains `SUNSET_DISPLAY` (for instance `HDMI-A-5`): Sunset fits the
//! title's window to the primary work area (`sunset_hle`'s lifecycle
//! module) and makes it borderless over its monitor.
//!
//! Windows' display configuration (`QueryDisplayConfig`, advanced colour)
//! has no counterpart here: it fails with `ERROR_NOT_SUPPORTED`, and
//! `sunset_gpu::host::hdr` then reports the display's HDR state as unknown.

#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use windows_sys::Win32::Devices::Display::{
    DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_TOPOLOGY_ID,
    QUERY_DISPLAY_CONFIG_FLAGS,
};
use windows_sys::Win32::Foundation::{HWND, RECT, WIN32_ERROR};
use windows_sys::Win32::Graphics::Gdi::{DEVMODEW, ENUM_DISPLAY_SETTINGS_MODE, HMONITOR, MONITOR_FROM_FLAGS, MONITORINFO, MONITORINFOEXW};
use windows_sys::Win32::UI::WindowsAndMessaging::{self as wm, SYSTEM_METRICS_INDEX, SYSTEM_PARAMETERS_INFO_ACTION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS};
use windows_sys::core::{BOOL, PCWSTR};

use crate::sdl::{self, Display};

/// `HMONITOR`s are this plus the display's place in [`monitors`].
const MONITOR_BASE: usize = 0x0065_0000;

/// SDL's displays, the primary one first (`SUNSET_DISPLAY` picks it by name).
pub fn monitors() -> Vec<Display> {
    let mut all = sdl::displays();
    if let Ok(wanted) = std::env::var("SUNSET_DISPLAY")
        && let Some(at) = all.iter().position(|d| d.name.contains(wanted.as_str()))
    {
        let d = all.remove(at);
        all.insert(0, d);
    }
    all
}

/// The primary display, if there is one.
pub fn primary() -> Option<Display> {
    monitors().into_iter().next()
}

fn rect_of(r: sdl::Rect) -> RECT {
    RECT { left: r.x, top: r.y, right: r.x + r.w, bottom: r.y + r.h }
}

/// The display a window is on: SDL's answer for a window with an SDL
/// window, else the one holding the middle of its rectangle.
fn display_of(hwnd: usize) -> Option<(usize, Display)> {
    let all = monitors();
    if let Some(sdl_window) = crate::window::sdl_window(hwnd)
        && let Some(sdl) = sdl::get()
    {
        // SAFETY: SDL's thread; our live window.
        let id = sdl.call(move |api| unsafe { (api.SDL_GetDisplayForWindow)(sdl_window as sdl::Window) });
        if let Some(at) = all.iter().position(|d| d.id == id) {
            return Some((at, all[at].clone()));
        }
    }
    let r = crate::window::find(hwnd)?.lock().rect;
    let (cx, cy) = ((r.left + r.right) / 2, (r.top + r.bottom) / 2);
    let at = all.iter().position(|d| {
        let b = d.bounds;
        cx >= b.x && cx < b.x + b.w && cy >= b.y && cy < b.y + b.h
    })?;
    Some((at, all[at].clone()))
}

#[unsafe(no_mangle)]
pub extern "system" fn MonitorFromWindow(hwnd: HWND, flags: MONITOR_FROM_FLAGS) -> HMONITOR {
    match display_of(hwnd as usize) {
        Some((at, _)) => (MONITOR_BASE + at) as HMONITOR,
        None if flags == 0 => std::ptr::null_mut(), // MONITOR_DEFAULTTONULL
        None if monitors().is_empty() => std::ptr::null_mut(),
        None => MONITOR_BASE as HMONITOR,
    }
}

fn device_name(at: usize) -> [u16; 32] {
    let mut name = [0u16; 32];
    for (i, c) in format!(r"\\.\DISPLAY{}", at + 1).encode_utf16().enumerate().take(31) {
        name[i] = c;
    }
    name
}

#[unsafe(no_mangle)]
pub extern "system" fn GetMonitorInfoW(monitor: HMONITOR, info: *mut MONITORINFO) -> BOOL {
    let at = (monitor as usize).wrapping_sub(MONITOR_BASE);
    let Some(d) = monitors().into_iter().nth(at) else { return 0 };
    // SAFETY: the caller's structure, of the size its cbSize says.
    unsafe {
        let Some(out) = info.as_mut() else { return 0 };
        let size = out.cbSize as usize;
        if size < size_of::<MONITORINFO>() {
            return 0;
        }
        out.rcMonitor = rect_of(d.bounds);
        out.rcWork = rect_of(d.usable);
        out.dwFlags = if at == 0 { 1 } else { 0 }; // MONITORINFOF_PRIMARY
        if size >= size_of::<MONITORINFOEXW>() {
            (*info.cast::<MONITORINFOEXW>()).szDevice = device_name(at);
        }
    }
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn EnumDisplaySettingsW(device: PCWSTR, mode: ENUM_DISPLAY_SETTINGS_MODE, out: *mut DEVMODEW) -> BOOL {
    const ENUM_CURRENT_SETTINGS: u32 = u32::MAX;
    const ENUM_REGISTRY_SETTINGS: u32 = u32::MAX - 1;
    let all = monitors();
    let at = if device.is_null() {
        0
    } else {
        let name = String::from_utf16_lossy(&crate::window::wide(device));
        name.trim_start_matches(r"\\.\DISPLAY").parse::<usize>().map_or(usize::MAX, |n| n.wrapping_sub(1))
    };
    let Some(d) = all.get(at) else { return 0 };
    if !(mode == ENUM_CURRENT_SETTINGS || mode == ENUM_REGISTRY_SETTINGS || mode == 0) {
        return 0;
    }
    // SAFETY: the caller's structure.
    let Some(out) = (unsafe { out.as_mut() }) else { return 0 };
    out.dmDeviceName = device_name(at);
    out.dmBitsPerPel = 32;
    out.dmPelsWidth = d.width.max(d.bounds.w) as u32;
    out.dmPelsHeight = d.height.max(d.bounds.h) as u32;
    out.dmDisplayFrequency = d.refresh_hz.round() as u32;
    out.dmFields = 0x0004_0000 | 0x0008_0000 | 0x0010_0000 | 0x0040_0000;
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn GetSystemMetrics(index: SYSTEM_METRICS_INDEX) -> i32 {
    let all = monitors();
    let primary = all.first();
    let bounds = primary.map_or(sdl::Rect { x: 0, y: 0, w: 1920, h: 1080 }, |d| d.bounds);
    let usable = primary.map_or(bounds, |d| d.usable);
    let virtual_rect = all.iter().fold(None::<RECT>, |acc, d| {
        let r = rect_of(d.bounds);
        Some(match acc {
            None => r,
            Some(a) => RECT { left: a.left.min(r.left), top: a.top.min(r.top), right: a.right.max(r.right), bottom: a.bottom.max(r.bottom) },
        })
    });
    let v = virtual_rect.unwrap_or(rect_of(bounds));
    match index {
        wm::SM_CXSCREEN => bounds.w,
        wm::SM_CYSCREEN => bounds.h,
        wm::SM_CXFULLSCREEN | wm::SM_CXMAXIMIZED => usable.w,
        wm::SM_CYFULLSCREEN | wm::SM_CYMAXIMIZED => usable.h,
        wm::SM_XVIRTUALSCREEN => v.left,
        wm::SM_YVIRTUALSCREEN => v.top,
        wm::SM_CXVIRTUALSCREEN => v.right - v.left,
        wm::SM_CYVIRTUALSCREEN => v.bottom - v.top,
        wm::SM_CMONITORS => all.len().max(1) as i32,
        wm::SM_CXICON | wm::SM_CYICON | wm::SM_CXCURSOR | wm::SM_CYCURSOR => 32,
        wm::SM_CXSMICON | wm::SM_CYSMICON => 16,
        wm::SM_CXDOUBLECLK | wm::SM_CYDOUBLECLK => 4,
        wm::SM_MOUSEPRESENT => 1,
        wm::SM_CMOUSEBUTTONS => 5,
        wm::SM_SAMEDISPLAYFORMAT => 1,
        // No frame, caption or menu bar: the compositor draws them, outside.
        _ => 0,
    }
}

fn dpi_of(scale: f32) -> u32 {
    (96.0 * scale).round().max(96.0) as u32
}

#[unsafe(no_mangle)]
pub extern "system" fn GetSystemMetricsForDpi(index: SYSTEM_METRICS_INDEX, dpi: u32) -> i32 {
    let base = GetSystemMetrics(index);
    match index {
        wm::SM_CXICON | wm::SM_CYICON | wm::SM_CXSMICON | wm::SM_CYSMICON | wm::SM_CXCURSOR | wm::SM_CYCURSOR => {
            (base as u32 * dpi.max(1) / 96) as i32
        }
        _ => base,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn GetDpiForSystem() -> u32 {
    primary().map_or(96, |d| dpi_of(d.scale))
}

#[unsafe(no_mangle)]
pub extern "system" fn GetDpiForWindow(hwnd: HWND) -> u32 {
    if crate::window::find(hwnd as usize).is_none() {
        return 0;
    }
    display_of(hwnd as usize).map_or_else(|| GetDpiForSystem(), |(_, d)| dpi_of(d.scale))
}

/// `shcore!GetDpiForMonitor`: the display's scale as a DPI, the same on both axes and for
/// every kind asked (effective, angular, raw).
#[unsafe(no_mangle)]
pub extern "system" fn GetDpiForMonitor(monitor: HMONITOR, _kind: u32, x: *mut u32, y: *mut u32) -> windows_sys::core::HRESULT {
    const E_INVALIDARG: windows_sys::core::HRESULT = 0x8007_0057_u32 as i32;
    let at = (monitor as usize).wrapping_sub(MONITOR_BASE);
    let Some(d) = monitors().into_iter().nth(at) else { return E_INVALIDARG };
    if x.is_null() || y.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: the caller's two values, checked non-null.
    unsafe {
        *x = dpi_of(d.scale);
        *y = dpi_of(d.scale);
    }
    0
}

/// `SetThreadDpiAwarenessContext`: every thread here sees real pixels, which is per-monitor
/// awareness (version 2, -4); that is what a thread had before, whatever is asked.
#[unsafe(no_mangle)]
pub extern "system" fn SetThreadDpiAwarenessContext(_context: isize) -> isize {
    -4
}

#[unsafe(no_mangle)]
pub extern "system" fn SystemParametersInfoW(action: SYSTEM_PARAMETERS_INFO_ACTION, _param: u32, value: *mut core::ffi::c_void, _ini: SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS) -> BOOL {
    if value.is_null() {
        return 0;
    }
    // SAFETY: each action writes the type Windows documents for it to the
    // caller's pointer.
    unsafe {
        match action {
            wm::SPI_GETWORKAREA => {
                let Some(d) = primary() else { return 0 };
                *value.cast::<RECT>() = rect_of(d.usable);
                1
            }
            wm::SPI_GETWHEELSCROLLLINES | wm::SPI_GETWHEELSCROLLCHARS => {
                *value.cast::<u32>() = 3;
                1
            }
            wm::SPI_GETMOUSESPEED => {
                *value.cast::<u32>() = 10;
                1
            }
            wm::SPI_GETMOUSE => {
                *value.cast::<[i32; 3]>() = [6, 10, 1];
                1
            }
            _ => {
                sunset_linux_core::set_last_error(sunset_linux_core::error::INVALID_PARAMETER);
                0
            }
        }
    }
}

const ERROR_NOT_SUPPORTED: WIN32_ERROR = 50;

#[unsafe(no_mangle)]
pub extern "system" fn GetDisplayConfigBufferSizes(_flags: QUERY_DISPLAY_CONFIG_FLAGS, paths: *mut u32, modes: *mut u32) -> WIN32_ERROR {
    // SAFETY: the caller's counts.
    unsafe {
        if let Some(p) = paths.as_mut() {
            *p = 0;
        }
        if let Some(m) = modes.as_mut() {
            *m = 0;
        }
    }
    ERROR_NOT_SUPPORTED
}

#[unsafe(no_mangle)]
pub extern "system" fn QueryDisplayConfig(
    _flags: QUERY_DISPLAY_CONFIG_FLAGS,
    _paths: *mut u32,
    _path_array: *mut DISPLAYCONFIG_PATH_INFO,
    _modes: *mut u32,
    _mode_array: *mut DISPLAYCONFIG_MODE_INFO,
    _topology: *mut DISPLAYCONFIG_TOPOLOGY_ID,
) -> WIN32_ERROR {
    ERROR_NOT_SUPPORTED
}

#[unsafe(no_mangle)]
pub extern "system" fn DisplayConfigGetDeviceInfo(_request: *mut DISPLAYCONFIG_DEVICE_INFO_HEADER) -> i32 {
    ERROR_NOT_SUPPORTED as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_names_count_from_one() {
        let name = device_name(4);
        assert_eq!(String::from_utf16_lossy(&name[..name.iter().position(|&c| c == 0).unwrap()]), r"\\.\DISPLAY5");
        assert_eq!(dpi_of(1.0), 96);
        assert_eq!(dpi_of(1.5), 144);
    }
}
