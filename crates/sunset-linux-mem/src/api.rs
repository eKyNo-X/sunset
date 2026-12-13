//! The Win32 memory functions: each defined once, as the symbol Sunset's
//! `windows-sys` declarations resolve to (`#[unsafe(no_mangle)] extern
//! "system"`, exactly windows-sys 0.61.2's signature, checked by
//! `tests::signatures_match_windows_sys`), with an `extern "win64"` twin for
//! the title (`<Name>::guest`). Other crates call them as plain Rust
//! (`sunset_linux_mem::VirtualAlloc(..)`): the loader maps images through them, so
//! that one region map describes everything.
//!
//! The symbols are the memory functions Sunset links against: its binary
//! (the link census), and its tests (`VirtualLock` in `ramtrim.rs`,
//! `HeapDestroy` in `xmem.rs`). What else the title imports of this area
//! (`VirtualAllocEx`, `HeapReAlloc`, `LocalAlloc`…) is served to it alone,
//! by [`crate::guest`], so no other lot's symbol can clash with one of these.
#![allow(non_snake_case)]
// Called by Sunset and the title with the pointers the real API trusts.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::ffi::c_void;
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{HANDLE, HLOCAL};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::System::Memory::{
    HEAP_SUMMARY, MEM_ADDRESS_REQUIREMENTS, MEM_EXTENDED_PARAMETER, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS,
    MemExtendedParameterAddressRequirements, MemExtendedParameterMax, PROCESS_HEAP_ENTRY,
};
use windows_sys::core::{BOOL, PCWSTR};

use crate::space::{self, Kind};
pub(crate) use crate::space::pages;
use crate::sys::{self, PAGE};
use crate::virt::Ask;
use crate::win::*;
use crate::{heap, section, virt, watch};

/// The title's twin of a function, in a module of its name: `Name::guest`,
/// the same function with the win64 ABI.
macro_rules! twin {
    ($name:ident($($arg:ident: $ty:ty),*) -> $ret:ty) => {
        #[allow(non_snake_case, dead_code)]
        pub(crate) mod $name {
            #[allow(unused_imports)]
            use super::*;
            pub(crate) extern "win64" fn guest($($arg: $ty),*) -> $ret {
                super::$name($($arg),*)
            }
        }
    };
}

