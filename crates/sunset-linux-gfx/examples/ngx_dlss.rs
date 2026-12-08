//! The native `_nvngx.dll` (`sunset_linux_gfx::ngx`) driven as post-merge's
//! `sunset_gpu::dlss` drives NGX's D3D12 API: its seven functions found
//! by name in `sunset_linux_core::exports` ("_nvngx.dll", host side), UTF-16
//! strings, the engine's parameter-layout probe (reversed overloads tried
//! first), the feature made and evaluated with the engine's parameters on a
//! D3D12 list of vkd3d-proton, between D3D12 compute dispatches of the
//! same list (descriptor heap, root signature and pipeline set before NGX
//! and again after it, as a NGX caller restores its state).
//!
//! Scene: 960x540 RGBA16F colour (an 8-pixel checkerboard in red, a
//! horizontal ramp in green, a vertical one in blue), D32 depth cleared
//! to 0.5, zero motion vectors; output 1920x1080 RGBA16F (Performance,
//! ratio 0.5), six frames with FSR's Halton jitter, reset on the first.
//! Checks: every output value finite, its mean near the colour's, the
//! output's 2x2 means near the colour (mean absolute error; the output is
//! cleared to -1 before each evaluation, so the last frame's is checked), the dispatch
//! after NGX reading the output (scratch = output / 2) and the one before
//! it reading the colour, the device not removed. Writes `color.ppm` and
//! `output.ppm` into the folder given.
//!
//! ```text
//! SUNSET_LIB=<sunset-deps/lib> SUNSET_NGX_MODEL_DIR=<SR model folder> ngx_dlss <folder> [frames]
//! ```
//! A GPU test: offline, under the card lock (`tools/linux/ngx-check.sh`
//! with `NGX_CHECK_EXE`).

extern crate sunset_linux_gfx;

use std::ffi::{CStr, c_char, c_void};
use std::io::Write;

use sunset_linux_gfx::dl::Library;
use sunset_linux_gfx::ngx::CommonInfo16;
use windows::Win32::Graphics::Direct3D::{D3D_FEATURE_LEVEL_12_0, ID3DBlob};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, PCSTR};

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

// The engine's types (`sunset_gpu::dlss`).
type InitProjectId = unsafe extern "C" fn(*const u8, i32, *const u8, *const u16, Ptr, u32, *const CommonInfo16) -> u32;
type GetParams = unsafe extern "C" fn(*mut Ptr) -> u32;
type DestroyParams = unsafe extern "C" fn(Ptr) -> u32;
type CreateFeature = unsafe extern "C" fn(Ptr, i32, Ptr, *mut Ptr) -> u32;
type EvaluateFeature = unsafe extern "C" fn(Ptr, Ptr, Ptr, Ptr) -> u32;
type ReleaseFeature = unsafe extern "C" fn(Ptr) -> u32;
type Shutdown1 = unsafe extern "C" fn(Ptr) -> u32;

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

/// A parameter map with the engine's `Layout` slots.
#[derive(Clone, Copy)]
struct Layout {
    set_u32: usize,
    set_i32: usize,
    set_f32: usize,
    set_d3d12: usize,
    get_u32: usize,
    get_i32: usize,
    get_f32: usize,
    name: &'static str,
}
const LAYOUTS: [Layout; 2] = [
    Layout { set_u32: 4, set_i32: 3, set_f32: 6, set_d3d12: 1, get_u32: 12, get_i32: 11, get_f32: 14, name: "reverse" },
    Layout { set_u32: 3, set_i32: 4, set_f32: 1, set_d3d12: 6, get_u32: 11, get_i32: 12, get_f32: 9, name: "declared" },
];

