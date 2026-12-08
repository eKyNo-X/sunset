//! HLSL compilers for Sunset's own helper shaders.
//!
//! - `D3DCompile` (FXC) has no Linux build: it compiles with native DXC
//!   instead, at shader model 6.0 for FXC's 4.x and 5.x profiles
//!   (`cs_5_1` is `cs_6_0`), with HLSL 2018's rules as FXC reads them
//!   (`-HV 2018`, as `sunset_gpu::hlsl::dxc_compile_for` does), its defines
//!   and the flags DXC knows. The code is DXIL in the same container (the
//!   `DXBC` magic, a `DXIL` part, the `RTS0` root signature when the source
//!   declares one), which vkd3d-proton takes wherever D3D12 takes bytecode
//!   (dxil-spirv); compile errors are `E_FAIL` with DXC's messages in the
//!   error blob, and warnings come in it too, as FXC's do. Sunset's direct
//!   FXC callers (`sunset_gpu::upscale_fallback`, `compose`, `inplace`,
//!   `mesh_rest`) and `sunset_gpu::hlsl`'s first try get DXIL this way; none
//!   reads DXBC's own parts (no `D3DReflect`, `SHEX` or `SHDR` anywhere).
//! - `D3DCreateBlob`: a blob of our own.
//! - DXC is native `libdxcompiler.so` (`SUNSET_DXC`, the switch Sunset
//!   reads for `dxcompiler.dll`, names it or its folder). Sunset finds
//!   `DxcCreateInstance` with `GetProcAddress` (`crate::host_exports`). Its
//!   COM objects use Windows' layout and the SysV ABI (DXC 1.10's
//!   `WinAdapter.h`: no virtual destructor in `IUnknown`, empty
//!   `__stdcall`), but its `LPCWSTR` is `wchar_t*`, 32 bits on Linux, and
//!   Sunset passes UTF-16 arguments: `IDxcCompiler3` is wrapped to widen
//!   them. The DXIL validator (`dxil.dll`, `libdxil.so`) takes no strings
//!   and is given as it is.

#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::OnceLock;

use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG, E_NOINTERFACE, E_OUTOFMEMORY, E_POINTER};
use windows::Win32::Graphics::Direct3D::Dxc::{CLSID_DxcCompiler, DxcBuffer, IDxcCompiler3, IDxcCompiler3_Impl, IDxcIncludeHandler, IDxcResult};
use windows::Win32::Graphics::Direct3D::{D3D_SHADER_MACRO, ID3DBlob, ID3DBlob_Impl};
use windows_core::{GUID, HRESULT, Interface, PCSTR, PCWSTR, Ref, implement};

use crate::dl::Library;

/// A blob: bytes of our own, handed out by pointer (callers write into a
/// `D3DCreateBlob` blob through it, as on Windows).
#[implement(ID3DBlob)]
pub struct Blob {
    data: *mut u8,
    len: usize,
}

// SAFETY: the blob owns its bytes; the pointer is only given out, never
// shared state of ours.
unsafe impl Send for Blob {}
// SAFETY: as above.
unsafe impl Sync for Blob {}

impl Drop for Blob {
    fn drop(&mut self) {
        // SAFETY: the bytes `blob` leaked, given back once.
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(self.data, self.len)) });
    }
}

impl ID3DBlob_Impl for Blob_Impl {
    fn GetBufferPointer(&self) -> *mut c_void {
        self.data.cast()
    }
    fn GetBufferSize(&self) -> usize {
        self.len
    }
}

/// A blob of `bytes`.
pub fn blob(bytes: &[u8]) -> ID3DBlob {
    let owned: Box<[u8]> = bytes.to_vec().into_boxed_slice();
    let len = owned.len();
    Blob { data: Box::into_raw(owned).cast::<u8>(), len }.into()
}

