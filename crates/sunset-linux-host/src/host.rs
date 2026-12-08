//! Sunset's own by-name lookups of system DLL functions: [`host_exports`].
//!
//! `sunset-hle` binds some title imports to wrappers that call "the host's
//! own function" (`files::host!`, `media::host_or_return!`,
//! `host::function`): on Windows, the PC's kernel32, ucrtbase, ws2_32...
//! looked up with `GetProcAddress`. The integrator's contract: Sunset's
//! `GetProcAddress` (`sunset-linux-rt`) answers those from
//! `sunset_linux_core::exports::host`, System V, as Sunset's wrappers call them;
//! the title's own binding uses the win64 guest list. So each name Sunset
//! asks for is listed here with a System V entry point: the
//! `#[unsafe(no_mangle)]` function itself where [`crate::win32!`] made one
//! (list A), a thin System V wrapper of the win64 function otherwise.
//!
//! The names are every `host!`/`host::function` site in `sunset-hle`
//! (`imports.rs`, `HLE_HOST`, checked by a test) and `XAudio2Create`
//! (`crate::xaudio2`). Media Foundation's are left out on purpose: without
//! them `sunset-hle`'s wrappers answer `PROC_NOT_FOUND`, Windows without the
//! Media Feature Pack, which titles handle (`crate::media`). The other
//! `GetProcAddress` sites in Sunset name vendor libraries, Sunset's own, or
//! the GPU lot's (`d3d12`, `dxcompiler`, `vulkan-1`, `user32`, `xinput1_4`),
//! or serve diagnostics (`dbghelp`, the timeline's own import table).

use std::ffi::c_void;
use std::sync::LazyLock;

use windows_sys::Win32::Storage::FileSystem::{WIN32_FILE_ATTRIBUTE_DATA, WIN32_FIND_DATAA, WIN32_FIND_DATAW};

use crate::{GuestExport, Handle};

/// System V wrappers of win64 functions: `Name(args) -> R => target;` makes
/// `extern "system" fn Name(args) -> R { target(args) }`.
macro_rules! sysv {
    ($($name:ident($($arg:ident: $ty:ty),* $(,)?) $(-> $ret:ty)? => $target:path;)*) => {
        $(
            pub(crate) extern "system" fn $name($($arg: $ty),*) $(-> $ret)? {
                $target($($arg),*)
            }
        )*
    };
}
pub(crate) use sysv;

mod kernel {
    use super::*;
    use crate::{files, fs};

