//! The module system: `LoadLibrary*`, `GetModuleHandle*`, `GetProcAddress`,
//! `FreeLibrary`, `GetModuleFileName*`, for Sunset and for the title.
//!
//! Three kinds of module answer to a name:
//! - **PE images** (the title's executable, its DLLs): Sunset maps the
//!   prepared copy with `LoadLibraryExW(path)`, as on Windows, and this module
//!   maps it as the Windows loader would: at its preferred base or
//!   relocated, sections with their protections, its `.pdata` registered for
//!   the unwinder, its static TLS given an index (the first image gets 0,
//!   which an executable assumes, so `sunset-loader::tls` has nothing to
//!   rewrite in the usual order: executable first). The `HMODULE` is the base.
//!   Nothing of the image runs here: prepared images have no entry point
//!   and no imports (`sunset-loader::prepare`). Memory comes from the memory
//!   lot (`crate::mem`), so its `VirtualQuery`/`VirtualProtect` know images.
//! - **System DLLs** (kernel32, ntdll, `api-ms-win-*`, ucrtbase…) and **host
//!   libraries** Sunset loads for itself (d3d12, dxgi, dxcompiler…): pseudo
//!   modules, each a page with a minimal PE header (code that walks a
//!   module's headers finds a valid, empty one). Sunset's own
//!   `GetProcAddress` answers SysV entry points there
//!   (`sunset_linux_core::exports::host`), as Sunset calls what it looks up; the
//!   title's (`GetProcAddress` in [`exports`], win64) answers the title's
//!   (`sunset_linux_core::exports::guest`). Sunset binds the title's imports with
//!   guest entries too (`sunset-loader`'s resolver). `dlsym` is not used: the
//!   binary's own symbols are not in its dynamic table.
//! - **Native libraries** standing for a host DLL (`vulkan-1.dll`:
//!   `libvulkan.so.1`): `dlsym` in the library.
//!
//! Any other name fails with `ERROR_MOD_NOT_FOUND`. Names compare without
//! case, and get `.dll` when they have no extension, as on Windows.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, RwLock};

use crate::pe::{self, Export, Mapped};
use crate::seh::unwind;
use crate::teb::{self, set_last_error};
use crate::{CORE, Export as GuestExport, mem, win64};

const ERROR_MOD_NOT_FOUND: u32 = 126;
const ERROR_PROC_NOT_FOUND: u32 = 127;
const ERROR_BAD_EXE_FORMAT: u32 = 193;
const ERROR_INVALID_ADDRESS: u32 = 487;
const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 4;

/// A PE image we mapped.
struct Image {
    base: usize,
    len: usize,
    path: PathBuf,
    /// Lowercase file name.
    name: String,
    refs: u32,
    tls_index: Option<u32>,
    exports: (u32, u32),
}

static IMAGES: RwLock<Vec<Image>> = RwLock::new(Vec::new());

/// A pseudo module: a system DLL (guest exports), a host library (host
/// exports), or a native library standing for a host DLL (`dlsym` in it).
struct Pseudo {
    name: String,
    page: usize,
    host: bool,
    /// The `dlopen` handle of a native library, 0 for the others.
    native: usize,
}

/// Host DLLs that are native libraries on Linux: Sunset looks their
/// functions up itself (`rig.rs` asks Vulkan for the card). Searched in
/// `SUNSET_LIB` first, as `sunset-linux-gfx` loads them, so both get the same
/// library (one Vulkan loader per process).
const NATIVE: &[(&str, &str)] = &[("vulkan-1.dll", "libvulkan.so.1")];

fn open_native(file: &str) -> usize {
    let mut paths: Vec<std::path::PathBuf> = Vec::new();
    if let Some(dir) = std::env::var_os("SUNSET_LIB").filter(|v| !v.is_empty()) {
        paths.push(Path::new(&dir).join(file));
    }
    paths.push(PathBuf::from(file));
    for path in paths {
        let Ok(c) = std::ffi::CString::new(path.to_string_lossy().as_bytes()) else { continue };
        // SAFETY: a NUL-terminated library path; the library stays loaded.
        let handle = unsafe { libc::dlopen(c.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if !handle.is_null() {
            return handle as usize;
        }
    }
    0
}

static PSEUDO: Mutex<Vec<Pseudo>> = Mutex::new(Vec::new());

fn images() -> std::sync::RwLockReadGuard<'static, Vec<Image>> {
    IMAGES.read().unwrap_or_else(|e| e.into_inner())
}

fn images_mut() -> std::sync::RwLockWriteGuard<'static, Vec<Image>> {
    IMAGES.write().unwrap_or_else(|e| e.into_inner())
}

/// Whether `address` lies in a PE image we mapped (title code).
pub fn in_title_image(address: usize) -> bool {
    images().iter().any(|i| (i.base..i.base + i.len).contains(&address))
}

/// The mapped images, as (base, size, path), in load order.
pub fn mapped_images() -> Vec<(usize, usize, PathBuf)> {
    images().iter().map(|i| (i.base, i.len, i.path.clone())).collect()
}

/// System DLLs Windows always has, pseudo modules even before any crate
/// lists an export of them.
const SYSTEM: &[&str] = &[
    "kernel32.dll",
    "kernelbase.dll",
    "ntdll.dll",
    "ucrtbase.dll",
    "msvcrt.dll",
    "api-ms-win-*",
    "ext-ms-win-*",
    "vcruntime140*",
    "msvcp140*",
    "msvcp_win.dll",
    "ws2_32.dll",
    "winmm.dll",
];

fn matches(pattern: &str, name: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => name.starts_with(prefix),
        None => name == pattern,
    }
}

