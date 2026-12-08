//! The exception dispatcher: vectored handlers, frame handlers over the
//! title's unwind data, the unhandled-exception filter, and the jump into a
//! `CONTEXT` that continuing (or unwinding to a handler) ends with.
//!
//! - Vectored handlers are one list for Sunset's (SysV, `windows-sys`'s
//!   `PVECTORED_EXCEPTION_HANDLER`) and the title's (win64, through the guest
//!   `AddVectoredExceptionHandler`); a handler Sunset registers that lies in a
//!   title image is the title's. Sunset's run first when added first, as on
//!   Windows: `console_insn` steps over the Zen 2 instructions this CPU lacks.
//! - Frame handlers are found as `RtlDispatchException` finds them: unwind
//!   the context frame by frame (`unwind::virtual_unwind`), call each
//!   language handler with the exception's context and a
//!   `DISPATCHER_CONTEXT` holding the frame's own. The walk ends at the first
//!   frame that is not title code (Sunset's frames have no `.pdata`).
//! - `RtlUnwindEx` called while an exception is dispatched on the thread
//!   starts from that exception's context (the language handler and our
//!   dispatcher are not title frames); otherwise from its caller's.
//! - A context is resumed by `sunset_linux_restore_context`: the XSAVE image (or
//!   `fxrstor`), the registers, then `iretq`, which sets `rsp`, `rip` and the
//!   flags together without writing below the target's stack pointer.

use std::cell::RefCell;
use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU64, AtomicUsize, Ordering};

use super::signal::Frame;
use super::unwind::{self, Bounds, RuntimeFunction, UNW_FLAG_EHANDLER, UNW_FLAG_UHANDLER};
use super::*;
use crate::{CORE, Export, NT, VCRT, win64};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Abi {
    SysV,
    Win64,
}

#[derive(Clone, Copy)]
struct Handler {
    f: usize,
    abi: Abi,
}

impl Handler {
    fn of(f: usize, guest: bool) -> Handler {
        let abi = if guest || crate::module::in_title_image(f) { Abi::Win64 } else { Abi::SysV };
        Handler { f, abi }
    }

    /// # Safety
    /// `ptrs` is valid for the call; `f` takes one pointer.
    unsafe fn call(self, ptrs: *mut ExceptionPointers) -> i32 {
        // SAFETY: a handler of the ABI it was registered with.
        unsafe {
            match self.abi {
                Abi::SysV => std::mem::transmute::<usize, unsafe extern "C" fn(*mut ExceptionPointers) -> i32>(self.f)(ptrs),
                Abi::Win64 => std::mem::transmute::<usize, unsafe extern "win64" fn(*mut ExceptionPointers) -> i32>(self.f)(ptrs),
            }
        }
    }
}

struct Vectored {
    id: usize,
    handler: Handler,
}

static VECTORED: Mutex<Vec<Vectored>> = Mutex::new(Vec::new());
static CONTINUE: Mutex<Vec<Vectored>> = Mutex::new(Vec::new());
/// The vectored handlers as [`dispatch`] reads them: the list as it stood at the last add or remove,
/// never changed afterwards. A dispatch takes no lock and allocates nothing: it used to collect the
/// list into a `Vec` that a handler's "continue execution" never freed ([`continue_at`] does not
/// return), 88 bytes for each of the title's guarded writes, about 25 MB a second in play. The list a
/// change replaces is left allocated (a dispatch on another thread may be reading it): handlers
/// change a few times a run.
static VECTORED_NOW: AtomicPtr<Vec<Handler>> = AtomicPtr::new(std::ptr::null_mut());
/// Exceptions dispatched; those a vectored handler continued, by the handler's place in the list
/// (the last counter: place 7 and beyond); those left to the title's frames. Read and reset by
/// [`take_counts`] for the line the guard thread logs.
static DISPATCHED: AtomicU64 = AtomicU64::new(0);
static CONTINUED: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
static SEARCHED: AtomicU64 = AtomicU64::new(0);

/// The vectored handlers now, in the order they are asked.
fn vectored_now() -> &'static [Handler] {
    let now = VECTORED_NOW.load(Ordering::Acquire);
    // SAFETY: a list published by `publish` and never freed or changed.
    if now.is_null() { &[] } else { unsafe { &*now } }
}

/// Publishes `all` as the list dispatches read; called with the vectored list's lock held.
fn publish(all: &[Vectored]) {
    let list: Vec<Handler> = all.iter().map(|v| v.handler).collect();
    VECTORED_NOW.store(Box::into_raw(Box::new(list)), Ordering::Release);
}

/// What was dispatched since the last call: exceptions, those each vectored handler continued (its
/// code address beside its count, in the order of the list now), those left to the title's frames.
pub(crate) fn take_counts() -> (u64, Vec<(usize, u64)>, u64) {
    let continued: Vec<(usize, u64)> = CONTINUED
        .iter()
        .enumerate()
        .map(|(i, n)| (vectored_now().get(i).map_or(0, |h| h.f), n.swap(0, Ordering::Relaxed)))
        .collect();
    (DISPATCHED.swap(0, Ordering::Relaxed), continued, SEARCHED.swap(0, Ordering::Relaxed))
}
static NEXT_ID: AtomicUsize = AtomicUsize::new(1);
static UNHANDLED: Mutex<Option<Handler>> = Mutex::new(None);
static ANY: AtomicBool = AtomicBool::new(false);

/// Whether anyone (Sunset or the title) handles exceptions: faults in
/// Sunset's own code go to the default action otherwise.
pub fn has_handlers() -> bool {
    ANY.load(Ordering::Relaxed)
}

fn add(list: &Mutex<Vec<Vectored>>, first: bool, handler: Handler) -> usize {
    crate::init();
    ANY.store(true, Ordering::Relaxed);
    super::signal::start_guard();
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed) << 4;
    let mut all = list.lock().unwrap_or_else(|e| e.into_inner());
    let entry = Vectored { id, handler };
    if first {
        all.insert(0, entry);
    } else {
        all.push(entry);
    }
    if std::ptr::eq(list, &VECTORED) {
        publish(&all);
    }
    id
}

fn remove(list: &Mutex<Vec<Vectored>>, id: usize) -> u32 {
    let mut all = list.lock().unwrap_or_else(|e| e.into_inner());
    let before = all.len();
    all.retain(|v| v.id != id);
    if all.len() != before && std::ptr::eq(list, &VECTORED) {
        publish(&all);
    }
    u32::from(all.len() != before)
}

#[unsafe(no_mangle)]
pub extern "system" fn AddVectoredExceptionHandler(first: u32, handler: usize) -> *mut c_void {
    if handler == 0 {
        return std::ptr::null_mut();
    }
    add(&VECTORED, first != 0, Handler::of(handler, false)) as *mut c_void
}

#[unsafe(no_mangle)]
pub extern "system" fn RemoveVectoredExceptionHandler(handle: *const c_void) -> u32 {
    remove(&VECTORED, handle as usize)
}

extern "system" fn add_vectored_guest(first: u32, handler: usize) -> usize {
    if handler == 0 { 0 } else { add(&VECTORED, first != 0, Handler::of(handler, true)) }
}

extern "system" fn add_continue_guest(first: u32, handler: usize) -> usize {
    if handler == 0 { 0 } else { add(&CONTINUE, first != 0, Handler::of(handler, true)) }
}

extern "system" fn remove_continue_guest(handle: usize) -> u32 {
    remove(&CONTINUE, handle)
}

fn set_filter(handler: Option<Handler>) -> usize {
    crate::init();
    if handler.is_some() {
        ANY.store(true, Ordering::Relaxed);
    }
    let previous = std::mem::replace(&mut *UNHANDLED.lock().unwrap_or_else(|e| e.into_inner()), handler);
    previous.map_or(0, |h| h.f)
}

#[unsafe(no_mangle)]
pub extern "system" fn SetUnhandledExceptionFilter(filter: usize) -> usize {
    set_filter((filter != 0).then(|| Handler::of(filter, false)))
}

