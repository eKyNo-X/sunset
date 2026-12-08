//! The Win32 values this crate reads and answers: windows-sys' where it has
//! them, the rest from `winnt.h`, `winerror.h` and `ntstatus.h`.

pub(crate) use windows_sys::Win32::System::Memory::{
    FILE_MAP_COPY, FILE_MAP_EXECUTE, FILE_MAP_READ, FILE_MAP_WRITE, MEM_COMMIT, MEM_DECOMMIT, MEM_FREE,
    MEM_IMAGE, MEM_LARGE_PAGES, MEM_MAPPED, MEM_PRESERVE_PLACEHOLDER, MEM_PRIVATE, MEM_RELEASE, MEM_REPLACE_PLACEHOLDER,
    MEM_RESERVE, MEM_RESERVE_PLACEHOLDER, MEM_RESET, MEM_RESET_UNDO, PAGE_EXECUTE, PAGE_EXECUTE_READ,
    PAGE_EXECUTE_READWRITE, PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOACCESS, PAGE_NOCACHE, PAGE_READONLY,
    PAGE_READWRITE, PAGE_TARGETS_INVALID, PAGE_WRITECOMBINE, PAGE_WRITECOPY, SEC_COMMIT, SEC_RESERVE,
};

/// `VirtualAlloc`: the address is chosen from the top.
pub(crate) const MEM_TOP_DOWN: u32 = 0x10_0000;
/// `VirtualAlloc`: the kernel keeps a written bit per page (`GetWriteWatch`).
pub(crate) const MEM_WRITE_WATCH: u32 = 0x20_0000;
/// `VirtualFree`: joins adjacent placeholders.
pub(crate) const MEM_COALESCE_PLACEHOLDERS: u32 = 0x1;
/// `GetWriteWatch`: clears what it reports.
pub(crate) const WRITE_WATCH_FLAG_RESET: u32 = 1;

pub(crate) const ERROR_ACCESS_DENIED: u32 = 5;
pub(crate) const ERROR_INVALID_HANDLE: u32 = 6;
pub(crate) const ERROR_NOT_ENOUGH_MEMORY: u32 = 8;
pub(crate) const ERROR_NOT_SUPPORTED: u32 = 50;
pub(crate) const ERROR_INVALID_PARAMETER: u32 = 87;
pub(crate) const ERROR_INSUFFICIENT_BUFFER: u32 = 122;
pub(crate) const ERROR_NOT_LOCKED: u32 = 158;
pub(crate) const ERROR_ALREADY_EXISTS: u32 = 183;
pub(crate) const ERROR_NO_MORE_ITEMS: u32 = 259;
pub(crate) const ERROR_PARTIAL_COPY: u32 = 299;
pub(crate) const ERROR_INVALID_ADDRESS: u32 = 487;
pub(crate) const ERROR_NOACCESS: u32 = 998;
pub(crate) const ERROR_FILE_INVALID: u32 = 1006;
pub(crate) const ERROR_MAPPED_ALIGNMENT: u32 = 1132;

pub(crate) const STATUS_SUCCESS: i32 = 0;
pub(crate) const STATUS_PARTIAL_COPY: i32 = 0x8000_000d_u32 as i32;
pub(crate) const STATUS_INVALID_INFO_CLASS: i32 = 0xc000_0003_u32 as i32;
pub(crate) const STATUS_INFO_LENGTH_MISMATCH: i32 = 0xc000_0004_u32 as i32;
pub(crate) const STATUS_INVALID_HANDLE: i32 = 0xc000_0008_u32 as i32;
pub(crate) const STATUS_INVALID_PARAMETER: i32 = 0xc000_000d_u32 as i32;
pub(crate) const STATUS_INVALID_ADDRESS: i32 = 0xc000_0141_u32 as i32;

/// A Win32 result: the value, or the error `GetLastError` will say.
pub(crate) type Win<T> = Result<T, u32>;

/// The protection without its modifiers, if it names exactly one of the
/// eight page protections.
pub(crate) fn base_protection(protect: u32) -> Option<u32> {
    let base = protect & 0xff;
    (base.count_ones() == 1).then_some(base)
}

/// Whether `protect` is a protection a page may be given: one base value,
/// and the modifiers only on a base value that allows them (`PAGE_GUARD`
/// and the cache modifiers are refused on `PAGE_NOACCESS`; the two cache
/// modifiers exclude each other).
pub(crate) fn valid_protection(protect: u32) -> bool {
    let known = 0xff | PAGE_GUARD | PAGE_NOCACHE | PAGE_WRITECOMBINE | PAGE_TARGETS_INVALID;
    let Some(base) = base_protection(protect) else { return false };
    let modifiers = protect & (PAGE_GUARD | PAGE_NOCACHE | PAGE_WRITECOMBINE);
    protect & !known == 0
        && !(base == PAGE_NOACCESS && modifiers != 0)
        && protect & (PAGE_NOCACHE | PAGE_WRITECOMBINE) != (PAGE_NOCACHE | PAGE_WRITECOMBINE)
}

/// Whether `protect` writes.
pub(crate) fn writable(protect: u32) -> bool {
    matches!(protect & 0xff, PAGE_READWRITE | PAGE_WRITECOPY | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY)
}

/// Whether `protect` executes.
pub(crate) fn executable(protect: u32) -> bool {
    matches!(protect & 0xff, PAGE_EXECUTE | PAGE_EXECUTE_READ | PAGE_EXECUTE_READWRITE | PAGE_EXECUTE_WRITECOPY)
}