#[unsafe(no_mangle)]
pub extern "system" fn D3DCreateBlob(size: usize, out: *mut *mut c_void) -> HRESULT {
    if out.is_null() {
        return E_POINTER;
    }
    if size > isize::MAX as usize {
        return E_OUTOFMEMORY;
    }
    // SAFETY: the caller's out-pointer takes the new blob's reference.
    unsafe { *out = blob(&vec![0; size]).into_raw() };
    HRESULT(0)
}

/// FXC's flags DXC has a switch for (`D3DCOMPILE_*` to DXC's argument).
const FLAG_SWITCHES: &[(u32, &str)] = &[
    (0x4, "-Od"),                        // SKIP_OPTIMIZATION
    (0x8, "-Zpr"),                       // PACK_MATRIX_ROW_MAJOR
    (0x10, "-Zpc"),                      // PACK_MATRIX_COLUMN_MAJOR
    (0x200, "-Gfa"),                     // AVOID_FLOW_CONTROL
    (0x400, "-Gfp"),                     // PREFER_FLOW_CONTROL
    (0x800, "-Ges"),                     // ENABLE_STRICTNESS
    (0x2000, "-Gis"),                    // IEEE_STRICTNESS
    (0x4_0000, "-WX"),                   // WARNINGS_ARE_ERRORS
    (0x8_0000, "-res-may-alias"),        // RESOURCES_MAY_ALIAS
    (0x20_0000, "-all-resources-bound"), // ALL_RESOURCES_BOUND
];

/// DXC's profile for FXC's `target`: shader model 6.0 for 4.x and 5.x,
/// 6.x as it is; `None` for what DXC cannot make (the 2.x/3.x models,
/// effects, 4.0 level 9 profiles).
fn dxc_target(target: &str) -> Option<String> {
    let (stage, model) = target.split_once('_')?;
    if !matches!(stage, "vs" | "ps" | "cs" | "gs" | "hs" | "ds" | "lib" | "ms" | "as") {
        return None;
    }
    match model {
        "4_0" | "4_1" | "5_0" | "5_1" => Some(format!("{stage}_6_0")),
        m if m.starts_with("6_") && !m.contains("level") => Some(target.to_owned()),
        _ => None,
    }
}

/// DXC's arguments for an FXC call (UTF-16, each NUL-terminated).
fn dxc_arguments(name: Option<&str>, entry: &str, target: &str, defines: &[(String, String)], flags: u32) -> Vec<Vec<u16>> {
    let mut args: Vec<String> = Vec::new();
    if let Some(name) = name.filter(|n| !n.is_empty()) {
        args.push(name.to_owned());
    }
    args.extend(["-E", entry, "-T", target, "-HV", "2018"].map(str::to_owned));
    // FXC's optimisation levels: 0 is bit 14 alone; DXC's own default is 3.
    if flags & 0xc000 == 0x4000 {
        args.push("-O0".to_owned());
    } else if flags & 0x4 == 0 {
        args.push("-O3".to_owned());
    }
    args.extend(FLAG_SWITCHES.iter().filter(|(bit, _)| flags & bit != 0).map(|(_, switch)| (*switch).to_owned()));
    for (define, value) in defines {
        args.push("-D".to_owned());
        args.push(if value.is_empty() { define.clone() } else { format!("{define}={value}") });
    }
    args.iter().map(|a| a.encode_utf16().chain([0]).collect()).collect()
}

fn narrow(p: PCSTR) -> Option<String> {
    // SAFETY: the caller's NUL-terminated string, or null.
    (!p.is_null()).then(|| unsafe { std::ffi::CStr::from_ptr(p.0.cast()) }.to_string_lossy().into_owned())
}

/// A blob of `text`, NUL-terminated as FXC's messages are.
fn message_blob(text: &str) -> ID3DBlob {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    blob(&bytes)
}

thread_local! {
    /// One compiler per thread: a DXC compiler is not to be shared between threads.
    static COMPILER: std::cell::RefCell<Option<IDxcCompiler3>> = const { std::cell::RefCell::new(None) };
}