    sysv! {
        CopyFile2(from: *const u16, to: *const u16, params: *const c_void) -> i32 => fs::CopyFile2;
        CopyFileExW(from: *const u16, to: *const u16, progress: *const c_void, data: *const c_void, cancel: *const i32, flags: u32) -> i32 => fs::CopyFileExW;
        CopyFileW(from: *const u16, to: *const u16, fail_if_exists: i32) -> i32 => fs::CopyFileW;
        CreateDirectoryExW(template: *const u16, name: *const u16, security: *const c_void) -> i32 => fs::CreateDirectoryExW;
        CreateDirectoryW(name: *const u16, security: *const c_void) -> i32 => fs::CreateDirectoryW;
        CreateFile2(name: *const u16, access: u32, share: u32, disposition: u32, params: *const c_void) -> Handle => files::CreateFile2;
        CreateFileA(name: *const u8, access: u32, share: u32, security: *const c_void, disposition: u32, flags: u32, template: Handle) -> Handle => files::CreateFileA;
        DeleteFileA(name: *const u8) -> i32 => fs::DeleteFileA;
        DeleteFileW(name: *const u16) -> i32 => fs::DeleteFileW;
        FindFirstFileA(name: *const u8, out: *mut WIN32_FIND_DATAA) -> Handle => fs::FindFirstFileA;
        FindFirstFileExA(name: *const u8, level: i32, out: *mut c_void, op: i32, filter: *const c_void, flags: u32) -> Handle => fs::FindFirstFileExA;
        FindFirstFileExW(name: *const u16, level: i32, out: *mut c_void, op: i32, filter: *const c_void, flags: u32) -> Handle => fs::FindFirstFileExW;
        FindFirstFileW(name: *const u16, out: *mut WIN32_FIND_DATAW) -> Handle => fs::FindFirstFileW;
        GetDiskFreeSpaceA(root: *const u8, per_cluster: *mut u32, per_sector: *mut u32, free: *mut u32, total: *mut u32) -> i32 => fs::GetDiskFreeSpaceA;
        GetDiskFreeSpaceW(root: *const u16, per_cluster: *mut u32, per_sector: *mut u32, free: *mut u32, total: *mut u32) -> i32 => fs::GetDiskFreeSpaceW;
        GetDriveTypeA(root: *const u8) -> u32 => fs::GetDriveTypeA;
        GetFileAttributesA(name: *const u8) -> u32 => fs::GetFileAttributesA;
        GetFileAttributesExW(name: *const u16, level: i32, out: *mut WIN32_FILE_ATTRIBUTE_DATA) -> i32 => fs::GetFileAttributesExW;
        GetFileAttributesW(name: *const u16) -> u32 => fs::GetFileAttributesW;
        GetTempFileNameW(dir: *const u16, prefix: *const u16, unique: u32, out: *mut u16) -> u32 => fs::GetTempFileNameW;
        GetVolumeInformationA(root: *const u8, name: *mut u8, name_size: u32, serial: *mut u32, max_component: *mut u32, flags: *mut u32, fs_name: *mut u8, fs_size: u32) -> i32 => fs::GetVolumeInformationA;
        GetVolumeInformationW(root: *const u16, name: *mut u16, name_size: u32, serial: *mut u32, max_component: *mut u32, flags: *mut u32, fs_name: *mut u16, fs_size: u32) -> i32 => fs::GetVolumeInformationW;
        GetVolumePathNameA(name: *const u8, out: *mut u8, size: u32) -> i32 => fs::GetVolumePathNameA;
        GetVolumePathNameW(name: *const u16, out: *mut u16, size: u32) -> i32 => fs::GetVolumePathNameW;
        MoveFileExW(from: *const u16, to: *const u16, flags: u32) -> i32 => fs::MoveFileExW;
        MoveFileW(from: *const u16, to: *const u16) -> i32 => fs::MoveFileW;
        RemoveDirectoryW(name: *const u16) -> i32 => fs::RemoveDirectoryW;
        ReplaceFileW(replaced: *const u16, replacement: *const u16, backup: *const u16, flags: u32, exclude: *const c_void, reserved: *const c_void) -> i32 => fs::ReplaceFileW;
        SearchPathA(dirs: *const u8, file: *const u8, ext: *const u8, size: u32, out: *mut u8, part: *mut *mut u8) -> u32 => fs::SearchPathA;
        SearchPathW(dirs: *const u16, file: *const u16, ext: *const u16, size: u32, out: *mut u16, part: *mut *mut u16) -> u32 => fs::SearchPathW;
        SetCurrentDirectoryA(dir: *const u8) -> i32 => fs::SetCurrentDirectoryA;
        SetCurrentDirectoryW(dir: *const u16) -> i32 => fs::SetCurrentDirectoryW;
        SetFileAttributesW(name: *const u16, attributes: u32) -> i32 => fs::SetFileAttributesW;
        WerRegisterFile(file: *const u16, kind: i32, flags: u32) -> i32 => fs::WerRegisterFile;
        WerUnregisterFile(file: *const u16) -> i32 => fs::WerUnregisterFile;
        PathCreateFromUrlW(url: *const u16, out: *mut u16, len: *mut u32, flags: u32) -> i32 => files::PathCreateFromUrlW;
    }
}

mod network {
    use super::*;
    use crate::net;