extern "system" fn set_filter_guest(filter: usize) -> usize {
    set_filter((filter != 0).then(|| Handler::of(filter, true)))
}

/// The title's direct call: the top-level filter's verdict, or
/// `EXCEPTION_EXECUTE_HANDLER` (end the process) when it has none.
extern "system" fn unhandled_exception_filter(ptrs: *mut ExceptionPointers) -> i32 {
    let filter = *UNHANDLED.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: the title's exception pointers.
    match filter.map(|f| unsafe { f.call(ptrs) }) {
        Some(EXCEPTION_CONTINUE_EXECUTION) => EXCEPTION_CONTINUE_EXECUTION,
        _ => EXCEPTION_EXECUTE_HANDLER,
    }
}

core::arch::global_asm!(
    // Where a faulting thread is sent: rdi = &Frame, rsp 16-aligned. The
    // title's MXCSR and x87 state stay in the context; ours are the defaults.
    ".p2align 4",
    ".globl sunset_linux_dispatch_entry",
    "sunset_linux_dispatch_entry:",
    "ldmxcsr [rip + sunset_linux_default_mxcsr]",
    "fninit",
    "call {dispatch}",
    "ud2",
    ".p2align 2",
    "sunset_linux_default_mxcsr:",
    ".long 0x1F80",
    // sunset_linux_restore_context(ctx: rdi, xsave: rsi or 0) -> !: the FPU and
    // vector state, the registers, then iretq to the context's rip, rsp and
    // flags.
    ".p2align 4",
    ".globl sunset_linux_restore_context",
    "sunset_linux_restore_context:",
    "mov rbx, rdi",
    "test rsi, rsi",
    "jz .Lsunset_linux_restore_fx",
    "mov eax, 0xFFFFFFFF",
    "mov edx, 0xFFFFFFFF",
    "xrstor64 [rsi]",
    "jmp .Lsunset_linux_restore_gpr",
    ".Lsunset_linux_restore_fx:",
    "fxrstor64 [rbx + 0x100]",
    ".Lsunset_linux_restore_gpr:",
    "xor eax, eax",
    "mov ax, ss",
    "push rax",
    "push qword ptr [rbx + 0x98]",
    "mov eax, dword ptr [rbx + 0x44]",
    "push rax",
    "xor eax, eax",
    "mov ax, cs",
    "push rax",
    "push qword ptr [rbx + 0xF8]",
    "mov rax, [rbx + 0x78]",
    "mov rcx, [rbx + 0x80]",
    "mov rdx, [rbx + 0x88]",
    "mov rbp, [rbx + 0xA0]",
    "mov rsi, [rbx + 0xA8]",
    "mov rdi, [rbx + 0xB0]",
    "mov r8, [rbx + 0xB8]",
    "mov r9, [rbx + 0xC0]",
    "mov r10, [rbx + 0xC8]",
    "mov r11, [rbx + 0xD0]",
    "mov r12, [rbx + 0xD8]",
    "mov r13, [rbx + 0xE0]",
    "mov r14, [rbx + 0xE8]",
    "mov r15, [rbx + 0xF0]",
    "mov rbx, [rbx + 0x90]",
    "iretq",
    // RtlCaptureContext(rcx: CONTEXT*), win64: the caller's registers at
    // its call, rip its return address.
    ".p2align 4",
    ".globl sunset_linux_RtlCaptureContext",
    "sunset_linux_RtlCaptureContext:",
    "mov [rcx + 0x78], rax",
    "mov [rcx + 0x80], rcx",
    "mov [rcx + 0x88], rdx",
    "mov [rcx + 0x90], rbx",
    "lea rax, [rsp + 8]",
    "mov [rcx + 0x98], rax",
    "mov [rcx + 0xA0], rbp",
    "mov [rcx + 0xA8], rsi",
    "mov [rcx + 0xB0], rdi",
    "mov [rcx + 0xB8], r8",
    "mov [rcx + 0xC0], r9",
    "mov [rcx + 0xC8], r10",
    "mov [rcx + 0xD0], r11",
    "mov [rcx + 0xD8], r12",
    "mov [rcx + 0xE0], r13",
    "mov [rcx + 0xE8], r14",
    "mov [rcx + 0xF0], r15",
    "mov rax, [rsp]",
    "mov [rcx + 0xF8], rax",
    "pushfq",
    "pop rax",
    "mov [rcx + 0x44], eax",
    "fxsave64 [rcx + 0x100]",
    "stmxcsr [rcx + 0x34]",
    "mov dword ptr [rcx + 0x30], 0x10000F",
    "mov word ptr [rcx + 0x38], 0x33",
    "mov word ptr [rcx + 0x3A], 0x2B",
    "mov word ptr [rcx + 0x3C], 0x2B",
    "mov word ptr [rcx + 0x3E], 0x53",
    "mov word ptr [rcx + 0x40], 0x2B",
    "mov word ptr [rcx + 0x42], 0x2B",
    "mov rax, [rcx + 0x78]",
    "ret",
    // The same for our own code (SysV: rdi), and Sunset's RtlCaptureContext.
    ".p2align 4",
    ".globl sunset_linux_capture_context",
    ".globl RtlCaptureContext",
    "sunset_linux_capture_context:",
    "RtlCaptureContext:",
    "mov rcx, rdi",
    "jmp sunset_linux_RtlCaptureContext",
    // RaiseException(ecx: code, edx: flags, r8d: count, r9: arguments), win64:
    // the caller's context, then the dispatch.
    ".p2align 4",
    ".globl sunset_linux_RaiseException",
    "sunset_linux_RaiseException:",
    "sub rsp, 0x528",
    "mov [rsp + 0x20], rcx",
    "mov [rsp + 0x28], rdx",
    "mov [rsp + 0x30], r8",
    "mov [rsp + 0x38], r9",
    "lea rcx, [rsp + 0x50]",
    "call sunset_linux_RtlCaptureContext",
    "lea rax, [rsp + 0x530]",
    "mov [rsp + 0xE8], rax",
    "mov rax, [rsp + 0x528]",
    "mov [rsp + 0x148], rax",
    "lea rdi, [rsp + 0x50]",
    "mov esi, [rsp + 0x20]",
    "mov edx, [rsp + 0x28]",
    "mov ecx, [rsp + 0x30]",
    "mov r8, [rsp + 0x38]",
    "call {raise}",
    "ud2",
    // RtlRaiseException(rcx: EXCEPTION_RECORD*), win64.
    ".p2align 4",
    ".globl sunset_linux_RtlRaiseException",
    "sunset_linux_RtlRaiseException:",
    "sub rsp, 0x528",
    "mov [rsp + 0x20], rcx",
    "lea rcx, [rsp + 0x50]",
    "call sunset_linux_RtlCaptureContext",
    "lea rax, [rsp + 0x530]",
    "mov [rsp + 0xE8], rax",
    "mov rax, [rsp + 0x528]",
    "mov [rsp + 0x148], rax",
    "lea rdi, [rsp + 0x50]",
    "mov rsi, [rsp + 0x20]",
    "call {raise_record}",
    "ud2",
    // RtlUnwindEx(rcx: frame, rdx: target ip, r8: record, r9: return value,
    // [rsp+0x28]: context, [rsp+0x30]: history), win64.
    ".p2align 4",
    ".globl sunset_linux_RtlUnwindEx",
    "sunset_linux_RtlUnwindEx:",
    "sub rsp, 0x528",
    "mov [rsp + 0x20], rcx",
    "mov [rsp + 0x28], rdx",
    "mov [rsp + 0x30], r8",
    "mov [rsp + 0x38], r9",
    "lea rcx, [rsp + 0x50]",
    "call sunset_linux_RtlCaptureContext",
    "lea rax, [rsp + 0x530]",
    "mov [rsp + 0xE8], rax",
    "mov rax, [rsp + 0x528]",
    "mov [rsp + 0x148], rax",
    "lea rdi, [rsp + 0x50]",
    "mov rsi, [rsp + 0x20]",
    "mov rdx, [rsp + 0x28]",
    "mov rcx, [rsp + 0x30]",
    "mov r8, [rsp + 0x38]",
    "call {unwind}",
    "ud2",
    // RtlUnwind(frame, target ip, record, return value), win64.
    ".p2align 4",
    ".globl sunset_linux_RtlUnwind",
    "sunset_linux_RtlUnwind:",
    "jmp sunset_linux_RtlUnwindEx",
    // _local_unwind(frame, target), win64: an unwind with no record.
    ".p2align 4",
    ".globl sunset_linux_local_unwind",
    "sunset_linux_local_unwind:",
    "xor r8d, r8d",
    "xor r9d, r9d",
    "jmp sunset_linux_RtlUnwindEx",
    // RtlCaptureStackBackTrace(ecx: skip, edx: count, r8: frames, r9: hash), win64.
    ".p2align 4",
    ".globl sunset_linux_RtlCaptureStackBackTrace",
    "sunset_linux_RtlCaptureStackBackTrace:",
    "sub rsp, 0x528",
    "mov [rsp + 0x20], rcx",
    "mov [rsp + 0x28], rdx",
    "mov [rsp + 0x30], r8",
    "mov [rsp + 0x38], r9",
    "lea rcx, [rsp + 0x50]",
    "call sunset_linux_RtlCaptureContext",
    "lea rax, [rsp + 0x530]",
    "mov [rsp + 0xE8], rax",
    "mov rax, [rsp + 0x528]",
    "mov [rsp + 0x148], rax",
    "lea rdi, [rsp + 0x50]",
    "mov esi, [rsp + 0x20]",
    "mov edx, [rsp + 0x28]",
    "mov rcx, [rsp + 0x30]",
    "mov r8, [rsp + 0x38]",
    "call {backtrace}",
    "add rsp, 0x528",
    "ret",
    dispatch = sym dispatch_from_signal,
    raise = sym raise_exception,
    raise_record = sym raise_record,
    unwind = sym unwind_ex,
    backtrace = sym backtrace_from,
);