/// Defines each function as Sunset's symbol, with its title twin.
macro_rules! win32 {
    ($(
        $(#[$attr:meta])*
        fn $name:ident($($arg:ident: $ty:ty),* $(,)?) -> $ret:ty $body:block
    )*) => {$(
        $(#[$attr])*
        #[unsafe(no_mangle)]
        pub extern "system" fn $name($($arg: $ty),*) -> $ret $body
        twin!($name($($arg: $ty),*) -> $ret);
    )*};
}



/// Says `error` to `GetLastError` and returns `value`.
pub(crate) fn fail<T>(error: u32, value: T) -> T {
    sunset_linux_core::set_last_error(error);
    value
}

/// `TRUE`, or `FALSE` with the error said.
fn boolean(r: Win<()>) -> BOOL {
    match r {
        Ok(()) => 1,
        Err(e) => fail(e, 0),
    }
}

/// Whether `process` is this process (`null_ok`: null stands for it too, as
/// for the `…2`/`…3` functions). Memory of another process is not ours.
pub(crate) fn ours(process: HANDLE, null_ok: bool) -> bool {
    let h = process as usize;
    h == sunset_linux_core::CURRENT_PROCESS || (null_ok && h == 0) || sunset_linux_core::kind(h) == Some("process")
}

/// The address requirements among `MEM_EXTENDED_PARAMETER`s: lowest,
/// highest, alignment (0s: none). Other kinds (NUMA node, attributes) are
/// taken and change nothing here.
fn requirements(params: *mut MEM_EXTENDED_PARAMETER, count: u32) -> Win<(usize, usize, usize)> {
    if params.is_null() || count == 0 {
        return Ok((0, 0, 0));
    }
    let mut found = (0, 0, 0);
    // SAFETY: the caller passes `count` parameters.
    for p in unsafe { std::slice::from_raw_parts(params, count as usize) } {
        let kind = (p.Anonymous1._bitfield & 0xff) as i32;
        if kind == 0 || kind >= MemExtendedParameterMax {
            return Err(ERROR_INVALID_PARAMETER);
        }
        if kind == MemExtendedParameterAddressRequirements {
            // SAFETY: this kind's union member is a pointer to the requirements.
            let r = unsafe { p.Anonymous2.Pointer }.cast::<MEM_ADDRESS_REQUIREMENTS>();
            if r.is_null() {
                return Err(ERROR_INVALID_PARAMETER);
            }
            // SAFETY: the caller's structure.
            let r = unsafe { r.read() };
            if r.Alignment != 0 && !r.Alignment.is_power_of_two() {
                return Err(ERROR_INVALID_PARAMETER);
            }
            found = (r.LowestStartingAddress as usize, r.HighestEndingAddress as usize, r.Alignment);
        }
    }
    Ok(found)
}

fn alloc(ask: Ask) -> *mut c_void {
    match virt::alloc(&ask) {
        Ok(at) => at as *mut c_void,
        Err(e) => fail(e, std::ptr::null_mut()),
    }
}

fn query(at: *const c_void, out: *mut MEMORY_BASIC_INFORMATION, len: usize) -> usize {
    const ERROR_BAD_LENGTH: u32 = 24;
    if len < size_of::<MEMORY_BASIC_INFORMATION>() {
        return fail(ERROR_BAD_LENGTH, 0);
    }
    let info = space::query(&space::read(), at as usize);
    match info {
        Ok(info) => {
            // SAFETY: the caller's room for one structure (checked above).
            unsafe { out.write(info) };
            size_of::<MEMORY_BASIC_INFORMATION>()
        }
        Err(e) => fail(e, 0),
    }
}

fn view(r: Win<usize>) -> MEMORY_MAPPED_VIEW_ADDRESS {
    match r {
        Ok(at) => MEMORY_MAPPED_VIEW_ADDRESS { Value: at as *mut c_void },
        Err(e) => fail(e, MEMORY_MAPPED_VIEW_ADDRESS { Value: std::ptr::null_mut() }),
    }
}

/// The section behind a handle.
fn section_of(h: HANDLE) -> Win<std::sync::Arc<section::Section>> {
    sunset_linux_core::get_as::<section::Section>(h as usize).ok_or(ERROR_INVALID_HANDLE)
}

/// A copy between our memory and our memory through the kernel: the count,
/// or the error.
fn copy(write: bool, process: HANDLE, remote: usize, local: usize, len: usize, done: *mut usize) -> Win<()> {
    if !ours(process, false) {
        return Err(ERROR_INVALID_HANDLE);
    }
    let n = sys::copy_through_kernel(write, remote, local, len).unwrap_or(0);
    if !done.is_null() {
        // SAFETY: the caller's out-parameter.
        unsafe { done.write(n) };
    }
    if n == len { Ok(()) } else { Err(ERROR_PARTIAL_COPY) }
}

/// The working-set limits (`SetProcessWorkingSetSizeEx` keeps what it is
/// told: Linux has no such limit). Windows' defaults.
static WORKING_SET: Mutex<(usize, usize, u32)> = Mutex::new((
    204_800,
    1_413_120,
    windows_sys::Win32::System::Memory::QUOTA_LIMITS_HARDWS_MIN_DISABLE | windows_sys::Win32::System::Memory::QUOTA_LIMITS_HARDWS_MAX_DISABLE,
));

/// `PSAPI_WORKING_SET_EX_BLOCK` of the page at `at`: valid (in memory),
/// share count, protection, shared, locked.
fn working_set_flags(at: usize) -> usize {
    let mut entry = [0u64];
    if !sys::page_flags(at, &mut entry) {
        return 0;
    }
    let e = entry[0];
    let shared = (e >> 61 & 1) as usize;
    if e >> 63 & 1 == 0 {
        return shared << 15;
    }
    let space = space::read();
    let protect = match space.find(at) {
        Some((base, a)) => space::live(at, a.runs.at(at - base).2).protect,
        None => sys::vma_from(at).filter(|v| v.start <= at).map_or(0, space::vma_protect),
    } as usize;
    let page = at & !(PAGE - 1);
    let locked = space.all_locked(page, page + PAGE) as usize;
    let share_count = if e >> 56 & 1 != 0 { 1 } else { 2 };
    1 | share_count << 1 | (protect & 0x7ff) << 4 | shared << 15 | locked << 22
}

/// `MEMORY_REGION_INFORMATION` (ntddk), what classes 3 and 7 answer.
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct RegionInformation {
    allocation_base: usize,
    allocation_protect: u32,
    region_type: u32,
    region_size: usize,
    commit_size: usize,
    partition_id: usize,
    node_preference: usize,
}

fn region_information(at: usize) -> Option<RegionInformation> {
    const PRIVATE: u32 = 1;
    const MAPPED_DATA_FILE: u32 = 1 << 1;
    const MAPPED_IMAGE: u32 = 1 << 2;
    const MAPPED_PAGE_FILE: u32 = 1 << 3;
    const PLACEHOLDER: u32 = 1 << 8;
    const WRITE_WATCH: u32 = 1 << 10;
    let space = space::read();
    if let Some((base, a)) = space.find(at) {
        let kind = match &a.kind {
            _ if a.image => MAPPED_IMAGE,
            Kind::Private => PRIVATE,
            Kind::Placeholder => PRIVATE | PLACEHOLDER,
            Kind::View(v) if v.section.file => MAPPED_DATA_FILE,
            Kind::View(_) => MAPPED_PAGE_FILE,
        };
        let watched = if a.watch != space::Watch::No { WRITE_WATCH } else { 0 };
        return Some(RegionInformation {
            allocation_base: base,
            allocation_protect: a.protect,
            region_type: kind | watched,
            region_size: a.size,
            commit_size: a.runs.committed(),
            ..Default::default()
        });
    }
    let v = sys::vma_from(at).filter(|v| v.start <= at)?;
    let kind = match (v.file, v.flags & sys::VMA_SHARED != 0) {
        (false, false) => PRIVATE,
        (false, true) => MAPPED_PAGE_FILE,
        (true, true) => MAPPED_DATA_FILE,
        (true, false) => MAPPED_IMAGE,
    };
    Some(RegionInformation {
        allocation_base: v.start,
        allocation_protect: space::vma_protect(v),
        region_type: kind,
        region_size: v.end - v.start,
        commit_size: v.end - v.start,
        ..Default::default()
    })
}

win32! {
    /// In this process only (larp main exports it to the title from its kernel module).
    fn VirtualAllocEx(_process: HANDLE, lpaddress: *const c_void, dwsize: usize, flallocationtype: u32, flprotect: u32) -> *mut c_void {
        alloc(Ask { at: lpaddress as usize, size: dwsize, kind: flallocationtype, protect: flprotect, ..Default::default() })
    }

    fn VirtualAlloc(lpaddress: *const c_void, dwsize: usize, flallocationtype: u32, flprotect: u32) -> *mut c_void {
        alloc(Ask { at: lpaddress as usize, size: dwsize, kind: flallocationtype, protect: flprotect, ..Default::default() })
    }

    fn VirtualAlloc2(
        process: HANDLE,
        baseaddress: *const c_void,
        size: usize,
        allocationtype: u32,
        pageprotection: u32,
        extendedparameters: *mut MEM_EXTENDED_PARAMETER,
        parametercount: u32,
    ) -> *mut c_void {
        if !ours(process, true) {
            return fail(ERROR_INVALID_HANDLE, std::ptr::null_mut());
        }
        let (lowest, highest, align) = match requirements(extendedparameters, parametercount) {
            Ok(r) => r,
            Err(e) => return fail(e, std::ptr::null_mut()),
        };
        let at = baseaddress as usize;
        if at != 0 && (lowest, highest, align) != (0, 0, 0) {
            return fail(ERROR_INVALID_PARAMETER, std::ptr::null_mut());
        }
        alloc(Ask { at, size, kind: allocationtype, protect: pageprotection, lowest, highest, align })
    }

    fn VirtualFree(lpaddress: *mut c_void, dwsize: usize, dwfreetype: u32) -> BOOL {
        boolean(virt::free(lpaddress as usize, dwsize, dwfreetype))
    }

    fn VirtualProtect(lpaddress: *const c_void, dwsize: usize, flnewprotect: u32, lpfloldprotect: *mut u32) -> BOOL {
        if lpfloldprotect.is_null() {
            return fail(ERROR_NOACCESS, 0);
        }
        match virt::protect(lpaddress as usize, dwsize, flnewprotect) {
            Ok(old) => {
                // SAFETY: the caller's out-parameter.
                unsafe { lpfloldprotect.write(old) };
                1
            }
            Err(e) => fail(e, 0),
        }
    }

    fn VirtualQuery(lpaddress: *const c_void, lpbuffer: *mut MEMORY_BASIC_INFORMATION, dwlength: usize) -> usize {
        query(lpaddress, lpbuffer, dwlength)
    }

    fn VirtualQueryEx(hprocess: HANDLE, lpaddress: *const c_void, lpbuffer: *mut MEMORY_BASIC_INFORMATION, dwlength: usize) -> usize {
        if !ours(hprocess, false) {
            return fail(ERROR_INVALID_HANDLE, 0);
        }
        query(lpaddress, lpbuffer, dwlength)
    }

    fn VirtualLock(lpaddress: *const c_void, dwsize: usize) -> BOOL {
        boolean(virt::lock(lpaddress as usize, dwsize))
    }

    fn VirtualUnlock(lpaddress: *const c_void, dwsize: usize) -> BOOL {
        boolean(virt::unlock(lpaddress as usize, dwsize))
    }

    fn DiscardVirtualMemory(virtualaddress: *mut c_void, size: usize) -> u32 {
        match virt::discard(virtualaddress as usize, size) {
            Ok(()) => 0,
            Err(e) => e,
        }
    }

    fn FlushInstructionCache(hprocess: HANDLE, lpbaseaddress: *const c_void, dwsize: usize) -> BOOL {
        let _ = (lpbaseaddress, dwsize);
        if !ours(hprocess, false) {
            return fail(ERROR_INVALID_HANDLE, 0);
        }
        // x86-64 keeps its instruction caches coherent with stores; a
        // serialising fence is all a cross-modifying writer needs here.
        std::sync::atomic::fence(std::sync::atomic::Ordering::SeqCst);
        1
    }

    fn CreateFileMappingW(
        hfile: HANDLE,
        lpfilemappingattributes: *const SECURITY_ATTRIBUTES,
        flprotect: u32,
        dwmaximumsizehigh: u32,
        dwmaximumsizelow: u32,
        lpname: PCWSTR,
    ) -> HANDLE {
        let _ = lpfilemappingattributes;
        let name = (!lpname.is_null()).then(|| {
            // SAFETY: a NUL-terminated wide string of the caller's.
            let len = (0..).take_while(|&i| unsafe { *lpname.add(i) } != 0).count();
            // SAFETY: `len` characters before the NUL.
            unsafe { std::slice::from_raw_parts(lpname, len) }.to_vec()
        });
        let size = (dwmaximumsizehigh as u64) << 32 | dwmaximumsizelow as u64;
        match section::create(hfile as usize, flprotect, size, name) {
            Ok((h, existed)) => {
                sunset_linux_core::set_last_error(if existed { ERROR_ALREADY_EXISTS } else { 0 });
                h as HANDLE
            }
            Err(e) => fail(e, std::ptr::null_mut()),
        }
    }

    fn MapViewOfFile(
        hfilemappingobject: HANDLE,
        dwdesiredaccess: u32,
        dwfileoffsethigh: u32,
        dwfileoffsetlow: u32,
        dwnumberofbytestomap: usize,
    ) -> MEMORY_MAPPED_VIEW_ADDRESS {
        view(section_of(hfilemappingobject).and_then(|section| {
            section::map_view(section::MapAsk {
                section,
                at: 0,
                offset: (dwfileoffsethigh as u64) << 32 | dwfileoffsetlow as u64,
                size: dwnumberofbytestomap,
                replace: false,
                protect: section::access_protection(dwdesiredaccess),
                lowest: 0,
                highest: 0,
                align: 0,
            })
        }))
    }

    fn MapViewOfFile3(
        filemapping: HANDLE,
        process: HANDLE,
        baseaddress: *const c_void,
        offset: u64,
        viewsize: usize,
        allocationtype: u32,
        pageprotection: u32,
        extendedparameters: *mut MEM_EXTENDED_PARAMETER,
        parametercount: u32,
    ) -> MEMORY_MAPPED_VIEW_ADDRESS {
        if !ours(process, true) {
            return view(Err(ERROR_INVALID_HANDLE));
        }
        if allocationtype & !(MEM_REPLACE_PLACEHOLDER | MEM_RESERVE | MEM_LARGE_PAGES) != 0 {
            return view(Err(ERROR_INVALID_PARAMETER));
        }
        let replace = allocationtype & MEM_REPLACE_PLACEHOLDER != 0;
        view(requirements(extendedparameters, parametercount).and_then(|(lowest, highest, align)| {
            section::map_view(section::MapAsk {
                section: section_of(filemapping)?,
                at: baseaddress as usize,
                offset,
                size: viewsize,
                replace,
                protect: pageprotection,
                lowest,
                highest,
                align,
            })
        }))
    }

    fn UnmapViewOfFile(lpbaseaddress: MEMORY_MAPPED_VIEW_ADDRESS) -> BOOL {
        boolean(section::unmap_view(lpbaseaddress.Value as usize, false))
    }

    fn UnmapViewOfFile2(process: HANDLE, baseaddress: MEMORY_MAPPED_VIEW_ADDRESS, unmapflags: u32) -> BOOL {
        const MEM_UNMAP_WITH_TRANSIENT_BOOST: u32 = 1;
        if !ours(process, true) {
            return fail(ERROR_INVALID_HANDLE, 0);
        }
        if unmapflags & !(MEM_PRESERVE_PLACEHOLDER | MEM_UNMAP_WITH_TRANSIENT_BOOST) != 0 {
            return fail(ERROR_INVALID_PARAMETER, 0);
        }
        boolean(section::unmap_view(baseaddress.Value as usize, unmapflags & MEM_PRESERVE_PLACEHOLDER != 0))
    }

    fn GetWriteWatch(
        dwflags: u32,
        lpbaseaddress: *const c_void,
        dwregionsize: usize,
        lpaddresses: *mut *mut c_void,
        lpdwcount: *mut usize,
        lpdwgranularity: *mut u32,
    ) -> u32 {
        if dwflags & !WRITE_WATCH_FLAG_RESET != 0 || lpaddresses.is_null() || lpdwcount.is_null() || lpdwgranularity.is_null() {
            return fail(ERROR_INVALID_PARAMETER, u32::MAX);
        }
        // SAFETY: the caller's in/out count.
        let room = unsafe { lpdwcount.read() };
        match watch::written(dwflags & WRITE_WATCH_FLAG_RESET != 0, lpbaseaddress as usize, dwregionsize, lpaddresses, room) {
            Ok(n) => {
                // SAFETY: the caller's out-parameters.
                unsafe {
                    lpdwcount.write(n);
                    lpdwgranularity.write(PAGE as u32);
                }
                0
            }
            Err(e) => fail(e, u32::MAX),
        }
    }

    fn ResetWriteWatch(lpbaseaddress: *const c_void, dwregionsize: usize) -> u32 {
        match watch::reset(lpbaseaddress as usize, dwregionsize) {
            Ok(()) => 0,
            Err(e) => fail(e, u32::MAX),
        }
    }

    fn GetProcessHeap() -> HANDLE {
        heap::process() as HANDLE
    }

    fn GetProcessHeaps(numberofheaps: u32, processheaps: *mut HANDLE) -> u32 {
        heap::heaps(processheaps, numberofheaps as usize) as u32
    }

    fn HeapCreate(floptions: u32, dwinitialsize: usize, dwmaximumsize: usize) -> HANDLE {
        heap::create(floptions, dwinitialsize, dwmaximumsize) as HANDLE
    }

    fn HeapDestroy(hheap: HANDLE) -> BOOL {
        boolean(heap::destroy(hheap as usize))
    }

    fn HeapAlloc(hheap: HANDLE, dwflags: u32, dwbytes: usize) -> *mut c_void {
        match heap::alloc(hheap as usize, dwflags, dwbytes) {
            Ok(p) => p,
            Err(e) => fail(e, std::ptr::null_mut()),
        }
    }

    fn HeapFree(hheap: HANDLE, dwflags: u32, lpmem: *const c_void) -> BOOL {
        let _ = dwflags;
        boolean(heap::free(hheap as usize, lpmem))
    }

    fn HeapLock(hheap: HANDLE) -> BOOL {
        boolean(heap::lock(hheap as usize))
    }

    fn HeapUnlock(hheap: HANDLE) -> BOOL {
        boolean(heap::unlock(hheap as usize))
    }

    fn HeapWalk(hheap: HANDLE, lpentry: *mut PROCESS_HEAP_ENTRY) -> BOOL {
        if lpentry.is_null() {
            return fail(ERROR_INVALID_PARAMETER, 0);
        }
        // SAFETY: the caller's walk state.
        boolean(heap::walk(hheap as usize, unsafe { &mut *lpentry }))
    }

    fn HeapSummary(hheap: HANDLE, dwflags: u32, lpsummary: *mut HEAP_SUMMARY) -> BOOL {
        let _ = dwflags;
        if lpsummary.is_null() {
            return fail(ERROR_INVALID_PARAMETER, 0);
        }
        // SAFETY: the caller's structure.
        boolean(heap::summary(hheap as usize, unsafe { &mut *lpsummary }))
    }

    fn HeapSetInformation(heaphandle: HANDLE, heapinformationclass: i32, heapinformation: *const c_void, heapinformationlength: usize) -> BOOL {
        let _ = (heaphandle, heapinformation, heapinformationlength);
        boolean(heap::set_information(heapinformationclass))
    }

    fn LocalFree(hmem: HLOCAL) -> HLOCAL {
        heap::local_free(hmem)
    }

    /// The two without flags (larp main's memory saver), as their `Ex` forms.
    fn GetProcessWorkingSetSize(hprocess: HANDLE, lpminimumworkingsetsize: *mut usize, lpmaximumworkingsetsize: *mut usize) -> BOOL {
        // SAFETY: the caller's out-parameters, passed on.
        unsafe { GetProcessWorkingSetSizeEx(hprocess, lpminimumworkingsetsize, lpmaximumworkingsetsize, std::ptr::null_mut()) }
    }

    fn SetProcessWorkingSetSize(hprocess: HANDLE, dwminimumworkingsetsize: usize, dwmaximumworkingsetsize: usize) -> BOOL {
        // SAFETY: plain values.
        unsafe { SetProcessWorkingSetSizeEx(hprocess, dwminimumworkingsetsize, dwmaximumworkingsetsize, 0) }
    }

    fn GetProcessWorkingSetSizeEx(hprocess: HANDLE, lpminimumworkingsetsize: *mut usize, lpmaximumworkingsetsize: *mut usize, flags: *mut u32) -> BOOL {
        if !ours(hprocess, false) {
            return fail(ERROR_INVALID_HANDLE, 0);
        }
        let (least, most, f) = *WORKING_SET.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the caller's out-parameters (null ones are skipped).
        unsafe {
            if !lpminimumworkingsetsize.is_null() {
                lpminimumworkingsetsize.write(least);
            }
            if !lpmaximumworkingsetsize.is_null() {
                lpmaximumworkingsetsize.write(most);
            }
            if !flags.is_null() {
                flags.write(f);
            }
        }
        1
    }

    fn SetProcessWorkingSetSizeEx(hprocess: HANDLE, dwminimumworkingsetsize: usize, dwmaximumworkingsetsize: usize, flags: u32) -> BOOL {
        if !ours(hprocess, false) {
            return fail(ERROR_INVALID_HANDLE, 0);
        }
        // (-1, -1): trim the working set, which the kernel does by itself here.
        if (dwminimumworkingsetsize, dwmaximumworkingsetsize) == (usize::MAX, usize::MAX) {
            return 1;
        }
        if dwminimumworkingsetsize > dwmaximumworkingsetsize || flags & !0xf != 0 {
            return fail(ERROR_INVALID_PARAMETER, 0);
        }
        *WORKING_SET.lock().unwrap_or_else(|e| e.into_inner()) = (dwminimumworkingsetsize, dwmaximumworkingsetsize, flags);
        1
    }

    fn K32QueryWorkingSetEx(hprocess: HANDLE, pv: *mut c_void, cb: u32) -> BOOL {
        if !ours(hprocess, false) {
            return fail(ERROR_INVALID_HANDLE, 0);
        }
        let entries = pv.cast::<[usize; 2]>();
        for k in 0..cb as usize / 16 {
            // SAFETY: the caller's array of `cb / 16` entries: an address,
            // then the flags to fill.
            unsafe {
                let at = (*entries.add(k))[0];
                (*entries.add(k))[1] = working_set_flags(at);
            }
        }
        1
    }

    fn K32EmptyWorkingSet(hprocess: HANDLE) -> BOOL {
        // The kernel trims by itself; nothing is pushed out on request.
        if !ours(hprocess, false) {
            return fail(ERROR_INVALID_HANDLE, 0);
        }
        1
    }

    fn ReadProcessMemory(hprocess: HANDLE, lpbaseaddress: *const c_void, lpbuffer: *mut c_void, nsize: usize, lpnumberofbytesread: *mut usize) -> BOOL {
        boolean(copy(false, hprocess, lpbaseaddress as usize, lpbuffer as usize, nsize, lpnumberofbytesread))
    }

    fn WriteProcessMemory(hprocess: HANDLE, lpbaseaddress: *const c_void, lpbuffer: *const c_void, nsize: usize, lpnumberofbyteswritten: *mut usize) -> BOOL {
        boolean(copy(true, hprocess, lpbaseaddress as usize, lpbuffer as usize, nsize, lpnumberofbyteswritten))
    }

    /// `ntdll`'s write into a process's memory (Sunset declares it by hand):
    /// negative when a page of the range is missing or not writable, and no
    /// protection is changed.
    fn NtWriteVirtualMemory(process: *mut c_void, base: *mut c_void, buffer: *const c_void, size: usize, written: *mut usize) -> i32 {
        match copy(true, process, base as usize, buffer as usize, size, written) {
            Ok(()) => STATUS_SUCCESS,
            Err(ERROR_INVALID_HANDLE) => STATUS_INVALID_HANDLE,
            Err(_) => STATUS_PARTIAL_COPY,
        }
    }

    /// `ntdll`'s query of the address space (Sunset declares it by hand):
    /// classes 0 (`MemoryBasicInformation`), 3 and 7 (`MemoryRegionInformation`,
    /// `…Ex`, which name placeholders).
    fn NtQueryVirtualMemory(process: *mut c_void, at: *const c_void, class: u32, out: *mut c_void, len: usize, returned: *mut usize) -> i32 {
        const BASIC: u32 = 0;
        const REGION: u32 = 3;
        const REGION_EX: u32 = 7;
        if !ours(process, false) {
            return STATUS_INVALID_HANDLE;
        }
        let put = |bytes: &[u8]| {
            // SAFETY: the caller's room of `len` bytes (checked by the caller of `put`).
            unsafe {
                std::ptr::copy_nonoverlapping(bytes.as_ptr(), out.cast::<u8>(), bytes.len());
                if !returned.is_null() {
                    returned.write(bytes.len());
                }
            }
        };
        match class {
            BASIC => {
                if len < size_of::<MEMORY_BASIC_INFORMATION>() {
                    return STATUS_INFO_LENGTH_MISMATCH;
                }
                // (The map's lock is let go before the caller's room is written.)
                let info = space::query(&space::read(), at as usize);
                match info {
                    Ok(info) => {
                        // SAFETY: plain data, read as its bytes.
                        put(unsafe { std::slice::from_raw_parts((&raw const info).cast::<u8>(), size_of_val(&info)) });
                        STATUS_SUCCESS
                    }
                    Err(_) => STATUS_INVALID_PARAMETER,
                }
            }
            REGION | REGION_EX => {
                // (The first version of the structure ends before the partition.)
                if len < 32 {
                    return STATUS_INFO_LENGTH_MISMATCH;
                }
                let Some(info) = region_information(at as usize) else { return STATUS_INVALID_ADDRESS };
                // SAFETY: plain data, read as its bytes.
                let bytes = unsafe { std::slice::from_raw_parts((&raw const info).cast::<u8>(), size_of_val(&info)) };
                put(&bytes[..len.min(bytes.len())]);
                STATUS_SUCCESS
            }
            _ => STATUS_INVALID_INFO_CLASS,
        }
    }
}

/// Whether `[at, at + len)` reads (`write`: writes) without a fault: the
/// kernel's answer, page by page (`IsBadReadPtr`, `IsBadWritePtr`); a guard
/// page is no access to the kernel, so it is bad and keeps its guard.
pub(crate) fn bad(at: usize, len: usize, write: bool) -> bool {
    if len == 0 {
        return false;
    }
    let Some((start, end)) = pages(at, len) else { return true };
    let mut page = start;
    let mut buf = [0u8; 1];
    while page < end {
        let probe = page.max(at);
        let n = if write {
            // A read first, then the same byte written back: nothing changes.
            sys::copy_through_kernel(false, probe, buf.as_mut_ptr() as usize, 1)
                .and_then(|_| sys::copy_through_kernel(true, probe, buf.as_ptr() as usize, 1))
        } else {
            sys::copy_through_kernel(false, probe, buf.as_mut_ptr() as usize, 1)
        };
        if n.unwrap_or(0) != 1 {
            return true;
        }
        page += PAGE;
    }
    false
}