    sysv! {
        bind(s: usize, addr: *const u8, len: i32) -> i32 => net::bind;
        closesocket(s: usize) -> i32 => net::closesocket;
        connect(s: usize, addr: *const u8, len: i32) -> i32 => net::connect;
        getaddrinfo(node: *const u8, service: *const u8, hints: *const c_void, result: *mut *mut c_void) -> i32 => net::getaddrinfo;
        GetAddrInfoExA(name: *const u8, service: *const u8, namespace: u32, provider: *const c_void, hints: *const c_void, result: *mut *mut c_void, timeout: *const c_void, overlapped: *mut c_void, routine: *const c_void, handle: *mut *mut c_void) -> i32 => net::GetAddrInfoExA;
        GetAddrInfoExW(name: *const u16, service: *const u16, namespace: u32, provider: *const c_void, hints: *const c_void, result: *mut *mut c_void, timeout: *const c_void, overlapped: *mut c_void, routine: *const c_void, handle: *mut *mut c_void) -> i32 => net::GetAddrInfoExW;
        GetAddrInfoW(node: *const u16, service: *const u16, hints: *const c_void, result: *mut *mut c_void) -> i32 => net::GetAddrInfoW;
        gethostbyaddr(addr: *const u8, len: i32, kind: i32) -> *mut c_void => net::gethostbyaddr;
        gethostbyname(name: *const u8) -> *mut c_void => net::gethostbyname;
        getnameinfo(addr: *const u8, len: i32, host: *mut u8, host_len: u32, serv: *mut u8, serv_len: u32, flags: i32) -> i32 => net::getnameinfo;
        GetNameInfoW(addr: *const u8, len: i32, host: *mut u16, host_len: u32, serv: *mut u16, serv_len: u32, flags: i32) -> i32 => net::GetNameInfoW;
        getsockname(s: usize, addr: *mut u8, len: *mut i32) -> i32 => net::getsockname;
        getsockopt(s: usize, level: i32, name: i32, value: *mut u8, len: *mut i32) -> i32 => net::getsockopt;
        listen(s: usize, backlog: i32) -> i32 => net::listen;
        sendto(s: usize, buf: *const u8, len: i32, flags: i32, to: *const u8, to_len: i32) -> i32 => net::sendto;
        setsockopt(s: usize, level: i32, name: i32, value: *const u8, len: i32) -> i32 => net::setsockopt;
        socket(family: i32, kind: i32, protocol: i32) -> usize => net::socket;
        WSAAsyncGetHostByAddr(window: *mut c_void, message: u32, addr: *const u8, len: i32, kind: i32, buf: *mut u8, buf_len: i32) -> *mut c_void => net::WSAAsyncGetHostByAddr;
        WSAAsyncGetHostByName(window: *mut c_void, message: u32, name: *const u8, buf: *mut u8, len: i32) -> *mut c_void => net::WSAAsyncGetHostByName;
        WSAConnect(s: usize, name: *const u8, len: i32, caller: *const c_void, callee: *mut c_void, sqos: *const c_void, gqos: *const c_void) -> i32 => net::WSAConnect;
        WSAConnectByList(s: usize, list: *const c_void, local_len: *mut u32, local: *mut u8, remote_len: *mut u32, remote: *mut u8, timeout: *const c_void, reserved: *const c_void) -> i32 => net::WSAConnectByList;
        WSAConnectByNameA(s: usize, node: *const u8, service: *const u8, local_len: *mut u32, local: *mut u8, remote_len: *mut u32, remote: *mut u8, timeout: *const c_void, reserved: *const c_void) -> i32 => net::WSAConnectByNameA;
        WSAConnectByNameW(s: usize, node: *const u16, service: *const u16, local_len: *mut u32, local: *mut u8, remote_len: *mut u32, remote: *mut u8, timeout: *const c_void, reserved: *const c_void) -> i32 => net::WSAConnectByNameW;
        WSAGetLastError() -> i32 => net::WSAGetLastError;
        WSAIoctl(s: usize, code: u32, input: *const c_void, in_len: u32, output: *mut c_void, out_len: u32, returned: *mut u32, overlapped: *mut c_void, routine: *const c_void) -> i32 => net::WSAIoctl;
        WSAJoinLeaf(s: usize, name: *const u8, len: i32, caller: *const c_void, callee: *mut c_void, sqos: *const c_void, gqos: *const c_void, flags: u32) -> usize => net::WSAJoinLeaf;
        WSASendMsg(s: usize, msg: *const c_void, flags: u32, sent: *mut u32, overlapped: *mut c_void, routine: *const c_void) -> i32 => net::WSASendMsg;
        WSASendTo(s: usize, buffers: *const c_void, count: u32, sent: *mut u32, flags: u32, to: *const u8, to_len: i32, overlapped: *mut c_void, routine: *const c_void) -> i32 => net::WSASendTo;
        WSASetLastError(code: i32) => net::WSASetLastError;
        WinHttpCloseHandle(h: *mut c_void) -> i32 => net::WinHttpCloseHandle;
        WinHttpConnect(session: *mut c_void, server: *const u16, port: u16, reserved: u32) -> *mut c_void => net::WinHttpConnect;
        WinHttpOpen(agent: *const u16, access: u32, proxy: *const u16, bypass: *const u16, flags: u32) -> *mut c_void => net::WinHttpOpen;
        WinHttpSetOption(h: *mut c_void, option: u32, buffer: *const c_void, len: u32) -> i32 => net::WinHttpSetOption;
        WSALookupServiceBeginA(restrictions: *const c_void, flags: u32, lookup: *mut *mut c_void) -> i32 => net::WSALookupServiceBeginA;
        WSALookupServiceBeginW(restrictions: *const c_void, flags: u32, lookup: *mut *mut c_void) -> i32 => net::WSALookupServiceBeginW;
        WinHttpDetectAutoProxyConfigUrl(flags: u32, url: *mut *mut u16) -> i32 => net::WinHttpDetectAutoProxyConfigUrl;
        WinHttpGetProxyForUrl(session: *mut c_void, url: *const u16, options: *const c_void, info: *mut c_void) -> i32 => net::WinHttpGetProxyForUrl;
        WinHttpGetProxyForUrlEx(resolver: *mut c_void, url: *const u16, options: *const c_void, context: usize) -> u32 => net::WinHttpGetProxyForUrlEx;
        WinHttpGetProxyForUrlEx2(resolver: *mut c_void, url: *const u16, options: *const c_void, selection_len: u32, selection: *const u8, context: usize) -> u32 => net::WinHttpGetProxyForUrlEx2;
    }
}