fn compiler() -> Option<IDxcCompiler3> {
    COMPILER.with_borrow_mut(|slot| {
        if slot.is_none() {
            let mut raw = std::ptr::null_mut();
            if dxc_create_instance(&CLSID_DxcCompiler, &IDxcCompiler3::IID, &mut raw).is_ok() && !raw.is_null() {
                // SAFETY: the reference DxcCreateInstance returned.
                *slot = Some(unsafe { IDxcCompiler3::from_raw(raw) });
            }
        }
        slot.clone()
    })
}

/// FXC's `D3DCompile`, done by DXC (see the module's notes): the code and
/// DXC's warnings, or its messages.
fn compile_with_dxc(source: &[u8], name: Option<&str>, defines: &[(String, String)], entry: &str, target: &str, flags: u32) -> Result<(Vec<u8>, String), String> {
    let six = dxc_target(target).ok_or_else(|| format!("{target}: no DXC profile for it (DXC makes shader model 6)"))?;
    let compiler = compiler().ok_or("DXC is not available (SUNSET_DXC or SUNSET_LIB names libdxcompiler.so's folder)")?;
    let wide = dxc_arguments(name, entry, &six, defines, flags);
    let arguments: Vec<PCWSTR> = wide.iter().map(|w| PCWSTR(w.as_ptr())).collect();
    let buffer = DxcBuffer { Ptr: source.as_ptr().cast(), Size: source.len(), Encoding: 65001 }; // DXC_CP_UTF8
    // SAFETY: the buffer, the arguments and the strings they point at
    // outlive the calls; the blobs' bytes are read while they live.
    unsafe {
        let result: IDxcResult = compiler.Compile(&buffer, Some(&arguments), None).map_err(|e| format!("DXC: {e}"))?;
        let messages = result
            .GetErrorBuffer()
            .ok()
            .map(|b| String::from_utf8_lossy(bytes_of(b.GetBufferPointer(), b.GetBufferSize())).trim_end_matches('\0').to_owned())
            .unwrap_or_default();
        if result.GetStatus().map_err(|e| e.to_string())?.is_err() {
            return Err(if messages.is_empty() { "DXC refused the shader".to_owned() } else { messages });
        }
        let code = result.GetResult().map_err(|e| e.to_string())?;
        Ok((bytes_of(code.GetBufferPointer(), code.GetBufferSize()).to_vec(), messages))
    }
}

/// A blob's bytes (an empty blob may have no pointer at all).
///
/// # Safety
/// `pointer` holds `size` bytes, alive while the slice is used.
unsafe fn bytes_of<'a>(pointer: *mut c_void, size: usize) -> &'a [u8] {
    if pointer.is_null() || size == 0 {
        return &[];
    }
    // SAFETY: as the caller says.
    unsafe { std::slice::from_raw_parts(pointer.cast::<u8>(), size) }
}

