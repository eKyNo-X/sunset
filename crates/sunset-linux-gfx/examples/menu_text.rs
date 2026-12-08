//! Menu text on screen: a canvas drawn the way `sunset_gpu::host::font` draws
//! the F1 menu (a 32-bit DIB section in a memory DC, a box filled, words
//! written with `TextOutW` in Bahnschrift and Consolas over a one-pixel
//! shadow), copied into each back buffer of a DXGI swap chain on native
//! vkd3d-proton and presented. One presented back buffer is read back:
//! the text's pixels must be in it, where the canvas has them.
//!
//! ```text
//! SUNSET_LIB=<folder> cargo run --example menu_text -- [frames=240]
//! ```
//! A GPU test: run it for seconds only, under the card lock.

extern crate sunset_linux_gfx;

use std::ffi::c_void;

use windows::Win32::Foundation::{HANDLE, HWND};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;
use windows_sys::Win32::Foundation::{LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi as gdi;
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

const BUFFERS: u32 = 3;
const CANVAS_W: u32 = 720;
const CANVAS_H: u32 = 300;
/// Where the canvas goes in the 1920x1080 back buffer.
const AT_X: u32 = 600;
const AT_Y: u32 = 390;
/// `sunset_gpu::host::font::theme`'s colours, as COLORREF (0x00BBGGRR).
const BG: u32 = 0x001c_0d11;
const TEXT: u32 = 0x00f4_e2e8;
const PINK: u32 = 0x00a3_4fff;
const SHADOW: u32 = 0x000a_0305;

extern "system" fn window_proc(hwnd: windows_sys::Win32::Foundation::HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if message == wm::WM_DESTROY {
        // SAFETY: plain call on this window's thread.
        unsafe { wm::PostQuitMessage(0) };
        return 0;
    }
    // SAFETY: the default handling of our window.
    unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) }
}

fn window() -> usize {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let class: Vec<u16> = "SunsetLinuxMenuText\0".encode_utf16().collect();
        let title: Vec<u16> = "sunset_linux menu text\0".encode_utf16().collect();
        // SAFETY: a class and a window of ours; the strings live through the calls.
        let hwnd = unsafe {
            let wc = wm::WNDCLASSEXW { cbSize: size_of::<wm::WNDCLASSEXW>() as u32, lpfnWndProc: Some(window_proc), lpszClassName: class.as_ptr(), ..std::mem::zeroed() };
            wm::RegisterClassExW(&wc);
            wm::CreateWindowExW(0, class.as_ptr(), title.as_ptr(), wm::WS_OVERLAPPEDWINDOW | wm::WS_VISIBLE, wm::CW_USEDEFAULT, wm::CW_USEDEFAULT, 1920, 1080, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null())
        };
        let _ = sender.send(hwnd as usize);
        // SAFETY: the standard message loop of this thread's window.
        unsafe {
            let mut msg: wm::MSG = std::mem::zeroed();
            while wm::GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                wm::TranslateMessage(&msg);
                wm::DispatchMessageW(&msg);
            }
        }
    });
    receiver.recv().expect("window made")
}

