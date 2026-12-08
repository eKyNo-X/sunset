//! System information: processors and their topology, CPU sets, memory,
//! process statistics, versions, firmware tables, performance counters,
//! power requests and process priority.
//!
//! The topology is read once from `/sys/devices/system/cpu` (siblings,
//! packages, caches) and `/sys/devices/system/node`: the real one. On this
//! i9-12900K that is 8 P-cores with two threads each (logical processors
//! 0-15) and 8 E-cores (16-23), an L2 per P-core and per four E-cores and
//! one L3. Hybrid processors list their kinds in `/sys/devices/cpu_core` and
//! `/sys/devices/cpu_atom`; P-cores get efficiency class 1 and E-cores 0,
//! as Windows gives them (higher is faster), and a processor of one kind is
//! all class 0. `sunset-gpu/src/cores.rs` places its threads from these.
//!
//! CPU sets: set `0x100 + n` is logical processor `n` ([`CPU_SET_BASE`], as
//! Windows numbers them). `SetProcessDefaultCpuSets` sets the affinity of
//! every thread of the process (`/proc/self/task`); new threads inherit it
//! from the thread that makes them. shortcut: a thread `sunset-linux-rt` gave
//! sets of its own (`SetThreadSelectedCpuSets`) is moved too; Windows would
//! leave it.
//!
//! Memory: Linux overcommits, so its "committed" total says nothing about
//! what can still be allocated. The commit limit is reported as memory plus
//! swap and the commit charge as what is in use (memory not available, plus
//! swap used), so Sunset's headroom checks (`ahead.rs`, `residency.rs`)
//! read what is really left.
//!
//! The version is Windows 11 24H2 (10.0.26100), the build the Windows
//! measurements ran on; `sunset-gpu/src/resource.rs` gates on it, and
//! `SUNSET_WINDOWS_BUILD` still overrides it there.

use std::ffi::c_void;
use std::sync::{Arc, LazyLock, Mutex};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Performance::{PDH_FMT_COUNTERVALUE, PDH_FMT_DOUBLE, PDH_FMT_LARGE, PDH_FMT_LONG};
use windows_sys::Win32::System::ProcessStatus::{PERFORMANCE_INFORMATION, PROCESS_MEMORY_COUNTERS};
use windows_sys::Win32::System::SystemInformation::*;
use windows_sys::Win32::System::Threading::*;

use crate::files::filetime;
use crate::{Handle, KERNEL, exports, fail, put, set_error, win32};

// Constants of windows-sys modules outside the workspace's features.
const PROCESSOR_AMD_X8664: u32 = 8664;
const LTP_PC_SMT: u8 = 1;
const ES_CONTINUOUS: u32 = 0x8000_0000;
const VER_PLATFORM_WIN32_NT: u32 = 2;

/// `IsProcessorFeaturePresent`'s numbers (winnt.h), here so a missing name
/// cannot turn a match arm into a catch-all binding.
mod pf {
    pub const COMPARE_EXCHANGE_DOUBLE: u32 = 2;
    pub const MMX: u32 = 3;
    pub const XMMI: u32 = 6;
    pub const RDTSC: u32 = 8;
    pub const PAE: u32 = 9;
    pub const XMMI64: u32 = 10;
    pub const NX: u32 = 12;
    pub const SSE3: u32 = 13;
    pub const COMPARE_EXCHANGE128: u32 = 14;
    pub const COMPARE64_EXCHANGE128: u32 = 15;
    pub const XSAVE: u32 = 17;
    pub const SLAT: u32 = 20;
    pub const FASTFAIL: u32 = 23;
    pub const RDRAND: u32 = 28;
    pub const RDTSCP: u32 = 32;
    pub const SSSE3: u32 = 36;
    pub const SSE4_1: u32 = 37;
    pub const SSE4_2: u32 = 38;
    pub const AVX: u32 = 39;
    pub const AVX2: u32 = 40;
    pub const AVX512F: u32 = 41;
    pub const ERMS: u32 = 42;
}

/// The id of CPU set 0 (logical processor 0); set ids are this plus the
/// logical processor's index, as on Windows. `sunset-linux-rt`'s
/// `SetThreadSelectedCpuSets` maps them with [`cpu_of_set`].
pub const CPU_SET_BASE: u32 = 0x100;

/// The logical processor (Linux CPU number) of a CPU set id.
pub fn cpu_of_set(id: u32) -> Option<usize> {
    let cpu = id.checked_sub(CPU_SET_BASE)? as usize;
    topology().cpus.iter().any(|c| c.index == cpu).then_some(cpu)
}

/// One logical processor.
#[derive(Debug, Clone)]
pub(crate) struct Cpu {
    pub(crate) index: usize,
    /// The first logical processor of its core.
    pub(crate) core: usize,
    pub(crate) package: usize,
    pub(crate) node: usize,
    /// Efficiency class: higher is faster.
    pub(crate) class: u8,
    /// The first logical processor under its last-level cache.
    pub(crate) llc: usize,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Cache {
    pub(crate) level: u8,
    /// `CacheUnified`, `CacheInstruction`, `CacheData`.
    pub(crate) kind: i32,
    pub(crate) size: u32,
    pub(crate) ways: u8,
    pub(crate) line: u16,
    pub(crate) mask: u64,
}

#[derive(Debug, Default)]
pub(crate) struct Topology {
    pub(crate) cpus: Vec<Cpu>,
    pub(crate) caches: Vec<Cache>,
}

/// A CPU list (`0-3,8,10-11`).
pub(crate) fn parse_list(text: &str) -> Vec<usize> {
    let mut out = Vec::new();
    for part in text.trim().split(',').filter(|p| !p.is_empty()) {
        match part.split_once('-') {
            Some((a, b)) => {
                if let (Ok(a), Ok(b)) = (a.trim().parse::<usize>(), b.trim().parse::<usize>()) {
                    out.extend(a..=b);
                }
            }
            None => out.extend(part.trim().parse::<usize>().ok()),
        }
    }
    out
}

fn mask_of(cpus: &[usize]) -> u64 {
    cpus.iter().filter(|&&c| c < 64).fold(0, |m, &c| m | 1 << c)
}

fn read(path: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

/// The topology under `root` (`/sys/devices` on a real system; a copy in tests).
pub(crate) fn read_topology(root: &str) -> Topology {
    let cpu_dir = format!("{root}/system/cpu");
    let mut online = read(&format!("{cpu_dir}/online")).map(|t| parse_list(&t)).unwrap_or_default();
    if online.is_empty() {
        let n = std::thread::available_parallelism().map_or(1, |n| n.get());
        online = (0..n).collect();
        let cpus = online.iter().map(|&i| Cpu { index: i, core: i, package: 0, node: 0, class: 0, llc: 0 }).collect();
        return Topology { cpus, caches: Vec::new() };
    }
    let big = read(&format!("{root}/cpu_core/cpus")).map(|t| parse_list(&t));
    let little = read(&format!("{root}/cpu_atom/cpus")).map(|t| parse_list(&t));
    let hybrid = big.is_some() && little.as_ref().is_some_and(|l| !l.is_empty());
    let mut nodes: Vec<(usize, Vec<usize>)> = Vec::new();
    if let Ok(dir) = std::fs::read_dir(format!("{root}/system/node")) {
        for e in dir.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if let Some(n) = name.strip_prefix("node").and_then(|n| n.parse::<usize>().ok())
                && let Some(list) = read(&format!("{root}/system/node/{name}/cpulist"))
            {
                nodes.push((n, parse_list(&list)));
            }
        }
    }
    let mut cpus = Vec::new();
    let mut caches: Vec<Cache> = Vec::new();
    for &i in &online {
        let base = format!("{cpu_dir}/cpu{i}");
        let siblings = read(&format!("{base}/topology/thread_siblings_list")).map(|t| parse_list(&t)).unwrap_or_else(|| vec![i]);
        let package = read(&format!("{base}/topology/physical_package_id")).and_then(|t| t.trim().parse().ok()).unwrap_or(0);
        let node = nodes.iter().find(|(_, l)| l.contains(&i)).map_or(0, |(n, _)| *n);
        let class = u8::from(hybrid && big.as_ref().is_some_and(|b| b.contains(&i)));
        let mut llc = (0u8, i);
        for k in 0..8 {
            let idx = format!("{base}/cache/index{k}");
            let Some(level) = read(&format!("{idx}/level")).and_then(|t| t.trim().parse::<u8>().ok()) else { break };
            let kind = match read(&format!("{idx}/type")).as_deref().map(str::trim) {
                Some("Data") => CacheData,
                Some("Instruction") => CacheInstruction,
                _ => CacheUnified,
            };
            let size = read(&format!("{idx}/size")).map_or(0, |t| {
                let t = t.trim();
                let (n, unit) = t.split_at(t.find(|c: char| !c.is_ascii_digit()).unwrap_or(t.len()));
                n.parse::<u32>().unwrap_or(0) * match unit {
                    "K" => 1024,
                    "M" => 1 << 20,
                    _ => 1,
                }
            });
            let shared = read(&format!("{idx}/shared_cpu_list")).map(|t| parse_list(&t)).unwrap_or_else(|| vec![i]);
            if level >= llc.0 {
                llc = (level, shared.iter().copied().min().unwrap_or(i));
            }
            let cache = Cache {
                level,
                kind,
                size,
                ways: read(&format!("{idx}/ways_of_associativity")).and_then(|t| t.trim().parse().ok()).unwrap_or(0),
                line: read(&format!("{idx}/coherency_line_size")).and_then(|t| t.trim().parse().ok()).unwrap_or(64),
                mask: mask_of(&shared),
            };
            if !caches.contains(&cache) {
                caches.push(cache);
            }
        }
        cpus.push(Cpu { index: i, core: siblings.iter().copied().min().unwrap_or(i), package, node, class, llc: llc.1 });
    }
    Topology { cpus, caches }
}

pub(crate) fn topology() -> &'static Topology {
    static TOPOLOGY: LazyLock<Topology> = LazyLock::new(|| read_topology("/sys/devices"));
    &TOPOLOGY
}