mod other {
    use super::*;
    use crate::{com, registry};

    sysv! {
        RegCloseKey(key: isize) -> u32 => registry::RegCloseKey;
        RegOpenKeyExW(key: isize, sub: *const u16, options: u32, access: u32, result: *mut isize) -> u32 => registry::RegOpenKeyExW;
        RegOpenKeyW(key: isize, sub: *const u16, result: *mut isize) -> u32 => registry::RegOpenKeyW;
        RegQueryValueExW(key: isize, name: *const u16, reserved: *const u32, kind: *mut u32, data: *mut u8, size: *mut u32) -> u32 => registry::RegQueryValueExW;
        CoIncrementMTAUsage(cookie: *mut *mut c_void) -> i32 => com::CoIncrementMTAUsage;
    }
}

/// `(dll, name, address)` for each function: the DLL names as Sunset spells
/// them in its lookups.
macro_rules! entries {
    ($out:ident, $dll:literal; $($name:ident => $f:path),* $(,)?) => {
        $( $out.push(($dll, stringify!($name), $f as *const () as usize)); )*
    };
}

/// Sunset's own by-name lookups of system DLL functions, System V (see the
/// module's notes). The `sunset_linux` umbrella registers it as sunset-linux-host's
/// `host` list.
pub fn host_exports() -> sunset_linux_core::Exports {
    static ALL: LazyLock<Vec<GuestExport>> = LazyLock::new(|| {
        let mut out: Vec<GuestExport> = Vec::with_capacity(128);
        entries!(out, "kernel32.dll";
            CloseHandle => sunset_linux_core::CloseHandle,
            CreateFileW => crate::files::CreateFileW,
            ReadFile => crate::files::ReadFile,
            GetOverlappedResult => crate::files::GetOverlappedResult,
            GetDiskFreeSpaceExW => crate::fs::GetDiskFreeSpaceExW,
            GetDriveTypeW => crate::fs::GetDriveTypeW,
            CopyFile2 => kernel::CopyFile2,
            CopyFileExW => kernel::CopyFileExW,
            CopyFileW => kernel::CopyFileW,
            CreateDirectoryExW => kernel::CreateDirectoryExW,
            CreateDirectoryW => kernel::CreateDirectoryW,
            CreateFile2 => kernel::CreateFile2,
            CreateFileA => kernel::CreateFileA,
            DeleteFileA => kernel::DeleteFileA,
            DeleteFileW => kernel::DeleteFileW,
            FindFirstFileA => kernel::FindFirstFileA,
            FindFirstFileExA => kernel::FindFirstFileExA,
            FindFirstFileExW => kernel::FindFirstFileExW,
            FindFirstFileW => kernel::FindFirstFileW,
            GetDiskFreeSpaceA => kernel::GetDiskFreeSpaceA,
            GetDiskFreeSpaceW => kernel::GetDiskFreeSpaceW,
            GetDriveTypeA => kernel::GetDriveTypeA,
            GetFileAttributesA => kernel::GetFileAttributesA,
            GetFileAttributesExW => kernel::GetFileAttributesExW,
            GetFileAttributesW => kernel::GetFileAttributesW,
            GetTempFileNameW => kernel::GetTempFileNameW,
            GetVolumeInformationA => kernel::GetVolumeInformationA,
            GetVolumeInformationW => kernel::GetVolumeInformationW,
            GetVolumePathNameA => kernel::GetVolumePathNameA,
            GetVolumePathNameW => kernel::GetVolumePathNameW,
            MoveFileExW => kernel::MoveFileExW,
            MoveFileW => kernel::MoveFileW,
            RemoveDirectoryW => kernel::RemoveDirectoryW,
            ReplaceFileW => kernel::ReplaceFileW,
            SearchPathA => kernel::SearchPathA,
            SearchPathW => kernel::SearchPathW,
            SetCurrentDirectoryA => kernel::SetCurrentDirectoryA,
            SetCurrentDirectoryW => kernel::SetCurrentDirectoryW,
            SetFileAttributesW => kernel::SetFileAttributesW,
            WerRegisterFile => kernel::WerRegisterFile,
            WerUnregisterFile => kernel::WerUnregisterFile,
            // post-merge's `sunset_hle::modules::placement` (which cores the title runs on).
            GetCurrentProcess => crate::process::GetCurrentProcess,
            GetLogicalProcessorInformationEx => crate::system::GetLogicalProcessorInformationEx,
        );
        entries!(out, "shlwapi.dll"; PathCreateFromUrlW => kernel::PathCreateFromUrlW);
        entries!(out, "ws2_32.dll";
            bind => network::bind,
            closesocket => network::closesocket,
            connect => network::connect,
            getaddrinfo => network::getaddrinfo,
            GetAddrInfoExA => network::GetAddrInfoExA,
            GetAddrInfoExW => network::GetAddrInfoExW,
            GetAddrInfoW => network::GetAddrInfoW,
            gethostbyaddr => network::gethostbyaddr,
            gethostbyname => network::gethostbyname,
            getnameinfo => network::getnameinfo,
            GetNameInfoW => network::GetNameInfoW,
            getsockname => network::getsockname,
            getsockopt => network::getsockopt,
            listen => network::listen,
            sendto => network::sendto,
            setsockopt => network::setsockopt,
            socket => network::socket,
            WSAAsyncGetHostByAddr => network::WSAAsyncGetHostByAddr,
            WSAAsyncGetHostByName => network::WSAAsyncGetHostByName,
            WSAConnect => network::WSAConnect,
            WSAConnectByList => network::WSAConnectByList,
            WSAConnectByNameA => network::WSAConnectByNameA,
            WSAConnectByNameW => network::WSAConnectByNameW,
            WSAGetLastError => network::WSAGetLastError,
            WSAIoctl => network::WSAIoctl,
            WSAJoinLeaf => network::WSAJoinLeaf,
            WSASendMsg => network::WSASendMsg,
            WSASendTo => network::WSASendTo,
            WSASetLastError => network::WSASetLastError,
            WSALookupServiceBeginA => network::WSALookupServiceBeginA,
            WSALookupServiceBeginW => network::WSALookupServiceBeginW,
        );
        // The ordinals sunset-hle's net module overrides, as the same entries
        // (its test compares the two lookups).
        for (ordinal, name) in [("#2", "bind"), ("#4", "connect"), ("#20", "sendto"), ("#51", "gethostbyaddr"), ("#52", "gethostbyname"), ("#102", "WSAAsyncGetHostByAddr"), ("#103", "WSAAsyncGetHostByName")] {
            if let Some(&(_, _, address)) = out.iter().find(|e| e.0 == "ws2_32.dll" && e.1 == name) {
                out.push(("ws2_32.dll", ordinal, address));
            }
        }
        entries!(out, "winhttp.dll";
            WinHttpCloseHandle => network::WinHttpCloseHandle,
            WinHttpConnect => network::WinHttpConnect,
            WinHttpOpen => network::WinHttpOpen,
            WinHttpSetOption => network::WinHttpSetOption,
            WinHttpDetectAutoProxyConfigUrl => network::WinHttpDetectAutoProxyConfigUrl,
            WinHttpGetProxyForUrl => network::WinHttpGetProxyForUrl,
            WinHttpGetProxyForUrlEx => network::WinHttpGetProxyForUrlEx,
            WinHttpGetProxyForUrlEx2 => network::WinHttpGetProxyForUrlEx2,
        );
        entries!(out, "advapi32.dll";
            RegCloseKey => other::RegCloseKey,
            RegOpenKeyExW => other::RegOpenKeyExW,
            RegOpenKeyW => other::RegOpenKeyW,
            RegQueryValueExW => other::RegQueryValueExW,
        );
        entries!(out, "ole32.dll"; CoIncrementMTAUsage => other::CoIncrementMTAUsage);
        crate::ucrt::host(&mut out);
        crate::xaudio2::host(&mut out);
        out
    });
    &ALL
}

