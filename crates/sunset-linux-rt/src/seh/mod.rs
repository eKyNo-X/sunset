//! Exceptions for title code on Linux: what Windows' ntdll does.
//!
//! - [`signal`]: SIGSEGV, SIGBUS, SIGILL, SIGFPE and SIGTRAP. The memory
//!   lot's hook sees each access fault first (guard pages, the write watch);
//!   a thread reading `gs:` with no TEB gets one; anything else becomes an
//!   `EXCEPTION_RECORD` and a `CONTEXT` (with its XSAVE state) on the
//!   faulting thread's own stack, and the thread is sent to the dispatcher.
//! - [`dispatch`]: vectored handlers (Sunset's SysV ones and the title's
//!   win64 ones, in one list), then the title's frame handlers through its
//!   `.pdata` ([`unwind`]) with `__C_specific_handler` here, then the
//!   unhandled-exception filter. Continuing ends in a jump to a `CONTEXT`
//!   (`xrstor`, then `iretq`, which sets `rsp` without touching the stack
//!   below it: Sunset's own code has a red zone there).
//!
//! Ported from Native-Victory-macOS (`crates/victory-loader/src/native/seh`,
//! GPL-3.0): the unwinder and the dispatch order. What differs: no GS swap
//! (GS is the TEB throughout), Linux's `ucontext_t`, full XSAVE state, and
//! the handlers' third argument is the exception's context, as Windows
//! passes it (`DispatcherContext.ContextRecord` is the frame's).

pub mod dispatch;
pub mod signal;
pub mod unwind;

use crate::Export;

/// `CONTEXT` (x64), 0x4D0 bytes, 16-aligned. The general registers are one
/// array in the order unwind codes number them: rax, rcx, rdx, rbx, rsp,
/// rbp, rsi, rdi, r8 to r15. `flt` is the `FXSAVE` image.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct Context {
    pub p_home: [u64; 6],
    pub context_flags: u32,
    pub mx_csr: u32,
    pub seg_cs: u16,
    pub seg_ds: u16,
    pub seg_es: u16,
    pub seg_fs: u16,
    pub seg_gs: u16,
    pub seg_ss: u16,
    pub eflags: u32,
    pub dr: [u64; 6],
    pub gpr: [u64; 16],
    pub rip: u64,
    pub flt: [u8; 512],
    pub vector_register: [[u8; 16]; 26],
    pub vector_control: u64,
    pub debug_control: u64,
    pub last_branch: [u64; 4],
}

const _: () = {
    assert!(size_of::<Context>() == 0x4D0);
    assert!(std::mem::offset_of!(Context, context_flags) == 0x30);
    assert!(std::mem::offset_of!(Context, eflags) == 0x44);
    assert!(std::mem::offset_of!(Context, gpr) == 0x78);
    assert!(std::mem::offset_of!(Context, rip) == 0xF8);
    assert!(std::mem::offset_of!(Context, flt) == 0x100);
};

pub const RAX: usize = 0;
pub const RCX: usize = 1;
pub const RDX: usize = 2;
pub const RBX: usize = 3;
pub const RSP: usize = 4;
pub const RBP: usize = 5;
pub const RSI: usize = 6;
pub const RDI: usize = 7;

pub const CONTEXT_AMD64: u32 = 0x10_0000;
pub const CONTEXT_CONTROL: u32 = CONTEXT_AMD64 | 0x1;
pub const CONTEXT_INTEGER: u32 = CONTEXT_AMD64 | 0x2;
pub const CONTEXT_SEGMENTS: u32 = CONTEXT_AMD64 | 0x4;
pub const CONTEXT_FLOATING_POINT: u32 = CONTEXT_AMD64 | 0x8;
pub const CONTEXT_FULL: u32 = CONTEXT_CONTROL | CONTEXT_INTEGER | CONTEXT_FLOATING_POINT;
pub const CONTEXT_ALL: u32 = CONTEXT_FULL | CONTEXT_SEGMENTS | CONTEXT_AMD64 | 0x10;
pub const CONTEXT_XSTATE: u32 = CONTEXT_AMD64 | 0x40;
/// A context unwound to a call site: its `rip` is a return address.
pub const CONTEXT_UNWOUND_TO_CALL: u32 = 0x2000_0000;

/// Offsets in the `FXSAVE` image.
pub const FLT_MXCSR: usize = 0x18;
pub const FLT_XMM: usize = 0xA0;

impl Context {
    pub fn zeroed() -> Context {
        // SAFETY: every field is an integer or an array of them.
        unsafe { std::mem::zeroed() }
    }

    pub fn xmm(&self, i: usize) -> [u8; 16] {
        self.flt[FLT_XMM + i * 16..FLT_XMM + i * 16 + 16].try_into().unwrap_or([0; 16])
    }

    pub fn set_xmm(&mut self, i: usize, value: [u8; 16]) {
        self.flt[FLT_XMM + i * 16..FLT_XMM + i * 16 + 16].copy_from_slice(&value);
    }
}