fn all_mask() -> u64 {
    mask_of(&topology().cpus.iter().map(|c| c.index).collect::<Vec<_>>())
}

/// Family, model and stepping (as Windows reports them: display values).
fn processor_id() -> (u16, u16) {
    // CPUID leaf 1 exists on every x86-64 processor.
    let eax = std::arch::x86_64::__cpuid(1).eax;
    let family = (eax >> 8) & 0xF;
    let model = (eax >> 4) & 0xF;
    let (family, model) = match family {
        0xF => (family + ((eax >> 20) & 0xFF), model | ((eax >> 16) & 0xF) << 4),
        6 => (family, model | ((eax >> 16) & 0xF) << 4),
        _ => (family, model),
    };
    (family as u16, ((model << 8) | (eax & 0xF)) as u16)
}

fn system_info() -> SYSTEM_INFO {
    let (level, revision) = processor_id();
    // SAFETY: a zeroed structure, filled below.
    let mut info: SYSTEM_INFO = unsafe { std::mem::zeroed() };
    info.Anonymous.Anonymous.wProcessorArchitecture = PROCESSOR_ARCHITECTURE_AMD64;
    info.dwPageSize = 4096;
    info.lpMinimumApplicationAddress = 0x1_0000 as *mut c_void;
    info.lpMaximumApplicationAddress = 0x7FFF_FFFE_FFFF as *mut c_void;
    info.dwActiveProcessorMask = all_mask() as usize;
    info.dwNumberOfProcessors = topology().cpus.len().min(64) as u32;
    info.dwProcessorType = PROCESSOR_AMD_X8664;
    info.dwAllocationGranularity = 0x1_0000;
    info.wProcessorLevel = level;
    info.wProcessorRevision = revision;
    info
}