struct Map(Ptr, Layout);
impl Map {
    fn slot(&self, i: usize) -> usize {
        // SAFETY: a live parameter object, 17 entries.
        unsafe { (*(self.0 as *const *const usize)).add(i).read() }
    }
    fn set_u32(&self, n: &CStr, v: u32) {
        // SAFETY: as the engine's `Map::set_u32`.
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(Ptr, *const c_char, u32)>(self.slot(self.1.set_u32))(self.0, n.as_ptr(), v) }
    }
    fn set_i32(&self, n: &CStr, v: i32) {
        // SAFETY: as above.
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(Ptr, *const c_char, i32)>(self.slot(self.1.set_i32))(self.0, n.as_ptr(), v) }
    }
    fn set_f32(&self, n: &CStr, v: f32) {
        // SAFETY: as above.
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(Ptr, *const c_char, f32)>(self.slot(self.1.set_f32))(self.0, n.as_ptr(), v) }
    }
    fn set_resource(&self, n: &CStr, v: Ptr) {
        // SAFETY: as above.
        unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(Ptr, *const c_char, Ptr)>(self.slot(self.1.set_d3d12))(self.0, n.as_ptr(), v) }
    }
    fn get(&self, i: usize, n: &CStr) -> Option<u64> {
        let mut out = 0u64;
        // SAFETY: as the engine's `Map::get`.
        let r = unsafe { std::mem::transmute::<usize, unsafe extern "C" fn(Ptr, *const c_char, *mut u64) -> u32>(self.slot(i))(self.0, n.as_ptr(), &mut out) };
        ok(r).then_some(out)
    }
}

