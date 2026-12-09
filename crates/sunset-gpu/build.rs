//! Compiles D3D12 Memory Allocator and the layer's two C functions over it (`d3d12ma/`), for
//! `src/texheap.rs`. Only a Windows target has D3D12.

fn main() {
    println!("cargo:rerun-if-changed=d3d12ma");
    // The directory line covers files added or removed; these name the files
    // compiled below and the header both of them include, so an edit of one
    // reruns the build even where a directory timestamp would not.
    println!("cargo:rerun-if-changed=d3d12ma/D3D12MemAlloc.cpp");
    println!("cargo:rerun-if-changed=d3d12ma/D3D12MemAlloc.h");
    println!("cargo:rerun-if-changed=d3d12ma/shim.cpp");
    // Sunset Linux: on Linux the host's Direct3D 12 is vkd3d-proton's native build.
    if std::env::var_os("CARGO_CFG_SUNSET_LINUX").is_some() {
        sunset_linux();
        return;
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }
    cc::Build::new()
        .cpp(true)
        .std("c++17")
        .include("d3d12ma")
        // A game folder's older MSVCP140 (14.29) has no constexpr mutex
        // constructor: std::mutex::lock faults at MSVCP140+0x12f70.
        .define("_DISABLE_CONSTEXPR_MUTEX_CONSTRUCTOR", None)
        .file("d3d12ma/D3D12MemAlloc.cpp")
        .file("d3d12ma/shim.cpp")
        .warnings(false)
        .compile("sunset_d3d12ma");
}

/// Sunset Linux: the same two sources for the native Linux build, compiled against
/// vkd3d-proton's native headers (`d3d12ma/sunset_linux/sunset_linux_d3d12.h`, included before each
/// source, has what that takes and why `-fshort-wchar`). `SUNSET_VKD3D_INCLUDE` names the
/// folders of those headers (`vkd3d_windows.h`, and the generated `vkd3d_d3d12.h` of the
/// build whose libraries the runs load), separated by `:`; `tools/linux/dcargo` sets it.
fn sunset_linux() {
    println!("cargo:rerun-if-env-changed=SUNSET_VKD3D_INCLUDE");
    let include = std::env::var("SUNSET_VKD3D_INCLUDE")
        .expect("SUNSET_VKD3D_INCLUDE: the folders of vkd3d-proton's native headers, separated by ':' (tools/linux/dcargo sets it)");
    let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("d3d12ma");
    let mut build = cc::Build::new();
    build
        .cpp(true)
        // GNU C++17: vkd3d-proton's `__uuidof` is written with `typeof`.
        .std("gnu++17")
        .include(&here)
        .include(here.join("sunset_linux"));
    for dir in include.split(':').filter(|dir| !dir.is_empty()) {
        build.include(dir);
    }
    build
        .flag("-fshort-wchar")
        .flag("-include")
        .flag(here.join("sunset_linux").join("sunset_linux_d3d12.h").to_str().expect("a UTF-8 path"))
        .define("D3D12MA_D3D12_HEADERS_ALREADY_INCLUDED", None)
        .file(here.join("D3D12MemAlloc.cpp"))
        .file(here.join("shim.cpp"))
        .file(here.join("sunset_linux").join("sunset_linux_guids.cpp"))
        .warnings(false)
        .compile("sunset_d3d12ma");
}