/// Records of one relationship for `GetLogicalProcessorInformationEx`.
fn records(relationship: LOGICAL_PROCESSOR_RELATIONSHIP) -> Vec<u8> {
    let t = topology();
    let mut out = Vec::new();
    let head = std::mem::offset_of!(SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX, Anonymous);
    let mut push = |rel: LOGICAL_PROCESSOR_RELATIONSHIP, body: &[u8]| {
        let size = (head + body.len()) as u32;
        out.extend_from_slice(&rel.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(body);
    };
    fn bytes<T>(v: &T) -> &[u8] {
        // SAFETY: a plain-old-data structure viewed as its bytes.
        unsafe { std::slice::from_raw_parts((v as *const T).cast(), size_of::<T>()) }
    }
    let affinity = |mask: u64| GROUP_AFFINITY { Mask: mask as usize, Group: 0, Reserved: [0; 3] };
    let all = relationship == RelationAll;
    if all || relationship == RelationProcessorCore {
        let mut cores: Vec<usize> = t.cpus.iter().map(|c| c.core).collect();
        cores.dedup();
        for core in cores {
            let threads: Vec<&Cpu> = t.cpus.iter().filter(|c| c.core == core).collect();
            // SAFETY: a zeroed structure, filled below.
            let mut p: PROCESSOR_RELATIONSHIP = unsafe { std::mem::zeroed() };
            p.Flags = if threads.len() > 1 { LTP_PC_SMT } else { 0 };
            p.EfficiencyClass = threads[0].class;
            p.GroupCount = 1;
            p.GroupMask[0] = affinity(mask_of(&threads.iter().map(|c| c.index).collect::<Vec<_>>()));
            push(RelationProcessorCore, bytes(&p));
        }
    }
    if all || relationship == RelationNumaNode || relationship == RelationNumaNodeEx {
        let mut nodes: Vec<usize> = t.cpus.iter().map(|c| c.node).collect();
        nodes.sort_unstable();
        nodes.dedup();
        for node in nodes {
            // SAFETY: as above.
            let mut n: NUMA_NODE_RELATIONSHIP = unsafe { std::mem::zeroed() };
            n.NodeNumber = node as u32;
            n.GroupCount = 1;
            n.Anonymous.GroupMask = affinity(mask_of(&t.cpus.iter().filter(|c| c.node == node).map(|c| c.index).collect::<Vec<_>>()));
            push(RelationNumaNode, bytes(&n));
        }
    }
    if all || relationship == RelationCache {
        for cache in &t.caches {
            // SAFETY: as above.
            let mut c: CACHE_RELATIONSHIP = unsafe { std::mem::zeroed() };
            c.Level = cache.level;
            c.Associativity = cache.ways;
            c.LineSize = cache.line;
            c.CacheSize = cache.size;
            c.Type = cache.kind;
            c.GroupCount = 1;
            c.Anonymous.GroupMask = affinity(cache.mask);
            push(RelationCache, bytes(&c));
        }
    }
    if all || relationship == RelationProcessorPackage {
        let mut packages: Vec<usize> = t.cpus.iter().map(|c| c.package).collect();
        packages.sort_unstable();
        packages.dedup();
        for package in packages {
            // SAFETY: as above.
            let mut p: PROCESSOR_RELATIONSHIP = unsafe { std::mem::zeroed() };
            p.GroupCount = 1;
            p.GroupMask[0] = affinity(mask_of(&t.cpus.iter().filter(|c| c.package == package).map(|c| c.index).collect::<Vec<_>>()));
            push(RelationProcessorPackage, bytes(&p));
        }
    }
    if all || relationship == RelationGroup {
        // SAFETY: as above.
        let mut g: GROUP_RELATIONSHIP = unsafe { std::mem::zeroed() };
        g.MaximumGroupCount = 1;
        g.ActiveGroupCount = 1;
        let n = t.cpus.len().min(64) as u8;
        g.GroupInfo[0] = PROCESSOR_GROUP_INFO { MaximumProcessorCount: n, ActiveProcessorCount: n, Reserved: [0; 38], ActiveProcessorMask: all_mask() as usize };
        push(RelationGroup, bytes(&g));
    }
    out
}

/// One CPU set record per logical processor.
fn cpu_sets() -> Vec<SYSTEM_CPU_SET_INFORMATION> {
    let t = topology();
    let mut caches: Vec<usize> = t.cpus.iter().map(|c| c.llc).collect();
    caches.sort_unstable();
    caches.dedup();
    t.cpus
        .iter()
        .map(|c| {
            // SAFETY: a zeroed record, filled below.
            let mut s: SYSTEM_CPU_SET_INFORMATION = unsafe { std::mem::zeroed() };
            s.Size = size_of::<SYSTEM_CPU_SET_INFORMATION>() as u32;
            s.Type = CpuSetInformation;
            // SAFETY: the record's one union member.
            let set = unsafe { &mut s.Anonymous.CpuSet };
            set.Id = CPU_SET_BASE + c.index as u32;
            set.Group = 0;
            set.LogicalProcessorIndex = c.index as u8;
            set.CoreIndex = c.core as u8;
            set.LastLevelCacheIndex = c.llc as u8;
            set.NumaNodeIndex = c.node as u8;
            set.EfficiencyClass = c.class;
            set.Anonymous2.SchedulingClass = c.class;
            s
        })
        .collect()
}

/// The process's default CPU sets, as `SetProcessDefaultCpuSets` was given them.
static DEFAULT_SETS: std::sync::Mutex<Vec<u32>> = std::sync::Mutex::new(Vec::new());

win32! {
    fn GetSystemInfo(out: *mut SYSTEM_INFO) {
        // SAFETY: the caller's structure.
        unsafe { put(out, system_info()) };
    }

    fn GetLogicalProcessorInformationEx(relationship: LOGICAL_PROCESSOR_RELATIONSHIP, buffer: *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX, length: *mut u32) -> i32 {
        if length.is_null() {
            return fail(ERROR_INVALID_PARAMETER, 0);
        }
        let data = records(relationship);
        // SAFETY: the caller's length word and buffer.
        unsafe {
            let room = length.read();
            length.write(data.len() as u32);
            if buffer.is_null() || (room as usize) < data.len() {
                return fail(ERROR_INSUFFICIENT_BUFFER, 0);
            }
            std::ptr::copy_nonoverlapping(data.as_ptr(), buffer.cast::<u8>(), data.len());
        }
        1
    }

    fn GetSystemCpuSetInformation(info: *mut SYSTEM_CPU_SET_INFORMATION, length: u32, returned: *mut u32, _process: Handle, _flags: u32) -> i32 {
        let sets = cpu_sets();
        let bytes = (sets.len() * size_of::<SYSTEM_CPU_SET_INFORMATION>()) as u32;
        // SAFETY: the caller's out pointer and buffer.
        unsafe {
            put(returned, bytes);
            if info.is_null() || length < bytes {
                return fail(ERROR_INSUFFICIENT_BUFFER, 0);
            }
            std::ptr::copy_nonoverlapping(sets.as_ptr(), info, sets.len());
        }
        1
    }

    fn SetProcessDefaultCpuSets(_process: Handle, ids: *const u32, count: u32) -> i32 {
        let (cpus, chosen): (Vec<usize>, Vec<u32>) = if ids.is_null() || count == 0 {
            (topology().cpus.iter().map(|c| c.index).collect(), Vec::new())
        } else {
            // SAFETY: the caller's list of `count` ids.
            let ids = unsafe { std::slice::from_raw_parts(ids, count as usize) };
            match ids.iter().map(|&id| cpu_of_set(id)).collect::<Option<Vec<_>>>() {
                Some(c) => (c, ids.to_vec()),
                None => return fail(ERROR_INVALID_PARAMETER, 0),
            }
        };
        match set_process_affinity(&cpus) {
            Ok(()) => {
                *DEFAULT_SETS.lock().unwrap_or_else(|e| e.into_inner()) = chosen;
                1
            }
            Err(e) => fail(e, 0),
        }
    }

    /// The sets [`SetProcessDefaultCpuSets`] chose, in its order; none (a
    /// count of 0) until it chose some, or after it cleared them.
    fn GetProcessDefaultCpuSets(_process: Handle, ids: *mut u32, room: u32, needed: *mut u32) -> i32 {
        if needed.is_null() {
            return fail(ERROR_INVALID_PARAMETER, 0);
        }
        let chosen = DEFAULT_SETS.lock().unwrap_or_else(|e| e.into_inner()).clone();
        // SAFETY: the caller's count word and buffer of `room` ids.
        unsafe {
            needed.write(chosen.len() as u32);
            if chosen.len() > room as usize || (ids.is_null() && !chosen.is_empty()) {
                return fail(ERROR_INSUFFICIENT_BUFFER, 0);
            }
            std::ptr::copy_nonoverlapping(chosen.as_ptr(), ids, chosen.len());
        }
        1
    }

    fn GlobalMemoryStatusEx(out: *mut MEMORYSTATUSEX) -> i32 {
        if out.is_null() {
            return fail(ERROR_INVALID_PARAMETER, 0);
        }
        // SAFETY: the caller's structure (its dwLength is checked as Windows does).
        unsafe {
            if (*out).dwLength as usize != size_of::<MEMORYSTATUSEX>() {
                return fail(ERROR_INVALID_PARAMETER, 0);
            }
            put(out, memory_status());
        }
        1
    }

    fn K32GetPerformanceInfo(out: *mut PERFORMANCE_INFORMATION, size: u32) -> i32 {
        if out.is_null() || (size as usize) < size_of::<PERFORMANCE_INFORMATION>() {
            return fail(ERROR_BAD_LENGTH, 0);
        }
        // SAFETY: the caller's structure.
        unsafe { put(out, performance_information()) };
        1
    }

    /// The Windows system folder (larp main's `mods`: is a loaded winmm.dll Windows' own): the
    /// folder a Windows has, `C:\\Windows\\system32`; nothing of ours is loaded from there.
    fn GetSystemDirectoryW(out: *mut u16, size: u32) -> u32 {
        let folder: Vec<u16> = "C:\\Windows\\system32".encode_utf16().collect();
        if out.is_null() || (size as usize) <= folder.len() {
            return folder.len() as u32 + 1;
        }
        // SAFETY: the caller's buffer of `size` units, longer than the folder.
        unsafe {
            std::ptr::copy_nonoverlapping(folder.as_ptr(), out, folder.len());
            out.add(folder.len()).write(0);
        }
        folder.len() as u32
    }

    /// The process's modules (larp main's `mfg`: is NVIDIA's frame generation library loaded):
    /// shortcut: none said (`ERROR_NOT_SUPPORTED`); no Windows DLL of the driver is loaded natively.
    fn EnumProcessModules(_process: Handle, _modules: *mut *mut c_void, _size: u32, _needed: *mut u32) -> i32 {
        fail(ERROR_NOT_SUPPORTED, 0)
    }

    fn K32GetProcessMemoryInfo(process: Handle, out: *mut PROCESS_MEMORY_COUNTERS, size: u32) -> i32 {
        // SAFETY: the caller's structure of `size` bytes.
        unsafe { process_memory(process, out, size) }
    }

    fn GetProcessTimes(process: Handle, created: *mut FILETIME, exited: *mut FILETIME, kernel: *mut FILETIME, user: *mut FILETIME) -> i32 {
        let Some(pid) = crate::process::pid_of(process) else {
            return fail(ERROR_INVALID_HANDLE, 0);
        };
        let Some((start, utime, stime)) = process_stat(pid) else {
            return fail(ERROR_INVALID_HANDLE, 0);
        };
        // SAFETY: the caller's out pointers.
        unsafe {
            put(created, start);
            put(exited, FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 });
            put(kernel, ticks_ft(stime));
            put(user, ticks_ft(utime));
        }
        1
    }

    fn GetSystemTimes(idle: *mut FILETIME, kernel: *mut FILETIME, user: *mut FILETIME) -> i32 {
        let Some(times) = system_times() else {
            return fail(ERROR_GEN_FAILURE, 0);
        };
        // SAFETY: the caller's out pointers.
        unsafe {
            put(idle, ticks_ft(times.0));
            put(kernel, ticks_ft(times.1));
            put(user, ticks_ft(times.2));
        }
        1
    }

    fn GetSystemFirmwareTable(provider: u32, id: u32, buffer: *mut u8, size: u32) -> u32 {
        let Some(table) = firmware_table(provider, id) else {
            return 0;
        };
        if !buffer.is_null() && table.len() <= size as usize {
            // SAFETY: the caller's buffer of `size` bytes.
            unsafe { std::ptr::copy_nonoverlapping(table.as_ptr(), buffer, table.len()) };
        } else {
            set_error(ERROR_INSUFFICIENT_BUFFER);
        }
        table.len() as u32
    }

    fn RtlGetVersion(info: *mut OSVERSIONINFOW) -> i32 {
        if info.is_null() {
            return 0xC000_000Du32 as i32;
        }
        // SAFETY: the caller's OSVERSIONINFOW (or EX: its size says).
        unsafe { fill_version(info.cast(), true) };
        0
    }

    fn PdhOpenQueryW(_source: *const u16, _user: usize, query: *mut isize) -> u32 {
        if query.is_null() {
            return PDH_INVALID_ARGUMENT;
        }
        let h = sunset_linux_core::insert(Arc::new(Query::default()), "pdh query");
        // SAFETY: the caller's out pointer.
        unsafe { query.write(h as isize) };
        0
    }

    fn PdhAddEnglishCounterW(query: isize, path: *const u16, _user: usize, counter: *mut isize) -> u32 {
        let Some(q) = sunset_linux_core::get_as::<Query>(query as usize) else {
            return PDH_INVALID_HANDLE;
        };
        // SAFETY: the caller's NUL-terminated counter path.
        let Some(path) = (unsafe { crate::wide_string(path) }) else {
            return PDH_INVALID_ARGUMENT;
        };
        let Some(kind) = Counter::of(&path) else {
            tracing::debug!(path, "PdhAddEnglishCounterW: counter not provided");
            return PDH_CSTATUS_NO_COUNTER;
        };
        let mut counters = q.counters.lock().unwrap_or_else(|e| e.into_inner());
        counters.push((kind, None));
        // A counter handle: the query's handle and the counter's index.
        let h = sunset_linux_core::insert(Arc::new((query as usize, counters.len() - 1)), "pdh counter");
        if counter.is_null() {
            return PDH_INVALID_ARGUMENT;
        }
        // SAFETY: the caller's out pointer.
        unsafe { counter.write(h as isize) };
        0
    }

    fn PdhCollectQueryData(query: isize) -> u32 {
        let Some(q) = sunset_linux_core::get_as::<Query>(query as usize) else {
            return PDH_INVALID_HANDLE;
        };
        let mut counters = q.counters.lock().unwrap_or_else(|e| e.into_inner());
        for (kind, value) in counters.iter_mut() {
            *value = kind.sample();
        }
        0
    }

    fn PdhGetFormattedCounterValue(counter: isize, format: u32, kind: *mut u32, value: *mut PDH_FMT_COUNTERVALUE) -> u32 {
        let Some(c) = sunset_linux_core::get_as::<(usize, usize)>(counter as usize) else {
            return PDH_INVALID_HANDLE;
        };
        let Some(q) = sunset_linux_core::get_as::<Query>(c.0) else {
            return PDH_INVALID_HANDLE;
        };
        let counters = q.counters.lock().unwrap_or_else(|e| e.into_inner());
        let Some(sample) = counters.get(c.1).and_then(|(_, v)| *v) else {
            return PDH_INVALID_DATA;
        };
        if value.is_null() {
            return PDH_INVALID_ARGUMENT;
        }
        // SAFETY: a zeroed value, then the caller's out pointers.
        unsafe {
            let mut v: PDH_FMT_COUNTERVALUE = std::mem::zeroed();
            v.CStatus = 0;
            if format & PDH_FMT_DOUBLE != 0 {
                v.Anonymous.doubleValue = sample;
            } else if format & PDH_FMT_LARGE != 0 {
                v.Anonymous.largeValue = sample as i64;
            } else if format & PDH_FMT_LONG != 0 {
                v.Anonymous.longValue = sample as i32;
            } else {
                v.Anonymous.doubleValue = sample;
            }
            put(value, v);
            put(kind, 0);
        }
        0
    }

    fn PowerCreateRequest(_context: *const REASON_CONTEXT) -> Handle {
        sunset_linux_core::insert(Arc::new(()), "power request") as Handle
    }

    fn PowerSetRequest(request: Handle, _kind: i32) -> i32 {
        power_request(request)
    }

    fn PowerClearRequest(request: Handle, _kind: i32) -> i32 {
        power_request(request)
    }

    fn SetThreadExecutionState(flags: u32) -> u32 {
        use std::sync::atomic::{AtomicU32, Ordering};
        static STATE: AtomicU32 = AtomicU32::new(ES_CONTINUOUS);
        if flags & ES_CONTINUOUS != 0 {
            STATE.swap(flags, Ordering::Relaxed)
        } else {
            STATE.load(Ordering::Relaxed)
        }
    }

    fn SetPriorityClass(process: Handle, class: u32) -> i32 {
        if crate::process::pid_of(process) != Some(std::process::id()) {
            return fail(ERROR_ACCESS_DENIED, 0);
        }
        set_priority_class(class)
    }

    fn SetProcessInformation(process: Handle, class: i32, info: *const c_void, size: u32) -> i32 {
        if crate::process::pid_of(process).is_none() || (info.is_null() && size != 0) {
            return fail(ERROR_INVALID_PARAMETER, 0);
        }
        // Power throttling, memory priority, ...: no Linux counterpart for one
        // process; accepted, so Sunset's settings proceed as on Windows.
        tracing::debug!(class, "SetProcessInformation accepted (no Linux counterpart)");
        set_error(ERROR_SUCCESS);
        1
    }
}