unsafe extern "C" {
    fn sunset_linux_dispatch_entry();
    fn sunset_linux_restore_context(ctx: *const Context, xsave: *const u8) -> !;
    fn sunset_linux_RtlCaptureContext();
    fn sunset_linux_capture_context(ctx: *mut Context);
    fn sunset_linux_RaiseException();
    fn sunset_linux_RtlRaiseException();
    fn sunset_linux_RtlUnwindEx();
    fn sunset_linux_RtlUnwind();
    fn sunset_linux_local_unwind();
    fn sunset_linux_RtlCaptureStackBackTrace();
}

/// Where a faulting thread is redirected.
pub(crate) fn entry_address() -> usize {
    sunset_linux_dispatch_entry as *const () as usize
}

/// The calling thread's context at its call of this function's caller.
pub fn capture() -> Context {
    let mut ctx = Context::zeroed();
    // SAFETY: a context of ours to fill.
    unsafe { sunset_linux_capture_context(&mut ctx) };
    ctx
}

/// One exception being dispatched on this thread: its context, and the
/// dispatcher's own frame, below which (deeper) a resume leaves it behind.
struct Active {
    ctx: *mut Context,
    frame_addr: usize,
}

thread_local! {
    static ACTIVE: RefCell<Vec<Active>> = const { RefCell::new(Vec::new()) };
}

fn stack_bounds() -> Bounds {
    let (low, high) = crate::teb::stack_limits();
    (low != 0 && high > low).then_some((low, high))
}

/// The XSAVE header of a context with `CONTEXT_XSTATE`, and its length.
///
/// # Safety
/// `ctx` is a context whose `CONTEXT_EX` follows it when the flag is set.
unsafe fn xstate_of(ctx: *const Context) -> Option<(*mut u8, usize)> {
    // SAFETY: forwarded from the caller.
    let flags = unsafe { (*ctx).context_flags };
    if flags & CONTEXT_XSTATE != CONTEXT_XSTATE {
        return None;
    }
    let ex = (ctx as usize + size_of::<Context>()) as *const ContextEx;
    // SAFETY: as above.
    let chunk = unsafe { (*ex).xstate };
    (chunk.length >= 64 && chunk.length < 0x10_0000)
        .then(|| ((ex as isize + chunk.offset as isize) as *mut u8, chunk.length as usize))
}

/// Continues at `ctx`: every register, the vector state when the context
/// has it; dispatches on this thread whose frames are deeper end.
///
/// # Safety
/// `ctx` describes code to run on this thread's stack.
pub unsafe fn resume(ctx: *const Context) -> ! {
    // SAFETY: a valid context, per the caller.
    let mut c = unsafe { *ctx };
    let rsp = c.gpr[RSP] as usize;
    ACTIVE.with(|a| a.borrow_mut().retain(|x| x.frame_addr > rsp));
    c.flt[FLT_MXCSR..FLT_MXCSR + 4].copy_from_slice(&c.mx_csr.to_le_bytes());
    // An XSAVE image in standard form: the legacy area from the context
    // (handlers change XMM registers there), then the header and the rest.
    #[repr(C, align(64))]
    struct Area([u8; 8192]);
    let mut area = Area([0; 8192]);
    // SAFETY: forwarded from the caller.
    let xsave = match unsafe { xstate_of(ctx) } {
        Some((header, len)) if 512 + len <= area.0.len() => {
            area.0[..512].copy_from_slice(&c.flt);
            // SAFETY: the context's header and extended state, `len` bytes.
            unsafe { std::ptr::copy_nonoverlapping(header, area.0.as_mut_ptr().add(512), len) };
            // The legacy components come from the area (not their reset state).
            area.0[512] |= 3;
            // Standard form: no compaction.
            area.0[512 + 8..512 + 16].fill(0);
            area.0.as_ptr()
        }
        _ => std::ptr::null(),
    };
    // SAFETY: the context and image built above, on this thread's stack.
    unsafe { sunset_linux_restore_context(&c, xsave) }
}

extern "C" fn dispatch_from_signal(frame: *mut Frame) -> ! {
    // SAFETY: the frame the signal handler wrote below the faulting stack.
    let f = unsafe { &*frame };
    // SAFETY: as above.
    unsafe { dispatch(f.ctx, f.rec) }
}

extern "C" fn raise_exception(ctx: *mut Context, code: u32, flags: u32, count: u32, args: *const usize) -> ! {
    // SAFETY: the context RaiseException captured on this thread's stack.
    let rip = unsafe { (*ctx).rip } as usize;
    let mut rec = ExceptionRecord::new(code, flags & EXCEPTION_NONCONTINUABLE, rip);
    let count = (count as usize).min(15);
    rec.number_parameters = count as u32;
    if !args.is_null() {
        // SAFETY: the caller's `count` arguments.
        unsafe { std::ptr::copy_nonoverlapping(args, rec.information.as_mut_ptr(), count) };
    }
    // SAFETY: both ours for this dispatch.
    unsafe { dispatch(ctx, &mut rec) }
}

extern "C" fn raise_record(ctx: *mut Context, record: *mut ExceptionRecord) -> ! {
    // SAFETY: the caller's record and the context captured for it.
    unsafe {
        if (*record).address == 0 {
            (*record).address = (*ctx).rip as usize;
        }
        dispatch(ctx, record)
    }
}

