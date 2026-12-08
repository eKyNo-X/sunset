//! DLSS frame generation through the native `_nvngx.dll` (`sunset_linux_gfx::ngx`),
//! driven as post-merge's `sunset_gpu::dlssfg` drives NGX's D3D12 API:
//! feature 11 made with the window's size and DXGI format, then evaluated
//! with the engine's named inputs (`DLSSG.Backbuffer`, `MVecs`, `Depth`,
//! `OutputInterpolated`, camera values) on a D3D12 list of vkd3d-proton.
//!
//! Scene: a 1280x720 RGBA8 picture (8-pixel checkerboard in red, ramps in
//! green and blue), the same at every frame, zero motion vectors, D32 depth
//! cleared to 0.5. The generated picture is cleared to magenta before each
//! evaluation; with nothing moving it should come back as the picture.
//! Checks: the capability says frame generation is there, every evaluation
//! succeeds, the last generated picture is no longer magenta and its mean
//! absolute error to the picture is small, the device is not removed.
//! Writes `picture.ppm` and `generated.ppm` into the folder given.
//!
//! ```text
//! SUNSET_LIB=<sunset-deps/lib> SUNSET_NGX_MODEL_DIR=<model folder> ngx_dlssg <folder> [frames]
//! ```
//! A GPU test: offline, under the card lock (`tools/linux/ngx-check.sh`
//! with `NGX_CHECK_EXE`).

extern crate sunset_linux_gfx;

use std::ffi::{CStr, c_char, c_void};
use std::io::Write;

use sunset_linux_gfx::dl::Library;
use sunset_linux_gfx::ngx::CommonInfo16;
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::Interface;

macro_rules! say {
    ($($t:tt)*) => {{ println!($($t)*); let _ = std::io::stdout().flush(); }};
}

type Ptr = *mut c_void;

/// sunset-linux-gfx hands vkd3d-proton sunset-linux-rt's `SetEvent`; this test links
/// without sunset-linux-rt and waits its fence with a null event.
#[unsafe(no_mangle)]
extern "system" fn SetEvent(_handle: Ptr) -> i32 {
    0
}

type InitProjectId = unsafe extern "C" fn(*const u8, i32, *const u8, *const u16, Ptr, u32, *const CommonInfo16) -> u32;
type GetParams = unsafe extern "C" fn(*mut Ptr) -> u32;
type DestroyParams = unsafe extern "C" fn(Ptr) -> u32;
type CreateFeature = unsafe extern "C" fn(Ptr, i32, Ptr, *mut Ptr) -> u32;
type EvaluateFeature = unsafe extern "C" fn(Ptr, Ptr, Ptr, Ptr) -> u32;
type ReleaseFeature = unsafe extern "C" fn(Ptr) -> u32;
type Shutdown1 = unsafe extern "C" fn(Ptr) -> u32;

const W: u32 = 1280;
const H: u32 = 720;
const FEATURE_FRAME_GENERATION: i32 = 11;

unsafe extern "C" fn ngx_log(message: *const c_char, level: u32, feature: i32) {
    if !message.is_null() {
        // SAFETY: NGX passes a terminated string valid for the call.
        let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
        say!("  [ngx l{level} f{feature}] {}", text.trim_end());
    }
}

fn ok(r: u32) -> bool {
    r & 0xFFF0_0000 != 0xBAD0_0000
}

/// A parameter object of the layer, its table in declared order (`ngx.rs`).
struct Map(Ptr);

