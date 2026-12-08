//! The memory functions the title may import that Sunset itself never
//! calls: served to the title alone (`extern "win64"`, listed by
//! [`crate::guest_exports`], no symbol, so nothing can clash with another
//! lot's), on the same code as [`crate::api`].
#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;

use windows_sys::Win32::Foundation::{HANDLE, HGLOBAL, HLOCAL};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, WIN32_MEMORY_RANGE_ENTRY};
use windows_sys::core::{BOOL, PCSTR};

use crate::api::{self, fail, ours};
use crate::sys::PAGE;
use crate::win::*;
use crate::{heap, virt};

pub(crate) extern "win64" fn VirtualAllocEx(process: HANDLE, at: *const c_void, size: usize, kind: u32, protect: u32) -> *mut c_void {
    if !ours(process, false) {
        return fail(ERROR_INVALID_HANDLE, std::ptr::null_mut());
    }
    api::VirtualAlloc(at, size, kind, protect)
}

pub(crate) extern "win64" fn VirtualFreeEx(process: HANDLE, at: *mut c_void, size: usize, kind: u32) -> BOOL {
    if !ours(process, false) {
        return fail(ERROR_INVALID_HANDLE, 0);
    }
    api::VirtualFree(at, size, kind)
}

pub(crate) extern "win64" fn VirtualProtectEx(process: HANDLE, at: *const c_void, size: usize, new: u32, old: *mut u32) -> BOOL {
    if !ours(process, false) {
        return fail(ERROR_INVALID_HANDLE, 0);
    }
    api::VirtualProtect(at, size, new, old)
}

pub(crate) extern "win64" fn MapViewOfFileEx(section: HANDLE, access: u32, high: u32, low: u32, size: usize, at: *const c_void) -> MEMORY_MAPPED_VIEW_ADDRESS {
    if at.is_null() {
        return api::MapViewOfFile(section, access, high, low, size);
    }
    let protect = crate::section::access_protection(access);
    api::MapViewOfFile3(section, sunset_linux_core::CURRENT_PROCESS as HANDLE, at, (high as u64) << 32 | low as u64, size, 0, protect, std::ptr::null_mut(), 0)
}

pub(crate) extern "win64" fn UnmapViewOfFileEx(at: MEMORY_MAPPED_VIEW_ADDRESS, flags: u32) -> BOOL {
    api::UnmapViewOfFile2(sunset_linux_core::CURRENT_PROCESS as HANDLE, at, flags)
}

pub(crate) extern "win64" fn FlushViewOfFile(at: *const c_void, size: usize) -> BOOL {
    let start = at as usize & !(PAGE - 1);
    let len = if size == 0 { PAGE } else { (at as usize + size).next_multiple_of(PAGE) - start };
    // SAFETY: the caller's view; msync fails cleanly on anything else.
    if unsafe { libc::msync(start as *mut c_void, len, libc::MS_SYNC) } != 0 {
        return fail(ERROR_INVALID_ADDRESS, 0);
    }
    1
}

pub(crate) extern "win64" fn CreateFileMappingA(file: HANDLE, attributes: *const SECURITY_ATTRIBUTES, protect: u32, high: u32, low: u32, name: PCSTR) -> HANDLE {
    // Names are ASCII here: widened as they are.
    let wide: Option<Vec<u16>> = (!name.is_null()).then(|| {
        // SAFETY: a NUL-terminated string of the caller's.
        let bytes = unsafe { std::ffi::CStr::from_ptr(name.cast()) }.to_bytes();
        bytes.iter().map(|&b| b as u16).chain([0]).collect()
    });
    api::CreateFileMappingW(file, attributes, protect, high, low, wide.as_ref().map_or(std::ptr::null(), |w| w.as_ptr()))
}

pub(crate) extern "win64" fn HeapReAlloc(h: HANDLE, flags: u32, p: *const c_void, size: usize) -> *mut c_void {
    match heap::realloc(h as usize, flags, p, size) {
        Ok(q) => q,
        Err(e) => fail(e, std::ptr::null_mut()),
    }
}

pub(crate) extern "win64" fn HeapSize(h: HANDLE, _flags: u32, p: *const c_void) -> usize {
    heap::size(h as usize, p).unwrap_or_else(|e| fail(e, usize::MAX))
}

pub(crate) extern "win64" fn HeapValidate(h: HANDLE, _flags: u32, p: *const c_void) -> BOOL {
    (p.is_null() || heap::size(h as usize, p).is_ok()).into()
}

pub(crate) extern "win64" fn HeapCompact(_h: HANDLE, _flags: u32) -> usize {
    // The largest free block, as far as anyone can tell: the allocator grows.
    64 << 10
}