/// # Safety
/// `ctx` and `rec` stay valid until the thread is resumed.
unsafe fn dispatch(ctx: *mut Context, rec: *mut ExceptionRecord) -> ! {
    let marker = 0u8;
    let frame_addr = std::ptr::from_ref(&marker) as usize;
    ACTIVE.with(|a| a.borrow_mut().push(Active { ctx, frame_addr }));
    // Title handlers may read gs: (a thread we did not start gets its TEB).
    crate::teb::current();
    let mut ptrs = ExceptionPointers { record: rec, context: ctx };
    DISPATCHED.fetch_add(1, Ordering::Relaxed);
    // Nothing owned may be alive across `continue_at`, which does not return: the published list is
    // borrowed, not collected (see `VECTORED_NOW`).
    for (place, handler) in vectored_now().iter().enumerate() {
        // SAFETY: our pointers, valid for the call.
        if unsafe { handler.call(&mut ptrs) } == EXCEPTION_CONTINUE_EXECUTION {
            CONTINUED[place.min(CONTINUED.len() - 1)].fetch_add(1, Ordering::Relaxed);
            // SAFETY: forwarded from the caller.
            unsafe { continue_at(ctx, rec) };
        }
    }
    SEARCHED.fetch_add(1, Ordering::Relaxed);
    // SAFETY: the record being dispatched.
    note_title_exception(unsafe { &*rec });
    // SAFETY: forwarded from the caller.
    unsafe { walk_frames(ctx, rec) };
    // SAFETY: forwarded from the caller.
    unsafe { unhandled(ctx, rec) }
}

/// Exceptions the vectored handlers leave to the title's own frames (a C++
/// throw, a fault its `__try` catches) are logged once per code and place,
/// then at 10, 100, 1000... of them, with the thrown type of a C++ one. A
/// title that catches a fault goes on with whatever the faulting code held (a
/// lock, a half-built object), and nothing else in the log would tell of it
/// (run 18, 2026-12-05: a lock held by an idle worker froze the loading).
fn note_title_exception(rec: &ExceptionRecord) {
    use std::collections::HashMap;
    static SEEN: Mutex<Option<HashMap<(u32, usize), u64>>> = Mutex::new(None);
    let n = {
        let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        let n = seen.get_or_insert_with(HashMap::new).entry((rec.code, rec.address)).or_insert(0);
        *n += 1;
        *n
    };
    if !matches!(n, 1 | 10 | 100 | 1000 | 10_000 | 100_000 | 1_000_000) {
        return;
    }
    let place = crate::module::mapped_images()
        .into_iter()
        .find(|(base, len, _)| (*base..base + len).contains(&rec.address))
        .map(|(base, _, path)| {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            format!("{name}+{:#x}", rec.address - base)
        })
        .unwrap_or_else(|| format!("{:#x}", rec.address));
    let thrown = if rec.code == 0xE06D_7363 && rec.number_parameters >= 4 { cxx_type(rec) } else { None };
    tracing::warn!(
        code = format_args!("{:#010x}", rec.code),
        place,
        times = n,
        thread = crate::sys::gettid(),
        info = format_args!("{:x?}", &rec.information[..(rec.number_parameters as usize).min(4)]),
        thrown = thrown.as_deref().unwrap_or(""),
        "an exception goes to the title's frame handlers"
    );
}

/// The decorated name of the first catchable type of an MSVC C++ exception
/// (`information`: magic, object, `ThrowInfo` address, image base; the
/// `ThrowInfo`'s catchable type array, then each `CatchableType`'s type
/// descriptor, are RVAs from that base; the name is 16 bytes into it).
fn cxx_type(rec: &ExceptionRecord) -> Option<String> {
    let (info, base) = (rec.information[2], rec.information[3]);
    if info == 0 || base == 0 || !crate::module::in_title_image(info) {
        return None;
    }
    let rva = |at: usize| -> Option<usize> {
        // SAFETY: inside a title image (checked) and the field's 4 bytes.
        let v = unsafe { (at as *const i32).read_unaligned() };
        let p = base.checked_add(usize::try_from(v).ok()?)?;
        crate::module::in_title_image(p).then_some(p)
    };
    let array = rva(info + 12)?;
    let first = rva(array + 4)?;
    let descriptor = rva(first + 4)?;
    let name = descriptor + 16;
    let len = if crate::module::in_title_image(name + 127) { 128 } else { 16 };
    // SAFETY: a NUL-terminated name inside the title image (bounded above).
    let bytes = unsafe { std::slice::from_raw_parts(name as *const u8, len) };
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    Some(String::from_utf8_lossy(&bytes[..end]).into_owned())
}

/// A handler continues the exception: the continue handlers hear of it,
/// and a noncontinuable one is raised as such instead.
///
/// # Safety
/// As [`dispatch`].
unsafe fn continue_at(ctx: *mut Context, rec: *mut ExceptionRecord) -> ! {
    // SAFETY: valid for the whole dispatch.
    if unsafe { (*rec).flags } & EXCEPTION_NONCONTINUABLE != 0 {
        let mut record = ExceptionRecord::new(
            EXCEPTION_NONCONTINUABLE_EXCEPTION,
            EXCEPTION_NONCONTINUABLE,
            // SAFETY: as above.
            unsafe { (*ctx).rip } as usize,
        );
        record.record = rec;
        // SAFETY: as above; the new record lives in this frame, which the
        // nested dispatch never leaves.
        unsafe { dispatch(ctx, &mut record) }
    }
    let mut ptrs = ExceptionPointers { record: rec, context: ctx };
    let list: Vec<Handler> = CONTINUE.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|v| v.handler).collect();
    for handler in list {
        // SAFETY: our pointers, valid for the call.
        if unsafe { handler.call(&mut ptrs) } == EXCEPTION_CONTINUE_EXECUTION {
            break;
        }
    }
    // SAFETY: as above.
    unsafe { resume(ctx) }
}

/// The first pass: asks each title frame's language handler, from the
/// faulting frame out, to take the exception. Returns if nobody does.
///
/// # Safety
/// As [`dispatch`].
unsafe fn walk_frames(ctx: *mut Context, rec: *mut ExceptionRecord) {
    let bounds = stack_bounds();
    // SAFETY: a valid context; its copy never claims the XSAVE state after it.
    let mut c = unsafe { *ctx };
    c.context_flags &= !(CONTEXT_XSTATE & !CONTEXT_AMD64);
    for _ in 0..4096 {
        let pc = c.rip as usize;
        if !stack_ok(&c, bounds) {
            return;
        }
        let mut frame_ctx = c;
        match unwind::lookup(pc) {
            Some((base, entry)) => {
                // SAFETY: an entry of a table we hold.
                let Some(u) = (unsafe { unwind::virtual_unwind(UNW_FLAG_EHANDLER, base, pc, entry, &mut c, bounds) }) else {
                    return;
                };
                if u.handler != 0 {
                    let mut dc = dispatcher_context(base, pc, entry, u, &mut frame_ctx);
                    // SAFETY: a title language handler: (record, frame,
                    // context, dispatcher context), win64.
                    let disposition = unsafe { call_language_handler(u.handler, rec, u.frame, ctx, &mut dc) };
                    match disposition {
                        DISPOSITION_CONTINUE_EXECUTION => {
                            // SAFETY: as above.
                            unsafe { continue_at(ctx, rec) };
                        }
                        DISPOSITION_CONTINUE_SEARCH => {}
                        // A nested exception or a collided unwind: keep
                        // looking from the frame that has it.
                        _ => {}
                    }
                }
            }
            None => {
                // A leaf function has no entry: its return address is at rsp.
                // Anywhere but in title code the walk ends.
                if !unwind::is_title_code(pc) {
                    return;
                }
                let rsp = c.gpr[RSP];
                match bounds.map_or(true, |(l, h)| (rsp as usize) >= l && (rsp as usize) + 8 <= h) {
                    // SAFETY: inside the stack.
                    true => c.rip = unsafe { (rsp as *const u64).read() },
                    false => return,
                }
                c.gpr[RSP] = rsp + 8;
            }
        }
        c.context_flags |= CONTEXT_UNWOUND_TO_CALL;
        if c.rip == 0 {
            return;
        }
    }
}

/// # Safety
/// `handler` is a win64 language handler.
unsafe fn call_language_handler(
    handler: usize,
    rec: *mut ExceptionRecord,
    frame: u64,
    ctx: *mut Context,
    dc: *mut DispatcherContext,
) -> u32 {
    type LanguageHandler = unsafe extern "win64" fn(*mut ExceptionRecord, u64, *mut Context, *mut DispatcherContext) -> u32;
    // SAFETY: forwarded from the caller.
    unsafe { std::mem::transmute::<usize, LanguageHandler>(handler)(rec, frame, ctx, dc) }
}

