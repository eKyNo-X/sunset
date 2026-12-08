//! The Linux calls under the Win32 memory API: anonymous and file mappings,
//! userfaultfd write protection, `PAGEMAP_SCAN` and `PROCMAP_QUERY`.
//!
//! Numbers measured on the development PC (kernel 7.2.11-zen1, no root,
//! `vm.unprivileged_userfaultfd=0`, 2026-12-05, `scratchpad/probes/semantics.py`):
//! - `userfaultfd(UFFD_USER_MODE_ONLY)` opens without privilege and grants
//!   `UFFD_FEATURE_WP_ASYNC | UFFD_FEATURE_WP_UNPOPULATED`. A range registered
//!   for write protection may be `PROT_NONE`; `UFFDIO_WRITEPROTECT` on it
//!   installs markers in its empty page-table entries, and `mprotect` keeps
//!   them, so the first write after a commit is seen.
//! - `PAGEMAP_SCAN` reports as written an empty entry of a page table that
//!   exists (a neighbour was touched) and a page faulted in after
//!   `MADV_DONTNEED` without new markers, but never a page only read. So every
//!   page that becomes committed is write-protected first ([`Uffd::protect`]),
//!   and what a scan finds is kept to committed pages by the caller. A hole
//!   (no page table at all) counts as written too, and a reset fills it with
//!   markers: an empty 16 GiB reservation took 11.6 ms and 32 MiB of page
//!   tables (`probes/holes.py`). Scans go over committed spans only.
//! - `PM_SCAN_WP_MATCHING` with `max_pages` re-protects exactly the pages it
//!   reports (the rest stay written for the next ask), and with `vec_len` 0 it
//!   re-protects without reporting: `ResetWriteWatch`.
//! - `process_vm_readv`/`process_vm_writev` on our own pid stop at the first
//!   page that is not readable (writable) and say how far they got.
//! - `PROCMAP_QUERY` (Linux 6.11) answers "the mapping at or after this
//!   address" in one ioctl, where `/proc/self/maps` is one line per mapping
//!   (the title maps about 100,000 single-page views; reading them all for a
//!   `VirtualQuery` of a free address would cost milliseconds).

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::sync::OnceLock;

/// The kernel's page and Windows' page.
pub(crate) const PAGE: usize = 4096;
/// Windows' allocation granularity: reservations and views start on it.
pub(crate) const GRANULE: usize = 64 << 10;
/// A page table's reach (2 MiB): write protection is installed per table.
pub(crate) const TABLE: usize = 2 << 20;

pub(crate) fn errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Where a mapping goes.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Place {
    /// Where the kernel likes.
    Anywhere,
    /// At this address, failing (`EEXIST`) if anything is mapped there.
    Exactly(usize),
    /// At this address, in place of what is there (ours to replace).
    Over(usize),
}

impl Place {
    fn split(self) -> (usize, i32) {
        match self {
            Place::Anywhere => (0, 0),
            Place::Exactly(at) => (at, libc::MAP_FIXED_NOREPLACE),
            Place::Over(at) => (at, libc::MAP_FIXED),
        }
    }
}

fn mapped(p: *mut libc::c_void, place: Place, len: usize) -> io::Result<usize> {
    if p == libc::MAP_FAILED {
        return Err(io::Error::last_os_error());
    }
    // Kernels before 4.17 take MAP_FIXED_NOREPLACE as a hint: never ours to keep.
    if let Place::Exactly(at) = place
        && p as usize != at
    {
        // SAFETY: the mapping the kernel just made elsewhere, nobody knows it.
        unsafe { libc::munmap(p, len) };
        return Err(io::Error::from_raw_os_error(libc::EEXIST));
    }
    Ok(p as usize)
}

/// Says once if `vm.max_map_count` is low for a title that maps about
/// 100,000 single-page views (each a kernel mapping): Proton asks for
/// 1,048,576 or more, and SteamOS sets 2,147,483,642.
pub(crate) fn check_map_count() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let most = std::fs::read_to_string("/proc/sys/vm/max_map_count").ok().and_then(|s| s.trim().parse::<u64>().ok());
        if let Some(most) = most.filter(|&m| m < 1 << 20) {
            tracing::warn!(most, "vm.max_map_count is low: the title's views may run out of mappings (sysctl vm.max_map_count=1048576 or more, as for Proton)");
        }
    });
}