/// Sets every thread's affinity to `cpus`.
fn set_process_affinity(cpus: &[usize]) -> Result<(), u32> {
    // SAFETY: an affinity set built locally, applied to our own threads.
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        for &c in cpus {
            libc::CPU_SET(c, &mut set);
        }
        let mut failed = None;
        let tasks = std::fs::read_dir("/proc/self/task").map_err(|e| crate::win32_from_io(&e))?;
        for task in tasks.flatten() {
            let Some(tid) = task.file_name().to_str().and_then(|s| s.parse::<i32>().ok()) else { continue };
            if libc::sched_setaffinity(tid, size_of::<libc::cpu_set_t>(), &set) != 0 {
                let e = crate::errno();
                // A thread that ended meanwhile is not a failure.
                if e != libc::ESRCH {
                    failed = Some(crate::win32_from_errno(e));
                }
            }
        }
        match failed {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }
}

/// `/proc/meminfo`, in bytes by name.
fn meminfo() -> std::collections::HashMap<String, u64> {
    let mut out = std::collections::HashMap::new();
    if let Some(text) = read("/proc/meminfo") {
        for line in text.lines() {
            let Some((name, rest)) = line.split_once(':') else { continue };
            let mut it = rest.split_whitespace();
            let n: u64 = it.next().and_then(|v| v.parse().ok()).unwrap_or(0);
            let scale = if it.next() == Some("kB") { 1024 } else { 1 };
            out.insert(name.to_owned(), n * scale);
        }
    }
    out
}

/// Bytes of this process's address space in use (`VmSize`).
fn virtual_size() -> u64 {
    read("/proc/self/status")
        .and_then(|t| t.lines().find_map(|l| l.strip_prefix("VmSize:").map(|v| v.split_whitespace().next().unwrap_or("0").parse::<u64>().unwrap_or(0) * 1024)))
        .unwrap_or(0)
}

/// The user-mode address space: 128 TiB less the first 64 KiB and the last page.
const TOTAL_VIRTUAL: u64 = 0x7FFF_FFFE_0000;

pub(crate) fn memory_status() -> MEMORYSTATUSEX {
    let m = meminfo();
    let total = m.get("MemTotal").copied().unwrap_or(0);
    let available = m.get("MemAvailable").copied().unwrap_or_else(|| m.get("MemFree").copied().unwrap_or(0));
    let swap_total = m.get("SwapTotal").copied().unwrap_or(0);
    let swap_free = m.get("SwapFree").copied().unwrap_or(0);
    MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        dwMemoryLoad: (100 * (total - available.min(total))).checked_div(total).unwrap_or(0) as u32,
        ullTotalPhys: total,
        ullAvailPhys: available,
        ullTotalPageFile: total + swap_total,
        ullAvailPageFile: available + swap_free,
        ullTotalVirtual: TOTAL_VIRTUAL,
        ullAvailVirtual: TOTAL_VIRTUAL.saturating_sub(virtual_size()),
        ullAvailExtendedVirtual: 0,
    }
}

fn count_dir(path: &str, numeric: bool) -> u32 {
    std::fs::read_dir(path).map_or(0, |d| {
        d.flatten().filter(|e| !numeric || e.file_name().to_str().is_some_and(|n| n.bytes().all(|b| b.is_ascii_digit()))).count() as u32
    })
}

fn performance_information() -> PERFORMANCE_INFORMATION {
    let m = meminfo();
    let page = 4096u64;
    let get = |k: &str| m.get(k).copied().unwrap_or(0);
    let (total, available) = (get("MemTotal"), get("MemAvailable"));
    let (swap_total, swap_free) = (get("SwapTotal"), get("SwapFree"));
    let used = total.saturating_sub(available) + swap_total.saturating_sub(swap_free);
    // Threads: the total in /proc/loadavg ("0.12 0.10 0.09 2/1234 5678").
    let threads = read("/proc/loadavg").and_then(|t| t.split_whitespace().nth(3).and_then(|f| f.split('/').nth(1)).and_then(|n| n.parse().ok())).unwrap_or(0);
    PERFORMANCE_INFORMATION {
        cb: size_of::<PERFORMANCE_INFORMATION>() as u32,
        CommitTotal: (used / page) as usize,
        CommitLimit: ((total + swap_total) / page) as usize,
        CommitPeak: (used / page) as usize,
        PhysicalTotal: (total / page) as usize,
        PhysicalAvailable: (available / page) as usize,
        SystemCache: ((get("Cached") + get("Buffers")) / page) as usize,
        KernelTotal: (get("Slab") / page) as usize,
        KernelPaged: (get("SReclaimable") / page) as usize,
        KernelNonpaged: (get("SUnreclaim") / page) as usize,
        PageSize: page as usize,
        HandleCount: count_dir("/proc/self/fd", false),
        ProcessCount: count_dir("/proc", true),
        ThreadCount: threads,
    }
}