/// `CONTEXT_CHUNK`, and `CONTEXT_EX`, which follows a `CONTEXT` that has
/// `CONTEXT_XSTATE`: offsets from the `CONTEXT_EX` itself.
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct Chunk {
    pub offset: i32,
    pub length: u32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
pub struct ContextEx {
    pub all: Chunk,
    pub legacy: Chunk,
    /// The `XSAVE_AREA_HEADER` and the extended state after it.
    pub xstate: Chunk,
}

/// `EXCEPTION_RECORD`, 0x98 bytes.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ExceptionRecord {
    pub code: u32,
    pub flags: u32,
    pub record: *mut ExceptionRecord,
    pub address: usize,
    pub number_parameters: u32,
    pub information: [usize; 15],
}

const _: () = assert!(size_of::<ExceptionRecord>() == 0x98);

impl ExceptionRecord {
    pub fn new(code: u32, flags: u32, address: usize) -> ExceptionRecord {
        ExceptionRecord { code, flags, record: std::ptr::null_mut(), address, number_parameters: 0, information: [0; 15] }
    }
}

/// `EXCEPTION_POINTERS`.
#[repr(C)]
pub struct ExceptionPointers {
    pub record: *mut ExceptionRecord,
    pub context: *mut Context,
}

/// `DISPATCHER_CONTEXT`: what a language handler is told about its frame.
#[repr(C)]
pub struct DispatcherContext {
    pub control_pc: u64,
    pub image_base: u64,
    pub function_entry: *const unwind::RuntimeFunction,
    pub establisher_frame: u64,
    pub target_ip: u64,
    pub context_record: *mut Context,
    pub language_handler: usize,
    pub handler_data: usize,
    pub history_table: *mut std::ffi::c_void,
    pub scope_index: u32,
    pub fill: u32,
}

pub const EXCEPTION_NONCONTINUABLE: u32 = 0x01;
pub const EXCEPTION_UNWINDING: u32 = 0x02;
pub const EXCEPTION_EXIT_UNWIND: u32 = 0x04;
pub const EXCEPTION_TARGET_UNWIND: u32 = 0x20;
pub const EXCEPTION_COLLIDED_UNWIND: u32 = 0x40;

pub const EXCEPTION_ACCESS_VIOLATION: u32 = 0xC000_0005;
pub const EXCEPTION_IN_PAGE_ERROR: u32 = 0xC000_0006;
pub const EXCEPTION_GUARD_PAGE: u32 = 0x8000_0001;
pub const EXCEPTION_DATATYPE_MISALIGNMENT: u32 = 0x8000_0002;
pub const EXCEPTION_BREAKPOINT: u32 = 0x8000_0003;
pub const EXCEPTION_SINGLE_STEP: u32 = 0x8000_0004;
pub const EXCEPTION_ILLEGAL_INSTRUCTION: u32 = 0xC000_001D;
pub const EXCEPTION_PRIV_INSTRUCTION: u32 = 0xC000_0096;
pub const EXCEPTION_NONCONTINUABLE_EXCEPTION: u32 = 0xC000_0025;
pub const EXCEPTION_INT_DIVIDE_BY_ZERO: u32 = 0xC000_0094;
pub const EXCEPTION_INT_OVERFLOW: u32 = 0xC000_0095;
pub const EXCEPTION_FLT_DIVIDE_BY_ZERO: u32 = 0xC000_008E;
pub const EXCEPTION_FLT_INEXACT_RESULT: u32 = 0xC000_008F;
pub const EXCEPTION_FLT_INVALID_OPERATION: u32 = 0xC000_0090;
pub const EXCEPTION_FLT_OVERFLOW: u32 = 0xC000_0091;
pub const EXCEPTION_FLT_UNDERFLOW: u32 = 0xC000_0093;
pub const EXCEPTION_ARRAY_BOUNDS_EXCEEDED: u32 = 0xC000_008C;
pub const STATUS_FLOAT_MULTIPLE_FAULTS: u32 = 0xC000_02B4;
pub const EXCEPTION_STACK_OVERFLOW: u32 = 0xC000_00FD;
pub const STATUS_UNWIND: u32 = 0xC000_0027;
pub const STATUS_UNWIND_CONSOLIDATE: u32 = 0x8000_0029;
pub const STATUS_INVALID_UNWIND_TARGET: u32 = 0xC000_0029;

pub const EXCEPTION_EXECUTE_HANDLER: i32 = 1;
pub const EXCEPTION_CONTINUE_SEARCH: i32 = 0;
pub const EXCEPTION_CONTINUE_EXECUTION: i32 = -1;

/// Language handler dispositions.
pub const DISPOSITION_CONTINUE_EXECUTION: u32 = 0;
pub const DISPOSITION_CONTINUE_SEARCH: u32 = 1;
pub const DISPOSITION_NESTED_EXCEPTION: u32 = 2;
pub const DISPOSITION_COLLIDED_UNWIND: u32 = 3;

pub(crate) fn exports() -> Vec<Export> {
    let mut all = dispatch::exports();
    all.extend(unwind::exports());
    all
}