fn dispatcher_context(
    base: usize,
    pc: usize,
    entry: *const RuntimeFunction,
    u: unwind::Unwound,
    frame_ctx: *mut Context,
) -> DispatcherContext {
    DispatcherContext {
        control_pc: pc as u64,
        image_base: base as u64,
        function_entry: entry,
        establisher_frame: u.frame,
        target_ip: 0,
        context_record: frame_ctx,
        language_handler: u.handler,
        handler_data: u.handler_data,
        history_table: std::ptr::null_mut(),
        scope_index: 0,
        fill: 0,
    }
}

fn stack_ok(c: &Context, bounds: Bounds) -> bool {
    let rsp = c.gpr[RSP] as usize;
    bounds.is_none_or(|(low, high)| rsp >= low && rsp + 8 <= high)
}

/// Nobody took the exception: the unhandled-exception filter, then the end.
///
/// # Safety
/// As [`dispatch`].
unsafe fn unhandled(ctx: *mut Context, rec: *mut ExceptionRecord) -> ! {
    let filter = *UNHANDLED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(handler) = filter {
        let mut ptrs = ExceptionPointers { record: rec, context: ctx };
        // SAFETY: our pointers.
        if unsafe { handler.call(&mut ptrs) } == EXCEPTION_CONTINUE_EXECUTION {
            // SAFETY: as above.
            unsafe { resume(ctx) }
        }
    }
    // SAFETY: valid for the whole dispatch.
    let (code, address, info) = unsafe { ((*rec).code, (*rec).address, (*rec).information) };
    let place = match unwind::image_base_of(address) {
        Some(base) => format!("image {base:#x}+{:#x}", address - base),
        None => format!("{address:#x}"),
    };
    eprintln!("sunset_linux: unhandled exception {code:#010x} at {place} {:x?}", &info[..2]);
    std::process::abort()
}

/// `RtlUnwindEx`: runs the termination handlers of the frames between the
/// exception (or the caller) and `target_frame`, then continues at
/// `target_ip` in that frame with `retval` in `rax`.
extern "C" fn unwind_ex(caller: *mut Context, target_frame: u64, target_ip: u64, rec: *mut ExceptionRecord, retval: u64) -> ! {
    let start = ACTIVE.with(|a| a.borrow().last().map(|x| x.ctx)).unwrap_or(caller);
    let mut local = ExceptionRecord::new(STATUS_UNWIND, 0, 0);
    let rec = if rec.is_null() { &raw mut local } else { rec };
    // SAFETY: a record the caller or this function owns.
    unsafe {
        (*rec).flags |= EXCEPTION_UNWINDING;
        if target_frame == 0 {
            (*rec).flags |= EXCEPTION_EXIT_UNWIND;
        }
    }
    let bounds = stack_bounds();
    // SAFETY: a context of this thread: the dispatch's, or the caller's.
    let mut c = unsafe { *start };
    c.context_flags &= !(CONTEXT_XSTATE & !CONTEXT_AMD64);
    for _ in 0..4096 {
        let pc = c.rip as usize;
        if !stack_ok(&c, bounds) {
            break;
        }
        let mut frame_ctx = c;
        let mut frame = 0;
        match unwind::lookup(pc) {
            Some((base, entry)) => {
                // SAFETY: an entry of a table we hold.
                let Some(u) = (unsafe { unwind::virtual_unwind(UNW_FLAG_UHANDLER, base, pc, entry, &mut c, bounds) }) else {
                    break;
                };
                frame = u.frame;
                if target_frame != 0 && frame > target_frame {
                    break;
                }
                if u.handler != 0 {
                    // SAFETY: valid, per above.
                    unsafe {
                        if frame == target_frame {
                            (*rec).flags |= EXCEPTION_TARGET_UNWIND;
                        }
                    }
                    let mut dc = dispatcher_context(base, pc, entry, u, &mut frame_ctx);
                    dc.target_ip = target_ip;
                    // SAFETY: a title language handler.
                    unsafe {
                        call_language_handler(u.handler, rec, u.frame, &mut frame_ctx, &mut dc);
                        (*rec).flags &= !(EXCEPTION_COLLIDED_UNWIND | EXCEPTION_TARGET_UNWIND);
                    }
                }
            }
            None => {
                if !unwind::is_title_code(pc) {
                    break;
                }
                let rsp = c.gpr[RSP];
                if !bounds.is_none_or(|(l, h)| (rsp as usize) >= l && (rsp as usize) + 8 <= h) {
                    break;
                }
                // SAFETY: inside the stack.
                c.rip = unsafe { (rsp as *const u64).read() };
                c.gpr[RSP] = rsp + 8;
            }
        }
        if frame == target_frame && target_frame != 0 {
            frame_ctx.gpr[RAX] = retval;
            frame_ctx.rip = target_ip;
            frame_ctx.context_flags &= !CONTEXT_UNWOUND_TO_CALL;
            // A consolidated unwind (how the C++ runtime's frame handlers run
            // a catch block): the record's callback runs first and says
            // where the frame goes on (`RtlRestoreContext` does the same).
            // SAFETY: the record the caller passed for this unwind.
            unsafe {
                if (*rec).code == STATUS_UNWIND_CONSOLIDATE && (*rec).number_parameters >= 1 {
                    type Consolidate = unsafe extern "win64" fn(*mut ExceptionRecord) -> u64;
                    frame_ctx.rip = std::mem::transmute::<usize, Consolidate>((*rec).information[0])(rec);
                }
            }
            // SAFETY: the context of a live frame of this thread's stack.
            unsafe { resume(&frame_ctx) };
        }
        c.context_flags |= CONTEXT_UNWOUND_TO_CALL;
        if c.rip == 0 {
            break;
        }
    }
    eprintln!("sunset_linux: RtlUnwindEx found no frame {target_frame:#x}");
    std::process::abort()
}

/// `RtlRestoreContext`: continues at the context. A consolidated unwind
/// (`STATUS_UNWIND_CONSOLIDATE`, C++ catch blocks) first calls the record's
/// callback, which returns where to continue.
extern "system" fn restore_context(ctx: *mut Context, rec: *mut ExceptionRecord) {
    // SAFETY: the caller's context and record (or null).
    unsafe {
        if !rec.is_null() && (*rec).code == STATUS_UNWIND_CONSOLIDATE && (*rec).number_parameters >= 1 {
            type Consolidate = unsafe extern "win64" fn(*mut ExceptionRecord) -> u64;
            let target = std::mem::transmute::<usize, Consolidate>((*rec).information[0])(rec);
            (*ctx).rip = target;
        }
        resume(ctx)
    }
}

