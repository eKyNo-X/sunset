//! Sunset Linux graphics (lot "GPU et fenêtre"): D3D12, DXGI and the window on Linux.
//!
//! - [`d3d12`]: `D3D12CreateDevice` and friends, forwarded to native
//!   vkd3d-proton (loaded with `dlopen`, `SUNSET_VKD3D`).
//! - [`dxgi`]: a DXGI of our own over vkd3d-proton's swap chain factory,
//!   adapters from Vulkan ([`vk`]), outputs from SDL's displays.
//! - [`window`]: Win32 windows, messages and input on SDL3 ([`sdl`],
//!   `SUNSET_SDL3`), with Win32's threading model; [`display`] for monitors,
//!   metrics and DPI; [`gdi`] for the GDI Sunset uses, its text drawn by
//!   [`text`] with installed fonts; [`dialog`] for message boxes.
//! - [`input`]: XInput on SDL's gamepads; HID and SetupAPI with no devices.
//! - [`shader`]: `D3DCompile` (with native DXC), `D3DCreateBlob`, DXC
//!   (`libdxcompiler.so`) for Sunset's `GetProcAddress`.
//! - [`kmt`]: `D3DKMT*` (not supported).
//! - [`ngx`]: `_nvngx.dll`, NGX's D3D12 API (DLSS Super Resolution) over
//!   the driver's NGX for Vulkan on vkd3d-proton's device.
//! - [`guest`]: COM objects for the title (win64 tables) standing for the
//!   host's (System V) where `sunset_gpu::root` hands them out.
//!
//! Every native library is opened when first needed ([`dl`]): Sunset builds
//! and its tests run without them.

pub mod d3d12;
pub mod dialog;
pub mod display;
pub mod dl;
pub mod dxgi;
pub mod gdi;
pub mod guest;
pub mod input;
pub mod kmt;
pub mod ngx;
pub mod sdl;
pub mod shader;
pub mod text;
pub mod vk;
pub mod window;

use std::sync::OnceLock;

/// The title-facing (`extern "win64"`) entry points this crate implements,
/// as `(dll pattern, name, address)`; a trailing `*` in the pattern matches a
/// prefix (API sets). The host resolver in `sunset-linux-host` merges every crate's list.
pub fn guest_exports() -> &'static [(&'static str, &'static str, usize)] {
    static LIST: OnceLock<Vec<(&'static str, &'static str, usize)>> = OnceLock::new();
    LIST.get_or_init(window::guest::exports)
}

/// The SysV entry points Sunset looks up itself with `GetProcAddress` in the
/// host libraries this crate stands for (`sunset_linux_core::exports`, "host"):
/// d3d12 (`sunset_gpu::root`), dxgi, d3dcompiler_47 (`sunset_gpu::root`'s
/// `D3DCreateBlob`), dxcompiler (`sunset_gpu::hlsl`), dxil
/// (`sunset_shader::emit::validator`), XInput (`sunset_hle`'s gameinput) and
/// NGX's core `_nvngx.dll` (`sunset_gpu::dlss`, [`ngx`]).
pub fn host_exports() -> sunset_linux_core::Exports {
    static LIST: OnceLock<Vec<(&'static str, &'static str, usize)>> = OnceLock::new();
    LIST.get_or_init(|| {
        vec![
            ("d3d12.dll", "D3D12CreateDevice", d3d12::D3D12CreateDevice as *const () as usize),
            ("d3d12.dll", "D3D12GetDebugInterface", d3d12::D3D12GetDebugInterface as *const () as usize),
            ("d3d12.dll", "D3D12SerializeRootSignature", d3d12::serialize_root_signature as *const () as usize),
            ("d3d12.dll", "D3D12SerializeVersionedRootSignature", d3d12::D3D12SerializeVersionedRootSignature as *const () as usize),
            ("d3d12.dll", "D3D12CreateRootSignatureDeserializer", d3d12::create_root_signature_deserializer as *const () as usize),
            (
                "d3d12.dll",
                "D3D12CreateVersionedRootSignatureDeserializer",
                d3d12::D3D12CreateVersionedRootSignatureDeserializer as *const () as usize,
            ),
            ("d3d12.dll", "D3D12EnableExperimentalFeatures", d3d12::enable_experimental_features as *const () as usize),
            ("dxgi.dll", "CreateDXGIFactory", dxgi::create_factory_0 as *const () as usize),
            ("dxgi.dll", "CreateDXGIFactory1", dxgi::CreateDXGIFactory1 as *const () as usize),
            ("dxgi.dll", "CreateDXGIFactory2", dxgi::CreateDXGIFactory2 as *const () as usize),
            ("d3dcompiler_47.dll", "D3DCompile", shader::D3DCompile as *const () as usize),
            ("d3dcompiler_47.dll", "D3DCreateBlob", shader::D3DCreateBlob as *const () as usize),
            ("dxcompiler.dll", "DxcCreateInstance", shader::dxc_create_instance as *const () as usize),
            ("dxil.dll", "DxcCreateInstance", shader::dxil_create_instance as *const () as usize),
            ("xinput1_4.dll", "XInputGetState", input::XInputGetState as *const () as usize),
            ("xinput1_4.dll", "XInputSetState", input::XInputSetState as *const () as usize),
            ("xinput1_3.dll", "XInputGetState", input::XInputGetState as *const () as usize),
            ("xinput1_3.dll", "XInputSetState", input::XInputSetState as *const () as usize),
            ("xinput9_1_0.dll", "XInputGetState", input::XInputGetState as *const () as usize),
            ("xinput9_1_0.dll", "XInputSetState", input::XInputSetState as *const () as usize),
        ]
        .into_iter()
        .chain(ngx::exports())
        .collect()
    })
}

#[cfg(test)]
mod tests {
    /// Every host export names a lowercase DLL and a function.
    #[test]
    fn host_exports_are_lowercase_and_non_null() {
        let list = super::host_exports();
        assert!(list.iter().all(|(dll, name, address)| *dll == dll.to_lowercase() && !name.is_empty() && *address != 0));
        assert!(list.iter().any(|e| e.0 == "dxcompiler.dll" && e.1 == "DxcCreateInstance"));
    }
}