#[cfg(test)]
mod tests {
    use super::*;

    fn host(dll: &str, name: &str) -> Option<usize> {
        host_exports().iter().find(|&&(d, n, _)| d.eq_ignore_ascii_case(dll) && n == name).map(|e| e.2)
    }

    #[test]
    fn every_name_sunset_hle_asks_the_host_for_is_listed() {
        let missing: Vec<String> = crate::imports::HLE_HOST
            .iter()
            .flat_map(|&(dll, names)| names.split(' ').map(move |n| (dll, n)))
            .filter(|&(dll, name)| host(dll, name).is_none())
            .map(|(dll, name)| format!("{dll}!{name}"))
            .collect();
        assert!(missing.is_empty(), "sunset-hle would get PROC_NOT_FOUND or panic on: {missing:?}");
        assert!(host("xaudio2_9.dll", "XAudio2Create").is_some());
        // sunset-hle's net test: every override names a host export, and its ordinals the same ones.
        for name in ["WSALookupServiceBeginA", "WSALookupServiceBeginW", "WinHttpDetectAutoProxyConfigUrl", "WinHttpGetProxyForUrl", "WinHttpGetProxyForUrlEx", "WinHttpGetProxyForUrlEx2"] {
            let dll = if name.starts_with("WinHttp") { "winhttp.dll" } else { "ws2_32.dll" };
            assert!(host(dll, name).is_some(), "{name}");
        }
        assert_eq!(host("ws2_32.dll", "#4"), host("ws2_32.dll", "connect"));
    }