/// `name` as Windows looks it up: lowercase, `.dll` added without an extension.
fn normalize(name: &str) -> String {
    let mut n = name.trim().to_ascii_lowercase();
    if !n.rsplit_once(['\\', '/']).map_or(n.as_str(), |(_, f)| f).contains('.') {
        n.push_str(".dll");
    }
    n.trim_end_matches('.').to_owned()
}

fn file_name(path: &str) -> String {
    normalize(path.rsplit_once(['\\', '/']).map_or(path, |(_, f)| f))
}

/// A page with a minimal valid PE header, as a pseudo module's handle.
fn pseudo_page() -> usize {
    let page = crate::sys::map(crate::sys::PAGE);
    if page.is_null() {
        return 0;
    }
    // SAFETY: a fresh zeroed page of ours.
    unsafe {
        let put16 = |at: usize, v: u16| (page.add(at) as *mut u16).write_unaligned(v);
        let put32 = |at: usize, v: u32| (page.add(at) as *mut u32).write_unaligned(v);
        let put64 = |at: usize, v: u64| (page.add(at) as *mut u64).write_unaligned(v);
        put16(0, 0x5A4D);
        put32(0x3C, 0x40);
        put32(0x40, 0x4550);
        put16(0x44, 0x8664);
        put16(0x54, 0xF0);
        put16(0x56, 0x2022);
        put16(0x58, 0x20B);
        put64(0x58 + 24, page as u64);
        put32(0x58 + 32, 0x1000);
        put32(0x58 + 36, 0x200);
        put32(0x58 + 56, 0x1000);
        put32(0x58 + 60, 0x200);
        put32(0x58 + 108, 16);
    }
    page as usize
}

/// The pseudo module of a system DLL or host library, made on first use;
/// `None` for a name nobody answers.
fn pseudo(name: &str) -> Option<usize> {
    {
        let all = PSEUDO.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(p) = all.iter().find(|p| p.name == name) {
            return Some(p.page);
        }
    }
    let native = match NATIVE.iter().find(|(dll, _)| *dll == name) {
        Some((_, file)) => match open_native(file) {
            0 => return None,
            handle => handle,
        },
        None => 0,
    };
    let host = sunset_linux_core::exports::serves_host(name);
    if native == 0 && !host && !sunset_linux_core::exports::serves_guest(name) && !SYSTEM.iter().any(|p| matches(p, name)) {
        return None;
    }
    let mut all = PSEUDO.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(p) = all.iter().find(|p| p.name == name) {
        return Some(p.page);
    }
    let page = pseudo_page();
    if page == 0 {
        return None;
    }
    all.push(Pseudo { name: name.to_owned(), page, host, native });
    Some(page)
}

/// The pseudo module at `handle`: (name, host exports, native handle).
fn pseudo_at(handle: usize) -> Option<(String, bool, usize)> {
    let all = PSEUDO.lock().unwrap_or_else(|e| e.into_inner());
    all.iter()
        .find(|p| (p.page..p.page + crate::sys::PAGE).contains(&handle))
        .map(|p| (p.name.clone(), p.host, p.native))
}

/// An address inside ntdll's pseudo module: the start address reported for
/// threads we did not start (a system thread's, on Windows).
pub fn system_start_address() -> usize {
    pseudo("ntdll.dll").map_or(0, |p| p + 0x800)
}

