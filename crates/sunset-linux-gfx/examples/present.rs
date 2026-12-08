//! A window, a D3D12 device and a DXGI swap chain on Linux, the way Sunset
//! makes them (`sunset_gpu::host`): `RegisterClassExW` + `CreateWindowExW`
//! on a thread of its own pumping `GetMessageW`, `D3D12CreateDevice`
//! (native vkd3d-proton), `CreateDXGIFactory2` + `CreateSwapChainForHwnd`
//! (this crate's DXGI over vkd3d-proton's swap chain), then a clear and a
//! present per frame. Prints the frame rate.
//!
//! ```text
//! SUNSET_VKD3D=<folder> SUNSET_SDL3=<libSDL3.so.0> SUNSET_VULKAN=<libvulkan.so.1> \
//!     cargo run --example present -- [frames=600] [interval=1] [width=1920] [height=1080] [resize_at=0 new_width new_height]
//! ```
//! `resize_at` > 0: `ResizeBuffers` to `new_width` x `new_height` before that frame.
//! A GPU test: run it for seconds only, under the card lock.

extern crate sunset_linux_gfx;

use std::ffi::c_void;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Interface;
use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::WindowsAndMessaging as wm;

const BUFFERS: u32 = 3;

extern "system" fn window_proc(hwnd: windows_sys::Win32::Foundation::HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match message {
        wm::WM_DESTROY => {
            // SAFETY: plain call on this window's thread.
            unsafe { wm::PostQuitMessage(0) };
            0
        }
        // SAFETY: the default handling of our window.
        _ => unsafe { wm::DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

/// The window on a thread of its own, as `sunset_gpu::host::window` makes it.
fn window(width: i32, height: i32) -> usize {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("present-window".into())
        .spawn(move || {
            let class: Vec<u16> = "SunsetLinuxPresent\0".encode_utf16().collect();
            let title: Vec<u16> = "sunset_linux present\0".encode_utf16().collect();
            // SAFETY: a class and a window of ours; the strings live through the calls.
            let hwnd = unsafe {
                let wc = wm::WNDCLASSEXW {
                    cbSize: size_of::<wm::WNDCLASSEXW>() as u32,
                    lpfnWndProc: Some(window_proc),
                    lpszClassName: class.as_ptr(),
                    hCursor: wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_ARROW),
                    ..std::mem::zeroed()
                };
                wm::RegisterClassExW(&wc);
                let mut rect = windows_sys::Win32::Foundation::RECT { left: 0, top: 0, right: width, bottom: height };
                wm::AdjustWindowRect(&mut rect, wm::WS_OVERLAPPEDWINDOW, 0);
                wm::CreateWindowExW(
                    0,
                    class.as_ptr(),
                    title.as_ptr(),
                    wm::WS_OVERLAPPEDWINDOW | wm::WS_VISIBLE,
                    wm::CW_USEDEFAULT,
                    wm::CW_USEDEFAULT,
                    rect.right - rect.left,
                    rect.bottom - rect.top,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null(),
                )
            };
            let _ = sender.send(hwnd as usize);
            let mut msg: wm::MSG = unsafe { std::mem::zeroed() };
            // SAFETY: the standard message loop of this thread's window.
            unsafe {
                while wm::GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                    wm::TranslateMessage(&msg);
                    wm::DispatchMessageW(&msg);
                }
            }
        })
        .expect("window thread");
    receiver.recv().expect("window made")
}

fn arg(n: usize, default: u32) -> u32 {
    std::env::args().nth(n).and_then(|a| a.parse().ok()).unwrap_or(default)
}

fn main() -> windows::core::Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into())).init();
    let frames = arg(1, 600);
    let interval = arg(2, 1);
    let (width, height) = (arg(3, 1920), arg(4, 1080));
    let (resize_at, new_width, new_height) = (arg(5, 0), arg(6, 1920), arg(7, 1080));
    let hwnd = window(width as i32, height as i32);
    assert_ne!(hwnd, 0, "no window (is SDL3 there? SUNSET_SDL3)");
    // SAFETY: plain D3D12/DXGI object creation and use, as Sunset does it.
    unsafe {
        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device)?;
        let device = device.expect("device");
        let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let adapter: IDXGIAdapter3 = factory.EnumAdapterByLuid(device.GetAdapterLuid())?;
        let desc = adapter.GetDesc1()?;
        let name = String::from_utf16_lossy(&desc.Description);
        let mut budget = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut budget)?;
        println!(
            "adapter: {} (vendor {:#06x}, {} MiB own memory, budget {} MiB, used {} MiB)",
            name.trim_end_matches('\0'),
            desc.VendorId,
            desc.DedicatedVideoMemory >> 20,
            budget.Budget >> 20,
            budget.CurrentUsage >> 20
        );
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() })?;
        let factory5: IDXGIFactory5 = factory.cast()?;
        let mut tearing = windows::core::BOOL(0);
        let _ = factory5.CheckFeatureSupport(DXGI_FEATURE_PRESENT_ALLOW_TEARING, (&raw mut tearing).cast(), size_of::<windows::core::BOOL>() as u32);
        let tearing = tearing.as_bool() && interval == 0;
        let swap_chain: IDXGISwapChain3 = factory
            .CreateSwapChainForHwnd(
                &queue,
                HWND(hwnd as *mut c_void),
                &DXGI_SWAP_CHAIN_DESC1 {
                    Width: width,
                    Height: height,
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                    BufferCount: BUFFERS,
                    SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
                    Flags: if tearing { DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 as u32 } else { 0 },
                    ..Default::default()
                },
                None,
                None,
            )?
            .cast()?;
        let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
            NumDescriptors: BUFFERS,
            ..Default::default()
        })?;
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_RTV) as usize;
        let start = heap.GetCPUDescriptorHandleForHeapStart();
        let views = |chain: &IDXGISwapChain3| -> windows::core::Result<Vec<(ID3D12Resource, D3D12_CPU_DESCRIPTOR_HANDLE)>> {
            let mut targets = Vec::new();
            for i in 0..BUFFERS {
                let buffer: ID3D12Resource = chain.GetBuffer(i)?;
                let rtv = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: start.ptr + i as usize * step };
                device.CreateRenderTargetView(&buffer, None, rtv);
                targets.push((buffer, rtv));
            }
            Ok(targets)
        };
        let mut targets = views(&swap_chain)?;
        let allocators: Vec<ID3D12CommandAllocator> =
            (0..BUFFERS).map(|_| device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)).collect::<windows::core::Result<_>>()?;
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocators[0], None)?;
        list.Close()?;
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
        let mut waits = [0u64; BUFFERS as usize];
        let mut value = 0u64;
        let warm = 30.min(frames / 4);
        let mut times = Vec::with_capacity(frames as usize);
        let mut started = Instant::now();
        let mut last = started;
        println!("presenting {frames} frames, interval {interval}, {width}x{height}, tearing {tearing}");
        for frame in 0..frames {
            if frame == warm {
                started = Instant::now();
            }
            if resize_at > 0 && frame == resize_at {
                // Every buffer idle and released first, as DXGI requires.
                fence.SetEventOnCompletion(value, windows::Win32::Foundation::HANDLE::default())?;
                targets.clear();
                swap_chain.ResizeBuffers(BUFFERS, new_width, new_height, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(if tearing { DXGI_SWAP_CHAIN_FLAG_ALLOW_TEARING.0 } else { 0 }))?;
                targets = views(&swap_chain)?;
                let desc = swap_chain.GetDesc1()?;
                println!("resized before frame {frame}: now {}x{}", desc.Width, desc.Height);
            }
            let index = swap_chain.GetCurrentBackBufferIndex() as usize;
            if fence.GetCompletedValue() < waits[index] {
                // A null event: wait here until the fence reaches the value.
                fence.SetEventOnCompletion(waits[index], windows::Win32::Foundation::HANDLE::default())?;
            }
            let (target, rtv) = &targets[index];
            allocators[index].Reset()?;
            list.Reset(&allocators[index], None)?;
            let barrier = |before, after| D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(target),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: before,
                        StateAfter: after,
                    }),
                },
            };
            list.ResourceBarrier(&[barrier(D3D12_RESOURCE_STATE_PRESENT, D3D12_RESOURCE_STATE_RENDER_TARGET)]);
            let t = frame as f32 / 120.0;
            let turn = t * std::f32::consts::TAU;
            let third = std::f32::consts::TAU / 3.0;
            let colour = [0.5 + 0.5 * turn.sin(), 0.5 + 0.5 * (turn + third).sin(), 0.5 + 0.5 * (turn + 2.0 * third).sin(), 1.0];
            list.ClearRenderTargetView(*rtv, &colour, None);
            list.ResourceBarrier(&[barrier(D3D12_RESOURCE_STATE_RENDER_TARGET, D3D12_RESOURCE_STATE_PRESENT)]);
            list.Close()?;
            queue.ExecuteCommandLists(&[Some(list.cast()?)]);
            swap_chain.Present(interval, if tearing { DXGI_PRESENT_ALLOW_TEARING } else { DXGI_PRESENT(0) }).ok()?;
            value += 1;
            queue.Signal(&fence, value)?;
            waits[index] = value;
            let now = Instant::now();
            if frame >= warm {
                times.push(now.duration_since(last));
            }
            last = now;
        }
        let elapsed = started.elapsed();
        fence.SetEventOnCompletion(value, windows::Win32::Foundation::HANDLE::default())?;
        let measured = frames - warm;
        times.sort();
        let at = |p: f64| times.get(((times.len() as f64 - 1.0) * p) as usize).copied().unwrap_or(Duration::ZERO);
        println!(
            "presented {frames} frames; the last {measured} in {:.3} s: {:.1} fps (frame time p50 {:.2} ms, p99 {:.2} ms, max {:.2} ms)",
            elapsed.as_secs_f64(),
            f64::from(measured) / elapsed.as_secs_f64(),
            at(0.5).as_secs_f64() * 1e3,
            at(0.99).as_secs_f64() * 1e3,
            at(1.0).as_secs_f64() * 1e3,
        );
        println!("last present count: {:?}", swap_chain.GetLastPresentCount());
        drop(targets);
        drop(swap_chain);
        wm::PostMessageW(hwnd as _, wm::WM_CLOSE, 0, 0);
    }
    Ok(())
}