    #[test]
    fn host_entries_are_system_v_and_work_as_such() {
        // Called as Sunset calls them: through a System V function pointer.
        let lookup = host("kernel32.dll", "GetFileAttributesW").unwrap();
        // SAFETY: the entry is `extern "system" fn(*const u16) -> u32`.
        let get: extern "system" fn(*const u16) -> u32 = unsafe { std::mem::transmute(lookup) };
        let root: Vec<u16> = "/\0".encode_utf16().collect();
        assert_eq!(get(root.as_ptr()), windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_DIRECTORY);
        let fopen = host("ucrtbase.dll", "fopen").unwrap();
        // SAFETY: the entry is `extern "system" fn(*const u8, *const u8) -> *mut c_void`.
        let fopen: extern "system" fn(*const u8, *const u8) -> *mut c_void = unsafe { std::mem::transmute(fopen) };
        assert!(fopen(c"/proc/self/stat".as_ptr().cast(), c"rb".as_ptr().cast()).is_null().eq(&false));
        // No list entry is guest-only: every host entry differs from the win64 one of the same name.
        for &(dll, name, address) in host_exports() {
            let guest = crate::guest_exports().iter().find(|&&(p, n, _)| n == name && p.eq_ignore_ascii_case(dll)).map(|e| e.2);
            assert_ne!(guest, Some(address), "{dll}!{name} is the win64 entry");
        }
    }
}