impl Map {
    fn slot(&self, i: usize) -> usize {
        // SAFETY: a live parameter object; 17 entries.
        unsafe { (*(self.0 as *const *const usize)).add(i).read() }
    }
    fn set_u32(&self, n: &CStr, v: u32) {
        // SAFETY: `Set(const char*, unsigned int)`.
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(Ptr, *const c_char, u32)>(self.slot(3))(self.0, n.as_ptr(), v) }
    }
    fn set_f32(&self, n: &CStr, v: f32) {
        // SAFETY: `Set(const char*, float)`.
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(Ptr, *const c_char, f32)>(self.slot(1))(self.0, n.as_ptr(), v) }
    }
    fn set_resource(&self, n: &CStr, v: Ptr) {
        // SAFETY: `Set(const char*, ID3D12Resource*)`.
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(Ptr, *const c_char, Ptr)>(self.slot(6))(self.0, n.as_ptr(), v) }
    }
    fn set_ptr(&self, n: &CStr, v: *const c_void) {
        // SAFETY: `Set(const char*, void*)`.
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(Ptr, *const c_char, *const c_void)>(self.slot(7))(self.0, n.as_ptr(), v) }
    }
    fn get(&self, i: usize, n: &CStr) -> Option<u64> {
        let mut out = 0u64;
        // SAFETY: every `Get` overload writes at most eight bytes.
        let f: unsafe extern "C" fn(Ptr, *const c_char, *mut u64) -> u32 = unsafe { std::mem::transmute(self.slot(i)) };
        ok(unsafe { f(self.0, n.as_ptr(), &mut out) }).then_some(out)
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn color_at(x: u32, y: u32) -> [u8; 4] {
    let checker = if ((x / 8) + (y / 8)) % 2 == 0 { 204 } else { 51 };
    [checker, (x * 255 / W) as u8, (y * 255 / H) as u8, 255]
}

fn tex(device: &ID3D12Device, format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES, clear: Option<&D3D12_CLEAR_VALUE>) -> ID3D12Resource {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: W as u64,
        Height: H,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Flags: flags,
        ..Default::default()
    };
    let mut r: Option<ID3D12Resource> = None;
    // SAFETY: valid descriptions.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, clear.map(|c| c as *const _), &mut r) }.expect("texture");
    r.unwrap()
}

fn buffer(device: &ID3D12Device, size: u64, kind: D3D12_HEAP_TYPE, state: D3D12_RESOURCE_STATES) -> ID3D12Resource {
    let heap = D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Width: size,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        ..Default::default()
    };
    let mut r: Option<ID3D12Resource> = None;
    // SAFETY: valid descriptions.
    unsafe { device.CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, state, None, &mut r) }.expect("buffer");
    r.unwrap()
}

fn barrier(r: &ID3D12Resource, before: D3D12_RESOURCE_STATES, after: D3D12_RESOURCE_STATES) -> D3D12_RESOURCE_BARRIER {
    D3D12_RESOURCE_BARRIER {
        Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
        Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
        Anonymous: D3D12_RESOURCE_BARRIER_0 {
            Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                // SAFETY: a borrowed pointer; the barrier never releases it.
                pResource: unsafe { std::mem::transmute_copy(r) },
                Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                StateBefore: before,
                StateAfter: after,
            }),
        },
    }
}

/// Copies between a texture and `buf` at row pitch `pitch`.
unsafe fn copy(list: &ID3D12GraphicsCommandList, tex: &ID3D12Resource, buf: &ID3D12Resource, format: DXGI_FORMAT, pitch: u32, upload: bool) {
    let placed = D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: borrowed.
        pResource: unsafe { std::mem::transmute_copy(buf) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: W, Height: H, Depth: 1, RowPitch: pitch },
            },
        },
    };
    let sub = D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: borrowed.
        pResource: unsafe { std::mem::transmute_copy(tex) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    // SAFETY: an open list and valid locations.
    unsafe {
        if upload {
            list.CopyTextureRegion(&sub, 0, 0, 0, &placed, None);
        } else {
            list.CopyTextureRegion(&placed, 0, 0, 0, &sub, None);
        }
    }
}

fn write_ppm(path: &std::path::Path, px: &[[u8; 4]]) {
    let mut data = format!("P6\n{W} {H}\n255\n").into_bytes();
    for p in px {
        data.extend(&p[..3]);
    }
    let _ = std::fs::write(path, data);
}