#[unsafe(no_mangle)]
pub extern "system" fn D3DCompile(
    source: *const c_void,
    size: usize,
    name: PCSTR,
    defines: *const D3D_SHADER_MACRO,
    include: *mut c_void,
    entry: PCSTR,
    target: PCSTR,
    flags1: u32,
    _flags2: u32,
    code: *mut *mut c_void,
    errors: *mut *mut c_void,
) -> HRESULT {
    // SAFETY: the caller's out-pointers.
    unsafe {
        if !code.is_null() {
            *code = std::ptr::null_mut();
        }
        if !errors.is_null() {
            *errors = std::ptr::null_mut();
        }
    }
    let fail = |text: String| {
        if !errors.is_null() {
            // SAFETY: the caller's out-pointer takes the new blob's reference.
            unsafe { *errors = message_blob(&text).into_raw() };
        }
        E_FAIL
    };
    if code.is_null() {
        return E_INVALIDARG;
    }
    if source.is_null() {
        return fail("D3DCompile: no source".to_owned());
    }
    if !include.is_null() {
        tracing::warn!("D3DCompile: an include handler is not passed to DXC (#include will not resolve)");
    }
    let mut macros = Vec::new();
    let mut at = defines;
    // SAFETY: the caller's array of macros, ended by a null name.
    while let Some(m) = unsafe { at.as_ref() }.filter(|m| !m.Name.is_null()) {
        macros.push((narrow(m.Name).unwrap_or_default(), narrow(m.Definition).unwrap_or_default()));
        // SAFETY: the next entry of the same array.
        at = unsafe { at.add(1) };
    }
    // SAFETY: the caller's `size` bytes of source.
    let bytes = unsafe { std::slice::from_raw_parts(source.cast::<u8>(), size) };
    let (entry, target, name) = (narrow(entry).unwrap_or_else(|| "main".to_owned()), narrow(target).unwrap_or_default(), narrow(name));
    match compile_with_dxc(bytes, name.as_deref(), &macros, &entry, &target, flags1) {
        Ok((compiled, warnings)) => {
            tracing::debug!(name = name.as_deref().unwrap_or(""), %entry, %target, bytes = compiled.len(), "D3DCompile: compiled by DXC");
            // SAFETY: the caller's out-pointers take the new blobs' references.
            unsafe {
                *code = blob(&compiled).into_raw();
                if !errors.is_null() && !warnings.is_empty() {
                    *errors = message_blob(&warnings).into_raw();
                }
            }
            HRESULT(0)
        }
        Err(messages) => fail(messages),
    }
}

type CreateInstance = unsafe extern "system" fn(*const GUID, *const GUID, *mut *mut c_void) -> HRESULT;

fn open(env: &str, files: &[&str]) -> Option<CreateInstance> {
    let library = match crate::dl::find(env, files) {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!("{} could not be loaded: {e} ({env} names it or its folder)", files[0]);
            return None;
        }
    };
    // SAFETY: DXC's documented entry point.
    let create = unsafe { library.func::<CreateInstance>(c"DxcCreateInstance") };
    tracing::info!(library = %library.path.display(), found = create.is_some(), "DXC loaded");
    std::mem::forget::<Library>(library);
    create
}

fn dxcompiler() -> Option<CreateInstance> {
    static CREATE: OnceLock<Option<CreateInstance>> = OnceLock::new();
    *CREATE.get_or_init(|| open("SUNSET_DXC", &["libdxcompiler.so", "libdxcompiler.so.3.7"]))
}

fn dxil() -> Option<CreateInstance> {
    static CREATE: OnceLock<Option<CreateInstance>> = OnceLock::new();
    *CREATE.get_or_init(|| open("SUNSET_DXIL", &["libdxil.so"]))
}

/// `dxcompiler.dll!DxcCreateInstance`: native DXC, its `IDxcCompiler3`
/// taking Sunset's UTF-16 arguments.
pub extern "system" fn dxc_create_instance(clsid: *const GUID, riid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    let Some(create) = dxcompiler() else { return E_NOINTERFACE };
    if out.is_null() || clsid.is_null() || riid.is_null() {
        return E_POINTER;
    }
    // SAFETY: the caller's GUIDs.
    let (clsid_v, riid_v) = unsafe { (*clsid, *riid) };
    if clsid_v != CLSID_DxcCompiler || riid_v != IDxcCompiler3::IID {
        // SAFETY: DXC's entry point with the caller's arguments.
        return unsafe { create(clsid, riid, out) };
    }
    let mut raw = std::ptr::null_mut();
    // SAFETY: as above, into a pointer of ours.
    let hr = unsafe { create(clsid, riid, &mut raw) };
    if hr.is_err() {
        return hr;
    }
    // SAFETY: the reference DXC returned, as the interface asked for.
    let inner = unsafe { IDxcCompiler3::from_raw(raw) };
    let wrapped: IDxcCompiler3 = Compiler { inner }.into();
    // SAFETY: the caller's out-pointer takes our reference.
    unsafe { *out = wrapped.into_raw() };
    HRESULT(0)
}

