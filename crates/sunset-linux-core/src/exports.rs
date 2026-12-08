//! Who answers `GetProcAddress` for a DLL name that is not a PE image.
//!
//! Two kinds of entry points, never mixed:
//! - **guest**: `extern "win64"` functions the title calls through its import
//!   table (kernel32, ucrtbase, `api-ms-win-*`…), from each crate's
//!   `guest_exports()`;
//! - **host**: SysV functions Sunset itself looks up with `GetProcAddress`
//!   (d3d12.dll, dxgi.dll, dxcompiler.dll…), from `host_exports()`.
//!
//! The `sunset_linux` umbrella registers every implementation crate before `main`
//! (an `.init_array` entry), so the loader only asks here. `dlsym` cannot be
//! used for host names: a binary's own symbols are not in its dynamic table
//! (and exporting them would let them interpose inside vkd3d-proton or SDL).

use std::sync::RwLock;

/// `(dll pattern, name, address)`: lowercase pattern, a trailing `*` matches
/// a prefix (API sets such as `api-ms-win-core-memory-*`).
pub type Exports = &'static [(&'static str, &'static str, usize)];

/// One implementation crate's two lists.
#[derive(Clone, Copy)]
pub struct Provider {
    pub name: &'static str,
    pub guest: fn() -> Exports,
    pub host: Option<fn() -> Exports>,
}

static PROVIDERS: RwLock<Vec<Provider>> = RwLock::new(Vec::new());

/// Adds a crate's lists (once per name). Safe before `main`.
pub fn register(provider: Provider) {
    let mut all = PROVIDERS.write().unwrap_or_else(|e| e.into_inner());
    if !all.iter().any(|p| p.name == provider.name) {
        all.push(provider);
    }
}

fn matches(pattern: &str, dll: &str) -> bool {
    match pattern.strip_suffix('*') {
        Some(prefix) => dll.len() >= prefix.len() && dll[..prefix.len()].eq_ignore_ascii_case(prefix),
        None => pattern.eq_ignore_ascii_case(dll),
    }
}

fn find(dll: &str, name: &str, list: impl Fn(&Provider) -> Option<Exports>) -> Option<usize> {
    let all = PROVIDERS.read().unwrap_or_else(|e| e.into_inner());
    all.iter()
        .filter_map(&list)
        .flat_map(|exports| exports.iter())
        .find(|(pattern, export, _)| *export == name && matches(pattern, dll))
        .map(|&(_, _, address)| address)
}

fn serves(dll: &str, list: impl Fn(&Provider) -> Option<Exports>) -> bool {
    let all = PROVIDERS.read().unwrap_or_else(|e| e.into_inner());
    all.iter().filter_map(&list).flat_map(|e| e.iter()).any(|(pattern, _, _)| matches(pattern, dll))
}

/// The title-facing entry point for `dll!name`.
pub fn guest(dll: &str, name: &str) -> Option<usize> {
    find(dll, name, |p| Some((p.guest)()))
}

/// The SysV entry point Sunset asks for as `dll!name`.
pub fn host(dll: &str, name: &str) -> Option<usize> {
    find(dll, name, |p| p.host.map(|h| h()))
}

/// Whether any crate answers guest imports for this DLL name.
pub fn serves_guest(dll: &str) -> bool {
    serves(dll, |p| Some((p.guest)()))
}

/// Whether any crate answers Sunset's own lookups in this DLL name.
pub fn serves_host(dll: &str) -> bool {
    serves(dll, |p| p.host.map(|h| h()))
}

#[cfg(test)]
mod tests {
    use super::*;

    extern "win64" fn guest_fn() -> u32 {
        1
    }
    extern "system" fn host_fn() -> u32 {
        2
    }
    fn guest_list() -> Exports {
        static L: [(&str, &str, usize); 1] = [("api-ms-win-core-test-*", "Thing", 0)];
        &L
    }
    fn host_list() -> Exports {
        static L: [(&str, &str, usize); 1] = [("d3d12.dll", "Thing", 0)];
        &L
    }

    #[test]
    fn guest_and_host_lists_stay_apart() {
        let _ = (guest_fn as *const () as usize, host_fn as *const () as usize);
        register(Provider { name: "test", guest: guest_list, host: Some(host_list) });
        assert_eq!(guest("API-MS-WIN-CORE-TEST-L1-1-0.dll", "Thing"), Some(0));
        assert_eq!(guest("d3d12.dll", "Thing"), None);
        assert_eq!(host("D3D12.DLL", "Thing"), Some(0));
        assert!(serves_guest("api-ms-win-core-test-l2-1-0.dll") && serves_host("d3d12.dll"));
        assert!(!serves_host("kernel32.dll"));
    }
}