/// `/proc/<pid>/status` fields in bytes.
fn status_of(pid: u32) -> std::collections::HashMap<String, u64> {
    let mut out = std::collections::HashMap::new();
    if let Some(text) = read(&format!("/proc/{pid}/status")) {
        for line in text.lines() {
            let Some((name, rest)) = line.split_once(':') else { continue };
            let mut it = rest.split_whitespace();
            if let (Some(n), Some("kB")) = (it.next().and_then(|v| v.parse::<u64>().ok()), it.next()) {
                out.insert(name.to_owned(), n * 1024);
            }
        }
    }
    out
}

unsafe fn process_memory(process: Handle, out: *mut PROCESS_MEMORY_COUNTERS, size: u32) -> i32 {
    let base = size_of::<PROCESS_MEMORY_COUNTERS>();
    if out.is_null() || (size as usize) < base {
        return fail(ERROR_INSUFFICIENT_BUFFER, 0);
    }
    let Some(pid) = crate::process::pid_of(process) else {
        return fail(ERROR_INVALID_HANDLE, 0);
    };
    let s = status_of(pid);
    let get = |k: &str| s.get(k).copied().unwrap_or(0) as usize;
    let faults = read(&format!("/proc/{pid}/stat")).and_then(|t| {
        let rest = t[t.rfind(')')? + 2..].split(' ').collect::<Vec<_>>();
        // minflt is field 10, majflt 12 (1-based), so 7 and 9 after the comm.
        Some(rest.get(7)?.parse::<u64>().ok()? + rest.get(9)?.parse::<u64>().ok()?)
    });
    // Private memory as Windows charges it: private writable data (committed, touched or not) and swap.
    let private = get("VmData") + get("VmStk") + get("VmSwap");
    static PEAK: Mutex<usize> = Mutex::new(0);
    let peak = {
        let mut p = PEAK.lock().unwrap_or_else(|e| e.into_inner());
        *p = (*p).max(private);
        *p
    };
    let counters = PROCESS_MEMORY_COUNTERS {
        cb: size,
        PageFaultCount: faults.unwrap_or(0) as u32,
        PeakWorkingSetSize: get("VmHWM"),
        WorkingSetSize: get("VmRSS"),
        QuotaPeakPagedPoolUsage: 0,
        QuotaPagedPoolUsage: 0,
        QuotaPeakNonPagedPoolUsage: 0,
        QuotaNonPagedPoolUsage: 0,
        PagefileUsage: private,
        PeakPagefileUsage: peak,
    };
    // SAFETY: the caller's structure of `size` bytes: the base, then the _EX and _EX2 fields it has room for.
    unsafe {
        put(out, counters);
        let extra = out.cast::<u8>().add(base).cast::<usize>();
        if size as usize >= base + 8 {
            put(extra, private);
        }
        if size as usize >= base + 24 {
            put(extra.add(1), get("RssAnon"));
            put(extra.add(2), get("RssShmem"));
        }
    }
    1
}

/// FILETIME of 100 ns ticks.
fn ticks_ft(ticks: u64) -> FILETIME {
    FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 }
}

fn clock_ticks() -> u64 {
    // SAFETY: a plain query.
    (unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).max(1) as u64
}

/// A process's start time, user and kernel time (100 ns ticks).
fn process_stat(pid: u32) -> Option<(FILETIME, u64, u64)> {
    let stat = read(&format!("/proc/{pid}/stat"))?;
    let fields: Vec<&str> = stat[stat.rfind(')')? + 2..].split(' ').collect();
    // utime 14, stime 15, starttime 22 (1-based): 11, 12, 19 after the comm.
    let hz = clock_ticks();
    let utime = fields.get(11)?.parse::<u64>().ok()? * 10_000_000 / hz;
    let stime = fields.get(12)?.parse::<u64>().ok()? * 10_000_000 / hz;
    let start = fields.get(19)?.parse::<u64>().ok()?;
    let boot = read("/proc/stat")?.lines().find_map(|l| l.strip_prefix("btime ").and_then(|v| v.trim().parse::<i64>().ok()))?;
    let start_ns = (start % hz) * 1_000_000_000 / hz;
    Some((filetime(boot + (start / hz) as i64, start_ns as i64), utime, stime))
}

/// System idle, kernel (idle included, as Windows counts it) and user time, in 100 ns ticks.
fn system_times() -> Option<(u64, u64, u64)> {
    let stat = read("/proc/stat")?;
    let cpu: Vec<u64> = stat.lines().next()?.split_whitespace().skip(1).filter_map(|v| v.parse().ok()).collect();
    let f = |i: usize| cpu.get(i).copied().unwrap_or(0);
    let hz = clock_ticks();
    let t = |ticks: u64| ticks * 10_000_000 / hz;
    let idle = f(3) + f(4);
    let kernel = f(2) + f(5) + f(6) + idle;
    let user = f(0) + f(1);
    Some((t(idle), t(kernel), t(user)))
}

/// SMBIOS ('RSMB') as Windows hands it: an 8-byte header, then the table.
/// Linux lets only root read it (`/sys/firmware/dmi/tables`): others get
/// `ERROR_ACCESS_DENIED`, which Sunset's specs panel takes as "unknown".
fn firmware_table(provider: u32, id: u32) -> Option<Vec<u8>> {
    const RSMB: u32 = u32::from_be_bytes(*b"RSMB");
    if provider != RSMB || id != 0 {
        return fail(ERROR_NOT_FOUND, None);
    }
    let entry = std::fs::read("/sys/firmware/dmi/tables/smbios_entry_point");
    let table = std::fs::read("/sys/firmware/dmi/tables/DMI");
    let (entry, table) = match (entry, table) {
        (Ok(e), Ok(t)) => (e, t),
        (Err(e), _) | (_, Err(e)) => return fail(crate::win32_from_io(&e), None),
    };
    // "_SM3_": major at 7, minor at 8, docrev at 9; "_SM_": major 6, minor 7.
    let (major, minor, revision) = if entry.starts_with(b"_SM3_") {
        (entry.get(7).copied().unwrap_or(3), entry.get(8).copied().unwrap_or(0), entry.get(9).copied().unwrap_or(0))
    } else {
        (entry.get(6).copied().unwrap_or(2), entry.get(7).copied().unwrap_or(0), 0)
    };
    let mut out = vec![0, major, minor, revision];
    out.extend_from_slice(&(table.len() as u32).to_le_bytes());
    out.extend_from_slice(&table);
    Some(out)
}

const MAJOR: u32 = 10;
const MINOR: u32 = 0;
const BUILD: u32 = 26100;

/// Fills an OSVERSIONINFO(EX)W from its size field.
unsafe fn fill_version(info: *mut u8, rtl: bool) -> bool {
    // SAFETY: the caller's structure, whose first word is its size.
    unsafe {
        let size = info.cast::<u32>().read_unaligned() as usize;
        if size != size_of::<OSVERSIONINFOW>() && size != size_of::<OSVERSIONINFOEXW>() {
            return false;
        }
        let v = info.cast::<OSVERSIONINFOW>();
        (*v).dwMajorVersion = MAJOR;
        (*v).dwMinorVersion = MINOR;
        (*v).dwBuildNumber = BUILD;
        (*v).dwPlatformId = VER_PLATFORM_WIN32_NT;
        (*v).szCSDVersion = [0; 128];
        if size == size_of::<OSVERSIONINFOEXW>() {
            let x = info.cast::<OSVERSIONINFOEXW>();
            (*x).wServicePackMajor = 0;
            (*x).wServicePackMinor = 0;
            (*x).wSuiteMask = 0x100; // VER_SUITE_SINGLEUSERTS
            (*x).wProductType = 1; // VER_NT_WORKSTATION
            (*x).wReserved = 0;
        }
        let _ = rtl;
    }
    true
}

pub(crate) extern "win64" fn GetVersionExW(info: *mut OSVERSIONINFOW) -> i32 {
    // SAFETY: the caller's structure.
    if info.is_null() || !unsafe { fill_version(info.cast(), false) } {
        return fail(ERROR_INSUFFICIENT_BUFFER, 0);
    }
    1
}