/// `dxil.dll!DxcCreateInstance`: native DXC's validator, as it is.
pub extern "system" fn dxil_create_instance(clsid: *const GUID, riid: *const GUID, out: *mut *mut c_void) -> HRESULT {
    match dxil() {
        // SAFETY: the validator's entry point with the caller's arguments.
        Some(create) => unsafe { create(clsid, riid, out) },
        None => E_NOINTERFACE,
    }
}

/// UTF-16 `text` as a NUL-terminated `wchar_t` (UTF-32) string.
fn wchar(text: PCWSTR) -> Vec<u32> {
    if text.is_null() {
        return vec![0];
    }
    // Not `PCWSTR::as_wide`: windows-strings measures it with the C
    // library's `wcslen`, whose `wchar_t` is 32 bits here.
    let units = crate::window::wide(text.0);
    char::decode_utf16(units.iter().copied()).map(|c| c.map_or(0xfffd, u32::from)).chain([0]).collect()
}

#[implement(IDxcCompiler3)]
struct Compiler {
    inner: IDxcCompiler3,
}

impl IDxcCompiler3_Impl for Compiler_Impl {
    fn Compile(
        &self,
        source: *const DxcBuffer,
        arguments: *const PCWSTR,
        count: u32,
        include: Ref<IDxcIncludeHandler>,
        riid: *const GUID,
        result: *mut *mut c_void,
    ) -> windows_core::Result<()> {
        if !include.is_null() {
            tracing::warn!("a DXC include handler gets 32-bit wchar_t file names on Linux: unsupported");
        }
        let wide: Vec<Vec<u32>> = (0..count as usize)
            .map(|i| {
                // SAFETY: the caller's array of `count` arguments.
                wchar(unsafe { *arguments.add(i) })
            })
            .collect();
        let pointers: Vec<*const u32> = wide.iter().map(|w| w.as_ptr()).collect();
        // SAFETY: DXC's Compile through its vtable, with arguments in its
        // wchar_t; everything lives through the call.
        unsafe {
            (Interface::vtable(&self.inner).Compile)(
                self.inner.as_raw(),
                source,
                pointers.as_ptr().cast::<PCWSTR>(),
                count,
                include.as_ref().map_or(std::ptr::null_mut(), Interface::as_raw),
                riid,
                result,
            )
            .ok()
        }
    }