/// `__C_specific_handler`: the language handler of `__try`/`__except` and
/// `__try`/`__finally` (the scope table is the handler data).
extern "system" fn c_specific_handler(
    rec: *mut ExceptionRecord,
    frame: u64,
    ctx: *mut Context,
    dc: *mut DispatcherContext,
) -> u32 {
    // SAFETY: records the dispatcher or the unwinder built.
    let (flags, dc) = unsafe { ((*rec).flags, &mut *dc) };
    let table = dc.handler_data as *const u32;
    // SAFETY: the scope table: a count, then 16 bytes per scope.
    let count = unsafe { table.read_unaligned() } as usize;
    let scope = |i: usize| -> [u32; 4] {
        // SAFETY: `i < count`.
        unsafe { (table.add(1 + i * 4) as *const [u32; 4]).read_unaligned() }
    };
    let base = dc.image_base;
    let pc = dc.control_pc;
    let within = |begin: u32, end: u32, at: u64| at >= base + u64::from(begin) && at < base + u64::from(end);
    if flags & (EXCEPTION_UNWINDING | EXCEPTION_EXIT_UNWIND) != 0 {
        for i in dc.scope_index as usize..count {
            let [begin, end, handler, jump] = scope(i);
            if !within(begin, end, pc) {
                continue;
            }
            if flags & EXCEPTION_TARGET_UNWIND != 0 && within(begin, end, dc.target_ip) {
                break;
            }
            if jump != 0 {
                // The target is this `__except`: nothing past it runs.
                if flags & EXCEPTION_TARGET_UNWIND != 0 && dc.target_ip == base + u64::from(jump) {
                    break;
                }
                continue;
            }
            dc.scope_index = i as u32 + 1;
            type Finally = unsafe extern "win64" fn(u8, u64);
            // SAFETY: the title's `__finally` block: (abnormal, frame).
            unsafe { std::mem::transmute::<usize, Finally>((base + u64::from(handler)) as usize)(1, frame) };
        }
        return DISPOSITION_CONTINUE_SEARCH;
    }
    for i in dc.scope_index as usize..count {
        let [begin, end, handler, jump] = scope(i);
        if !within(begin, end, pc) || jump == 0 {
            continue;
        }
        let verdict = if handler == 1 {
            EXCEPTION_EXECUTE_HANDLER
        } else {
            let mut ptrs = ExceptionPointers { record: rec, context: ctx };
            type Filter = unsafe extern "win64" fn(*mut ExceptionPointers, u64) -> i32;
            // SAFETY: the title's filter: (pointers, frame).
            unsafe { std::mem::transmute::<usize, Filter>((base + u64::from(handler)) as usize)(&mut ptrs, frame) }
        };
        if verdict < 0 {
            return DISPOSITION_CONTINUE_EXECUTION;
        }
        if verdict > 0 {
            // SAFETY: the record of the exception being dispatched.
            let code = unsafe { (*rec).code };
            // Unwinds to the `__except` block in this frame, with the
            // exception code in eax; does not return.
            let mut caller = capture();
            unwind_ex(&mut caller, frame, base + u64::from(jump), rec, u64::from(code));
        }
    }
    DISPOSITION_CONTINUE_SEARCH
}

/// C++ exceptions are not handled yet: frames pass them on (and an SEH
/// unwind through C++ frames runs no destructors).
/// shortcut: `__CxxFrameHandler3/4` and `_CxxThrowException` are the next
/// step; a title that throws and catches C++ exceptions needs them.
extern "system" fn cxx_frame_handler(rec: *mut ExceptionRecord, _frame: u64, _ctx: *mut Context, _dc: *mut DispatcherContext) -> u32 {
    // SAFETY: the dispatcher's record.
    let (code, flags) = unsafe { ((*rec).code, (*rec).flags) };
    if code == 0xE06D_7363 && flags & EXCEPTION_UNWINDING == 0 {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| tracing::warn!("a C++ exception reached a frame handler: C++ catch is not implemented yet"));
    }
    DISPOSITION_CONTINUE_SEARCH
}

/// `XSTATE_BV` of a context with `CONTEXT_XSTATE`.
///
/// # Safety
/// As Windows' `GetXStateFeaturesMask`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn GetXStateFeaturesMask(ctx: *const Context, mask: *mut u64) -> i32 {
    if ctx.is_null() {
        return 0;
    }
    // SAFETY: forwarded from the caller.
    let Some((header, _)) = (unsafe { xstate_of(ctx) }) else { return 0 };
    if !mask.is_null() {
        // SAFETY: the header's first word, and the caller's out pointer.
        unsafe { mask.write((header as *const u64).read_unaligned()) };
    }
    1
}

/// Where a feature's state is in a context: 0 and 1 (x87, SSE) in the
/// `FXSAVE` image, the others in the XSAVE area at the offsets CPUID gives
/// (standard form).
///
/// # Safety
/// As Windows' `LocateXStateFeature`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn LocateXStateFeature(ctx: *const Context, feature: u32, length: *mut u32) -> *mut c_void {
    if ctx.is_null() || feature >= 64 {
        return std::ptr::null_mut();
    }
    let (p, len) = match feature {
        // SAFETY: inside the context.
        0 => (unsafe { (*ctx).flt.as_ptr() } as *mut u8, 160),
        // SAFETY: as above.
        1 => (unsafe { (*ctx).flt.as_ptr().add(FLT_XMM) } as *mut u8, 256),
        _ => {
            // SAFETY: forwarded from the caller.
            let Some((header, total)) = (unsafe { xstate_of(ctx) }) else { return std::ptr::null_mut() };
            #[allow(unused_unsafe)]
            // SAFETY: CPUID is always there on x86-64.
            let leaf = unsafe { core::arch::x86_64::__cpuid_count(0xD, feature) };
            let (size, offset) = (leaf.eax as usize, leaf.ebx as usize);
            if size == 0 || offset < 576 || offset - 512 + size > total {
                return std::ptr::null_mut();
            }
            // SAFETY: inside the context's XSAVE area (checked above).
            (unsafe { header.add(offset - 512) }, size as u32)
        }
    };
    if !length.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { length.write(len) };
    }
    p.cast()
}

#[unsafe(no_mangle)]
pub extern "system" fn DebugBreak() {
    // SAFETY: a breakpoint: a debugger, or a breakpoint exception.
    unsafe { std::arch::asm!("int3") };
}

#[unsafe(no_mangle)]
pub extern "system" fn IsDebuggerPresent() -> i32 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let tracer = status.lines().find_map(|l| l.strip_prefix("TracerPid:")).map(str::trim);
    i32::from(tracer.is_some_and(|t| t != "0"))
}

/// Return addresses up the stack from `start` by the unwind tables, ending
/// at the first frame that is not title code.
pub fn backtrace(start: Context, max: usize) -> Vec<usize> {
    let bounds = stack_bounds();
    let mut c = start;
    let mut chain = vec![c.rip as usize];
    while chain.len() < max {
        let pc = c.rip as usize;
        if !stack_ok(&c, bounds) {
            break;
        }
        match unwind::lookup(pc) {
            Some((b, entry)) => {
                // SAFETY: an entry of a table we hold.
                if unsafe { unwind::virtual_unwind(0, b, pc, entry, &mut c, bounds) }.is_none() {
                    break;
                }
            }
            None => {
                if !unwind::is_title_code(pc) {
                    break;
                }
                let rsp = c.gpr[RSP];
                // SAFETY: inside the stack (checked by stack_ok).
                c.rip = unsafe { (rsp as *const u64).read() };
                c.gpr[RSP] = rsp + 8;
            }
        }
        if c.rip == 0 {
            break;
        }
        chain.push(c.rip as usize);
    }
    chain
}

fn store_frames(frames: &[usize], skip: u32, count: u32, out: *mut usize, hash: *mut u32) -> u16 {
    let taken: Vec<usize> = frames.iter().copied().skip(skip as usize).take(count as usize).collect();
    if !out.is_null() {
        // SAFETY: the caller's array of `count` pointers.
        unsafe { std::ptr::copy_nonoverlapping(taken.as_ptr(), out, taken.len()) };
    }
    if !hash.is_null() {
        let h = taken.iter().fold(0u32, |h, &a| h.wrapping_add(a as u32));
        // SAFETY: the caller's out pointer.
        unsafe { hash.write(h) };
    }
    taken.len() as u16
}

/// The title's call: its own frames, by their unwind data.
extern "C" fn backtrace_from(ctx: *mut Context, skip: u32, count: u32, out: *mut usize, hash: *mut u32) -> u16 {
    // SAFETY: the context captured for this call.
    let frames = backtrace(unsafe { *ctx }, (skip + count) as usize);
    store_frames(&frames, skip, count, out, hash)
}

unsafe extern "C" {
    fn _Unwind_Backtrace(trace: extern "C" fn(*mut c_void, *mut c_void) -> i32, arg: *mut c_void) -> i32;
    fn _Unwind_GetIP(ctx: *mut c_void) -> usize;
}