pub(crate) extern "win64" fn GetVersionExA(info: *mut OSVERSIONINFOA) -> i32 {
    if info.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    // SAFETY: the caller's structure; its size word says which form.
    unsafe {
        let size = (*info).dwOSVersionInfoSize as usize;
        if size != size_of::<OSVERSIONINFOA>() && size != size_of::<OSVERSIONINFOEXA>() {
            return fail(ERROR_INSUFFICIENT_BUFFER, 0);
        }
        (*info).dwMajorVersion = MAJOR;
        (*info).dwMinorVersion = MINOR;
        (*info).dwBuildNumber = BUILD;
        (*info).dwPlatformId = VER_PLATFORM_WIN32_NT;
        (*info).szCSDVersion = [0; 128];
    }
    1
}

pub(crate) extern "win64" fn GetVersion() -> u32 {
    BUILD << 16 | MINOR << 8 | MAJOR
}

pub(crate) extern "win64" fn GetNativeSystemInfo(out: *mut SYSTEM_INFO) {
    // SAFETY: the caller's structure.
    unsafe { put(out, system_info()) };
}

pub(crate) extern "win64" fn GetSystemInfoW64(out: *mut SYSTEM_INFO) {
    GetNativeSystemInfo(out)
}

pub(crate) extern "win64" fn GetLogicalProcessorInformation(buffer: *mut SYSTEM_LOGICAL_PROCESSOR_INFORMATION, length: *mut u32) -> i32 {
    if length.is_null() {
        return fail(ERROR_INVALID_PARAMETER, 0);
    }
    let t = topology();
    let mut records: Vec<SYSTEM_LOGICAL_PROCESSOR_INFORMATION> = Vec::new();
    let zero = || -> SYSTEM_LOGICAL_PROCESSOR_INFORMATION {
        // SAFETY: a plain record, zero is empty.
        unsafe { std::mem::zeroed() }
    };
    let mut cores: Vec<usize> = t.cpus.iter().map(|c| c.core).collect();
    cores.dedup();
    for core in cores {
        let threads: Vec<usize> = t.cpus.iter().filter(|c| c.core == core).map(|c| c.index).collect();
        let mut r = zero();
        r.ProcessorMask = mask_of(&threads) as usize;
        r.Relationship = RelationProcessorCore;
        r.Anonymous.ProcessorCore.Flags = u8::from(threads.len() > 1);
        records.push(r);
    }
    for cache in &t.caches {
        let mut r = zero();
        r.ProcessorMask = cache.mask as usize;
        r.Relationship = RelationCache;
        r.Anonymous.Cache = CACHE_DESCRIPTOR { Level: cache.level, Associativity: cache.ways, LineSize: cache.line, Size: cache.size, Type: cache.kind };
        records.push(r);
    }
    let mut r = zero();
    r.ProcessorMask = all_mask() as usize;
    r.Relationship = RelationProcessorPackage;
    records.push(r);
    let mut r = zero();
    r.ProcessorMask = all_mask() as usize;
    r.Relationship = RelationNumaNode;
    records.push(r);
    let bytes = (records.len() * size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION>()) as u32;
    // SAFETY: the caller's length word and buffer.
    unsafe {
        let room = length.read();
        length.write(bytes);
        if buffer.is_null() || room < bytes {
            return fail(ERROR_INSUFFICIENT_BUFFER, 0);
        }
        std::ptr::copy_nonoverlapping(records.as_ptr(), buffer, records.len());
    }
    1
}

/// What the processor has (CPUID), for `IsProcessorFeaturePresent`.
pub(crate) extern "win64" fn IsProcessorFeaturePresent(feature: u32) -> i32 {
    let x = |f: &str| match f {
        "sse3" => std::is_x86_feature_detected!("sse3"),
        "ssse3" => std::is_x86_feature_detected!("ssse3"),
        "sse4.1" => std::is_x86_feature_detected!("sse4.1"),
        "sse4.2" => std::is_x86_feature_detected!("sse4.2"),
        "avx" => std::is_x86_feature_detected!("avx"),
        "avx2" => std::is_x86_feature_detected!("avx2"),
        "avx512f" => std::is_x86_feature_detected!("avx512f"),
        "rdrand" => std::is_x86_feature_detected!("rdrand"),
        "xsave" => std::is_x86_feature_detected!("xsave"),
        "cmpxchg16b" => std::is_x86_feature_detected!("cmpxchg16b"),
        _ => false,
    };
    i32::from(match feature {
        pf::MMX | pf::XMMI | pf::XMMI64 | pf::RDTSC | pf::PAE | pf::NX | pf::COMPARE_EXCHANGE_DOUBLE => true,
        pf::COMPARE_EXCHANGE128 | pf::COMPARE64_EXCHANGE128 => x("cmpxchg16b"),
        pf::SSE3 => x("sse3"),
        pf::SSSE3 => x("ssse3"),
        pf::SSE4_1 => x("sse4.1"),
        pf::SSE4_2 => x("sse4.2"),
        pf::AVX => x("avx"),
        pf::AVX2 => x("avx2"),
        pf::AVX512F => x("avx512f"),
        pf::RDRAND => x("rdrand"),
        pf::XSAVE => x("xsave"),
        pf::RDTSCP | pf::FASTFAIL | pf::SLAT | pf::ERMS => true,
        _ => false,
    })
}

// Errors and debug output, for the title.

pub(crate) extern "win64" fn GetLastError() -> u32 {
    sunset_linux_core::last_error()
}

pub(crate) extern "win64" fn SetLastError(code: u32) {
    sunset_linux_core::set_last_error(code)
}

pub(crate) extern "win64" fn SetLastErrorEx(code: u32, _kind: u32) {
    sunset_linux_core::set_last_error(code)
}

/// Error modes have no effect here (no dialog boxes); the last one is kept.
pub(crate) extern "win64" fn SetErrorMode(mode: u32) -> u32 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static MODE: AtomicU32 = AtomicU32::new(0);
    MODE.swap(mode, Ordering::Relaxed)
}

pub(crate) extern "win64" fn GetErrorMode() -> u32 {
    0
}

pub(crate) extern "win64" fn OutputDebugStringA(text: *const u8) {
    // SAFETY: the caller's NUL-terminated string.
    if let Some(b) = unsafe { crate::narrow(text) } {
        tracing::info!(target: "title", "{}", String::from_utf8_lossy(b).trim_end());
    }
}

pub(crate) extern "win64" fn OutputDebugStringW(text: *const u16) {
    // SAFETY: the caller's NUL-terminated string.
    if let Some(s) = unsafe { crate::wide_string(text) } {
        tracing::info!(target: "title", "{}", s.trim_end());
    }
}

/// Pointer encoding: Windows XORs with a per-process secret; the identity
/// round-trips just as well and leaves pointers readable in a crash log.
pub(crate) extern "win64" fn EncodePointer(p: *mut c_void) -> *mut c_void {
    p
}

pub(crate) extern "win64" fn DecodePointer(p: *mut c_void) -> *mut c_void {
    p
}

pub(crate) extern "win64" fn EncodeSystemPointer(p: *mut c_void) -> *mut c_void {
    p
}

pub(crate) extern "win64" fn DecodeSystemPointer(p: *mut c_void) -> *mut c_void {
    p
}

// Performance counters.

#[derive(Clone, Copy, Debug, PartialEq)]
enum Counter {
    /// `\Processor Information(_Total)\% Processor Performance`: the clock
    /// now against the base clock, in percent.
    ProcessorPerformance,
    /// `\Processor Information(_Total)\% Processor Utility` and
    /// `\Processor(_Total)\% Processor Time`: busy time, in percent.
    ProcessorTime,
}

impl Counter {
    fn of(path: &str) -> Option<Counter> {
        let p = path.to_ascii_lowercase();
        if p.ends_with("% processor performance") {
            Some(Counter::ProcessorPerformance)
        } else if p.ends_with("% processor time") || p.ends_with("% processor utility") {
            Some(Counter::ProcessorTime)
        } else {
            None
        }
    }