/// Private anonymous memory, never charged to the commit limit: committing
/// is `mprotect` here, and the kernel gives pages as they are touched.
pub(crate) fn map_anon(place: Place, len: usize, prot: i32) -> io::Result<usize> {
    let (at, fixed) = place.split();
    // SAFETY: a new private mapping; `Over` replaces only what the caller owns.
    let p = unsafe {
        libc::mmap(
            at as *mut libc::c_void,
            len,
            prot,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_NORESERVE | fixed,
            -1,
            0,
        )
    };
    mapped(p, place, len)
}

/// `len` bytes of `fd` from `offset`, shared (a section's view) or private
/// (copy on write).
pub(crate) fn map_fd(place: Place, len: usize, prot: i32, shared: bool, fd: RawFd, offset: u64) -> io::Result<usize> {
    let (at, fixed) = place.split();
    let kind = if shared { libc::MAP_SHARED } else { libc::MAP_PRIVATE };
    // SAFETY: maps the caller's descriptor; `Over` replaces only what the caller owns.
    let p = unsafe { libc::mmap(at as *mut libc::c_void, len, prot, kind | fixed, fd, offset as libc::off_t) };
    mapped(p, place, len)
}

/// Address space for `len` bytes, no access, at a multiple of `align` (a
/// power of two, a page at least) of the kernel's choosing.
pub(crate) fn reserve_aligned(len: usize, align: usize) -> io::Result<usize> {
    let span = len.checked_add(align - PAGE).ok_or_else(|| io::Error::from_raw_os_error(libc::ENOMEM))?;
    let p = map_anon(Place::Anywhere, span, libc::PROT_NONE)?;
    let at = p.next_multiple_of(align);
    if at > p {
        unmap(p, at - p)?;
    }
    let (end, span_end) = (at + len, p + span);
    if span_end > end {
        unmap(end, span_end - end)?;
    }
    Ok(at)
}