/// Maps the PE image at `path` (Linux path), or takes one more reference to
/// it if it is mapped already.
///
/// `run`: the caller means to call into the module (no load-as-data flag). An image
/// whose import table names a DLL is then refused: it is a Windows library as its
/// maker built it, for a Windows loader to bind, and nothing here binds or initialises
/// it. The images that run here are sunset-loader's prepared copies, whose table is
/// empty (it binds them itself). So the libraries Sunset loads for itself where they are on
/// disk (FidelityFX's loader from `SUNSET_FSR_PATH`, `SDL3.dll`, the MFG unlocker, PIX,
/// an NGX core) fail to load, as on a PC that has none, and are not called as host code.
fn map_file(path: &Path, run: bool) -> Result<usize, u32> {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    {
        let mut all = images_mut();
        if let Some(i) = all.iter_mut().find(|i| i.path == canonical) {
            i.refs += 1;
            return Ok(i.base);
        }
    }
    let bytes = std::fs::read(&canonical).map_err(|_| ERROR_MOD_NOT_FOUND)?;
    let h = pe::parse(&bytes).map_err(|why| {
        tracing::warn!(path = %canonical.display(), why, "not a PE image we can map");
        ERROR_BAD_EXE_FORMAT
    })?;
    if run && pe::imports_any(&bytes, &h) {
        tracing::warn!(
            path = %canonical.display(),
            "a Windows library with an import table, asked for as code: not loaded (no Windows loader here; the layer goes on as without it)"
        );
        return Err(ERROR_BAD_EXE_FORMAT);
    }
    let len = (h.size_of_image as usize).next_multiple_of(crate::sys::PAGE);
    let relocatable = h.dirs[pe::DIR_BASERELOC].0 != 0;
    // The C++ runtime the title ships (msvcp140, vcruntime140…) is a system DLL on
    // Windows, mapped high, far from the title's own DLLs; its copies share their
    // default base (0x180000000) with XboxBvhBuilder, which keeps it that way.
    // Sunset maps prepared copies (`sunset-image-<hash>.dll`): the export
    // directory says which DLL it is, and that name is the module's.
    let exported = pe::export_name(&bytes, &h).map(|n| normalize(&n));
    let system_like = {
        let n = exported.clone().unwrap_or_else(|| file_name(&canonical.to_string_lossy())).to_ascii_lowercase();
        ["msvcp140", "vcruntime140", "concrt140", "vccorlib140", "vcomp140"].iter().any(|p| n.starts_with(p))
    };
    let base = if system_like && relocatable {
        mem::alloc_high(len, mem::PAGE_READWRITE)
    } else {
        mem::alloc(Some(h.image_base as usize), len, mem::PAGE_READWRITE)
            .or_else(|| relocatable.then(|| mem::alloc(None, len, mem::PAGE_READWRITE)).flatten())
    }
    .ok_or(ERROR_INVALID_ADDRESS)?;
    let image = Mapped { base, len };
    let filled = copy_sections(&image, &h, &bytes).and_then(|()| image.relocate(h.dirs[pe::DIR_BASERELOC], base.wrapping_sub(h.image_base as usize)));
    if let Err(why) = filled {
        tracing::warn!(path = %canonical.display(), why, "image not mapped");
        // SAFETY: our fresh mapping, not exposed to anything yet.
        unsafe { mem::release(base, len) };
        return Err(ERROR_BAD_EXE_FORMAT);
    }
    // Static TLS: an index for the image, written where it reads `_tls_index`.
    let tls_index = image.tls(h.dirs[pe::DIR_TLS]).and_then(|(start, end, zero_fill, index_at)| {
        let index = teb::register_tls(teb::Template { start, end, zero_fill })?;
        if (base..base + len).contains(&index_at) {
            // SAFETY: the image's `_tls_index`, still writable.
            unsafe { (index_at as *mut u32).write_unaligned(index) };
        }
        Some(index)
    });
    unwind::add_image(base, len, Some(h.dirs[pe::DIR_EXCEPTION]));
    protect(&image, &h);
    mem::mark_image(base);
    if h.entry != 0 && h.dirs[1].0 != 0 {
        tracing::debug!(path = %canonical.display(), "image has imports and an entry point: neither is run here");
    }
    tracing::info!(base = format_args!("{base:#x}"), preferred = format_args!("{:#x}", h.image_base), path = %canonical.display(), "PE image mapped");
    let name = match &exported {
        Some(n) if canonical.file_name().is_some_and(|f| f.to_string_lossy().starts_with("sunset-image-")) => n.to_ascii_lowercase(),
        _ => file_name(&canonical.to_string_lossy()),
    };
    images_mut().push(Image { base, len, path: canonical, name, refs: 1, tls_index, exports: h.dirs[pe::DIR_EXPORT] });
    Ok(base)
}

fn copy_sections(image: &Mapped, h: &pe::Headers, bytes: &[u8]) -> Result<(), &'static str> {
    let copy = |rva: usize, from: usize, len: usize| -> Result<(), &'static str> {
        let src = bytes.get(from..from.checked_add(len).ok_or("section overflows")?).ok_or("section data past the file")?;
        if rva.checked_add(len).is_none_or(|end| end > image.len) {
            return Err("section past the image");
        }
        // SAFETY: inside our own writable mapping (checked above).
        unsafe { std::ptr::copy_nonoverlapping(src.as_ptr(), (image.base + rva) as *mut u8, len) };
        Ok(())
    };
    copy(0, 0, (h.size_of_headers as usize).min(bytes.len()))?;
    for s in &h.sections {
        let len = if s.virtual_size == 0 { s.file_size } else { s.file_size.min(s.virtual_size) };
        if len > 0 {
            copy(s.rva as usize, s.file_offset as usize, len as usize)?;
        }
    }
    Ok(())
}

/// Each page's protection from the sections on it (the union where two
/// share a page); the headers read-only.
fn protect(image: &Mapped, h: &pe::Headers) {
    let page = crate::sys::PAGE;
    let mut pages = vec![pe::SCN_MEM_READ; image.len / page];
    let mut touched = vec![false; pages.len()];
    for s in &h.sections {
        let start = s.rva as usize / page;
        let end = (s.rva as usize + s.virtual_size.max(s.file_size) as usize).div_ceil(page).min(pages.len());
        let flags = s.characteristics & (pe::SCN_MEM_EXECUTE | pe::SCN_MEM_READ | pe::SCN_MEM_WRITE);
        for i in start..end {
            pages[i] = if touched[i] { pages[i] | flags } else { flags };
            touched[i] = true;
        }
    }
    let protection = |f: u32| match (f & pe::SCN_MEM_WRITE != 0, f & pe::SCN_MEM_EXECUTE != 0) {
        (true, true) => mem::PAGE_EXECUTE_READWRITE,
        (true, false) => mem::PAGE_READWRITE,
        (false, true) => mem::PAGE_EXECUTE_READ,
        (false, false) => mem::PAGE_READONLY,
    };
    let mut i = 0;
    while i < pages.len() {
        let mut j = i + 1;
        while j < pages.len() && protection(pages[j]) == protection(pages[i]) {
            j += 1;
        }
        mem::protect(image.base + i * page, (j - i) * page, protection(pages[i]));
        i = j;
    }
}

/// A Windows path as this host sees it (`\` to `/`).
fn host_path(name: &str) -> PathBuf {
    PathBuf::from(name.replace('\\', "/"))
}

/// `DONT_RESOLVE_DLL_REFERENCES`, `LOAD_LIBRARY_AS_DATAFILE`, `LOAD_LIBRARY_AS_IMAGE_RESOURCE`,
/// `LOAD_LIBRARY_AS_DATAFILE_EXCLUSIVE`: a load that runs no code of the module.
const LOAD_AS_DATA: u32 = 0x1 | 0x2 | 0x20 | 0x40;