/// Sunset's call: its own frames (DWARF unwind), up to the first title one.
#[unsafe(no_mangle)]
pub extern "system" fn RtlCaptureStackBackTrace(skip: u32, count: u32, out: *mut usize, hash: *mut u32) -> u16 {
    extern "C" fn each(ctx: *mut c_void, arg: *mut c_void) -> i32 {
        // SAFETY: the vector we pass, and the unwinder's context.
        let frames = unsafe { &mut *(arg as *mut Vec<usize>) };
        // SAFETY: as above.
        let ip = unsafe { _Unwind_GetIP(ctx) };
        if ip == 0 || frames.len() >= 256 {
            return 5; // _URC_END_OF_STACK
        }
        frames.push(ip);
        0 // _URC_NO_REASON
    }
    let mut frames: Vec<usize> = Vec::new();
    // SAFETY: a callback that only records addresses.
    unsafe { _Unwind_Backtrace(each, (&mut frames as *mut Vec<usize>).cast()) };
    // Ours is the first frame; Windows does not count it.
    store_frames(&frames, skip + 1, count, out, hash)
}

pub(crate) fn exports() -> Vec<Export> {
    let addr = |f: unsafe extern "C" fn()| f as *const () as usize;
    vec![
        (CORE, "AddVectoredExceptionHandler", win64!(add_vectored_guest; fn(f: u32, h: usize) -> usize)),
        (NT, "RtlAddVectoredExceptionHandler", win64!(add_vectored_guest; fn(f: u32, h: usize) -> usize)),
        (CORE, "RemoveVectoredExceptionHandler", win64!(RemoveVectoredExceptionHandler; fn(h: *const c_void) -> u32)),
        (NT, "RtlRemoveVectoredExceptionHandler", win64!(RemoveVectoredExceptionHandler; fn(h: *const c_void) -> u32)),
        (CORE, "AddVectoredContinueHandler", win64!(add_continue_guest; fn(f: u32, h: usize) -> usize)),
        (CORE, "RemoveVectoredContinueHandler", win64!(remove_continue_guest; fn(h: usize) -> u32)),
        (CORE, "SetUnhandledExceptionFilter", win64!(set_filter_guest; fn(f: usize) -> usize)),
        (CORE, "UnhandledExceptionFilter", win64!(unhandled_exception_filter; fn(p: *mut ExceptionPointers) -> i32)),
        (CORE, "RaiseException", addr(sunset_linux_RaiseException)),
        (NT, "RtlRaiseException", addr(sunset_linux_RtlRaiseException)),
        (NT, "RtlCaptureContext", addr(sunset_linux_RtlCaptureContext)),
        (NT, "RtlUnwindEx", addr(sunset_linux_RtlUnwindEx)),
        (NT, "RtlUnwind", addr(sunset_linux_RtlUnwind)),
        (NT, "RtlRestoreContext", win64!(restore_context; fn(c: *mut Context, r: *mut ExceptionRecord))),
        (NT, "RtlCaptureStackBackTrace", addr(sunset_linux_RtlCaptureStackBackTrace)),
        (CORE, "CaptureStackBackTrace", addr(sunset_linux_RtlCaptureStackBackTrace)),
        (VCRT, "__C_specific_handler", win64!(c_specific_handler; fn(r: *mut ExceptionRecord, f: u64, c: *mut Context, d: *mut DispatcherContext) -> u32)),
        (
            VCRT,
            "__C_specific_handler_noexcept",
            win64!(c_specific_handler; fn(r: *mut ExceptionRecord, f: u64, c: *mut Context, d: *mut DispatcherContext) -> u32),
        ),
        (NT, "__C_specific_handler", win64!(c_specific_handler; fn(r: *mut ExceptionRecord, f: u64, c: *mut Context, d: *mut DispatcherContext) -> u32)),
        (VCRT, "_local_unwind", addr(sunset_linux_local_unwind)),
        (VCRT, "__CxxFrameHandler", win64!(cxx_frame_handler; fn(r: *mut ExceptionRecord, f: u64, c: *mut Context, d: *mut DispatcherContext) -> u32)),
        (VCRT, "__CxxFrameHandler2", win64!(cxx_frame_handler; fn(r: *mut ExceptionRecord, f: u64, c: *mut Context, d: *mut DispatcherContext) -> u32)),
        (VCRT, "__CxxFrameHandler3", win64!(cxx_frame_handler; fn(r: *mut ExceptionRecord, f: u64, c: *mut Context, d: *mut DispatcherContext) -> u32)),
        (VCRT, "__CxxFrameHandler4", win64!(cxx_frame_handler; fn(r: *mut ExceptionRecord, f: u64, c: *mut Context, d: *mut DispatcherContext) -> u32)),
        (CORE, "GetXStateFeaturesMask", win64!(GetXStateFeaturesMask; fn(c: *const Context, m: *mut u64) -> i32)),
        (CORE, "LocateXStateFeature", win64!(LocateXStateFeature; fn(c: *const Context, f: u32, l: *mut u32) -> *mut c_void)),
        (CORE, "DebugBreak", win64!(DebugBreak; fn())),
        (NT, "DbgBreakPoint", win64!(DebugBreak; fn())),
        (CORE, "IsDebuggerPresent", win64!(IsDebuggerPresent; fn() -> i32)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    static SEEN: AtomicU32 = AtomicU32::new(0);

    thread_local! {
        /// Which test's handler takes this thread's faults (handlers are
        /// process-wide, and tests run side by side).
        static ARMED: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
    }

    /// A title-style vectored handler (win64): steps over the faulting
    /// `ud2` and puts a value in rax.
    extern "win64" fn step_over_ud2(ptrs: *mut ExceptionPointers) -> i32 {
        // SAFETY: the dispatcher's pointers.
        let (rec, ctx) = unsafe { (&*(*ptrs).record, &mut *(*ptrs).context) };
        if rec.code != EXCEPTION_ILLEGAL_INSTRUCTION || ARMED.with(|a| a.get()) != 1 {
            return EXCEPTION_CONTINUE_SEARCH;
        }
        SEEN.fetch_add(1, Ordering::SeqCst);
        ctx.rip += 2;
        ctx.gpr[RAX] = 0x5EED;
        EXCEPTION_CONTINUE_EXECUTION
    }

    /// Title-like code (win64) that faults and goes on after the handler
    /// stepped over the fault, keeping its callee-saved registers.
    extern "win64" fn faults_then_returns(x: u64) -> u64 {
        let out: u64;
        // SAFETY: `ud2` raises an exception the test's handler takes.
        unsafe {
            std::arch::asm!(
                "mov r12, {x}",
                "movq xmm6, {x}",
                "ud2",
                "movq rcx, xmm6",
                "add rax, r12",
                "add rax, rcx",
                x = in(reg) x,
                out("rax") out,
                out("r12") _,
                out("rcx") _,
                out("xmm6") _,
            )
        };
        out
    }

    #[test]
    fn an_exception_in_a_win64_function_is_caught_by_a_vectored_handler() {
        crate::init();
        let handle = add_vectored_guest(1, step_over_ud2 as *const () as usize);
        assert_ne!(handle, 0);
        let got = std::thread::spawn(|| {
            ARMED.with(|a| a.set(1));
            faults_then_returns(0x10)
        })
        .join()
        .unwrap();
        assert_eq!(got, 0x5EED + 0x20, "rax from the handler, r12 and xmm6 kept");
        assert!(SEEN.load(Ordering::SeqCst) >= 1);
        RemoveVectoredExceptionHandler(handle as *const c_void);
    }

    /// A thread with no signal stack (a library's; a std thread outside its
    /// closure) takes the signal on the stack it faulted on: the exception
    /// is laid out below the handler, not over it and the kernel's frame
    /// (`signal.rs`'s notes: the handler's `memset` returned to 0).
    #[test]
    fn a_fault_on_a_thread_with_no_signal_stack_is_dispatched() {
        crate::init();
        let handle = add_vectored_guest(1, step_over_ud2 as *const () as usize);
        assert_ne!(handle, 0);
        let got = std::thread::spawn(|| {
            let off = libc::stack_t { ss_sp: std::ptr::null_mut(), ss_flags: libc::SS_DISABLE, ss_size: 0 };
            // SAFETY: a record of ours for the stack std set on this thread.
            let mut std_stack: libc::stack_t = unsafe { std::mem::zeroed() };
            // SAFETY: this thread's own signal stack setting, put back below.
            unsafe { libc::sigaltstack(&off, &mut std_stack) };
            ARMED.with(|a| a.set(1));
            let got = faults_then_returns(0x10);
            // SAFETY: std's stack, still mapped (std unmaps it at the thread's end).
            unsafe { libc::sigaltstack(&std_stack, std::ptr::null_mut()) };
            got
        })
        .join()
        .unwrap();
        assert_eq!(got, 0x5EED + 0x20, "rax from the handler, r12 and xmm6 kept");
        RemoveVectoredExceptionHandler(handle as *const c_void);
    }

    /// RaiseException from win64 code, continued by a SysV handler (Sunset's
    /// kind), returns to its caller.
    #[test]
    fn a_raised_exception_continues_after_raise_exception() {
        crate::init();
        static CODE: AtomicU32 = AtomicU32::new(0);
        extern "C" fn sunset_handler(ptrs: *mut ExceptionPointers) -> i32 {
            // SAFETY: the dispatcher's pointers.
            let rec = unsafe { &*(*ptrs).record };
            if rec.code != 0x2345_6789 {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            CODE.store(rec.code ^ rec.information[0] as u32, Ordering::SeqCst);
            EXCEPTION_CONTINUE_EXECUTION
        }
        let handle = AddVectoredExceptionHandler(0, sunset_handler as *const () as usize);
        type Raise = unsafe extern "win64" fn(u32, u32, u32, *const usize);
        // SAFETY: our RaiseException, win64.
        let raise: Raise = unsafe { std::mem::transmute(sunset_linux_RaiseException as *const ()) };
        let args = [0x1111usize];
        // SAFETY: a continuable exception the handler takes.
        unsafe { raise(0x2345_6789, 0, 1, args.as_ptr()) };
        assert_eq!(CODE.load(Ordering::SeqCst), 0x2345_6789 ^ 0x1111);
        RemoveVectoredExceptionHandler(handle);
    }

    /// A function with `__try`/`__except` as MSVC lays it out (its `.pdata`
    /// added at run time): the fault in the `__try` goes through the frame
    /// walk, `__C_specific_handler` and `RtlUnwindEx` to the `__except`.
    #[test]
    fn a_fault_in_a_try_block_lands_in_its_except_block() {
        crate::init();
        let page = crate::sys::map(4096);
        assert!(!page.is_null());
        let base = page as usize;
        let code: [u8; 22] = [
            0x48, 0x83, 0xEC, 0x28, // 0: sub rsp, 0x28
            0x0F, 0x0B, // 4: ud2 (the __try)
            0xB8, 0x01, 0, 0, 0, // 6: mov eax, 1
            0x48, 0x83, 0xC4, 0x28, // 11: add rsp, 0x28
            0xC3, // 15: ret
            0xB8, 0x42, 0, 0, 0, // 16: mov eax, 0x42 (the __except)
            0xC3, // 21: ret... after the epilogue below
        ];
        // The __except block's epilogue: add rsp, 0x28; ret (at 21).
        let tail: [u8; 5] = [0x48, 0x83, 0xC4, 0x28, 0xC3];
        let handler = c_specific_handler_entry();
        // SAFETY: our fresh page, laid out here, then made executable.
        unsafe {
            std::ptr::copy_nonoverlapping(code.as_ptr(), page, 21);
            std::ptr::copy_nonoverlapping(tail.as_ptr(), page.add(21), 5);
            // 0x80: jmp [rip]; the language handler (within reach of the base).
            std::ptr::copy_nonoverlapping([0xFF, 0x25, 0, 0, 0, 0].as_ptr(), page.add(0x80), 6);
            (page.add(0x86) as *mut u64).write_unaligned(handler as u64);
            // 0x100: UNWIND_INFO v1, EHANDLER, prolog 4, one code: alloc 0x28 at 4.
            std::ptr::copy_nonoverlapping([0x09, 4, 1, 0].as_ptr(), page.add(0x100), 4);
            (page.add(0x104) as *mut u16).write_unaligned((4 << 12) | (2 << 8) | 4);
            (page.add(0x108) as *mut u32).write_unaligned(0x80);
            // The scope table: one scope [4, 11), filter 1 (execute), target 16.
            for (i, v) in [1u32, 4, 11, 1, 16].iter().enumerate() {
                (page.add(0x10C + i * 4) as *mut u32).write_unaligned(*v);
            }
            // 0x180: RUNTIME_FUNCTION [0, 26), unwind 0x100.
            for (i, v) in [0u32, 26, 0x100].iter().enumerate() {
                (page.add(0x180 + i * 4) as *mut u32).write_unaligned(*v);
            }
            libc::mprotect(page.cast(), 4096, libc::PROT_READ | libc::PROT_EXEC);
            assert_eq!(super::super::unwind::RtlAddFunctionTable((base + 0x180) as *const RuntimeFunction, 1, base as u64), 1);
        }
        // SAFETY: the function above, win64.
        let f: extern "win64" fn() -> u32 = unsafe { std::mem::transmute(page) };
        let got = std::thread::spawn(move || f()).join().unwrap();
        assert_eq!(got, 0x42, "the __except block ran and returned");
        super::super::unwind::RtlDeleteFunctionTable((base + 0x180) as *const RuntimeFunction);
    }

    /// The win64 entry of `__C_specific_handler`, as the title would bind it.
    fn c_specific_handler_entry() -> usize {
        exports().iter().find(|(_, name, _)| *name == "__C_specific_handler").map(|e| e.2).unwrap()
    }

    #[test]
    fn a_fault_carries_the_avx_state_and_resumes_with_it() {
        if !std::arch::is_x86_feature_detected!("avx2") {
            return;
        }
        crate::init();
        static UPPER: AtomicU32 = AtomicU32::new(0);
        extern "win64" fn read_ymm(ptrs: *mut ExceptionPointers) -> i32 {
            // SAFETY: the dispatcher's pointers.
            let (rec, ctx) = unsafe { (&*(*ptrs).record, &mut *(*ptrs).context) };
            if rec.code != EXCEPTION_ILLEGAL_INSTRUCTION || ARMED.with(|a| a.get()) != 2 {
                return EXCEPTION_CONTINUE_SEARCH;
            }
            let mut mask = 0;
            let mut len = 0;
            // SAFETY: the dispatcher's context.
            unsafe {
                if GetXStateFeaturesMask(ctx, &mut mask) != 0 && mask & 4 != 0 {
                    let p = LocateXStateFeature(ctx, 2, &mut len) as *const u32;
                    // The upper half of ymm1.
                    UPPER.store(p.add(4).read_unaligned(), Ordering::SeqCst);
                }
            }
            ctx.rip += 2;
            EXCEPTION_CONTINUE_EXECUTION
        }
        let handle = add_vectored_guest(1, read_ymm as *const () as usize);
        ARMED.with(|a| a.set(2));
        let after: u32;
        // SAFETY: AVX is there (checked); `ud2` is taken by the handler.
        unsafe {
            std::arch::asm!(
                "mov eax, 0xABCD1234",
                "vmovd xmm2, eax",
                "vpbroadcastd ymm1, xmm2",
                "ud2",
                "vextracti128 xmm3, ymm1, 1",
                "vmovd {after:e}, xmm3",
                "vzeroupper",
                after = out(reg) after,
                out("eax") _,
                out("xmm1") _,
                out("xmm2") _,
                out("xmm3") _,
            )
        };
        assert_eq!(UPPER.load(Ordering::SeqCst), 0xABCD_1234, "the handler sees the upper half");
        assert_eq!(after, 0xABCD_1234, "the upper half survives the resume");
        RemoveVectoredExceptionHandler(handle as *const c_void);
    }
}