/// The canvas, as `sunset_gpu::host::font::Canvas` makes and fills it: its
/// pixels (blue, green, red, unused; top row first).
fn canvas() -> Vec<u8> {
    let wide = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
    // SAFETY: a memory DC, a DIB section, fonts and a brush of our own, all
    // freed before returning; the bits are read while the bitmap lives.
    unsafe {
        let dc = gdi::CreateCompatibleDC(std::ptr::null_mut());
        let mut info: gdi::BITMAPINFO = std::mem::zeroed();
        info.bmiHeader = gdi::BITMAPINFOHEADER {
            biSize: size_of::<gdi::BITMAPINFOHEADER>() as u32,
            biWidth: CANVAS_W as i32,
            biHeight: -(CANVAS_H as i32),
            biPlanes: 1,
            biBitCount: 32,
            ..info.bmiHeader
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bitmap = gdi::CreateDIBSection(dc, &info, 0, &mut bits, std::ptr::null_mut(), 0);
        let old_bitmap = gdi::SelectObject(dc, bitmap);
        let brush = gdi::CreateSolidBrush(BG);
        gdi::FillRect(dc, &RECT { left: 0, top: 0, right: CANVAS_W as i32, bottom: CANVAS_H as i32 }, brush);
        let bar = gdi::CreateSolidBrush(PINK);
        gdi::FillRect(dc, &RECT { left: 0, top: 0, right: CANVAS_W as i32, bottom: 6 }, bar);
        gdi::SetBkMode(dc, 1); // TRANSPARENT
        let face = |name: &str, px: i32, bold: bool| {
            let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
            gdi::CreateFontW(-px, 0, 0, 0, if bold { 700 } else { 400 }, 0, 0, 0, 0, 0, 0, 4, 0, name.as_ptr())
        };
        let lines: [(&str, &str, i32, bool, u32, i32); 6] = [
            ("Bahnschrift", "Sunset settings (F1)", 34, true, PINK, 20),
            ("Bahnschrift", "Upscaler            DLSS Quality", 24, false, TEXT, 80),
            ("Bahnschrift", "Frame generation    off", 24, false, TEXT, 116),
            ("Bahnschrift", "Window              borderless", 24, false, TEXT, 152),
            ("Consolas", "fps  59.9   frame  16.7 ms   gpu  3.1 ms", 20, false, TEXT, 206),
            ("Consolas", "Enter: change   Esc: close   F3: panel", 18, false, TEXT, 252),
        ];
        for (name, text, px, bold, colour, y) in lines {
            let font = face(name, px, bold);
            let old = gdi::SelectObject(dc, font);
            let t = wide(text);
            gdi::SetTextColor(dc, SHADOW);
            gdi::TextOutW(dc, 25, y + 1, t.as_ptr(), t.len() as i32);
            gdi::SetTextColor(dc, colour);
            gdi::TextOutW(dc, 24, y, t.as_ptr(), t.len() as i32);
            gdi::SelectObject(dc, old);
            gdi::DeleteObject(font);
        }
        gdi::GdiFlush();
        let pixels = std::slice::from_raw_parts(bits.cast::<u8>(), (CANVAS_W * CANVAS_H * 4) as usize).to_vec();
        gdi::SelectObject(dc, old_bitmap);
        gdi::DeleteObject(bitmap);
        gdi::DeleteObject(brush);
        gdi::DeleteObject(bar);
        gdi::DeleteDC(dc);
        pixels
    }
}

/// Pixels in the text's own colour (blue, green, red first).
fn text_pixels(px: &[u8]) -> usize {
    let t = [(TEXT >> 16) as u8, (TEXT >> 8) as u8, TEXT as u8];
    px.chunks_exact(4).filter(|p| p[..3] == t).count()
}

fn barrier(resource: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer; the barrier never releases it.
                pResource: unsafe { std::mem::transmute_copy(resource) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

fn buffer(device: &ID3D12Device, kind: D3D12_HEAP_TYPE, size: u64, state: D3D12_RESOURCE_STATES) -> windows::core::Result<ID3D12Resource> {
    let mut made: Option<ID3D12Resource> = None;
    // SAFETY: a plain committed buffer.
    unsafe {
        device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                Width: size,
                Height: 1,
                DepthOrArraySize: 1,
                MipLevels: 1,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                ..Default::default()
            },
            state,
            None,
            &mut made,
        )?;
    }
    made.ok_or_else(windows::core::Error::empty)
}

fn main() -> windows::core::Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into())).init();
    let frames: u32 = std::env::args().nth(1).and_then(|a| a.parse().ok()).unwrap_or(240);
    let pixels = canvas();
    let in_canvas = text_pixels(&pixels);
    println!("canvas: {CANVAS_W}x{CANVAS_H}, {in_canvas} pixels in the text's colour");
    assert!(in_canvas > 200, "the canvas has no text");
    // `SUNSET_CANVAS_RAW=<file>`: the canvas's bytes (blue, green, red,
    // unused; top row first) written there, and nothing drawn on the GPU.
    if let Some(path) = std::env::var_os("SUNSET_CANVAS_RAW") {
        std::fs::write(&path, &pixels).expect("canvas written");
        println!("canvas written to {}", std::path::Path::new(&path).display());
        return Ok(());
    }
    let hwnd = window();
    // SAFETY: plain D3D12/DXGI object creation and use.
    unsafe {
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device)?;
        let device = device.expect("device");
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })?;
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let chain: IDXGISwapChain3 = factory
            .CreateSwapChainForHwnd(
                &queue,
                HWND(hwnd as *mut c_void),
                &DXGI_SWAP_CHAIN_DESC1 {
                    Width: 1920,
                    Height: 1080,
                    Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: BUFFERS,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                    ..Default::default()
                },
                None,
                None,
            )?
            .cast()?;
        let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV, NumDescriptors: BUFFERS, ..Default::default() })?;
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
        let start = heap.GetCPUDescriptorHandleForHeapStart();
        let mut targets = Vec::new();
        for i in 0..BUFFERS {
            let b: ID3D12Resource = chain.GetBuffer(i)?;
            let rtv = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + i as usize * step };
            device.CreateRenderTargetView(&b, None, rtv);
            targets.push((b, rtv));
        }
        // The canvas in an upload buffer, rows at the copy pitch.
        let mut footprint = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut total = 0;
        let canvas_desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(CANVAS_W),
            Height: CANVAS_H,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            ..Default::default()
        };
        device.GetCopyableFootprints(&canvas_desc, 0, 1, 0, Some(&mut footprint), None, None, Some(&mut total));
        let upload = buffer(&device, D3D12_HEAP_TYPE_UPLOAD, total, D3D12_RESOURCE_STATE_GENERIC_READ)?;
        let pitch = footprint.Footprint.RowPitch as usize;
        let mut mapped = std::ptr::null_mut();
        upload.Map(0, None, Some(&mut mapped))?;
        for row in 0..CANVAS_H as usize {
            std::ptr::copy_nonoverlapping(pixels[row * CANVAS_W as usize * 4..].as_ptr(), mapped.cast::<u8>().add(row * pitch), CANVAS_W as usize * 4);
        }
        upload.Unmap(0, None);
        let readback = buffer(&device, D3D12_HEAP_TYPE_READBACK, total, D3D12_RESOURCE_STATE_COPY_DEST)?;
        let allocators: Vec<ID3D12CommandAllocator> = (0..BUFFERS).map(|_| device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)).collect::<windows::core::Result<_>>()?;
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocators[0], None)?;
        list.Close()?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let (mut waits, mut value) = ([0u64; BUFFERS as usize], 0u64);
        let check = frames / 2;
        let started = std::time::Instant::now();
        for frame in 0..frames {
            let index = chain.GetCurrentBackBufferIndex() as usize;
            if fence.GetCompletedValue() < waits[index] {
                fence.SetEventOnCompletion(waits[index], HANDLE::default())?;
            }
            let (back, rtv) = &targets[index];
            allocators[index].Reset()?;
            list.Reset(&allocators[index], None)?;
            list.ResourceBarrier(&[barrier(back, D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
            list.ClearRenderTargetView(*rtv, &[0.02, 0.02, 0.03, 1.0], None);
            list.ResourceBarrier(&[barrier(back, D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_COPY_DEST)]);
            let from = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(&upload), Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint } };
            let to = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(back), Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 } };
            list.CopyTextureRegion(&to, AT_X, AT_Y, 0, &from, None);
            let mut after = D3D12_RESOURCE_STATE_COPY_DEST;
            if frame == check {
                // The presented picture's menu region, read back.
                list.ResourceBarrier(&[barrier(back, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                let region = D3D12_BOX { left: AT_X, top: AT_Y, front: 0, right: AT_X + CANVAS_W, bottom: AT_Y + CANVAS_H, back: 1 };
                let into = D3D12_TEXTURE_COPY_LOCATION { pResource: std::mem::transmute_copy(&readback), Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT, Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { PlacedFootprint: footprint } };
                list.CopyTextureRegion(&into, 0, 0, 0, &to, Some(&region));
                after = D3D12_RESOURCE_STATE_COPY_SOURCE;
            }
            list.ResourceBarrier(&[barrier(back, after, D3D12_RESOURCE_STATE_PRESENT)]);
            list.Close()?;
            queue.ExecuteCommandLists(&[Some(list.cast()?)]);
            chain.Present(1, DXGI_PRESENT(0)).ok()?;
            value += 1;
            queue.Signal(&fence, value)?;
            waits[index] = value;
        }
        fence.SetEventOnCompletion(value, HANDLE::default())?;
        let seconds = started.elapsed().as_secs_f64();
        let mut data = std::ptr::null_mut();
        readback.Map(0, None, Some(&mut data))?;
        let mut presented = Vec::with_capacity(pixels.len());
        for row in 0..CANVAS_H as usize {
            presented.extend_from_slice(std::slice::from_raw_parts(data.cast::<u8>().add(row * pitch), CANVAS_W as usize * 4));
        }
        readback.Unmap(0, None);
        let in_back_buffer = text_pixels(&presented);
        let same = pixels.chunks_exact(4).zip(presented.chunks_exact(4)).filter(|(a, b)| a[..3] == b[..3]).count();
        println!(
            "presented {frames} frames in {seconds:.2} s ({:.1} fps); back buffer {check}: {in_back_buffer} pixels in the text's colour, {same} of {} canvas pixels unchanged",
            f64::from(frames) / seconds,
            CANVAS_W * CANVAS_H
        );
        assert_eq!(in_back_buffer, in_canvas, "the menu text reached the presented picture");
        drop(targets);
        drop(chain);
        wm::PostMessageW(hwnd as _, wm::WM_CLOSE, 0, 0);
    }
    Ok(())
}