    fn sample(self) -> Option<f64> {
        match self {
            Counter::ProcessorPerformance => {
                let cpus = &topology().cpus;
                let mut sum = 0.0;
                let mut n = 0.0;
                for c in cpus {
                    let base = format!("/sys/devices/system/cpu/cpu{}/cpufreq", c.index);
                    let now = read(&format!("{base}/scaling_cur_freq")).and_then(|t| t.trim().parse::<f64>().ok());
                    let nominal = read(&format!("{base}/base_frequency"))
                        .or_else(|| read(&format!("{base}/cpuinfo_base_frequency")))
                        .or_else(|| read(&format!("{base}/cpuinfo_max_freq")))
                        .and_then(|t| t.trim().parse::<f64>().ok());
                    if let (Some(now), Some(nominal)) = (now, nominal)
                        && nominal > 0.0
                    {
                        sum += 100.0 * now / nominal;
                        n += 1.0;
                    }
                }
                (n > 0.0).then(|| sum / n)
            }
            Counter::ProcessorTime => {
                static LAST: Mutex<Option<(u64, u64)>> = Mutex::new(None);
                let (idle, kernel, user) = system_times()?;
                let total = kernel + user;
                let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
                let value = last.map(|(t, i)| {
                    let dt = total.saturating_sub(t).max(1) as f64;
                    100.0 * (1.0 - idle.saturating_sub(i) as f64 / dt)
                });
                *last = Some((total, idle));
                value.or(Some(0.0))
            }
        }
    }
}

#[derive(Default)]
struct Query {
    counters: Mutex<Vec<(Counter, Option<f64>)>>,
}

const PDH_INVALID_ARGUMENT: u32 = 0xC000_0BBD;
const PDH_INVALID_HANDLE: u32 = 0xC000_0BBC;
const PDH_INVALID_DATA: u32 = 0xC000_0BC6;
const PDH_CSTATUS_NO_COUNTER: u32 = 0xC000_0BB9;

pub(crate) extern "win64" fn PdhCloseQuery(query: isize) -> u32 {
    if sunset_linux_core::kind(query as usize) != Some("pdh query") {
        return PDH_INVALID_HANDLE;
    }
    sunset_linux_core::remove(query as usize);
    0
}

// Power and priority.

/// shortcut: a power request keeps nothing awake; the window lot's SDL keeps
/// the screen saver off while a game window shows, which is what Sunset
/// asks of it (`awake.rs`, `display.rs`).
fn power_request(request: Handle) -> i32 {
    if sunset_linux_core::kind(request as usize) != Some("power request") {
        return fail(ERROR_INVALID_HANDLE, 0);
    }
    1
}

static PRIORITY_CLASS: Mutex<u32> = Mutex::new(NORMAL_PRIORITY_CLASS);

/// The nice value a Windows priority class stands for.
fn nice_of(class: u32) -> Option<i32> {
    Some(match class {
        IDLE_PRIORITY_CLASS => 19,
        BELOW_NORMAL_PRIORITY_CLASS => 5,
        NORMAL_PRIORITY_CLASS => 0,
        ABOVE_NORMAL_PRIORITY_CLASS => -5,
        HIGH_PRIORITY_CLASS => -10,
        REALTIME_PRIORITY_CLASS => -15,
        _ => return None,
    })
}

/// The nice value of the process's priority class, the base `sunset-linux-rt`
/// adds a thread's priority to.
pub fn priority_class_nice() -> i32 {
    nice_of(*PRIORITY_CLASS.lock().unwrap_or_else(|e| e.into_inner())).unwrap_or(0)
}

/// Sets every thread's nice value to the class's. Raising it above normal
/// needs `CAP_SYS_NICE` or a nice limit (`RLIMIT_NICE`, `limits.conf`): without
/// them the call fails with `ERROR_ACCESS_DENIED`, which Sunset logs.
fn set_priority_class(class: u32) -> i32 {
    let Some(nice) = nice_of(class) else {
        return fail(ERROR_INVALID_PARAMETER, 0);
    };
    let mut denied = false;
    if let Ok(tasks) = std::fs::read_dir("/proc/self/task") {
        for task in tasks.flatten() {
            let Some(tid) = task.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
            // SAFETY: the priority of one of our own threads.
            if unsafe { libc::setpriority(libc::PRIO_PROCESS, tid, nice) } != 0 && crate::errno() != libc::ESRCH {
                denied = true;
            }
        }
    }
    if denied {
        return fail(ERROR_ACCESS_DENIED, 0);
    }
    *PRIORITY_CLASS.lock().unwrap_or_else(|e| e.into_inner()) = class;
    1
}

