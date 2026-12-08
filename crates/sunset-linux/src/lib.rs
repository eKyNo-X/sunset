//! Sunset Linux umbrella. Every Sunset crate root has `#[cfg(sunset_linux)] extern crate
//! sunset_linux as _;` (added by `tools/linux/widen-cfg.py`), which links the crates
//! below. They define the Win32 functions Sunset calls as
//! `#[unsafe(no_mangle)] extern "system"` symbols; the (patched) `windows-sys`
//! and `windows` crates declare them without a library on Linux, so the
//! linker resolves each call here. A function nobody implements shows up as an
//! undefined symbol at link time: that list is the work left.

pub extern crate sunset_linux_core;
pub extern crate sunset_linux_gfx;
pub extern crate sunset_linux_host;
pub extern crate sunset_linux_mem;
pub extern crate sunset_linux_rt;

/// Registers every implementation crate's export lists with
/// `sunset_linux_core::exports` before `main`, so the loader can answer
/// `GetProcAddress` for system DLL names (guest) and host libraries (host).
#[used]
#[unsafe(link_section = ".init_array")]
static REGISTER: extern "C" fn() = register;

extern "C" fn register() {
    use sunset_linux_core::exports::{Provider, register};
    register(Provider { name: "sunset-linux-mem", guest: sunset_linux_mem::guest_exports, host: None });
    register(Provider { name: "sunset-linux-rt", guest: sunset_linux_rt::guest_exports, host: Some(sunset_linux_rt::host_exports) });
    register(Provider { name: "sunset-linux-host", guest: sunset_linux_host::guest_exports, host: Some(sunset_linux_host::host_exports) });
    // sunset-linux-gfx also answers Sunset's own d3d12/dxgi/dxcompiler lookups.
    register(Provider { name: "sunset-linux-gfx", guest: sunset_linux_gfx::guest_exports, host: Some(sunset_linux_gfx::host_exports) });
}