    fn Disassemble(&self, object: *const DxcBuffer, riid: *const GUID, result: *mut *mut c_void) -> windows_core::Result<()> {
        // SAFETY: DXC's Disassemble with the caller's arguments (no strings).
        unsafe { (Interface::vtable(&self.inner).Disassemble)(self.inner.as_raw(), object, riid, result).ok() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sunset's own DXC call (`sunset_gpu::hlsl::dxc_compile_for`): its
    /// arguments, through the wrapper, give DXIL code with its root signature.
    #[test]
    #[ignore = "needs libdxcompiler.so (SUNSET_DXC names it or its folder)"]
    fn dxc_compiles_a_helper_with_sunset_s_arguments() {
        use windows::Win32::Graphics::Direct3D::Dxc::{DXC_CP_UTF8, IDxcResult};
        use windows::core::w;
        const SOURCE: &str = "RWByteAddressBuffer b : register(u0);\n[RootSignature(\"UAV(u0)\")]\n[numthreads(1, 1, 1)]\nvoid main() { b.Store(0, b.Load(0) + 1); }\n";
        let mut raw = std::ptr::null_mut();
        assert_eq!(dxc_create_instance(&CLSID_DxcCompiler, &IDxcCompiler3::IID, &mut raw), HRESULT(0));
        // SAFETY: the compiler DxcCreateInstance returned; the buffer and the
        // arguments outlive the calls.
        unsafe {
            let compiler = IDxcCompiler3::from_raw(raw);
            let buffer = DxcBuffer { Ptr: SOURCE.as_ptr().cast(), Size: SOURCE.len(), Encoding: DXC_CP_UTF8.0 };
            let arguments = [w!("-T"), w!("cs_6_0"), w!("-E"), w!("main"), w!("-O3"), w!("-HV"), w!("2018")];
            let result: IDxcResult = compiler.Compile(&buffer, Some(&arguments), None).unwrap();
            let status = result.GetStatus().unwrap();
            if status.is_err() {
                let errors = result.GetErrorBuffer().unwrap();
                let text = std::slice::from_raw_parts(errors.GetBufferPointer().cast::<u8>(), errors.GetBufferSize());
                panic!("DXC: {}", String::from_utf8_lossy(text));
            }
            let blob = result.GetResult().unwrap();
            let code = std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
            assert_eq!(&code[..4], b"DXBC", "a shader container");
            assert!(code.windows(4).any(|w| w == b"DXIL") && code.windows(4).any(|w| w == b"RTS0"), "DXIL with its root signature");
            println!("DXC made {} bytes of DXIL", code.len());
        }
    }

    #[test]
    fn utf16_arguments_become_wchar_t() {
        let arg: Vec<u16> = "-T cs_6_0 é𝄞".encode_utf16().chain([0]).collect();
        let w = wchar(PCWSTR(arg.as_ptr()));
        let expected: Vec<u32> = "-T cs_6_0 é𝄞".chars().map(u32::from).chain([0]).collect();
        assert_eq!(w, expected);
    }

    /// Without source (or without DXC) `D3DCompile` fails with a message in
    /// its error blob; blobs hold what is put in.
    #[test]
    fn d3dcompile_says_why_it_fails_and_blobs_hold_bytes() {
        let mut code = std::ptr::null_mut();
        let mut errors = std::ptr::null_mut();
        let hr = D3DCompile(std::ptr::null(), 0, PCSTR(c"probe".as_ptr().cast()), std::ptr::null(), std::ptr::null_mut(), PCSTR::null(), PCSTR::null(), 0, 0, &mut code, &mut errors);
        assert_eq!(hr, E_FAIL);
        assert!(code.is_null());
        // SAFETY: the blob D3DCompile returned.
        let errors = unsafe { ID3DBlob::from_raw(errors) };
        // SAFETY: the blob's own bytes.
        let text = unsafe { std::slice::from_raw_parts(errors.GetBufferPointer().cast::<u8>(), errors.GetBufferSize()) };
        assert_eq!(text.last(), Some(&0), "NUL-terminated, as FXC's");
        let mut raw = std::ptr::null_mut();
        assert_eq!(D3DCreateBlob(16, &mut raw), HRESULT(0));
        // SAFETY: as above.
        let made = unsafe { ID3DBlob::from_raw(raw) };
        // SAFETY: a plain query.
        assert_eq!(unsafe { made.GetBufferSize() }, 16);
    }

    #[test]
    fn fxc_profiles_become_shader_model_6_and_flags_dxc_switches() {
        assert_eq!(dxc_target("cs_5_1").as_deref(), Some("cs_6_0"));
        assert_eq!(dxc_target("ps_4_0").as_deref(), Some("ps_6_0"));
        assert_eq!(dxc_target("vs_6_6").as_deref(), Some("vs_6_6"));
        assert_eq!(dxc_target("ps_4_0_level_9_3"), None);
        assert_eq!(dxc_target("fx_5_0"), None);
        let args: Vec<String> = dxc_arguments(Some("probe"), "main", "cs_6_0", &[("N".into(), "4".into()), ("FAST".into(), String::new())], 0x8 | 0x4000)
            .iter()
            .map(|w| String::from_utf16_lossy(&w[..w.len() - 1]))
            .collect();
        assert_eq!(args, ["probe", "-E", "main", "-T", "cs_6_0", "-HV", "2018", "-O0", "-Zpr", "-D", "N=4", "-D", "FAST"]);
    }

    /// FXC's call as `sunset_gpu::upscale_fallback` makes it (`cs_5_1`, no
    /// flags): DXIL in a container, with the root signature the source declares.
    #[test]
    #[ignore = "needs libdxcompiler.so (SUNSET_DXC or SUNSET_LIB)"]
    fn d3dcompile_compiles_a_cs_5_1_helper_with_dxc() {
        const SOURCE: &str = "#define RS \"UAV(u0)\"\nRWByteAddressBuffer b : register(u0);\n[RootSignature(RS)]\n[numthreads(1, 1, 1)]\nvoid main() { b.Store(8, b.Load(0) + b.Load(4)); }\n";
        let (mut code, mut errors) = (std::ptr::null_mut(), std::ptr::null_mut());
        let hr = D3DCompile(SOURCE.as_ptr().cast(), SOURCE.len(), PCSTR(c"inplace".as_ptr().cast()), std::ptr::null(), std::ptr::null_mut(), PCSTR(c"main".as_ptr().cast()), PCSTR(c"cs_5_1".as_ptr().cast()), 0, 0, &mut code, &mut errors);
        if !errors.is_null() {
            // SAFETY: the blob D3DCompile returned.
            let errors = unsafe { ID3DBlob::from_raw(errors) };
            // SAFETY: its bytes.
            println!("messages: {}", String::from_utf8_lossy(unsafe { std::slice::from_raw_parts(errors.GetBufferPointer().cast::<u8>(), errors.GetBufferSize()) }));
        }
        assert_eq!(hr, HRESULT(0));
        // SAFETY: the blob D3DCompile returned, and its bytes.
        let code = unsafe { ID3DBlob::from_raw(code) };
        let bytes = unsafe { std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize()) };
        assert_eq!(&bytes[..4], b"DXBC");
        assert!(bytes.windows(4).any(|w| w == b"DXIL") && bytes.windows(4).any(|w| w == b"RTS0"));
        let bad = "void main() { this is not hlsl }";
        let (mut code, mut errors) = (std::ptr::null_mut(), std::ptr::null_mut());
        let hr = D3DCompile(bad.as_ptr().cast(), bad.len(), PCSTR::null(), std::ptr::null(), std::ptr::null_mut(), PCSTR(c"main".as_ptr().cast()), PCSTR(c"cs_5_0".as_ptr().cast()), 0, 0, &mut code, &mut errors);
        assert_eq!(hr, E_FAIL);
        assert!(code.is_null() && !errors.is_null());
        // SAFETY: the error blob.
        drop(unsafe { ID3DBlob::from_raw(errors) });
    }

    /// vkd3d-proton takes `D3DCompile`'s DXIL: the root signature out of the
    /// code, a compute pipeline, a dispatch whose result is read back (40 + 2).
    #[test]
    #[ignore = "needs a GPU, vkd3d-proton and libdxcompiler.so (SUNSET_LIB); run it under the card lock"]
    fn d3dcompile_code_runs_on_vkd3d_proton() {
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
        use windows::Win32::Graphics::Direct3D12::*;
        use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
        const SOURCE: &str = "#define RS \"UAV(u0)\"\nRWByteAddressBuffer b : register(u0);\n[RootSignature(RS)]\n[numthreads(1, 1, 1)]\nvoid main() { b.Store(8, b.Load(0) + b.Load(4)); }\n";
        let mut code = std::ptr::null_mut();
        assert_eq!(D3DCompile(SOURCE.as_ptr().cast(), SOURCE.len(), PCSTR(c"inplace".as_ptr().cast()), std::ptr::null(), std::ptr::null_mut(), PCSTR(c"main".as_ptr().cast()), PCSTR(c"cs_5_1".as_ptr().cast()), 0, 0, &mut code, std::ptr::null_mut()), HRESULT(0));
        // SAFETY: the blob D3DCompile returned; D3D12 objects made and used
        // as the API says, each buffer waited for before it is read.
        unsafe {
            let code = ID3DBlob::from_raw(code);
            let bytes = std::slice::from_raw_parts(code.GetBufferPointer().cast::<u8>(), code.GetBufferSize());
            let mut device: Option<ID3D12Device> = None;
            crate::d3d12::D3D12CreateDevice(std::ptr::null_mut(), D3D_FEATURE_LEVEL_12_0, &ID3D12Device::IID, (&raw mut device).cast()).ok().unwrap();
            let device = device.unwrap();
            let root: ID3D12RootSignature = device.CreateRootSignature(0, bytes).expect("the root signature in the code");
            let pso: ID3D12PipelineState = device
                .CreateComputePipelineState(&D3D12_COMPUTE_PIPELINE_STATE_DESC {
                    pRootSignature: std::mem::transmute_copy(&root),
                    CS: D3D12_SHADER_BYTECODE { pShaderBytecode: bytes.as_ptr().cast(), BytecodeLength: bytes.len() },
                    ..Default::default()
                })
                .expect("a compute pipeline from DXIL");
            let buffer = |kind: D3D12_HEAP_TYPE, flags: D3D12_RESOURCE_FLAGS, state: D3D12_RESOURCE_STATES| {
                let mut made: Option<ID3D12Resource> = None;
                device
                    .CreateCommittedResource(
                        &D3D12_HEAP_PROPERTIES { Type: kind, ..Default::default() },
                        D3D12_HEAP_FLAG_NONE,
                        &D3D12_RESOURCE_DESC {
                            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
                            Width: 256,
                            Height: 1,
                            DepthOrArraySize: 1,
                            MipLevels: 1,
                            Format: DXGI_FORMAT_UNKNOWN,
                            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
                            Flags: flags,
                            ..Default::default()
                        },
                        state,
                        None,
                        &mut made,
                    )
                    .unwrap();
                made.unwrap()
            };
            let upload = buffer(D3D12_HEAP_TYPE_UPLOAD, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_GENERIC_READ);
            let work = buffer(D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_DEST);
            let readback = buffer(D3D12_HEAP_TYPE_READBACK, D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATE_COPY_DEST);
            let mut mapped = std::ptr::null_mut();
            upload.Map(0, None, Some(&mut mapped)).unwrap();
            mapped.cast::<[u32; 3]>().write([40, 2, 0]);
            upload.Unmap(0, None);
            let queue: ID3D12CommandQueue = device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC { Type: D3D12_COMMAND_LIST_TYPE_DIRECT, ..Default::default() }).unwrap();
            let allocator: ID3D12CommandAllocator = device.CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT).unwrap();
            let list: ID3D12GraphicsCommandList = device.CreateCommandList(0, D3D12_COMMAND_LIST_TYPE_DIRECT, &allocator, &pso).unwrap();
            let transition = |resource: &ID3D12Resource, before, after| D3D12_RESOURCE_BARRIER {
                Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
                Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
                Anonymous: D3D12_RESOURCE_BARRIER_0 {
                    Transition: std::mem::ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                        pResource: std::mem::transmute_copy(resource),
                        Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                        StateBefore: before,
                        StateAfter: after,
                    }),
                },
            };
            list.CopyBufferRegion(&work, 0, &upload, 0, 256);
            list.ResourceBarrier(&[transition(&work, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_UNORDERED_ACCESS)]);
            list.SetComputeRootSignature(&root);
            list.SetComputeRootUnorderedAccessView(0, work.GetGPUVirtualAddress());
            list.Dispatch(1, 1, 1);
            list.ResourceBarrier(&[transition(&work, D3D12_RESOURCE_STATE_UNORDERED_ACCESS, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            list.CopyBufferRegion(&readback, 0, &work, 0, 256);
            list.Close().unwrap();
            queue.ExecuteCommandLists(&[Some(list.cast().unwrap())]);
            let fence: ID3D12Fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE).unwrap();
            queue.Signal(&fence, 1).unwrap();
            fence.SetEventOnCompletion(1, HANDLE::default()).unwrap();
            let mut data = std::ptr::null_mut();
            readback.Map(0, None, Some(&mut data)).unwrap();
            let words = data.cast::<[u32; 3]>().read();
            readback.Unmap(0, None);
            println!("D3DCompile's DXIL ran on vkd3d-proton: {words:?}");
            assert_eq!(words, [40, 2, 42]);
        }
    }
}
