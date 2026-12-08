//! Prints what the sunset_linux crates answer by name, a line each: `guest` (win64 entry points
//! the title's imports bind to) or `host` (System V ones Sunset's own `GetProcAddress`
//! and `host!` lookups get), the DLL pattern and the name. For the census of the names an
//! engine asks for (`tools/linux/census.py`).
fn main() {
    let lists: [(&str, sunset_linux::sunset_linux_core::Exports); 7] = [
        ("guest", sunset_linux::sunset_linux_mem::guest_exports()),
        ("guest", sunset_linux::sunset_linux_rt::guest_exports()),
        ("guest", sunset_linux::sunset_linux_host::guest_exports()),
        ("guest", sunset_linux::sunset_linux_gfx::guest_exports()),
        ("host", sunset_linux::sunset_linux_rt::host_exports()),
        ("host", sunset_linux::sunset_linux_host::host_exports()),
        ("host", sunset_linux::sunset_linux_gfx::host_exports()),
    ];
    for (kind, list) in lists {
        for (dll, name, _) in list {
            println!("{kind}\t{dll}\t{name}");
        }
    }
}