pub(crate) extern "win64" fn HeapQueryInformation(_h: HANDLE, class: i32, info: *mut c_void, len: usize, returned: *mut usize) -> BOOL {
    // HeapCompatibilityInformation: 2, the low-fragmentation heap.
    if class != 0 {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    if !returned.is_null() {
        // SAFETY: the caller's out-parameter.
        unsafe { returned.write(4) };
    }
    if len < 4 || info.is_null() {
        return fail(ERROR_INSUFFICIENT_BUFFER, 0);
    }
    // SAFETY: room for a ULONG.
    unsafe { info.cast::<u32>().write_unaligned(2) };
    1
}

pub(crate) extern "win64" fn LocalAlloc(flags: u32, size: usize) -> HLOCAL {
    heap::local_alloc(flags, size)
}

pub(crate) extern "win64" fn LocalReAlloc(h: HLOCAL, size: usize, flags: u32) -> HLOCAL {
    heap::local_realloc(h, size, flags)
}

pub(crate) extern "win64" fn LocalSize(h: HLOCAL) -> usize {
    heap::local_size(h)
}

pub(crate) extern "win64" fn LocalLock(h: HLOCAL) -> *mut c_void {
    h
}

pub(crate) extern "win64" fn LocalUnlock(_h: HLOCAL) -> BOOL {
    fail(0, 0)
}

pub(crate) extern "win64" fn LocalFree(h: HLOCAL) -> HLOCAL {
    heap::local_free(h)
}

pub(crate) extern "win64" fn GlobalAlloc(flags: u32, size: usize) -> HGLOBAL {
    heap::local_alloc(flags, size)
}

pub(crate) extern "win64" fn GlobalReAlloc(h: HGLOBAL, size: usize, flags: u32) -> HGLOBAL {
    heap::local_realloc(h, size, flags)
}

pub(crate) extern "win64" fn GlobalSize(h: HGLOBAL) -> usize {
    heap::local_size(h)
}

pub(crate) extern "win64" fn GlobalFree(h: HGLOBAL) -> HGLOBAL {
    heap::local_free(h)
}

pub(crate) extern "win64" fn OfferVirtualMemory(at: *mut c_void, size: usize, _priority: i32) -> u32 {
    virt::offered(at as usize, size).err().unwrap_or(0)
}

pub(crate) extern "win64" fn ReclaimVirtualMemory(at: *const c_void, size: usize) -> u32 {
    virt::offered(at as usize, size).err().unwrap_or(0)
}

pub(crate) extern "win64" fn PrefetchVirtualMemory(process: HANDLE, n: usize, ranges: *const WIN32_MEMORY_RANGE_ENTRY, _flags: u32) -> BOOL {
    if !ours(process, false) {
        return fail(ERROR_INVALID_HANDLE, 0);
    }
    if !ranges.is_null() {
        // SAFETY: the caller's `n` ranges.
        for r in unsafe { std::slice::from_raw_parts(ranges, n) } {
            if let Some((start, end)) = api::pages(r.VirtualAddress as usize, r.NumberOfBytes) {
                let _ = crate::sys::advise(start, end - start, libc::MADV_WILLNEED);
            }
        }
    }
    1
}

pub(crate) extern "win64" fn GetProcessWorkingSetSize(process: HANDLE, least: *mut usize, most: *mut usize) -> BOOL {
    api::GetProcessWorkingSetSizeEx(process, least, most, std::ptr::null_mut())
}

pub(crate) extern "win64" fn SetProcessWorkingSetSize(process: HANDLE, least: usize, most: usize) -> BOOL {
    api::SetProcessWorkingSetSizeEx(process, least, most, 0)
}

pub(crate) extern "win64" fn IsBadReadPtr(p: *const c_void, n: usize) -> BOOL {
    api::bad(p as usize, n, false).into()
}

pub(crate) extern "win64" fn IsBadWritePtr(p: *mut c_void, n: usize) -> BOOL {
    api::bad(p as usize, n, true).into()
}

pub(crate) extern "win64" fn NtReadVirtualMemory(process: HANDLE, base: *const c_void, buffer: *mut c_void, size: usize, read: *mut usize) -> i32 {
    match api::ReadProcessMemory(process, base, buffer, size, read) {
        0 if sunset_linux_core::last_error() == ERROR_INVALID_HANDLE => STATUS_INVALID_HANDLE,
        0 => STATUS_PARTIAL_COPY,
        _ => STATUS_SUCCESS,
    }
}

pub(crate) extern "win64" fn RtlAllocateHeap(h: HANDLE, flags: u32, size: usize) -> *mut c_void {
    heap::alloc(h as usize, flags, size).unwrap_or(std::ptr::null_mut())
}

pub(crate) extern "win64" fn RtlFreeHeap(h: HANDLE, _flags: u32, p: *mut c_void) -> u8 {
    heap::free(h as usize, p).is_ok() as u8
}

pub(crate) extern "win64" fn RtlReAllocateHeap(h: HANDLE, flags: u32, p: *mut c_void, size: usize) -> *mut c_void {
    heap::realloc(h as usize, flags, p, size).unwrap_or(std::ptr::null_mut())
}

pub(crate) extern "win64" fn RtlSizeHeap(h: HANDLE, _flags: u32, p: *const c_void) -> usize {
    heap::size(h as usize, p).unwrap_or(usize::MAX)
}

/// The title's entry points of this crate.
pub(crate) fn exports() -> Vec<(&'static str, &'static str, usize)> {
    const MEMORY: &[&str] = &["kernel32.dll", "kernelbase.dll", "api-ms-win-core-memory-*"];
    const HEAP: &[&str] = &["kernel32.dll", "kernelbase.dll", "api-ms-win-core-heap-*"];
    const LOCAL: &[&str] = &["kernel32.dll", "kernelbase.dll", "api-ms-win-core-heap-*", "api-ms-win-core-misc-*"];
    const THREADS: &[&str] = &["kernel32.dll", "kernelbase.dll", "api-ms-win-core-processthreads-*"];
    const PSAPI: &[&str] = &["kernel32.dll", "kernelbase.dll", "api-ms-win-core-psapi-*"];
    const NTDLL: &[&str] = &["ntdll.dll"];
    let mut all = Vec::new();
    let mut add = |dlls: &[&'static str], name: &'static str, f: usize| {
        for &dll in dlls {
            all.push((dll, name, f));
        }
    };
    add(MEMORY, "VirtualAlloc", api::VirtualAlloc::guest as *const () as usize);
    add(MEMORY, "VirtualAlloc2", api::VirtualAlloc2::guest as *const () as usize);
    add(MEMORY, "VirtualAllocEx", VirtualAllocEx as *const () as usize);
    add(MEMORY, "VirtualFree", api::VirtualFree::guest as *const () as usize);
    add(MEMORY, "VirtualFreeEx", VirtualFreeEx as *const () as usize);
    add(MEMORY, "VirtualProtect", api::VirtualProtect::guest as *const () as usize);
    add(MEMORY, "VirtualProtectEx", VirtualProtectEx as *const () as usize);
    add(MEMORY, "VirtualQuery", api::VirtualQuery::guest as *const () as usize);
    add(MEMORY, "VirtualQueryEx", api::VirtualQueryEx::guest as *const () as usize);
    add(MEMORY, "VirtualLock", api::VirtualLock::guest as *const () as usize);
    add(MEMORY, "VirtualUnlock", api::VirtualUnlock::guest as *const () as usize);
    add(MEMORY, "DiscardVirtualMemory", api::DiscardVirtualMemory::guest as *const () as usize);
    add(MEMORY, "OfferVirtualMemory", OfferVirtualMemory as *const () as usize);
    add(MEMORY, "ReclaimVirtualMemory", ReclaimVirtualMemory as *const () as usize);
    add(MEMORY, "PrefetchVirtualMemory", PrefetchVirtualMemory as *const () as usize);
    add(MEMORY, "CreateFileMappingW", api::CreateFileMappingW::guest as *const () as usize);
    add(MEMORY, "CreateFileMappingA", CreateFileMappingA as *const () as usize);
    add(MEMORY, "MapViewOfFile", api::MapViewOfFile::guest as *const () as usize);
    add(MEMORY, "MapViewOfFileEx", MapViewOfFileEx as *const () as usize);
    add(MEMORY, "MapViewOfFile3", api::MapViewOfFile3::guest as *const () as usize);
    add(MEMORY, "UnmapViewOfFile", api::UnmapViewOfFile::guest as *const () as usize);
    add(MEMORY, "UnmapViewOfFileEx", UnmapViewOfFileEx as *const () as usize);
    add(MEMORY, "UnmapViewOfFile2", api::UnmapViewOfFile2::guest as *const () as usize);
    add(MEMORY, "FlushViewOfFile", FlushViewOfFile as *const () as usize);
    add(MEMORY, "GetWriteWatch", api::GetWriteWatch::guest as *const () as usize);
    add(MEMORY, "ResetWriteWatch", api::ResetWriteWatch::guest as *const () as usize);
    add(MEMORY, "ReadProcessMemory", api::ReadProcessMemory::guest as *const () as usize);
    add(MEMORY, "WriteProcessMemory", api::WriteProcessMemory::guest as *const () as usize);
    add(MEMORY, "GetProcessWorkingSetSizeEx", api::GetProcessWorkingSetSizeEx::guest as *const () as usize);
    add(MEMORY, "SetProcessWorkingSetSizeEx", api::SetProcessWorkingSetSizeEx::guest as *const () as usize);
    add(THREADS, "GetProcessWorkingSetSize", GetProcessWorkingSetSize as *const () as usize);
    add(THREADS, "SetProcessWorkingSetSize", SetProcessWorkingSetSize as *const () as usize);
    add(THREADS, "FlushInstructionCache", api::FlushInstructionCache::guest as *const () as usize);
    add(&["kernel32.dll"], "IsBadReadPtr", IsBadReadPtr as *const () as usize);
    add(&["kernel32.dll"], "IsBadWritePtr", IsBadWritePtr as *const () as usize);
    add(HEAP, "GetProcessHeap", api::GetProcessHeap::guest as *const () as usize);
    add(HEAP, "GetProcessHeaps", api::GetProcessHeaps::guest as *const () as usize);
    add(HEAP, "HeapCreate", api::HeapCreate::guest as *const () as usize);
    add(HEAP, "HeapDestroy", api::HeapDestroy::guest as *const () as usize);
    add(HEAP, "HeapAlloc", api::HeapAlloc::guest as *const () as usize);
    add(HEAP, "HeapReAlloc", HeapReAlloc as *const () as usize);
    add(HEAP, "HeapFree", api::HeapFree::guest as *const () as usize);
    add(HEAP, "HeapSize", HeapSize as *const () as usize);
    add(HEAP, "HeapValidate", HeapValidate as *const () as usize);
    add(HEAP, "HeapCompact", HeapCompact as *const () as usize);
    add(HEAP, "HeapLock", api::HeapLock::guest as *const () as usize);
    add(HEAP, "HeapUnlock", api::HeapUnlock::guest as *const () as usize);
    add(HEAP, "HeapWalk", api::HeapWalk::guest as *const () as usize);
    add(HEAP, "HeapSummary", api::HeapSummary::guest as *const () as usize);
    add(HEAP, "HeapSetInformation", api::HeapSetInformation::guest as *const () as usize);
    add(HEAP, "HeapQueryInformation", HeapQueryInformation as *const () as usize);
    add(LOCAL, "LocalAlloc", LocalAlloc as *const () as usize);
    add(LOCAL, "LocalReAlloc", LocalReAlloc as *const () as usize);
    add(LOCAL, "LocalSize", LocalSize as *const () as usize);
    add(LOCAL, "LocalLock", LocalLock as *const () as usize);
    add(LOCAL, "LocalUnlock", LocalUnlock as *const () as usize);
    add(LOCAL, "LocalFree", LocalFree as *const () as usize);
    add(LOCAL, "GlobalAlloc", GlobalAlloc as *const () as usize);
    add(LOCAL, "GlobalReAlloc", GlobalReAlloc as *const () as usize);
    add(LOCAL, "GlobalSize", GlobalSize as *const () as usize);
    add(LOCAL, "GlobalLock", LocalLock as *const () as usize);
    add(LOCAL, "GlobalUnlock", LocalUnlock as *const () as usize);
    add(LOCAL, "GlobalFree", GlobalFree as *const () as usize);
    add(PSAPI, "K32QueryWorkingSetEx", api::K32QueryWorkingSetEx::guest as *const () as usize);
    add(PSAPI, "K32EmptyWorkingSet", api::K32EmptyWorkingSet::guest as *const () as usize);
    add(&["psapi.dll"], "QueryWorkingSetEx", api::K32QueryWorkingSetEx::guest as *const () as usize);
    add(&["psapi.dll"], "EmptyWorkingSet", api::K32EmptyWorkingSet::guest as *const () as usize);
    for (name, f) in [
        ("NtQueryVirtualMemory", api::NtQueryVirtualMemory::guest as *const () as usize),
        ("ZwQueryVirtualMemory", api::NtQueryVirtualMemory::guest as *const () as usize),
        ("NtWriteVirtualMemory", api::NtWriteVirtualMemory::guest as *const () as usize),
        ("ZwWriteVirtualMemory", api::NtWriteVirtualMemory::guest as *const () as usize),
        ("NtReadVirtualMemory", NtReadVirtualMemory as *const () as usize),
        ("ZwReadVirtualMemory", NtReadVirtualMemory as *const () as usize),
        ("RtlAllocateHeap", RtlAllocateHeap as *const () as usize),
        ("RtlFreeHeap", RtlFreeHeap as *const () as usize),
        ("RtlReAllocateHeap", RtlReAllocateHeap as *const () as usize),
        ("RtlSizeHeap", RtlSizeHeap as *const () as usize),
    ] {
        add(NTDLL, name, f);
    }
    all
}