/// `LoadLibraryExW` and friends, for one name and the call's flags.
fn load(name: &str, flags: u32) -> usize {
    crate::init();
    let has_path = name.contains(['/', '\\']);
    if has_path {
        let path = host_path(name);
        if path.is_file() {
            return match map_file(&path, flags & LOAD_AS_DATA == 0) {
                Ok(base) => base,
                Err(code) => {
                    set_last_error(code);
                    0
                }
            };
        }
    }
    let file = file_name(name);
    {
        let mut all = images_mut();
        if !has_path && let Some(i) = all.iter_mut().find(|i| i.name == file) {
            i.refs += 1;
            return i.base;
        }
    }
    match pseudo(&file) {
        Some(handle) => handle,
        None => {
            set_last_error(ERROR_MOD_NOT_FOUND);
            0
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn LoadLibraryExW(name: *const u16, _file: *mut libc::c_void, flags: u32) -> *mut libc::c_void {
    match crate::wide(name) {
        Some(n) => load(&n, flags) as *mut libc::c_void,
        None => {
            set_last_error(sunset_linux_core::error::INVALID_PARAMETER);
            std::ptr::null_mut()
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn LoadLibraryExA(name: *const u8, _file: *mut libc::c_void, flags: u32) -> *mut libc::c_void {
    match crate::narrow(name) {
        Some(n) => load(&n, flags) as *mut libc::c_void,
        None => {
            set_last_error(sunset_linux_core::error::INVALID_PARAMETER);
            std::ptr::null_mut()
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn LoadLibraryW(name: *const u16) -> *mut libc::c_void {
    LoadLibraryExW(name, std::ptr::null_mut(), 0)
}

#[unsafe(no_mangle)]
pub extern "system" fn LoadLibraryA(name: *const u8) -> *mut libc::c_void {
    LoadLibraryExA(name, std::ptr::null_mut(), 0)
}

/// The executable's own base and path (what `GetModuleHandle(NULL)` and
/// `GetModuleFileName(NULL)` answer to Sunset).
fn executable() -> (usize, String) {
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    // SAFETY: an address in this binary; a valid out structure.
    unsafe { libc::dladdr(executable as *const libc::c_void, &mut info) };
    let path = std::fs::read_link("/proc/self/exe").map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    (info.dli_fbase as usize, path)
}

/// The module (by base) holding `address`: an image, a pseudo module, or a
/// shared object of the process (`dladdr`).
fn module_at(address: usize) -> Option<usize> {
    if let Some(i) = images().iter().find(|i| (i.base..i.base + i.len).contains(&address)) {
        return Some(i.base);
    }
    if pseudo_at(address).is_some() {
        let all = PSEUDO.lock().unwrap_or_else(|e| e.into_inner());
        return all.iter().find(|p| (p.page..p.page + crate::sys::PAGE).contains(&address)).map(|p| p.page);
    }
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    // SAFETY: any address; dladdr only reads the loader's tables.
    let found = unsafe { libc::dladdr(address as *const libc::c_void, &mut info) } != 0;
    (found && !info.dli_fbase.is_null()).then_some(info.dli_fbase as usize)
}

/// A loaded module by name, without loading anything: images, then pseudo
/// modules (system DLLs are always loaded, host libraries once asked for).
fn handle_by_name(name: &str) -> usize {
    let file = file_name(name);
    if let Some(i) = images().iter().find(|i| i.name == file) {
        return i.base;
    }
    if let Some(p) = PSEUDO.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|p| p.name == file) {
        return p.page;
    }
    if SYSTEM.iter().any(|p| matches(p, &file))
        || sunset_linux_core::exports::serves_guest(&file)
        || sunset_linux_core::exports::serves_host(&file)
    {
        return pseudo(&file).unwrap_or(0);
    }
    set_last_error(ERROR_MOD_NOT_FOUND);
    0
}

#[unsafe(no_mangle)]
pub extern "system" fn GetModuleHandleW(name: *const u16) -> *mut libc::c_void {
    match crate::wide(name) {
        None => executable().0 as *mut libc::c_void,
        Some(n) => handle_by_name(&n) as *mut libc::c_void,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn GetModuleHandleA(name: *const u8) -> *mut libc::c_void {
    match crate::narrow(name) {
        None => executable().0 as *mut libc::c_void,
        Some(n) => handle_by_name(&n) as *mut libc::c_void,
    }
}

fn handle_ex(flags: u32, name: Option<String>, address: usize, out: *mut *mut libc::c_void) -> i32 {
    let handle = if flags & GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS != 0 {
        module_at(address).unwrap_or(0)
    } else {
        match name {
            None => executable().0,
            Some(n) => handle_by_name(&n),
        }
    };
    if !out.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { out.write(handle as *mut libc::c_void) };
    }
    if handle == 0 {
        set_last_error(ERROR_MOD_NOT_FOUND);
    }
    i32::from(handle != 0)
}

#[unsafe(no_mangle)]
pub extern "system" fn GetModuleHandleExW(flags: u32, name: *const u16, out: *mut *mut libc::c_void) -> i32 {
    let by_address = flags & GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS != 0;
    handle_ex(flags, if by_address { None } else { crate::wide(name) }, name as usize, out)
}

#[unsafe(no_mangle)]
pub extern "system" fn GetModuleHandleExA(flags: u32, name: *const u8, out: *mut *mut libc::c_void) -> i32 {
    let by_address = flags & GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS != 0;
    handle_ex(flags, if by_address { None } else { crate::narrow(name) }, name as usize, out)
}

/// Whose entry points a pseudo module answers with.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    /// Sunset's own lookups: SysV.
    Host,
    /// The title's: win64.
    Guest,
}

/// What `name` (a pointer, or an ordinal below 0x10000) names in `module`.
fn proc_address(module: usize, name: *const u8, depth: u32, side: Side) -> usize {
    let (by_name, ordinal) = if (name as usize) < 0x1_0000 {
        (None, name as usize as u16)
    } else {
        // SAFETY: not an ordinal: a NUL-terminated name.
        (Some(unsafe { std::ffi::CStr::from_ptr(name.cast()) }.to_bytes().to_vec()), 0)
    };
    let image = images().iter().find(|i| i.base == module).map(|i| (Mapped { base: i.base, len: i.len }, i.exports));
    if let Some((mapped, dir)) = image {
        return match mapped.export(dir, by_name.as_deref(), ordinal) {
            Some(Export::Address(a)) => a,
            Some(Export::Forward(to)) if depth < 8 => forward(&to, depth, side),
            _ => 0,
        };
    }
    let Some((dll, _, native)) = pseudo_at(module).filter(|_| module & (crate::sys::PAGE - 1) == 0) else { return 0 };
    let text = match &by_name {
        Some(n) => String::from_utf8_lossy(n).into_owned(),
        None => format!("#{ordinal}"),
    };
    if native != 0 {
        let Ok(c) = std::ffi::CString::new(text) else { return 0 };
        // SAFETY: a library we opened, and a NUL-terminated name.
        return unsafe { libc::dlsym(native as *mut libc::c_void, c.as_ptr()) } as usize;
    }
    let found = match side {
        Side::Host => sunset_linux_core::exports::host(&dll, &text),
        Side::Guest => sunset_linux_core::exports::guest(&dll, &text),
    };
    found.unwrap_or(0)
}

/// `DLL.Name` or `DLL.#ordinal`.
fn forward(to: &str, depth: u32, side: Side) -> usize {
    let Some((dll, what)) = to.rsplit_once('.') else { return 0 };
    let module = load(dll, 0);
    if module == 0 {
        return 0;
    }
    match what.strip_prefix('#').map(str::parse::<u16>) {
        Some(Ok(ordinal)) => proc_address(module, ordinal as usize as *const u8, depth + 1, side),
        _ => match std::ffi::CString::new(what) {
            Ok(n) => proc_address(module, n.as_ptr().cast(), depth + 1, side),
            Err(_) => 0,
        },
    }
}

/// Sunset's: an image's export (title code), or a pseudo module's SysV entry
/// point (`sunset_linux_core::exports::host`), as Sunset calls what it looks up.
#[unsafe(no_mangle)]
pub extern "system" fn GetProcAddress(module: *mut libc::c_void, name: *const u8) -> usize {
    let found = proc_address(module as usize, name, 0, Side::Host);
    if found == 0 {
        set_last_error(ERROR_PROC_NOT_FOUND);
    }
    found
}

/// The title's: a pseudo module answers its win64 entry points.
extern "system" fn get_proc_address_guest(module: *mut libc::c_void, name: *const u8) -> usize {
    let found = proc_address(module as usize, name, 0, Side::Guest);
    if found == 0 {
        set_last_error(ERROR_PROC_NOT_FOUND);
    }
    found
}

/// What the title's `GetProcAddress(module, name)` answers: an image's export,
/// or a pseudo module's win64 entry point. sunset-hle's own `GetProcAddress`
/// (the title's, in its kernel module) falls back to this for modules it does
/// not serve itself.
pub fn guest_proc_address(module: usize, name: *const u8) -> usize {
    proc_address(module, name, 0, Side::Guest)
}

/// What the title's `GetProcAddress` would answer for `dll!name`: its win64
/// entry point, through the same pseudo modules (for import binding).
pub fn guest_proc(dll: &str, name: &str) -> Option<usize> {
    sunset_linux_core::exports::guest(&file_name(dll), name)
}

/// Unmaps an image when its last reference goes; pseudo modules stay.
#[unsafe(no_mangle)]
pub extern "system" fn FreeLibrary(module: *mut libc::c_void) -> i32 {
    let base = module as usize;
    let gone = {
        let mut all = images_mut();
        match all.iter().position(|i| i.base == base) {
            Some(at) => {
                all[at].refs -= 1;
                (all[at].refs == 0).then(|| all.remove(at))
            }
            None => return i32::from(base != 0),
        }
    };
    if let Some(image) = gone {
        unwind::remove_image(image.base);
        if let Some(index) = image.tls_index {
            teb::unregister_tls(index);
        }
        // SAFETY: the image's last reference: the caller says nothing runs in it.
        unsafe { mem::release(image.base, image.len) };
        tracing::info!(base = format_args!("{:#x}", image.base), "PE image unmapped");
    }
    1
}

/// The module's path: an image's as it was mapped, a system DLL's in
/// `System32`, the executable's or a shared object's on this host.
fn file_name_of(module: usize) -> Option<String> {
    if module == 0 {
        return Some(executable().1);
    }
    if let Some(i) = images().iter().find(|i| i.base == module) {
        return Some(i.path.to_string_lossy().into_owned());
    }
    if let Some((name, _, _)) = pseudo_at(module) {
        return Some(format!(r"C:\Windows\System32\{name}"));
    }
    if module == executable().0 {
        return Some(executable().1);
    }
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    // SAFETY: an address in a shared object (its base); dladdr reads tables.
    if unsafe { libc::dladdr(module as *const libc::c_void, &mut info) } != 0 && !info.dli_fname.is_null() {
        // SAFETY: the loader's NUL-terminated name.
        return Some(unsafe { std::ffi::CStr::from_ptr(info.dli_fname) }.to_string_lossy().into_owned());
    }
    None
}

/// Copies `text` and a NUL into `size` units, as Windows does: truncated
/// (and still terminated) with `ERROR_INSUFFICIENT_BUFFER` when it does not fit.
fn copy_name<T: Copy + Default>(units: &[T], out: *mut T, size: u32) -> u32 {
    let size = size as usize;
    if out.is_null() || size == 0 {
        set_last_error(sunset_linux_core::error::INSUFFICIENT_BUFFER);
        return 0;
    }
    let n = units.len().min(size - 1);
    // SAFETY: the caller's buffer of `size` units.
    unsafe {
        std::ptr::copy_nonoverlapping(units.as_ptr(), out, n);
        out.add(n).write(T::default());
    }
    if units.len() >= size {
        set_last_error(sunset_linux_core::error::INSUFFICIENT_BUFFER);
        size as u32
    } else {
        set_last_error(0);
        n as u32
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn GetModuleFileNameW(module: *mut libc::c_void, out: *mut u16, size: u32) -> u32 {
    match file_name_of(module as usize) {
        Some(name) => copy_name(&name.encode_utf16().collect::<Vec<_>>(), out, size),
        None => {
            set_last_error(ERROR_MOD_NOT_FOUND);
            0
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn GetModuleFileNameA(module: *mut libc::c_void, out: *mut u8, size: u32) -> u32 {
    match file_name_of(module as usize) {
        Some(name) => copy_name(name.as_bytes(), out, size),
        None => {
            set_last_error(ERROR_MOD_NOT_FOUND);
            0
        }
    }
}

/// No thread notices go to modules here but title images, which
/// `sunset-loader` keeps its own flag for.
#[unsafe(no_mangle)]
pub extern "system" fn DisableThreadLibraryCalls(_module: *mut libc::c_void) -> i32 {
    1
}

extern "system" fn free_library_and_exit_thread(module: *mut libc::c_void, code: u32) {
    FreeLibrary(module);
    crate::thread::ExitThread(code)
}

pub(crate) fn exports() -> Vec<GuestExport> {
    type V = *mut libc::c_void;
    vec![
        (CORE, "LoadLibraryExW", win64!(LoadLibraryExW; fn(n: *const u16, f: V, x: u32) -> V)),
        (CORE, "LoadLibraryExA", win64!(LoadLibraryExA; fn(n: *const u8, f: V, x: u32) -> V)),
        (CORE, "LoadLibraryW", win64!(LoadLibraryW; fn(n: *const u16) -> V)),
        (CORE, "LoadLibraryA", win64!(LoadLibraryA; fn(n: *const u8) -> V)),
        (CORE, "GetModuleHandleW", win64!(GetModuleHandleW; fn(n: *const u16) -> V)),
        (CORE, "GetModuleHandleA", win64!(GetModuleHandleA; fn(n: *const u8) -> V)),
        (CORE, "GetModuleHandleExW", win64!(GetModuleHandleExW; fn(f: u32, n: *const u16, o: *mut V) -> i32)),
        (CORE, "GetModuleHandleExA", win64!(GetModuleHandleExA; fn(f: u32, n: *const u8, o: *mut V) -> i32)),
        (CORE, "GetProcAddress", win64!(get_proc_address_guest; fn(m: V, n: *const u8) -> usize)),
        (CORE, "FreeLibrary", win64!(FreeLibrary; fn(m: V) -> i32)),
        (CORE, "FreeLibraryAndExitThread", win64!(free_library_and_exit_thread; fn(m: V, c: u32))),
        (CORE, "GetModuleFileNameW", win64!(GetModuleFileNameW; fn(m: V, o: *mut u16, s: u32) -> u32)),
        (CORE, "GetModuleFileNameA", win64!(GetModuleFileNameA; fn(m: V, o: *mut u8, s: u32) -> u32)),
        (CORE, "DisableThreadLibraryCalls", win64!(DisableThreadLibraryCalls; fn(m: V) -> i32)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use sunset_linux_core::exports::{Provider, register};

    extern "win64" fn guest_thing() -> u32 {
        7
    }
    extern "system" fn host_thing() -> u32 {
        8
    }

    fn guest_list() -> sunset_linux_core::Exports {
        static L: std::sync::OnceLock<Vec<(&str, &str, usize)>> = std::sync::OnceLock::new();
        L.get_or_init(|| vec![("api-ms-win-core-modtest-*", "Thing", guest_thing as *const () as usize)])
    }
    fn host_list() -> sunset_linux_core::Exports {
        static L: std::sync::OnceLock<Vec<(&str, &str, usize)>> = std::sync::OnceLock::new();
        L.get_or_init(|| vec![("modtest-host.dll", "Thing", host_thing as *const () as usize)])
    }

    fn c(s: &str) -> std::ffi::CString {
        std::ffi::CString::new(s).unwrap()
    }

    #[test]
    fn system_dlls_answer_guest_entries_and_host_libraries_host_ones() {
        register(Provider { name: "module-test", guest: guest_list, host: Some(host_list) });
        let g = LoadLibraryA(c("API-MS-WIN-CORE-MODTEST-L1-1-0.dll").as_ptr().cast());
        assert!(!g.is_null());
        // The title's lookup gets the win64 entry, Sunset's the SysV one (none here).
        assert_eq!(get_proc_address_guest(g, c("Thing").as_ptr().cast()), guest_thing as *const () as usize);
        assert_eq!(GetProcAddress(g, c("Thing").as_ptr().cast()), 0);
        assert_eq!(get_proc_address_guest(g, c("Other").as_ptr().cast()), 0);
        let h = LoadLibraryA(c("ModTest-Host").as_ptr().cast());
        assert!(!h.is_null(), "a name with no extension gets .dll");
        assert_eq!(GetProcAddress(h, c("Thing").as_ptr().cast()), host_thing as *const () as usize);
        assert!(LoadLibraryA(c("not-a-dll-anyone-has.dll").as_ptr().cast()).is_null());
        assert_eq!(sunset_linux_core::last_error(), ERROR_MOD_NOT_FOUND);
        // Always loaded, with a valid empty PE header.
        let k = GetModuleHandleA(c("kernel32.dll").as_ptr().cast());
        assert!(!k.is_null());
        // SAFETY: the pseudo module's header page.
        assert_eq!(unsafe { *(k as *const u16) }, 0x5A4D);
        let mut by_address = std::ptr::null_mut();
        assert_eq!(GetModuleHandleExA(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, (k as usize + 0x800) as *const u8, &mut by_address), 1);
        assert_eq!(by_address, k);
        let mut name = [0u16; 64];
        let n = GetModuleFileNameW(k, name.as_mut_ptr(), 64) as usize;
        assert_eq!(String::from_utf16_lossy(&name[..n]), r"C:\Windows\System32\kernel32.dll");
    }

    #[test]
    fn the_executable_is_its_own_module() {
        let exe = GetModuleHandleW(std::ptr::null()) as usize;
        let mut found = std::ptr::null_mut();
        assert_eq!(GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, executable as *const u16, &mut found), 1);
        assert_eq!(found as usize, exe);
        let mut name = [0u8; 512];
        let n = GetModuleFileNameA(std::ptr::null_mut(), name.as_mut_ptr(), 512) as usize;
        assert!(n > 0 && name[0] == b'/');
    }

    /// A PE image built here: headers, one code section with an exported
    /// function, a TLS directory, relocations, and its unwind entry.
    fn synthetic_image(image_base: u64) -> Vec<u8> {
        let mut pe = vec![0u8; 0x600];
        let put16 = |d: &mut [u8], at: usize, v: u16| d[at..at + 2].copy_from_slice(&v.to_le_bytes());
        let put32 = |d: &mut [u8], at: usize, v: u32| d[at..at + 4].copy_from_slice(&v.to_le_bytes());
        let put64 = |d: &mut [u8], at: usize, v: u64| d[at..at + 8].copy_from_slice(&v.to_le_bytes());
        pe[0..2].copy_from_slice(b"MZ");
        put32(&mut pe, 0x3C, 0x40);
        pe[0x40..0x44].copy_from_slice(b"PE\0\0");
        put16(&mut pe, 0x44, 0x8664);
        put16(&mut pe, 0x46, 2);
        put16(&mut pe, 0x54, 0xF0);
        put16(&mut pe, 0x56, 0x2022);
        let opt = 0x58;
        put16(&mut pe, opt, 0x20B);
        put64(&mut pe, opt + 24, image_base);
        put32(&mut pe, opt + 32, 0x1000);
        put32(&mut pe, opt + 36, 0x200);
        put32(&mut pe, opt + 56, 0x3000);
        put32(&mut pe, opt + 60, 0x200);
        put32(&mut pe, opt + 108, 16);
        // .text at 0x1000 (file 0x200), .data at 0x2000 (file 0x400).
        let sec = opt + 0xF0;
        pe[sec..sec + 5].copy_from_slice(b".text");
        put32(&mut pe, sec + 8, 0x100);
        put32(&mut pe, sec + 12, 0x1000);
        put32(&mut pe, sec + 16, 0x200);
        put32(&mut pe, sec + 20, 0x200);
        put32(&mut pe, sec + 36, pe::SCN_MEM_READ | pe::SCN_MEM_EXECUTE);
        let sec = sec + 40;
        pe[sec..sec + 5].copy_from_slice(b".data");
        put32(&mut pe, sec + 8, 0x200);
        put32(&mut pe, sec + 12, 0x2000);
        put32(&mut pe, sec + 16, 0x200);
        put32(&mut pe, sec + 20, 0x400);
        put32(&mut pe, sec + 36, pe::SCN_MEM_READ | pe::SCN_MEM_WRITE);
        // Code: mov eax, 42; ret.
        pe[0x200..0x206].copy_from_slice(&[0xB8, 42, 0, 0, 0, 0xC3]);
        // .data: the export directory at 0x2000, names after it.
        let d = 0x400;
        put32(&mut pe, d + 16, 1); // ordinal base
        put32(&mut pe, d + 20, 1);
        put32(&mut pe, d + 24, 1);
        put32(&mut pe, d + 28, 0x2040); // functions
        put32(&mut pe, d + 32, 0x2044); // names
        put32(&mut pe, d + 36, 0x2048); // ordinals
        put32(&mut pe, d + 0x40, 0x1000);
        put32(&mut pe, d + 0x44, 0x2050);
        put16(&mut pe, d + 0x48, 0);
        pe[d + 0x50..d + 0x56].copy_from_slice(b"Probe\0");
        put32(&mut pe, opt + 112, 0x2000);
        put32(&mut pe, opt + 116, 0x60);
        // TLS directory at 0x2080: data 0x2100..0x2104, index at 0x2110.
        put64(&mut pe, d + 0x80, image_base + 0x2100);
        put64(&mut pe, d + 0x88, image_base + 0x2104);
        put64(&mut pe, d + 0x90, image_base + 0x2110);
        put32(&mut pe, d + 0xA0, 4); // zero fill
        pe[d + 0x100..d + 0x104].copy_from_slice(&[1, 2, 3, 4]);
        put32(&mut pe, d + 0x110, 0xFFFF);
        put32(&mut pe, opt + 112 + 9 * 8, 0x2080);
        put32(&mut pe, opt + 116 + 9 * 8, 40);
        // Relocations at 0x2180: the three TLS directory pointers.
        put32(&mut pe, d + 0x180, 0x2000);
        put32(&mut pe, d + 0x184, 16);
        put16(&mut pe, d + 0x188, 0xA080);
        put16(&mut pe, d + 0x18A, 0xA088);
        put16(&mut pe, d + 0x18C, 0xA090);
        put32(&mut pe, opt + 112 + 5 * 8, 0x2180);
        put32(&mut pe, opt + 116 + 5 * 8, 16);
        pe
    }

    #[test]
    fn a_pe_image_is_mapped_relocated_and_answers_for_its_exports() {
        let dir = std::env::temp_dir().join(format!("sunset-linux-module-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // A preferred base that is surely taken (this code's page): relocated.
        let taken = a_pe_image_is_mapped_relocated_and_answers_for_its_exports as *const () as usize & !0xFFFF;
        let path = dir.join("synthetic.dll");
        std::fs::write(&path, synthetic_image(taken as u64)).unwrap();
        let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain([0]).collect();
        let base = LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), 0) as usize;
        assert_ne!(base, 0, "mapped");
        assert_ne!(base, taken, "relocated");
        assert!(in_title_image(base + 0x1000));
        let f = GetProcAddress(base as *mut libc::c_void, c("Probe").as_ptr().cast());
        assert_eq!(f, base + 0x1000);
        assert_eq!(GetProcAddress(base as *mut libc::c_void, 1 as *const u8), base + 0x1000, "by ordinal");
        // SAFETY: the image's code, mapped executable.
        let probe: extern "win64" fn() -> u32 = unsafe { std::mem::transmute(f) };
        assert_eq!(probe(), 42);
        // Its TLS index was written, and this thread has a block for it.
        // SAFETY: the image's `_tls_index`.
        let index = unsafe { *((base + 0x2110) as *const u32) };
        assert!(index < teb::MAX_TLS_MODULES as u32);
        // SAFETY: the block holds the template's 8 bytes.
        assert_eq!(unsafe { std::slice::from_raw_parts(teb::tls_block(index) as *const u8, 4) }, [1, 2, 3, 4]);
        // By name, once mapped, with another reference.
        assert_eq!(LoadLibraryA(c("SYNTHETIC").as_ptr().cast()) as usize, base);
        assert_eq!(GetModuleHandleA(c("synthetic.dll").as_ptr().cast()) as usize, base);
        assert_eq!(FreeLibrary(base as *mut libc::c_void), 1);
        assert!(in_title_image(base), "one reference left");
        assert_eq!(FreeLibrary(base as *mut libc::c_void), 1);
        assert!(!in_title_image(base), "unmapped");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A Windows library as its maker built it (an import table) is not loaded as
    /// code: nothing here binds it (the libraries Sunset loads for itself where they
    /// are on disk). As data it is mapped.
    #[test]
    fn an_image_with_imports_is_not_loaded_as_code() {
        let dir = std::env::temp_dir().join(format!("sunset-linux-module-imports-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut image = synthetic_image(0x1_4000_0000);
        // The import directory (data directory 1): any table in the image.
        let opt = 0x58;
        // One descriptor at 0x21C0 (file 0x5C0) naming a DLL, then the empty terminator.
        image[opt + 112 + 8..opt + 112 + 12].copy_from_slice(&0x21C0u32.to_le_bytes());
        image[opt + 116 + 8..opt + 116 + 12].copy_from_slice(&40u32.to_le_bytes());
        image[0x5C0 + 12..0x5C0 + 16].copy_from_slice(&0x2050u32.to_le_bytes());
        // The same with the directory aimed at the terminator, as sunset-loader prepares it.
        let mut prepared = image.clone();
        prepared[opt + 112 + 8..opt + 112 + 12].copy_from_slice(&(0x21C0u32 + 20).to_le_bytes());
        prepared[opt + 116 + 8..opt + 116 + 12].copy_from_slice(&20u32.to_le_bytes());
        let path = dir.join("prepared.dll");
        std::fs::write(&path, prepared).unwrap();
        let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain([0]).collect();
        let base = LoadLibraryW(wide.as_ptr()) as usize;
        assert_ne!(base, 0, "an empty import table: loaded as code");
        assert_eq!(FreeLibrary(base as *mut libc::c_void), 1);
        let path = dir.join("vendor.dll");
        std::fs::write(&path, image).unwrap();
        let wide: Vec<u16> = path.to_string_lossy().encode_utf16().chain([0]).collect();
        assert!(LoadLibraryW(wide.as_ptr()).is_null(), "as code: refused");
        assert_eq!(sunset_linux_core::last_error(), ERROR_BAD_EXE_FORMAT);
        assert!(LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), 8).is_null(), "LOAD_WITH_ALTERED_SEARCH_PATH is still as code");
        const LOAD_LIBRARY_AS_DATAFILE: u32 = 2;
        let base = LoadLibraryExW(wide.as_ptr(), std::ptr::null_mut(), LOAD_LIBRARY_AS_DATAFILE) as usize;
        assert_ne!(base, 0, "as data: mapped");
        assert_eq!(FreeLibrary(base as *mut libc::c_void), 1);
        std::fs::remove_dir_all(&dir).ok();
    }
}