fn main() {
    let dir = std::path::PathBuf::from(std::env::args().nth(1).expect("output folder"));
    let frames: u32 = std::env::args().nth(2).and_then(|f| f.parse().ok()).unwrap_or(4);
    std::fs::create_dir_all(&dir).expect("folder");
    let _ = tracing_subscriber::fmt().with_max_level(tracing::Level::DEBUG).with_writer(std::io::stdout).try_init();
    sunset_linux_core::exports::register(sunset_linux_core::exports::Provider { name: "sunset-linux-gfx", guest: sunset_linux_gfx::guest_exports, host: Some(sunset_linux_gfx::host_exports) });
    let f = |name: &str| sunset_linux_core::exports::host("_nvngx.dll", name).unwrap_or_else(|| panic!("_nvngx.dll has no {name}"));
    if let Some(d) = sunset_linux_gfx::dl::shared_dir() {
        let _ = Library::open(&d.join("libvulkan.so.1")).map(std::mem::forget);
    }
    // SAFETY: D3D12 used as the API says; the exports with the engine's types.
    unsafe {
        let init: InitProjectId = std::mem::transmute(f("NVSDK_NGX_D3D12_Init_ProjectID"));
        let capability: GetParams = std::mem::transmute(f("NVSDK_NGX_D3D12_GetCapabilityParameters"));
        let allocate: GetParams = std::mem::transmute(f("NVSDK_NGX_D3D12_AllocateParameters"));
        let destroy: DestroyParams = std::mem::transmute(f("NVSDK_NGX_D3D12_DestroyParameters"));
        let create: CreateFeature = std::mem::transmute(f("NVSDK_NGX_D3D12_CreateFeature"));
        let evaluate: EvaluateFeature = std::mem::transmute(f("NVSDK_NGX_D3D12_EvaluateFeature"));
        let release: ReleaseFeature = std::mem::transmute(f("NVSDK_NGX_D3D12_ReleaseFeature"));
        let shutdown1: Shutdown1 = std::mem::transmute(f("NVSDK_NGX_D3D12_Shutdown1"));

        let mut device: Option<ID3D12Device> = None;
        D3D12CreateDevice(None, D3D_FEATURE_LEVEL_12_0, &mut device).expect("D3D12CreateDevice");
        let device = device.unwrap();
        let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
        let alloc: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
        let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &alloc, None).unwrap();
        let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();

        let data = wide(&dir.join("ngx").to_string_lossy());
        let _ = std::fs::create_dir_all(dir.join("ngx"));
        let model = std::env::var("SUNSET_NGX_MODEL_DIR").ok().map(|p| wide(&p));
        let paths: Vec<*const u16> = model.iter().map(|m| m.as_ptr()).collect();
        let info = CommonInfo16 { paths: if paths.is_empty() { std::ptr::null() } else { paths.as_ptr() }, path_count: paths.len() as u32, internal: std::ptr::null_mut(), log: Some(ngx_log), log_level: std::env::var("NGX_LOG_LEVEL").ok().and_then(|v| v.parse().ok()).unwrap_or(1), other_sinks_off: false };
        let r = init(c"6e0c1f52-5b0a-4c1e-9d63-2f1a7c9b4d10".as_ptr().cast(), 0, c"1.0".as_ptr().cast(), data.as_ptr(), device.as_raw(), 0x15, &info);
        say!("Init_ProjectID: {r:#x}");
        assert!(ok(r), "init");
        let mut caps = std::ptr::null_mut();
        assert!(ok(capability(&mut caps)));
        let c = Map(caps);
        let available = c.get(12, c"FrameGeneration.Available").map(|v| v as i32);
        say!(
            "FrameGeneration.Available {available:?}, NeedsUpdatedDriver {:?}, FeatureInitResult {:?}, DLSSG.MultiFrameCountMax {:?}",
            c.get(12, c"FrameGeneration.NeedsUpdatedDriver").map(|v| v as i32),
            c.get(12, c"FrameGeneration.FeatureInitResult").map(|v| v as u32 as i32),
            c.get(11, c"DLSSG.MultiFrameCountMax").map(|v| v as u32)
        );
        destroy(caps);

        let rgba = DXGI_FORMAT_R8G8B8A8_UNORM;
        let npsr = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let picture = tex(&device, rgba, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST, None);
        let vectors = tex(&device, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST, None);
        let clear = D3D12_CLEAR_VALUE { Format: DXGI_FORMAT_D32_FLOAT, Anonymous: D3D12_CLEAR_VALUE_0 { DepthStencil: D3D12_DEPTH_STENCIL_VALUE { Depth: 0.5, Stencil: 0 } } };
        let depth = tex(&device, DXGI_FORMAT_D32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_STATE_DEPTH_WRITE, Some(&clear));
        let generated = tex(&device, rgba, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, None);
        let pitch = |bpp: u32| (W * bpp).next_multiple_of(256);
        let up_picture = buffer(&device, (pitch(4) * H) as u64, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let up_vectors = buffer(&device, (pitch(4) * H) as u64, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let readback = buffer(&device, (pitch(4) * H) as u64, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        {
            let mut p: *mut c_void = std::ptr::null_mut();
            up_picture.Map(0, None, Some(&mut p)).unwrap();
            for y in 0..H {
                let row = (p as *mut u8).add((y * pitch(4)) as usize);
                for x in 0..W {
                    std::ptr::copy_nonoverlapping(color_at(x, y).as_ptr(), row.add((x * 4) as usize), 4);
                }
            }
            up_picture.Unmap(0, None);
            up_vectors.Map(0, None, Some(&mut p)).unwrap();
            std::ptr::write_bytes(p as *mut u8, 0, (pitch(4) * H) as usize);
            up_vectors.Unmap(0, None);
        }
        let dsv_heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV, NumDescriptors: 1, ..Default::default() }).unwrap();
        device.CreateDepthStencilView(&depth, None, dsv_heap.GetCPUDescriptorHandleForHeapStart());
        let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: rgba, ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D, ..Default::default() };
        let cpu_heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 1, ..Default::default() }).unwrap();
        device.CreateUnorderedAccessView(&generated, None, Some(&uav_desc), cpu_heap.GetCPUDescriptorHandleForHeapStart());
        let clear_heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 1, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 }).unwrap();
        device.CreateUnorderedAccessView(&generated, None, Some(&uav_desc), clear_heap.GetCPUDescriptorHandleForHeapStart());

        let identity: [f32; 16] = [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0];
        let mut feature: Ptr = std::ptr::null_mut();
        let mut params: Ptr = std::ptr::null_mut();
        let mut value = 1u64;
        let mut failed = false;
        for frame in 0..frames {
            if frame > 0 {
                alloc.Reset().unwrap();
                list.Reset(&alloc, None).unwrap();
            } else {
                copy(&list, &picture, &up_picture, rgba, pitch(4), true);
                copy(&list, &vectors, &up_vectors, DXGI_FORMAT_R16G16_FLOAT, pitch(4), true);
                list.ClearDepthStencilView(dsv_heap.GetCPUDescriptorHandleForHeapStart(), D3D12_CLEAR_FLAG_DEPTH, 0.5, 0, None);
                list.ResourceBarrier(&[
                    barrier(&picture, D3D12_RESOURCE_STATE_COPY_DEST, npsr),
                    barrier(&vectors, D3D12_RESOURCE_STATE_COPY_DEST, npsr),
                    barrier(&depth, D3D12_RESOURCE_STATE_DEPTH_WRITE, npsr),
                ]);
                assert!(ok(allocate(&mut params)));
                let m = Map(params);
                m.set_u32(c"CreationNodeMask", 1);
                m.set_u32(c"VisibilityNodeMask", 1);
                m.set_u32(c"Width", W);
                m.set_u32(c"Height", H);
                m.set_u32(c"DLSSG.BackbufferFormat", rgba.0 as u32);
                m.set_u32(c"DLSSG.InternalWidth", W);
                m.set_u32(c"DLSSG.InternalHeight", H);
                m.set_u32(c"DLSSG.DynamicResolution", 0);
                let r = create(list.as_raw(), FEATURE_FRAME_GENERATION, params, &mut feature);
                say!("CreateFeature(FrameGeneration) on the D3D12 list: {r:#x} handle {feature:p}");
                if !ok(r) || feature.is_null() {
                    say!("FAIL (create)");
                    std::process::exit(1);
                }
            }
            list.SetDescriptorHeaps(&[Some(clear_heap.clone())]);
            list.ClearUnorderedAccessViewFloat(clear_heap.GetGPUDescriptorHandleForHeapStart(), cpu_heap.GetCPUDescriptorHandleForHeapStart(), &generated, &[1.0, 0.0, 1.0, 1.0], &[]);
            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 { UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::transmute_copy(&generated) }) },
            }]);
            let m = Map(params);
            m.set_resource(c"DLSSG.Backbuffer", picture.as_raw());
            m.set_resource(c"DLSSG.MVecs", vectors.as_raw());
            m.set_resource(c"DLSSG.Depth", depth.as_raw());
            for name in [c"DLSSG.HUDLess", c"DLSSG.UI", c"DLSSG.UIAlpha", c"DLSSG.BidirectionalDistortionField", c"DLSSG.OutputReal", c"DLSSG.OutputDisableInterpolation"] {
                m.set_resource(name, std::ptr::null_mut());
            }
            m.set_resource(c"DLSSG.OutputInterpolated", generated.as_raw());
            m.set_u32(c"DLSSG.MultiFrameCount", 1);
            m.set_u32(c"DLSSG.MultiFrameIndex", 1);
            for name in [c"DLSSG.CameraViewToClip", c"DLSSG.ClipToCameraView", c"DLSSG.ClipToLensClip", c"DLSSG.ClipToPrevClip", c"DLSSG.PrevClipToClip"] {
                m.set_ptr(name, identity.as_ptr().cast());
            }
            for (name, v) in [
                (c"DLSSG.JitterOffsetX", 0.0),
                (c"DLSSG.JitterOffsetY", 0.0),
                (c"DLSSG.MvecScaleX", 1.0),
                (c"DLSSG.MvecScaleY", 1.0),
                (c"DLSSG.CameraPinholeOffsetX", 0.0),
                (c"DLSSG.CameraPinholeOffsetY", 0.0),
                (c"DLSSG.CameraPosX", 0.0),
                (c"DLSSG.CameraPosY", 0.0),
                (c"DLSSG.CameraPosZ", 0.0),
                (c"DLSSG.CameraUpX", 0.0),
                (c"DLSSG.CameraUpY", 1.0),
                (c"DLSSG.CameraUpZ", 0.0),
                (c"DLSSG.CameraRightX", 1.0),
                (c"DLSSG.CameraRightY", 0.0),
                (c"DLSSG.CameraRightZ", 0.0),
                (c"DLSSG.CameraFwdX", 0.0),
                (c"DLSSG.CameraFwdY", 0.0),
                (c"DLSSG.CameraFwdZ", 1.0),
                (c"DLSSG.CameraNear", 0.1),
                (c"DLSSG.CameraFar", 1000.0),
                (c"DLSSG.CameraFOV", 1.0),
                (c"DLSSG.CameraAspectRatio", W as f32 / H as f32),
            ] {
                m.set_f32(name, v);
            }
            for (name, v) in [
                (c"DLSSG.ColorBuffersHDR", 0),
                (c"DLSSG.DepthInverted", 0),
                (c"DLSSG.CameraMotionIncluded", 1),
                (c"DLSSG.Reset", u32::from(frame == 0)),
                (c"DLSSG.NotRenderingGameFrames", 0),
                (c"DLSSG.OrthoProjection", 0),
                (c"DLSSG.MvecDilated", 0),
                (c"DLSSG.MvecJittered", 0),
                (c"DLSSG.MenuDetectionEnabled", 0),
            ] {
                m.set_u32(name, v);
            }
            let r = evaluate(list.as_raw(), feature, params, std::ptr::null_mut());
            say!("frame {frame}: EvaluateFeature {r:#x}");
            failed |= !ok(r);
            if frame + 1 == frames {
                list.ResourceBarrier(&[barrier(&generated, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
                copy(&list, &generated, &readback, rgba, pitch(4), false);
            }
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            queue.Signal(&fence, value).unwrap();
            fence.SetEventOnCompletion(value, windows::Win32::Foundation::HANDLE::default()).unwrap();
            value += 1;
            if device.GetDeviceRemovedReason().is_err() {
                say!("DEVICE REMOVED after frame {frame}: {:?}", device.GetDeviceRemovedReason());
                std::process::exit(2);
            }
        }

        let mut p: *mut c_void = std::ptr::null_mut();
        readback.Map(0, None, Some(&mut p)).expect("map");
        let mut out = Vec::with_capacity((W * H) as usize);
        for y in 0..H {
            let row = std::slice::from_raw_parts((p as *const u8).add((y * pitch(4)) as usize), (W * 4) as usize);
            out.extend(row.chunks(4).map(|c| [c[0], c[1], c[2], c[3]]));
        }
        readback.Unmap(0, None);
        let input: Vec<[u8; 4]> = (0..H).flat_map(|y| (0..W).map(move |x| color_at(x, y))).collect();
        let magenta = out.iter().filter(|p| p[0] == 255 && p[1] == 0 && p[2] == 255).count();
        let mut mae = [0f64; 3];
        for (o, i) in out.iter().zip(&input) {
            for c in 0..3 {
                mae[c] += (o[c] as f64 - i[c] as f64).abs();
            }
        }
        mae.iter_mut().for_each(|m| *m /= (W * H) as f64 * 255.0);
        write_ppm(&dir.join("picture.ppm"), &input);
        write_ppm(&dir.join("generated.ppm"), &out);
        say!("generated: {magenta} magenta pixels of {}; mean abs error to the picture rgb {:.4} {:.4} {:.4}", W * H, mae[0], mae[1], mae[2]);
        let pass = available == Some(1) && !failed && magenta < (W * H / 100) as usize && mae.iter().all(|&m| m < 0.05);
        say!("ReleaseFeature: {:#x}", release(feature));
        say!("DestroyParameters: {:#x}", destroy(params));
        say!("Shutdown1: {:#x}", shutdown1(device.as_raw()));
        say!("{}", if pass { "PASS" } else { "FAIL" });
        std::process::exit(if pass { 0 } else { 1 });
    }
}