pub(crate) extern "win64" fn GetPriorityClass(process: Handle) -> u32 {
    if crate::process::pid_of(process) != Some(std::process::id()) {
        return fail(ERROR_ACCESS_DENIED, 0);
    }
    *PRIORITY_CLASS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Priority boosts are Windows' scheduler's; Linux has none to turn off.
pub(crate) extern "win64" fn SetProcessPriorityBoost(_process: Handle, _disable: i32) -> i32 {
    1
}

pub(crate) extern "win64" fn GetProcessPriorityBoost(_process: Handle, disabled: *mut i32) -> i32 {
    // SAFETY: the caller's out pointer.
    unsafe { put(disabled, 0) };
    1
}

pub(crate) fn exports(out: &mut Vec<crate::GuestExport>) {
    exports!(out, KERNEL;
        GetSystemInfo::win64, GetLogicalProcessorInformationEx::win64, GetSystemCpuSetInformation::win64,
        SetProcessDefaultCpuSets::win64, GetProcessDefaultCpuSets::win64, GlobalMemoryStatusEx::win64, K32GetPerformanceInfo::win64,
        K32GetProcessMemoryInfo::win64, GetProcessTimes::win64, GetSystemTimes::win64, GetSystemFirmwareTable::win64,
        RtlGetVersion::win64, SetThreadExecutionState::win64, SetPriorityClass::win64, SetProcessInformation::win64,
        PowerCreateRequest::win64, PowerSetRequest::win64, PowerClearRequest::win64,
        GetVersionExW, GetVersionExA, GetVersion, GetNativeSystemInfo, GetLogicalProcessorInformation,
        IsProcessorFeaturePresent, GetLastError, SetLastError, SetLastErrorEx, SetErrorMode, GetErrorMode,
        OutputDebugStringA, OutputDebugStringW,
        EncodePointer, DecodePointer, EncodeSystemPointer, DecodeSystemPointer,
        GetPriorityClass, SetProcessPriorityBoost, GetProcessPriorityBoost,
    );
    exports!(out, &["psapi.dll"]; K32GetPerformanceInfo::win64, K32GetProcessMemoryInfo::win64);
    exports!(out, &["pdh.dll"];
        PdhOpenQueryW::win64, PdhAddEnglishCounterW::win64, PdhCollectQueryData::win64,
        PdhGetFormattedCounterValue::win64, PdhCloseQuery,
    );
    exports!(out, &["powrprof.dll"]; PowerCreateRequest::win64, PowerSetRequest::win64, PowerClearRequest::win64);
    let _ = GetSystemInfoW64;
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The default sets read back as chosen, in their order, and a buffer too
    /// small is refused with the count needed.
    #[test]
    fn default_cpu_sets_read_back_as_chosen() {
        // The processors this process runs on now, last first: choosing them moves nothing.
        // SAFETY: a query of this thread's affinity into a local set.
        let mask = unsafe {
            let mut mask: libc::cpu_set_t = std::mem::zeroed();
            libc::sched_getaffinity(0, size_of::<libc::cpu_set_t>(), &mut mask);
            mask
        };
        // SAFETY: a test of a local set.
        let ids: Vec<u32> = topology().cpus.iter().filter(|c| unsafe { libc::CPU_ISSET(c.index, &mask) }).map(|c| CPU_SET_BASE + c.index as u32).rev().collect();
        let (mut out, mut needed) = (vec![0u32; ids.len()], u32::MAX);
        let me = sunset_linux_core::CURRENT_PROCESS as Handle;
        // SAFETY: lists of the lengths given.
        unsafe {
            assert_eq!(SetProcessDefaultCpuSets(me, ids.as_ptr(), ids.len() as u32), 1);
            assert_eq!(GetProcessDefaultCpuSets(me, out.as_mut_ptr(), out.len() as u32, &mut needed), 1);
            assert_eq!(out[..needed as usize], ids[..]);
            assert_eq!(GetProcessDefaultCpuSets(me, out.as_mut_ptr(), 0, &mut needed), 0);
            assert_eq!((sunset_linux_core::last_error(), needed as usize), (ERROR_INSUFFICIENT_BUFFER, ids.len()));
            // None chosen: a count of 0 (cleared here without allowing every processor again).
            DEFAULT_SETS.lock().unwrap().clear();
            assert_eq!(GetProcessDefaultCpuSets(me, std::ptr::null_mut(), 0, &mut needed), 1);
            assert_eq!(needed, 0);
        }
    }

    #[test]
    fn cpu_lists_parse() {
        assert_eq!(parse_list("0-3,8,10-11\n"), vec![0, 1, 2, 3, 8, 10, 11]);
        assert_eq!(parse_list(""), Vec::<usize>::new());
    }

    /// A fake `/sys/devices` of a hybrid processor: two P-cores with two
    /// threads, two E-cores, one L3.
    fn fake_hybrid() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let w = |p: &str, v: &str| {
            let p = root.join(p);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, v).unwrap();
        };
        w("system/cpu/online", "0-5\n");
        w("cpu_core/cpus", "0-3\n");
        w("cpu_atom/cpus", "4-5\n");
        w("system/node/node0/cpulist", "0-5\n");
        for cpu in 0..6 {
            let sib = match cpu {
                0 | 1 => "0-1",
                2 | 3 => "2-3",
                4 => "4",
                _ => "5",
            };
            w(&format!("system/cpu/cpu{cpu}/topology/thread_siblings_list"), sib);
            w(&format!("system/cpu/cpu{cpu}/topology/physical_package_id"), "0");
            w(&format!("system/cpu/cpu{cpu}/cache/index0/level"), "1");
            w(&format!("system/cpu/cpu{cpu}/cache/index0/type"), "Data");
            w(&format!("system/cpu/cpu{cpu}/cache/index0/size"), "48K");
            w(&format!("system/cpu/cpu{cpu}/cache/index0/shared_cpu_list"), sib);
            w(&format!("system/cpu/cpu{cpu}/cache/index1/level"), "3");
            w(&format!("system/cpu/cpu{cpu}/cache/index1/type"), "Unified");
            w(&format!("system/cpu/cpu{cpu}/cache/index1/size"), "30720K");
            w(&format!("system/cpu/cpu{cpu}/cache/index1/shared_cpu_list"), "0-5");
        }
        dir
    }

    #[test]
    fn a_hybrid_topology_reads_as_windows_reports_it() {
        let dir = fake_hybrid();
        let t = read_topology(&dir.path().to_string_lossy());
        assert_eq!(t.cpus.len(), 6);
        assert_eq!(t.cpus.iter().map(|c| c.class).collect::<Vec<_>>(), [1, 1, 1, 1, 0, 0]);
        assert_eq!(t.cpus.iter().map(|c| c.core).collect::<Vec<_>>(), [0, 0, 2, 2, 4, 5]);
        assert!(t.cpus.iter().all(|c| c.llc == 0));
        // One L1 per core (4 distinct masks) and one L3.
        assert_eq!(t.caches.iter().filter(|c| c.level == 1).count(), 4);
        assert_eq!(t.caches.iter().filter(|c| c.level == 3).map(|c| (c.mask, c.size)).collect::<Vec<_>>(), [(0x3F, 30 << 20)]);
    }

    #[test]
    fn this_machines_records_are_well_formed() {
        let t = topology();
        assert!(!t.cpus.is_empty());
        let mut len = 0u32;
        // SAFETY: a size query, then a buffer of that size.
        unsafe {
            assert_eq!(GetLogicalProcessorInformationEx(RelationAll, std::ptr::null_mut(), &mut len), 0);
            assert_eq!(sunset_linux_core::last_error(), ERROR_INSUFFICIENT_BUFFER);
            let mut buf = vec![0u64; len as usize / 8 + 1];
            assert_eq!(GetLogicalProcessorInformationEx(RelationAll, buf.as_mut_ptr().cast(), &mut len), 1);
            let bytes = std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), len as usize);
            let (mut at, mut threads, mut groups) = (0usize, 0u32, 0);
            while at < bytes.len() {
                let rel = i32::from_le_bytes(bytes[at..at + 4].try_into().unwrap());
                let size = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
                assert!(size >= 8 && at + size <= bytes.len());
                if rel == RelationProcessorCore {
                    let p = bytes.as_ptr().add(at + 8).cast::<PROCESSOR_RELATIONSHIP>().read_unaligned();
                    threads += p.GroupMask[0].Mask.count_ones();
                }
                groups += usize::from(rel == RelationGroup);
                at += size;
            }
            assert_eq!(threads as usize, t.cpus.len());
            assert_eq!(groups, 1);
            let mut bytes = 0u32;
            assert_eq!(GetSystemCpuSetInformation(std::ptr::null_mut(), 0, &mut bytes, std::ptr::null_mut(), 0), 0);
            assert_eq!(bytes as usize, t.cpus.len() * size_of::<SYSTEM_CPU_SET_INFORMATION>());
            let mut sets = vec![std::mem::zeroed::<SYSTEM_CPU_SET_INFORMATION>(); t.cpus.len()];
            assert_eq!(GetSystemCpuSetInformation(sets.as_mut_ptr(), bytes, &mut bytes, std::ptr::null_mut(), 0), 1);
            assert_eq!(sets[0].Anonymous.CpuSet.Id, CPU_SET_BASE);
            assert_eq!(cpu_of_set(CPU_SET_BASE), Some(0));
            assert_eq!(cpu_of_set(7), None);
        }
        let mut info: SYSTEM_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: our structure.
        unsafe { GetSystemInfo(&mut info) };
        assert_eq!(info.dwNumberOfProcessors as usize, t.cpus.len());
        assert_eq!(info.dwAllocationGranularity, 0x1_0000);
    }

    #[test]
    fn memory_and_process_numbers_are_plausible() {
        let mut m = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
        // SAFETY: our structures throughout.
        unsafe {
            assert_eq!(GlobalMemoryStatusEx(&mut m), 1);
            assert!(m.ullTotalPhys > 0 && m.ullAvailPhys <= m.ullTotalPhys);
            assert!(m.ullTotalPageFile >= m.ullTotalPhys && m.ullAvailPageFile <= m.ullTotalPageFile);
            let mut p = PERFORMANCE_INFORMATION::default();
            assert_eq!(K32GetPerformanceInfo(&mut p, size_of::<PERFORMANCE_INFORMATION>() as u32), 1);
            assert!(p.CommitLimit >= p.CommitTotal && p.PageSize == 4096 && p.ProcessCount > 0);
            let mut c = PROCESS_MEMORY_COUNTERS::default();
            assert_eq!(K32GetProcessMemoryInfo(sunset_linux_core::CURRENT_PROCESS as Handle, &mut c, size_of::<PROCESS_MEMORY_COUNTERS>() as u32), 1);
            assert!(c.WorkingSetSize > 0 && c.PeakWorkingSetSize >= c.WorkingSetSize);
            let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
            let (mut created, mut exited, mut kernel, mut user) = (z, z, z, z);
            assert_eq!(GetProcessTimes(sunset_linux_core::CURRENT_PROCESS as Handle, &mut created, &mut exited, &mut kernel, &mut user), 1);
            assert!(created.dwHighDateTime > 0x01D0_0000, "after 2015");
            let (mut idle, mut sk, mut su) = (z, z, z);
            assert_eq!(GetSystemTimes(&mut idle, &mut sk, &mut su), 1);
            let t = |f: FILETIME| u64::from(f.dwHighDateTime) << 32 | u64::from(f.dwLowDateTime);
            assert!(t(sk) >= t(idle), "kernel time includes idle time");
        }
    }

    #[test]
    fn the_version_is_windows_11_24h2() {
        let mut v = OSVERSIONINFOW { dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
        // SAFETY: our structure.
        assert_eq!(unsafe { RtlGetVersion(&mut v) }, 0);
        assert_eq!((v.dwMajorVersion, v.dwMinorVersion, v.dwBuildNumber), (10, 0, 26100));
    }

    #[test]
    fn a_frequency_counter_is_sampled() {
        let path: Vec<u16> = "\\Processor Information(_Total)\\% Processor Performance\0".encode_utf16().collect();
        let (mut q, mut c) = (0isize, 0isize);
        // SAFETY: our handles and values.
        unsafe {
            assert_eq!(PdhOpenQueryW(std::ptr::null(), 0, &mut q), 0);
            assert_eq!(PdhAddEnglishCounterW(q, path.as_ptr(), 0, &mut c), 0);
            assert_eq!(PdhCollectQueryData(q), 0);
            let mut v: PDH_FMT_COUNTERVALUE = std::mem::zeroed();
            let r = PdhGetFormattedCounterValue(c, PDH_FMT_DOUBLE, std::ptr::null_mut(), &mut v);
            // A machine without cpufreq has no value; with it, a positive percentage.
            assert!(r == PDH_INVALID_DATA || v.Anonymous.doubleValue > 0.0);
            let bogus: Vec<u16> = "\\Nope\\Nothing\0".encode_utf16().collect();
            assert_eq!(PdhAddEnglishCounterW(q, bogus.as_ptr(), 0, &mut c), PDH_CSTATUS_NO_COUNTER);
        }
    }
}