/// The engine's `probe`.
fn probe(allocate: GetParams, destroy: DestroyParams) -> Option<Layout> {
    for layout in LAYOUTS {
        let mut p = std::ptr::null_mut();
        // SAFETY: the export.
        if !ok(unsafe { allocate(&mut p) }) || p.is_null() {
            return None;
        }
        let m = Map(p, layout);
        m.set_u32(c"sunset.probe.u32", 0x1234_5678);
        m.set_f32(c"sunset.probe.f32", 2.5);
        let whole = m.get(layout.get_u32, c"sunset.probe.u32").map(|v| v as u32) == Some(0x1234_5678)
            && m.get(layout.get_f32, c"sunset.probe.f32").map(|v| v as u32) == Some(2.5f32.to_bits());
        // SAFETY: from `allocate`.
        unsafe { destroy(p) };
        if whole {
            return Some(layout);
        }
    }
    None
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn f16(v: f32) -> u16 {
    let b = v.to_bits();
    let sign = ((b >> 16) & 0x8000) as u16;
    let exp = ((b >> 23) & 0xFF) as i32 - 127 + 15;
    if v == 0.0 || exp <= 0 {
        return sign;
    }
    if exp >= 31 {
        return sign | 0x7C00;
    }
    sign | ((exp as u16) << 10) | ((b >> 13) & 0x3FF) as u16
}

fn f32_of(h: u16) -> f32 {
    let sign = if h & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = ((h >> 10) & 0x1F) as i32;
    let man = (h & 0x3FF) as f32;
    match exp {
        0 => sign * man * 2f32.powi(-24),
        31 => if man == 0.0 { sign * f32::INFINITY } else { f32::NAN },
        e => sign * (1.0 + man / 1024.0) * 2f32.powi(e - 15),
    }
}

fn halton(index: i32, base: i32) -> f32 {
    let (mut f, mut r, mut i) = (1.0f32, 0.0f32, index);
    while i > 0 {
        f /= base as f32;
        r += f * (i % base) as f32;
        i /= base;
    }
    r
}

const W: u32 = 960;
const H: u32 = 540;
const OW: u32 = 1920;
const OH: u32 = 1080;

fn color_at(x: u32, y: u32) -> [f32; 4] {
    let checker = if ((x / 8) + (y / 8)) % 2 == 0 { 0.8 } else { 0.2 };
    [checker, x as f32 / W as f32, y as f32 / H as f32, 1.0]
}

fn tex(device: &ID3D12Device, w: u32, h: u32, format: DXGI_FORMAT, flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES, clear: Option<&D3D12_CLEAR_VALUE>) -> ID3D12Resource {
    let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: w as u64,
        Height: h,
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

/// Copies a texture into `buf` at row pitch `pitch` (8 bytes a pixel or 4).
unsafe fn copy_to_buffer(list: &ID3D12GraphicsCommandList, tex: &ID3D12Resource, buf: &ID3D12Resource, w: u32, h: u32, format: DXGI_FORMAT, pitch: u32, upload: bool) {
    let placed = D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: borrowed.
        pResource: unsafe { std::mem::transmute_copy(buf) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: w, Height: h, Depth: 1, RowPitch: pitch },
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

fn read_rgba16f(buf: &ID3D12Resource, w: u32, h: u32) -> Vec<[f32; 4]> {
    let mut p: *mut c_void = std::ptr::null_mut();
    // SAFETY: a readback buffer, read after its list ran.
    unsafe { buf.Map(0, None, Some(&mut p)) }.expect("map");
    let pitch = (w * 8).next_multiple_of(256) as usize;
    let mut out = Vec::with_capacity((w * h) as usize);
    for y in 0..h as usize {
        // SAFETY: inside the mapped buffer.
        let row = unsafe { std::slice::from_raw_parts((p as *const u8).add(y * pitch) as *const u16, w as usize * 4) };
        out.extend(row.chunks(4).map(|c| [f32_of(c[0]), f32_of(c[1]), f32_of(c[2]), f32_of(c[3])]));
    }
    // SAFETY: mapped above.
    unsafe { buf.Unmap(0, None) };
    out
}

fn write_ppm(path: &std::path::Path, px: &[[f32; 4]], w: u32, h: u32) {
    let mut data = format!("P6\n{w} {h}\n255\n").into_bytes();
    for p in px {
        data.extend(p[..3].iter().map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8));
    }
    let _ = std::fs::write(path, data);
}

const SHADER: &str = r#"
#define RS "DescriptorTable(SRV(t0), UAV(u0))"
Texture2D<float4> src : register(t0);
RWTexture2D<float4> dst : register(u0);
[RootSignature(RS)]
[numthreads(8, 8, 1)]
void main(uint3 id : SV_DispatchThreadID) { dst[id.xy] = src[id.xy] * 0.5; }
"#;

fn main() {
    let dir = std::path::PathBuf::from(std::env::args().nth(1).expect("output folder"));
    let frames: i32 = std::env::args().nth(2).and_then(|f| f.parse().ok()).unwrap_or(6);
    std::fs::create_dir_all(&dir).expect("folder");
    let _ = tracing_subscriber::fmt().with_max_level(tracing::Level::DEBUG).with_writer(std::io::stdout).try_init();
    sunset_linux_core::exports::register(sunset_linux_core::exports::Provider { name: "sunset-linux-gfx", guest: sunset_linux_gfx::guest_exports, host: Some(sunset_linux_gfx::host_exports) });
    let f = |name: &str| sunset_linux_core::exports::host("_nvngx.dll", name).unwrap_or_else(|| panic!("_nvngx.dll has no {name}"));
    if let Some(d) = sunset_linux_gfx::dl::shared_dir() {
        let _ = Library::open(&d.join("libvulkan.so.1")).map(std::mem::forget);
    }
    say!("libnvidia-ml loaded before init: {}", Library::loaded(c"libnvidia-ml.so.1").is_some());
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

        // NGX, as the engine's `prepare`.
        let data = wide(&dir.join("ngx").to_string_lossy());
        let _ = std::fs::create_dir_all(dir.join("ngx"));
        let model = std::env::var("SUNSET_NGX_MODEL_DIR").ok().map(|p| wide(&p));
        let paths: Vec<*const u16> = model.iter().map(|m| m.as_ptr()).collect();
        let info = CommonInfo16 { paths: if paths.is_empty() { std::ptr::null() } else { paths.as_ptr() }, path_count: paths.len() as u32, internal: std::ptr::null_mut(), log: Some(ngx_log), log_level: std::env::var("NGX_LOG_LEVEL").ok().and_then(|v| v.parse().ok()).unwrap_or(1), other_sinks_off: false };
        let r = init(c"6e0c1f52-5b0a-4c1e-9d63-2f1a7c9b4d10".as_ptr().cast(), 0, c"1.0".as_ptr().cast(), data.as_ptr(), device.as_raw(), 0x15, &info);
        say!("Init_ProjectID: {r:#x}; libnvidia-ml loaded now: {}", Library::loaded(c"libnvidia-ml.so.1").is_some());
        assert!(ok(r), "init");
        let layout = probe(allocate, destroy).expect("no parameter layout");
        say!("engine's probe: overloads in {} order", layout.name);
        let mut caps = std::ptr::null_mut();
        assert!(ok(capability(&mut caps)));
        let c = Map(caps, layout);
        say!(
            "SuperSampling.Available {:?}, FrameGeneration.Available {:?}, SuperSamplingDenoising.Available {:?}",
            c.get(layout.get_i32, c"SuperSampling.Available").map(|v| v as i32),
            c.get(layout.get_i32, c"FrameGeneration.Available").map(|v| v as i32),
            c.get(layout.get_i32, c"SuperSamplingDenoising.Available").map(|v| v as i32)
        );
        destroy(caps);

        // Shader and resources.
        let mut code: *mut c_void = std::ptr::null_mut();
        let mut errors: *mut c_void = std::ptr::null_mut();
        let hr = sunset_linux_gfx::shader::D3DCompile(SHADER.as_ptr().cast(), SHADER.len(), PCSTR::null(), std::ptr::null(), std::ptr::null_mut(), PCSTR(c"main".as_ptr().cast()), PCSTR(c"cs_5_1".as_ptr().cast()), 0, 0, &mut code, &mut errors);
        assert!(hr.is_ok(), "D3DCompile {hr:?}");
        let code = ID3DBlob::from_raw(code);
        let bytes = std::slice::from_raw_parts(code.GetBufferPointer() as *const u8, code.GetBufferSize());
        let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes).expect("root signature");
        let pso: ID3D12PipelineState = device
            .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                pRootSignature: std::mem::transmute_copy(&root),
                CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
                ..Default::default()
            })
            .expect("pipeline");

        let rgba = DXGI_FORMAT_R16G16B16A16_FLOAT;
        let uav = D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS;
        let color = tex(&device, W, H, rgba, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST, None);
        let vectors = tex(&device, W, H, DXGI_FORMAT_R16G16_FLOAT, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST, None);
        let clear = D3D12_CLEAR_VALUE { Format: DXGI_FORMAT_D32_FLOAT, Anonymous: D3D12_CLEAR_VALUE_0 { DepthStencil: D3D12_DEPTH_STENCIL_VALUE { Depth: 0.5, Stencil: 0 } } };
        let depth = tex(&device, W, H, DXGI_FORMAT_D32_FLOAT, D3D12_RESOURCE_FLAG_ALLOW_DEPTH_STENCIL, D3D12_RESOURCE_STATE_DEPTH_WRITE, Some(&clear));
        let output = tex(&device, OW, OH, rgba, uav, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, None);
        let scratch_a = tex(&device, W, H, rgba, uav, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, None);
        let scratch_b = tex(&device, OW, OH, rgba, uav, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, None);
        let pitch = |w: u32, bpp: u32| (w * bpp).next_multiple_of(256);
        let up_color = buffer(&device, (pitch(W, 8) * H) as u64, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let up_vectors = buffer(&device, (pitch(W, 4) * H) as u64, D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_STATE_GENERIC_READ);
        let rb = |w, h| buffer(&device, (pitch(w, 8) * h) as u64, D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_STATE_COPY_DEST);
        let (rb_output, rb_a, rb_b) = (rb(OW, OH), rb(W, H), rb(OW, OH));
        {
            let mut p: *mut c_void = std::ptr::null_mut();
            up_color.Map(0, None, Some(&mut p)).unwrap();
            for y in 0..H {
                let row = (p as *mut u8).add((y * pitch(W, 8)) as usize) as *mut u16;
                for x in 0..W {
                    for (i, v) in color_at(x, y).iter().enumerate() {
                        row.add((x * 4) as usize + i).write(f16(*v));
                    }
                }
            }
            up_color.Unmap(0, None);
            up_vectors.Map(0, None, Some(&mut p)).unwrap();
            std::ptr::write_bytes(p as *mut u8, 0, (pitch(W, 4) * H) as usize);
            up_vectors.Unmap(0, None);
        }
        let heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 4, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 }).unwrap();
        let dsv_heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_DSV, NumDescriptors: 1, ..Default::default() }).unwrap();
        let step = device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) as usize;
        let cpu = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE { ptr: heap.GetCPUDescriptorHandleForHeapStart().ptr + i * step };
        let gpu = |i: usize| D3D12_GPU_DESCRIPTOR_HANDLE { ptr: heap.GetGPUDescriptorHandleForHeapStart().ptr + (i * step) as u64 };
        let srv = D3D12_SHADER_RESOURCE_VIEW_DESC { Format: rgba, ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D, Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING, Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D12_TEX2D_SRV { MipLevels: 1, ..Default::default() } } };
        let uav_desc = D3D12_UNORDERED_ACCESS_VIEW_DESC { Format: rgba, ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D, ..Default::default() };
        device.CreateShaderResourceView(&color, Some(&srv), cpu(0));
        device.CreateUnorderedAccessView(&scratch_a, None, Some(&uav_desc), cpu(1));
        device.CreateShaderResourceView(&output, Some(&srv), cpu(2));
        device.CreateUnorderedAccessView(&scratch_b, None, Some(&uav_desc), cpu(3));
        device.CreateDepthStencilView(&depth, None, dsv_heap.GetCPUDescriptorHandleForHeapStart());
        // The output cleared before each evaluation (a value DLSS never
        // writes here): the last frame's output is that evaluation's own.
        let cpu_heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 1, ..Default::default() }).unwrap();
        device.CreateUnorderedAccessView(&output, None, Some(&uav_desc), cpu_heap.GetCPUDescriptorHandleForHeapStart());
        let clear_heap: ID3D12DescriptorHeap = device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC { Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV, NumDescriptors: 1, Flags: D3D12_DESCRIPTOR_HEAP_FLAG_SHADER_VISIBLE, NodeMask: 0 }).unwrap();
        device.CreateUnorderedAccessView(&output, None, Some(&uav_desc), clear_heap.GetCPUDescriptorHandleForHeapStart());

        let npsr = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
        let pass = |table: usize, groups: (u32, u32)| {
            list.SetDescriptorHeaps(&[Some(heap.clone())]);
            list.SetComputeRootSignature(&root);
            list.SetPipelineState(&pso);
            list.SetComputeRootDescriptorTable(0, gpu(table));
            list.Dispatch(groups.0, groups.1, 1);
        };
        let mut feature: Ptr = std::ptr::null_mut();
        let mut params: Ptr = std::ptr::null_mut();
        let mut value = 1u64;
        // NGX_DLSS_REMAKE=1: at the middle frame a second feature (preset K) is made while the first lives, as an
        // F1 change does, used from then on, and the first released once that frame's list ran.
        let remake = std::env::var("NGX_DLSS_REMAKE").as_deref() == Ok("1");
        let mut old: Option<(Ptr, Ptr)> = None;
        for frame in 0..frames {
            if frame > 0 {
                alloc.Reset().unwrap();
                list.Reset(&alloc, None).unwrap();
            }
            if frame == 0 {
                copy_to_buffer(&list, &color, &up_color, W, H, rgba, pitch(W, 8), true);
                copy_to_buffer(&list, &vectors, &up_vectors, W, H, DXGI_FORMAT_R16G16_FLOAT, pitch(W, 4), true);
                list.ClearDepthStencilView(dsv_heap.GetCPUDescriptorHandleForHeapStart(), D3D12_CLEAR_FLAG_DEPTH, 0.5, 0, None);
                list.ResourceBarrier(&[
                    barrier(&color, D3D12_RESOURCE_STATE_COPY_DEST, npsr),
                    barrier(&vectors, D3D12_RESOURCE_STATE_COPY_DEST, npsr),
                    barrier(&depth, D3D12_RESOURCE_STATE_DEPTH_WRITE, npsr),
                ]);
            }
            // D3D12 work before NGX: colour / 2 into scratch A
            // (NGX_DLSS_PASS_BEFORE=0: after it, for a list whose
            // descriptor heap is not bound when NGX records).
            let before_ngx = std::env::var("NGX_DLSS_PASS_BEFORE").as_deref() != Ok("0");
            if before_ngx {
                pass(0, (W.div_ceil(8), H.div_ceil(8)));
            }
            let second = remake && frame == frames / 2 && frame > 0;
            if second {
                old = Some((feature, params));
            }
            if frame == 0 || second {
                assert!(ok(allocate(&mut params)));
                let m = Map(params, layout);
                m.set_u32(c"CreationNodeMask", 1);
                m.set_u32(c"VisibilityNodeMask", 1);
                m.set_u32(c"Width", W);
                m.set_u32(c"Height", H);
                m.set_u32(c"OutWidth", OW);
                m.set_u32(c"OutHeight", OH);
                m.set_i32(c"PerfQualityValue", 0);
                m.set_i32(c"DLSS.Feature.Create.Flags", (1 << 1) | (1 << 6));
                m.set_i32(c"DLSS.Enable.Output.Subrects", 0);
                m.set_i32(c"FreeMemOnReleaseFeature", 1);
                for hint in [c"DLSS.Hint.Render.Preset.DLAA", c"DLSS.Hint.Render.Preset.Quality", c"DLSS.Hint.Render.Preset.Balanced", c"DLSS.Hint.Render.Preset.Performance", c"DLSS.Hint.Render.Preset.UltraPerformance", c"DLSS.Hint.Render.Preset.UltraQuality"] {
                    m.set_u32(hint, if second { 11 } else { 13 });
                }
                let r = create(list.as_raw(), 1, params, &mut feature);
                say!("CreateFeature(SuperSampling{}) on the D3D12 list: {r:#x} handle {feature:p}", if second { ", second, preset K" } else { "" });
                assert!(ok(r) && !feature.is_null(), "create");
            }
            list.SetDescriptorHeaps(&[Some(clear_heap.clone())]);
            list.ClearUnorderedAccessViewFloat(clear_heap.GetGPUDescriptorHandleForHeapStart(), cpu_heap.GetCPUDescriptorHandleForHeapStart(), &output, &[-1.0, -1.0, -1.0, -1.0], &[]);
            list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_UAV,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 { UAV: std::mem::ManuallyDrop::new(D3D12_RESOURCE_UAV_BARRIER { pResource: std::mem::transmute_copy(&output) }) },
            }]);
            let m = Map(params, layout);
            m.set_resource(c"Color", color.as_raw());
            m.set_resource(c"Output", output.as_raw());
            m.set_resource(c"Depth", depth.as_raw());
            m.set_resource(c"MotionVectors", vectors.as_raw());
            m.set_resource(c"ExposureTexture", std::ptr::null_mut());
            let jitter = [halton(frame + 1, 2) - 0.5, halton(frame + 1, 3) - 0.5];
            m.set_f32(c"Jitter.Offset.X", jitter[0]);
            m.set_f32(c"Jitter.Offset.Y", jitter[1]);
            m.set_f32(c"MV.Scale.X", 1.0);
            m.set_f32(c"MV.Scale.Y", 1.0);
            m.set_i32(c"Reset", i32::from(frame == 0));
            m.set_f32(c"Sharpness", 0.0);
            m.set_u32(c"DLSS.Render.Subrect.Dimensions.Width", W);
            m.set_u32(c"DLSS.Render.Subrect.Dimensions.Height", H);
            m.set_f32(c"DLSS.Pre.Exposure", 1.0);
            m.set_f32(c"DLSS.Exposure.Scale", 1.0);
            m.set_f32(c"FrameTimeDeltaInMsec", 16.6);
            let r = evaluate(list.as_raw(), feature, params, std::ptr::null_mut());
            say!("frame {frame}: EvaluateFeature {r:#x}, jitter {:.3} {:.3}", jitter[0], jitter[1]);
            assert!(ok(r), "evaluate");
            // D3D12 work after NGX, state set again: output / 2 into scratch B.
            list.ResourceBarrier(&[barrier(&output, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, npsr)]);
            if !before_ngx {
                pass(0, (W.div_ceil(8), H.div_ceil(8)));
            }
            pass(2, (OW.div_ceil(8), OH.div_ceil(8)));
            if frame + 1 == frames {
                let src = D3D12_RESOURCE_STATE_COPY_SOURCE;
                list.ResourceBarrier(&[
                    barrier(&output, npsr, src),
                    barrier(&scratch_a, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, src),
                    barrier(&scratch_b, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, src),
                ]);
                copy_to_buffer(&list, &output, &rb_output, OW, OH, rgba, pitch(OW, 8), false);
                copy_to_buffer(&list, &scratch_a, &rb_a, W, H, rgba, pitch(W, 8), false);
                copy_to_buffer(&list, &scratch_b, &rb_b, OW, OH, rgba, pitch(OW, 8), false);
            } else {
                list.ResourceBarrier(&[barrier(&output, npsr, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            }
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            queue.Signal(&fence, value).unwrap();
            fence.SetEventOnCompletion(value, windows::Win32::Foundation::HANDLE::default()).unwrap();
            value += 1;
            if let Some((f, p)) = old.take() {
                say!("first feature released after frame {frame}: {:#x}, its parameters destroyed: {:#x}", release(f), destroy(p));
            }
            let removed = device.GetDeviceRemovedReason();
            if removed.is_err() {
                say!("DEVICE REMOVED after frame {frame}: {removed:?}");
                std::process::exit(2);
            }
        }

        // Checks.
        let out = read_rgba16f(&rb_output, OW, OH);
        let a = read_rgba16f(&rb_a, W, H);
        let b = read_rgba16f(&rb_b, OW, OH);
        let input: Vec<[f32; 4]> = (0..H).flat_map(|y| (0..W).map(move |x| color_at(x, y))).collect();
        let finite = out.iter().all(|p| p[..3].iter().all(|v| v.is_finite()));
        let mean = |px: &[[f32; 4]]| (0..3).map(|c| px.iter().map(|p| p[c] as f64).sum::<f64>() / px.len() as f64).collect::<Vec<_>>();
        let (mo, mi) = (mean(&out), mean(&input));
        let mut mae = [0f64; 3];
        for y in 0..H {
            for x in 0..W {
                let i = input[(y * W + x) as usize];
                for c in 0..3 {
                    let o: f32 = [(0, 0), (1, 0), (0, 1), (1, 1)].iter().map(|(dx, dy)| out[((2 * y + dy) * OW + 2 * x + dx) as usize][c]).sum::<f32>() / 4.0;
                    mae[c] += (o - i[c]).abs() as f64;
                }
            }
        }
        mae.iter_mut().for_each(|m| *m /= (W * H) as f64);
        let after = out.iter().zip(&b).map(|(o, s)| (0..3).map(|c| (o[c] * 0.5 - s[c]).abs()).fold(0f32, f32::max)).fold(0f32, f32::max);
        let before = input.iter().zip(&a).map(|(i, s)| (0..3).map(|c| (i[c] * 0.5 - s[c]).abs()).fold(0f32, f32::max)).fold(0f32, f32::max);
        write_ppm(&dir.join("color.ppm"), &input, W, H);
        write_ppm(&dir.join("output.ppm"), &out, OW, OH);
        say!("output: all finite {finite}; mean rgb {:.4} {:.4} {:.4} (colour {:.4} {:.4} {:.4})", mo[0], mo[1], mo[2], mi[0], mi[1], mi[2]);
        say!("output's 2x2 means against the colour: mean abs error rgb {:.4} {:.4} {:.4}", mae[0], mae[1], mae[2]);
        say!("dispatch after NGX (output/2): max error {after:.4}; dispatch before NGX (colour/2): max error {before:.4}");
        let close = (0..3).all(|c| (mo[c] - mi[c]).abs() <= 0.1 * mi[c].max(0.05));
        let pass = finite && close && mae.iter().all(|&m| m < 0.1) && after < 0.01 && before < 0.01;

        say!("ReleaseFeature: {:#x}", release(feature));
        say!("DestroyParameters: {:#x}", destroy(params));
        say!("Shutdown1: {:#x}", shutdown1(device.as_raw()));
        say!("device removed reason {:?}", device.GetDeviceRemovedReason());
        say!("{}", if pass { "PASS" } else { "FAIL" });
        std::process::exit(if pass { 0 } else { 1 });
    }
}