pub(crate) fn unmap(at: usize, len: usize) -> io::Result<()> {
    // SAFETY: the caller's own mapping.
    if unsafe { libc::munmap(at as *mut libc::c_void, len) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn protect(at: usize, len: usize, prot: i32) -> io::Result<()> {
    // SAFETY: the caller's own pages.
    if unsafe { libc::mprotect(at as *mut libc::c_void, len, prot) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub(crate) fn advise(at: usize, len: usize, advice: i32) -> io::Result<()> {
    // SAFETY: the caller's own pages; the advice is the caller's to give.
    if unsafe { libc::madvise(at as *mut libc::c_void, len, advice) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// The `PROT_*` bits of a Win32 page protection, for a committed page.
/// `PAGE_GUARD` and `PAGE_NOACCESS` are no access; the cache modifiers
/// (`PAGE_NOCACHE`, `PAGE_WRITECOMBINE`) change nothing here.
pub(crate) fn linux_prot(protect: u32) -> i32 {
    use crate::win::*;
    if protect & PAGE_GUARD != 0 {
        return libc::PROT_NONE;
    }
    match protect & 0xff {
        PAGE_READONLY => libc::PROT_READ,
        PAGE_READWRITE | PAGE_WRITECOPY => libc::PROT_READ | libc::PROT_WRITE,
        PAGE_EXECUTE => libc::PROT_EXEC | libc::PROT_READ,
        PAGE_EXECUTE_READ => libc::PROT_READ | libc::PROT_EXEC,
        PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY => libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC,
        _ => libc::PROT_NONE,
    }
}

// userfaultfd (linux/userfaultfd.h).
const UFFD_API: u64 = 0xaa;
const UFFD_USER_MODE_ONLY: libc::c_int = 1;
const UFFD_FEATURE_WP_UNPOPULATED: u64 = 1 << 13;
const UFFD_FEATURE_WP_ASYNC: u64 = 1 << 15;
const UFFDIO_API: libc::c_ulong = 0xc018_aa3f;
const UFFDIO_REGISTER: libc::c_ulong = 0xc020_aa00;
const UFFDIO_WRITEPROTECT: libc::c_ulong = 0xc018_aa06;
const UFFDIO_REGISTER_MODE_WP: u64 = 1 << 1;
const UFFDIO_WRITEPROTECT_MODE_WP: u64 = 1 << 0;

#[repr(C)]
struct UffdioApi {
    api: u64,
    features: u64,
    ioctls: u64,
}

#[repr(C)]
struct UffdioRegister {
    start: u64,
    len: u64,
    mode: u64,
    ioctls: u64,
}

#[repr(C)]
struct UffdioWriteprotect {
    start: u64,
    len: u64,
    mode: u64,
}

/// The process's userfaultfd, in asynchronous write-protect mode: the kernel
/// resolves every write fault itself (clearing the page's protection bit),
/// so no thread reads the descriptor and nothing ever waits on it.
pub(crate) struct Uffd {
    fd: OwnedFd,
}

impl Uffd {
    fn open() -> io::Result<Uffd> {
        // SAFETY: a plain system call; the descriptor is ours on success.
        let fd = unsafe {
            libc::syscall(libc::SYS_userfaultfd, libc::O_CLOEXEC | libc::O_NONBLOCK | UFFD_USER_MODE_ONLY)
        };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: a new descriptor nobody else owns.
        let fd = unsafe { OwnedFd::from_raw_fd(fd as RawFd) };
        let want = UFFD_FEATURE_WP_ASYNC | UFFD_FEATURE_WP_UNPOPULATED;
        let mut api = UffdioApi { api: UFFD_API, features: want, ioctls: 0 };
        // SAFETY: the structure the ioctl reads and fills.
        if unsafe { libc::ioctl(fd.as_raw_fd(), UFFDIO_API, &mut api) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if api.features & want != want {
            return Err(io::Error::other(format!("userfaultfd features {:#x}: no asynchronous write protection", api.features)));
        }
        Ok(Uffd { fd })
    }

    /// Registers `[at, at + len)` (whole mappings of ours) for write protection.
    pub(crate) fn register(&self, at: usize, len: usize) -> io::Result<()> {
        let mut r = UffdioRegister { start: at as u64, len: len as u64, mode: UFFDIO_REGISTER_MODE_WP, ioctls: 0 };
        // SAFETY: the structure the ioctl reads and fills; the range is ours.
        if unsafe { libc::ioctl(self.fd.as_raw_fd(), UFFDIO_REGISTER, &mut r) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Write-protects `[at, at + len)` of a registered range: its next writes
    /// are seen. Only for pages with nothing written to keep.
    pub(crate) fn protect(&self, at: usize, len: usize) -> io::Result<()> {
        let mut w = UffdioWriteprotect { start: at as u64, len: len as u64, mode: UFFDIO_WRITEPROTECT_MODE_WP };
        // SAFETY: the structure the ioctl reads; the range is ours.
        if unsafe { libc::ioctl(self.fd.as_raw_fd(), UFFDIO_WRITEPROTECT, &mut w) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

/// The userfaultfd, opened at the first write-watched allocation; `None`
/// where the kernel has no asynchronous write protection (said once).
pub(crate) fn uffd() -> Option<&'static Uffd> {
    static UFFD: OnceLock<Option<Uffd>> = OnceLock::new();
    UFFD.get_or_init(|| match Uffd::open() {
        Ok(u) => Some(u),
        Err(error) => {
            tracing::warn!(%error, "userfaultfd write protection unavailable: write-watched memory reports every committed page as written (Linux 6.7 or newer is needed)");
            None
        }
    })
    .as_ref()
}

fn open_proc(path: &std::ffi::CStr) -> Option<OwnedFd> {
    // SAFETY: a NUL-terminated path; the descriptor is ours on success.
    let fd = unsafe { libc::open(path.as_ptr(), libc::O_RDONLY | libc::O_CLOEXEC) };
    // SAFETY: a new descriptor nobody else owns.
    (fd >= 0).then(|| unsafe { OwnedFd::from_raw_fd(fd) })
}

/// `/proc/self/pagemap`, kept open.
pub(crate) fn pagemap() -> Option<RawFd> {
    static FD: OnceLock<Option<OwnedFd>> = OnceLock::new();
    FD.get_or_init(|| open_proc(c"/proc/self/pagemap")).as_ref().map(AsRawFd::as_raw_fd)
}

// PAGEMAP_SCAN (linux/fs.h).
const PAGEMAP_SCAN: libc::c_ulong = 0xc060_6610;
const PM_SCAN_WP_MATCHING: u64 = 1 << 0;
const PM_SCAN_CHECK_WPASYNC: u64 = 1 << 1;
const PAGE_IS_WRITTEN: u64 = 1 << 1;

#[repr(C)]
struct PmScanArg {
    size: u64,
    flags: u64,
    start: u64,
    end: u64,
    walk_end: u64,
    vec: u64,
    vec_len: u64,
    max_pages: u64,
    category_inverted: u64,
    category_mask: u64,
    category_anyof_mask: u64,
    return_mask: u64,
}

/// A run of pages a scan found, `[start, end)`.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct PageRegion {
    pub start: u64,
    pub end: u64,
    pub categories: u64,
}

/// One `PAGEMAP_SCAN` of `[start, end)` for written pages: at most
/// `max_pages` (0: no limit) into `out`, re-protecting what it reports when
/// `reset` (with an empty `out`, all it finds). Every mapping in the range
/// must be registered for asynchronous write protection (`EPERM` if not).
/// Returns the runs filled and where the walk stopped.
pub(crate) fn scan_written(start: usize, end: usize, reset: bool, max_pages: usize, out: &mut [PageRegion]) -> io::Result<(usize, usize)> {
    let fd = pagemap().ok_or_else(|| io::Error::from_raw_os_error(libc::ENOENT))?;
    let mut arg = PmScanArg {
        size: size_of::<PmScanArg>() as u64,
        flags: PM_SCAN_CHECK_WPASYNC | if reset { PM_SCAN_WP_MATCHING } else { 0 },
        start: start as u64,
        end: end as u64,
        walk_end: 0,
        vec: if out.is_empty() { 0 } else { out.as_mut_ptr() as u64 },
        vec_len: out.len() as u64,
        max_pages: max_pages as u64,
        category_inverted: 0,
        category_mask: PAGE_IS_WRITTEN,
        category_anyof_mask: 0,
        return_mask: PAGE_IS_WRITTEN,
    };
    // SAFETY: the argument and the `out` runs it points at, sized as said.
    let n = unsafe { libc::ioctl(fd, PAGEMAP_SCAN, &mut arg) };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((n as usize, arg.walk_end as usize))
}

/// What `/proc/self/pagemap` says of the page at `at`: bit 63 present,
/// 62 swapped, 61 a file's or shared page, 56 mapped once.
pub(crate) fn page_flags(at: usize, out: &mut [u64]) -> bool {
    let Some(fd) = pagemap() else { return false };
    let bytes = size_of_val(out);
    // SAFETY: `out` is writable for `bytes`; the offset is the page's entry.
    let n = unsafe { libc::pread(fd, out.as_mut_ptr().cast(), bytes, ((at / PAGE) * 8) as libc::off_t) };
    n == bytes as isize
}

// PROCMAP_QUERY (linux/fs.h, Linux 6.11).
const PROCMAP_QUERY: libc::c_ulong = 0xc068_6611;
const PROCMAP_QUERY_COVERING_OR_NEXT_VMA: u64 = 0x10;
pub(crate) const VMA_READ: u64 = 1;
pub(crate) const VMA_WRITE: u64 = 2;
pub(crate) const VMA_EXEC: u64 = 4;
pub(crate) const VMA_SHARED: u64 = 8;

#[repr(C)]
#[derive(Default)]
struct ProcmapQuery {
    size: u64,
    query_flags: u64,
    query_addr: u64,
    vma_start: u64,
    vma_end: u64,
    vma_flags: u64,
    vma_page_size: u64,
    vma_offset: u64,
    inode: u64,
    dev_major: u32,
    dev_minor: u32,
    vma_name_size: u32,
    build_id_size: u32,
    vma_name_addr: u64,
    build_id_addr: u64,
}

/// A mapping of the process, as the kernel has it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Vma {
    pub start: usize,
    pub end: usize,
    /// `VMA_*` bits.
    pub flags: u64,
    /// Backed by a file (or a memfd).
    pub file: bool,
}

/// The mapping holding `at`, or the first one above it; `None` past the last.
pub(crate) fn vma_from(at: usize) -> Option<Vma> {
    static MAPS: OnceLock<Option<OwnedFd>> = OnceLock::new();
    static NO_QUERY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let fd = MAPS.get_or_init(|| open_proc(c"/proc/self/maps")).as_ref()?;
    if !NO_QUERY.load(std::sync::atomic::Ordering::Relaxed) {
        let mut q = ProcmapQuery {
            size: size_of::<ProcmapQuery>() as u64,
            query_flags: PROCMAP_QUERY_COVERING_OR_NEXT_VMA,
            query_addr: at as u64,
            ..Default::default()
        };
        // SAFETY: the structure the ioctl reads and fills; no name or build id asked.
        if unsafe { libc::ioctl(fd.as_raw_fd(), PROCMAP_QUERY, &mut q) } == 0 {
            return Some(Vma { start: q.vma_start as usize, end: q.vma_end as usize, flags: q.vma_flags, file: q.inode != 0 });
        }
        match errno() {
            libc::ENOENT => return None,
            libc::ENOTTY | libc::EINVAL | libc::EOPNOTSUPP => {
                NO_QUERY.store(true, std::sync::atomic::Ordering::Relaxed);
                tracing::info!("PROCMAP_QUERY unavailable (Linux 6.11 or newer has it): /proc/self/maps is read instead");
            }
            _ => return None,
        }
    }
    vma_from_maps(at)
}

/// [`vma_from`] by reading `/proc/self/maps` whole (kernels before 6.11).
fn vma_from_maps(at: usize) -> Option<Vma> {
    let text = std::fs::read_to_string("/proc/self/maps").ok()?;
    text.lines().find_map(|line| {
        let mut fields = line.split_ascii_whitespace();
        let (range, perms) = (fields.next()?, fields.next()?);
        let (_offset, _dev, inode) = (fields.next()?, fields.next()?, fields.next()?);
        let (start, end) = range.split_once('-')?;
        let (start, end) = (usize::from_str_radix(start, 16).ok()?, usize::from_str_radix(end, 16).ok()?);
        if end <= at {
            return None;
        }
        let p = perms.as_bytes();
        let bit = |k: usize, c: u8, flag: u64| if p.get(k) == Some(&c) { flag } else { 0 };
        let flags = bit(0, b'r', VMA_READ) | bit(1, b'w', VMA_WRITE) | bit(2, b'x', VMA_EXEC) | bit(3, b's', VMA_SHARED);
        Some(Vma { start, end, flags, file: inode != "0" })
    })
}

/// A memfd of `size` bytes (a pagefile-backed section).
pub(crate) fn memfd(size: u64) -> io::Result<OwnedFd> {
    // SAFETY: a NUL-terminated name; the descriptor is ours on success.
    let fd = unsafe { libc::memfd_create(c"sunset-linux-section".as_ptr(), libc::MFD_CLOEXEC) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: a new descriptor nobody else owns.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    // SAFETY: our own descriptor.
    if unsafe { libc::ftruncate(fd.as_raw_fd(), size as libc::off_t) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(fd)
}

/// The size of the file behind `fd`.
pub(crate) fn file_size(fd: RawFd) -> io::Result<u64> {
    // SAFETY: plain data the call fills.
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: `st` is writable; `fd` is the caller's.
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(st.st_size as u64)
}

/// Copies between our own memory through the kernel, which stops at the
/// first page it may not read (or write) instead of faulting: the bytes
/// copied, or the error of the first page.
pub(crate) fn copy_through_kernel(write: bool, remote: usize, local: usize, len: usize) -> io::Result<usize> {
    // The kernel copies at most about 2 GiB a call.
    const PIECE: usize = 1 << 30;
    let mut done = 0;
    while done < len {
        let n = (len - done).min(PIECE);
        let l = libc::iovec { iov_base: (local + done) as *mut libc::c_void, iov_len: n };
        let r = libc::iovec { iov_base: (remote + done) as *mut libc::c_void, iov_len: n };
        // SAFETY: plain system calls on our own process; the kernel checks
        // both ranges page by page and fails rather than fault.
        let got = unsafe {
            if write {
                libc::process_vm_writev(libc::getpid(), &l, 1, &r, 1, 0)
            } else {
                libc::process_vm_readv(libc::getpid(), &l, 1, &r, 1, 0)
            }
        };
        if got < 0 {
            return if done == 0 { Err(io::Error::last_os_error()) } else { Ok(done) };
        }
        done += got as usize;
        if (got as usize) < n {
            break;
        }
    }
    Ok(done)
}
