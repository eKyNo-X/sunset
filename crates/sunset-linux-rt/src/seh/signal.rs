//! The signal handler: faults become Windows exceptions.
//!
//! The handler runs on the faulting thread (on its signal stack if it has
//! one, which std gives its threads and `CreateThread` gives ours) and only:
//! 1. asks the memory lot about access faults (`sunset_linux_mem::fault`, through
//!    [`crate::mem::on_access`]): a write-watched page or a lazy commit is
//!    its business and the instruction runs again; a guard page becomes
//!    `STATUS_GUARD_PAGE_VIOLATION`;
//! 2. gives a TEB to a thread that read `gs:` without one of its own
//!    (GS 0, or a base inherited from the thread that created it), and runs
//!    the instruction again;
//! 3. copies the thread's state into a `CONTEXT` (with a `CONTEXT_EX` and
//!    the kernel's XSAVE image, so `LocateXStateFeature` finds the upper
//!    halves of the YMM registers and a resume restores them) and an
//!    `EXCEPTION_RECORD` on the thread's own stack, below its red zone, and
//!    sets the saved state to enter the dispatcher there. Returning from
//!    the handler is the thread's jump into the dispatcher, which runs as
//!    plain code, as `KiUserExceptionDispatcher` does on Windows.
//!
//! A thread with no signal stack takes the signal on the stack it faulted
//! on: the kernel's frame and this handler then sit right below the
//! interrupted rsp and its red zone, exactly where step 3 writes. Threads
//! of libraries have none (vkd3d-proton's, SDL's, the driver's), and neither
//! has a std thread outside its closure (std gives its signal stack to the
//! closure only), where the images' thread notices run title code. Runs 33,
//! 37, 38, 40, 42 and 45 (2026-12-05/06; cores of 42 and 45) ended there: a
//! `vkd3d_fence` thread faulted in the title's TLS callback at its end, the
//! handler zeroed the `CONTEXT`'s place, which held its own frame and the
//! kernel's (`memset` returned to address 0, the stack all zeros, no report).
//! There the exception is laid out below the handler instead ([`HANDLER_ROOM`]).
//!
//! An access to memory released earlier, while the memory lot keeps such
//! ranges with no access (`SUNSET_MEM_QUARANTINE=1`, a diagnostic), is said
//! on stderr with its instruction and address before it goes on as the
//! access violation it is on Windows too ([`say_released`]).
//!
//! Faults nobody can take go to the handler installed before ours (Rust's
//! stack-overflow report, then the default action): signals another
//! process sent, a stack overflow, and faults in Sunset's own code while no
//! vectored handler or filter is registered.
//!
//! Windows' conventions kept: an `int3` reports its own address (Linux
//! leaves `rip` after it), in the record and the context; an access
//! violation's parameters are the kind (0 read, 1 write, 8 execute) and the
//! address; a general-protection fault reads as an access violation at
//! `-1`, or a privileged instruction.

use std::cell::UnsafeCell;
use std::sync::Once;

use super::*;
use crate::mem::{self, Fault};
use crate::teb;

const SIGNALS: [i32; 5] = [libc::SIGSEGV, libc::SIGBUS, libc::SIGILL, libc::SIGFPE, libc::SIGTRAP];

struct OldActions(UnsafeCell<[libc::sigaction; 32]>);

// SAFETY: written once, before our handler can run (see `install`).
unsafe impl Sync for OldActions {}

static OLD: OldActions = OldActions(UnsafeCell::new(unsafe { std::mem::zeroed() }));

/// Installs the handler, once per process.
pub fn install() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        for signal in SIGNALS {
            // SAFETY: a valid action; the old one is kept for chaining
            // before any signal can reach ours.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = on_signal as *const () as usize;
                action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
                libc::sigemptyset(&mut action.sa_mask);
                let old = (OLD.0.get() as *mut libc::sigaction).add(signal as usize);
                libc::sigaction(signal, &action, old);
            }
        }
    });
}

/// Starts [`guard`]'s thread, once. Not from [`install`]: a thread started
/// there enters sunset-linux-rt's thread start, which runs `crate::init` and so
/// `install` again inside its `Once` (run 26 hung at start, one thread on
/// a futex). Called when the first vectored handler is added, at run time.
pub(crate) fn start_guard() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new().name("sunset-linux-sigguard".into()).spawn(guard);
    });
}

/// Every 10 s, beside the fps line: how many exceptions were dispatched and who continued them. Each
/// is a signal, a walk of the vectored handlers and a restored context on the thread that faulted: a
/// cost of the layer that no other line shows. Measured in the cell on an Intel i9-12900K (perf-15,
/// 2026-12-07): 250,000 to 285,000 a second, all continued by `sunset_loader::crash::handler`, the
/// console's Zen 2 instructions this processor lacks (not the guarded writes of `sunset_gpu::watch`,
/// as this comment and the commit that added the line first said: no view is guarded there). A handler is named by its offset in its file (`addr2line -e <file> <offset>`).
fn exceptions_line() {
    let (dispatched, continued, searched) = super::dispatch::take_counts();
    if dispatched == 0 {
        return;
    }
    let by: Vec<String> = continued
        .iter()
        .enumerate()
        .filter(|(_, (_, n))| *n > 0)
        .map(|(place, (f, n))| {
            // SAFETY: dladdr on a code address (any value is accepted).
            let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
            let base = if unsafe { libc::dladdr(*f as *const libc::c_void, &mut info) } != 0 { info.dli_fbase as usize } else { 0 };
            format!("#{place} +{:#x}: {:.0}", f.wrapping_sub(base), *n as f64 / 10.0)
        })
        .collect();
    tracing::info!(
        "sunset_linux exceptions: {:.0} a second dispatched; continued by vectored handler (place +offset: a second): {}; left to the title's frames {:.1} a second",
        dispatched as f64 / 10.0,
        if by.is_empty() { "none".to_owned() } else { by.join(", ") },
        searched as f64 / 10.0,
    );
}

/// Puts our handler back when a library replaced it, once a second.
///
/// Run 25 (2026-12-05) ended on a fault in Sunset's protected copy
/// (`sunset_safe_copy_at`, a title page with no access) that Sunset's own
/// vectored handler sends to the copy's failing exit: the process got the
/// default action instead, as if our handler were no longer the one
/// installed. Host libraries loaded later can install their own: DXC's
/// LLVM (`libdxcompiler.so`) does, as sunset-linux-gfx loads it at start (run 27:
/// all five signals, 75 ms after the load). The handler found in our place
/// is logged and dropped: LLVM's only tidies up after DXC's own crashes, and
/// chaining to it would loop (it puts back the handler it found, ours, and
/// returns, so the fault comes back to us). Faults that are not ours still go
/// to the handler from before sunset_linux (Rust's, then the default action).
fn guard() {
    let ours = on_signal as *const () as usize;
    let mut seconds = 0u32;
    loop {
        std::thread::sleep(std::time::Duration::from_secs(1));
        seconds += 1;
        if seconds % 10 == 0 {
            exceptions_line();
        }
        for signal in SIGNALS {
            // SAFETY: reads the current action into a zeroed one of ours.
            let mut now: libc::sigaction = unsafe { std::mem::zeroed() };
            unsafe { libc::sigaction(signal, std::ptr::null(), &mut now) };
            if now.sa_sigaction == ours {
                continue;
            }
            // SAFETY: dladdr on a code address (any value is accepted).
            let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
            let library = if unsafe { libc::dladdr(now.sa_sigaction as *const libc::c_void, &mut info) } != 0 && !info.dli_fname.is_null() {
                // SAFETY: dladdr's NUL-terminated file name.
                unsafe { std::ffi::CStr::from_ptr(info.dli_fname) }.to_string_lossy().into_owned()
            } else {
                String::from("?")
            };
            // The flags say whether theirs resets itself on delivery (SA_RESETHAND):
            // two threads faulting together would then meet the default action.
            tracing::warn!(signal, handler = format_args!("{:#x}", now.sa_sigaction), flags = format_args!("{:#x}", now.sa_flags), library,
                "sunset_linux: another handler took a fault signal: ours is put back");
            // SAFETY: as in `install`; OLD keeps the handler from before sunset_linux.
            unsafe {
                let mut action: libc::sigaction = std::mem::zeroed();
                action.sa_sigaction = ours;
                action.sa_flags = libc::SA_SIGINFO | libc::SA_ONSTACK;
                libc::sigemptyset(&mut action.sa_mask);
                libc::sigaction(signal, &action, std::ptr::null_mut());
            }
        }
    }
}

/// Says on stderr why a fault goes to the handler before ours
/// (async-signal-safe: one `write` of a stack buffer).
fn say_chained(signal: i32, rip: u64, addr: usize, why: &[u8]) {
    let mut buf = [0u8; 160];
    let mut n = 0;
    let mut put = |b: &[u8]| {
        let k = b.len().min(buf.len() - n);
        buf[n..n + k].copy_from_slice(&b[..k]);
        n += k;
    };
    let hex = |v: u64| {
        let mut h = [0u8; 18];
        h[0] = b'0';
        h[1] = b'x';
        for i in 0..16 {
            let d = ((v >> ((15 - i) * 4)) & 0xF) as u8;
            h[2 + i] = if d < 10 { b'0' + d } else { b'a' + d - 10 };
        }
        h
    };
    put(b"sunset_linux: signal ");
    put(&[b'0' + (signal / 10) as u8, b'0' + (signal % 10) as u8]);
    put(b" at rip ");
    put(&hex(rip));
    put(b" addr ");
    put(&hex(addr as u64));
    put(b" goes to the previous handler: ");
    put(why);
    put(b"\n");
    // SAFETY: a write of our own buffer to stderr.
    unsafe { libc::write(2, buf.as_ptr().cast(), n) };
}

/// Says on stderr that `rip` reads or writes memory released earlier (the
/// memory lot's quarantine): the first 64 times, then no more
/// (async-signal-safe: one `write` of a stack buffer).
fn say_released(rip: u64, addr: usize, write: bool) {
    static SAID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = SAID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    if n > 64 {
        return;
    }
    let mut buf = [0u8; 200];
    let mut len = 0;
    let mut put = |b: &[u8]| {
        let k = b.len().min(buf.len() - len);
        buf[len..len + k].copy_from_slice(&b[..k]);
        len += k;
    };
    let hex = |v: u64| {
        let mut h = [0u8; 18];
        h[0] = b'0';
        h[1] = b'x';
        for i in 0..16 {
            let d = ((v >> ((15 - i) * 4)) & 0xF) as u8;
            h[2 + i] = if d < 10 { b'0' + d } else { b'a' + d - 10 };
        }
        h
    };
    if n == 64 {
        put(b"sunset_linux: quarantine: more accesses to released memory, not said any more\n");
    } else {
        put(b"sunset_linux: quarantine: rip ");
        put(&hex(rip));
        put(if write { b" writes " } else { b" reads " });
        put(&hex(addr as u64));
        put(b", memory released earlier (thread ");
        let mut tid = crate::sys::gettid();
        let mut digits = [0u8; 10];
        let mut at = digits.len();
        loop {
            at -= 1;
            digits[at] = b'0' + (tid % 10) as u8;
            tid /= 10;
            if tid == 0 {
                break;
            }
        }
        put(&digits[at..]);
        put(b")\n");
    }
    // SAFETY: a write of our own buffer to stderr.
    unsafe { libc::write(2, buf.as_ptr().cast(), len) };
}

/// Page-fault error code bits (`REG_ERR` for trap 14).
const PF_WRITE: u64 = 0x2;
const PF_FETCH: u64 = 0x10;
const TRAP_PAGE_FAULT: u64 = 14;
const TRAP_GP: u64 = 13;
const TRAP_BREAKPOINT: u64 = 3;
const TRAP_DEBUG: u64 = 1;
const TRAP_SIMD: u64 = 19;

// `si_code` of SIGFPE (asm-generic/siginfo.h).
const FPE_INTDIV: i32 = 1;
const FPE_INTOVF: i32 = 2;
const FPE_FLTDIV: i32 = 3;
const FPE_FLTOVF: i32 = 4;
const FPE_FLTUND: i32 = 5;
const FPE_FLTRES: i32 = 6;
const FPE_FLTSUB: i32 = 8;

/// `struct _fpx_sw_bytes` in the FXSAVE image's software area.
const FP_XSTATE_MAGIC1: u32 = 0x4650_5853;
const SW_BYTES: usize = 464;

/// Whether the instruction at `rip` addresses memory through GS.
///
/// # Safety
/// `rip` is readable code.
unsafe fn uses_gs(rip: usize) -> bool {
    for i in 0..15 {
        // SAFETY: forwarded from the caller (an instruction is at most 15 bytes).
        match unsafe { *((rip + i) as *const u8) } {
            0x65 => return true,
            0x26 | 0x2E | 0x36 | 0x3E | 0x64 | 0x66 | 0x67 | 0xF0 | 0xF2 | 0xF3 | 0x40..=0x4F => {}
            _ => return false,
        }
    }
    false
}

/// What a fault in a privileged instruction looks like on Windows.
///
/// # Safety
/// `rip` is readable code.
unsafe fn privileged(rip: usize) -> bool {
    // SAFETY: forwarded from the caller.
    let b = unsafe { std::slice::from_raw_parts(rip as *const u8, 3) };
    matches!(b[0], 0xF4 | 0xFA | 0xFB | 0xE4..=0xE7 | 0xEC..=0xEF | 0x6C..=0x6F)
        || (b[0] == 0x0F && matches!(b[1], 0x06 | 0x08 | 0x09 | 0x30 | 0x32 | 0x20..=0x23))
}

/// Kept free below the kernel's frame when the handler runs on the stack
/// that faulted: this handler's own frames and those of a signal that
/// interrupts it (the thread-control signal parks there), before the
/// exception's `CONTEXT`.
const HANDLER_ROOM: usize = 16 * 1024;

/// Where the redirected thread finds its exception.
#[repr(C)]
pub(crate) struct Frame {
    pub ctx: *mut Context,
    pub rec: *mut ExceptionRecord,
    /// The XSAVE image after the `CONTEXT_EX`, null if there is none.
    pub xsave: *mut u8,
}

/// # Safety
/// Called by the kernel with a valid `siginfo_t` and `ucontext_t`.
unsafe extern "C" fn on_signal(signal: i32, info: *mut libc::siginfo_t, uc: *mut libc::c_void) {
    let errno = crate::sys::errno();
    // SAFETY: the kernel's records for this signal.
    unsafe { handle(signal, info, uc.cast()) };
    // SAFETY: glibc's errno of this thread, as it was.
    unsafe { *libc::__errno_location() = errno };
}

/// # Safety
/// As [`on_signal`].
unsafe fn handle(signal: i32, info: *mut libc::siginfo_t, uc: *mut libc::ucontext_t) {
    // SAFETY: the kernel's records.
    let (code, addr, mc) = unsafe { ((*info).si_code, (*info).si_addr() as usize, &mut (*uc).uc_mcontext) };
    let g = |r: i32| mc.gregs[r as usize] as u64;
    let (rip, rsp, trap, err) = (g(libc::REG_RIP), g(libc::REG_RSP), g(libc::REG_TRAPNO), g(libc::REG_ERR));
    // Sent by a process (kill, tgkill, raise), not raised by an instruction.
    if code <= 0 && signal != libc::SIGTRAP {
        say_chained(signal, rip, addr, b"sent by a process");
        // SAFETY: the same arguments.
        return unsafe { chain(signal, info, uc) };
    }
    let page_fault = trap == TRAP_PAGE_FAULT && matches!(signal, libc::SIGSEGV | libc::SIGBUS);
    let fetch = page_fault && (err & PF_FETCH != 0 || addr as u64 == rip);
    let mut guard = false;
    if page_fault {
        match mem::on_access(addr, err & PF_WRITE != 0) {
            Fault::Handled => return,
            Fault::Guard => guard = true,
            Fault::NotOurs => {
                if mem::released(addr) {
                    say_released(rip, addr, err & PF_WRITE != 0);
                }
            }
        }
    }
    // SAFETY: not a fetch fault, so `rip` is readable code.
    if signal == libc::SIGSEGV && page_fault && !fetch && !teb::gs_is_own_teb() && unsafe { uses_gs(rip as usize) } {
        if teb::adopt_in_signal() {
            return;
        }
    }
    if stack_overflow(addr, rsp as usize, page_fault) {
        say_chained(signal, rip, addr, b"a stack overflow");
        // SAFETY: the same arguments.
        return unsafe { chain(signal, info, uc) };
    }
    let title = super::unwind::is_title_code(rip as usize);
    if !title && !super::dispatch::has_handlers() {
        say_chained(signal, rip, addr, b"no handler registered");
        // SAFETY: the same arguments.
        return unsafe { chain(signal, info, uc) };
    }

    // The kernel's FPU image: FXSAVE, followed by the XSAVE header and the
    // extended state when its software bytes say so.
    let fp = mc.fpregs as *const u8;
    let xsave_len = if fp.is_null() {
        0
    } else {
        // SAFETY: the software bytes of the kernel's FXSAVE image.
        unsafe {
            if (fp.add(SW_BYTES) as *const u32).read_unaligned() == FP_XSTATE_MAGIC1 {
                (fp.add(SW_BYTES + 16) as *const u32).read_unaligned() as usize
            } else {
                0
            }
        }
    };
    let has_xsave = xsave_len >= 576;
    // Whether the kernel's frame (`uc` is in it), and so this handler, is on
    // the stack that faulted: the thread has no signal stack, or it faulted
    // on it. The kernel's record of the signal stack says which.
    // SAFETY: the kernel's record.
    let alt = unsafe { (*uc).uc_stack };
    let on_alt = |p: usize| alt.ss_size != 0 && p.wrapping_sub(alt.ss_sp as usize) < alt.ss_size;
    let same_stack = !on_alt(uc as usize) || on_alt(rsp as usize);
    // Below the interrupted rsp and its red zone (Sunset's code has one), or
    // below this handler when it runs there itself (the module's notes).
    // Everything is written in place: this handler may run on std's small
    // signal stack, which a `CONTEXT` of its own would overflow.
    let top = if same_stack { uc as usize - HANDLER_ROOM } else { rsp as usize - 128 - 64 };
    let xsave_at = if has_xsave { (top - xsave_len) & !63 } else { top & !63 };
    let ctx_at = (xsave_at - 0x500) & !15;
    let rec_at = (ctx_at - size_of::<ExceptionRecord>() - 16) & !15;
    let frame_at = (rec_at - size_of::<Frame>() - 16) & !15;
    if same_stack {
        // The stack must reach that far down (the dispatcher starts there).
        let floor = if on_alt(uc as usize) {
            alt.ss_sp as usize
        } else if teb::gs_is_own_teb() {
            teb::stack_limits().0
        } else {
            0
        };
        if frame_at < floor + 4 * crate::sys::PAGE {
            say_chained(signal, rip, addr, b"no stack left below the handler");
            // SAFETY: the same arguments.
            return unsafe { chain(signal, info, uc) };
        }
    }
    // SAFETY: the thread's own stack below its rsp and red zone, which
    // nothing uses; the kernel's image is `xsave_len` bytes (512 without
    // the extended state).
    let (ctx, rec) = unsafe {
        std::ptr::write_bytes(ctx_at as *mut u8, 0, size_of::<Context>() + size_of::<ContextEx>());
        std::ptr::write_bytes(rec_at as *mut u8, 0, size_of::<ExceptionRecord>());
        (&mut *(ctx_at as *mut Context), &mut *(rec_at as *mut ExceptionRecord))
    };
    rec.address = rip as usize;
    match signal {
        libc::SIGSEGV | libc::SIGBUS if guard => {
            rec.code = EXCEPTION_GUARD_PAGE;
            rec.number_parameters = 2;
            rec.information[0] = usize::from(err & PF_WRITE != 0);
            rec.information[1] = addr;
        }
        libc::SIGBUS if code == libc::BUS_ADRALN => rec.code = EXCEPTION_DATATYPE_MISALIGNMENT,
        libc::SIGBUS if code == libc::BUS_ADRERR => {
            rec.code = EXCEPTION_IN_PAGE_ERROR;
            rec.number_parameters = 3;
            rec.information[0] = usize::from(err & PF_WRITE != 0);
            rec.information[1] = addr;
            rec.information[2] = 0xC000_0185; // STATUS_IO_DEVICE_ERROR
        }
        // SAFETY: a general-protection fault leaves `rip` on readable code.
        libc::SIGSEGV if trap == TRAP_GP && unsafe { privileged(rip as usize) } => rec.code = EXCEPTION_PRIV_INSTRUCTION,
        libc::SIGSEGV | libc::SIGBUS => {
            rec.code = EXCEPTION_ACCESS_VIOLATION;
            rec.number_parameters = 2;
            rec.information[0] = if fetch { 8 } else { usize::from(err & PF_WRITE != 0) };
            rec.information[1] = if trap == TRAP_GP { usize::MAX } else { addr };
        }
        libc::SIGILL => rec.code = EXCEPTION_ILLEGAL_INSTRUCTION,
        libc::SIGFPE => {
            rec.code = match code {
                _ if trap == TRAP_SIMD => STATUS_FLOAT_MULTIPLE_FAULTS,
                FPE_INTDIV => EXCEPTION_INT_DIVIDE_BY_ZERO,
                FPE_INTOVF => EXCEPTION_INT_OVERFLOW,
                FPE_FLTDIV => EXCEPTION_FLT_DIVIDE_BY_ZERO,
                FPE_FLTOVF => EXCEPTION_FLT_OVERFLOW,
                FPE_FLTUND => EXCEPTION_FLT_UNDERFLOW,
                FPE_FLTRES => EXCEPTION_FLT_INEXACT_RESULT,
                FPE_FLTSUB => EXCEPTION_ARRAY_BOUNDS_EXCEEDED,
                _ => EXCEPTION_FLT_INVALID_OPERATION,
            }
        }
        _ if trap == TRAP_BREAKPOINT => {
            // `int3` leaves rip after it; Windows reports its address in both.
            rec.code = EXCEPTION_BREAKPOINT;
            rec.address = rip as usize - 1;
            rec.number_parameters = 1;
        }
        _ if trap == TRAP_DEBUG => rec.code = EXCEPTION_SINGLE_STEP,
        _ => {
            say_chained(signal, rip, addr, b"a kind with no exception");
            // SAFETY: the same arguments.
            return unsafe { chain(signal, info, uc) };
        }
    }
    ctx.context_flags = CONTEXT_ALL;
    for (i, r) in [
        libc::REG_RAX,
        libc::REG_RCX,
        libc::REG_RDX,
        libc::REG_RBX,
        libc::REG_RSP,
        libc::REG_RBP,
        libc::REG_RSI,
        libc::REG_RDI,
        libc::REG_R8,
        libc::REG_R9,
        libc::REG_R10,
        libc::REG_R11,
        libc::REG_R12,
        libc::REG_R13,
        libc::REG_R14,
        libc::REG_R15,
    ]
    .into_iter()
    .enumerate()
    {
        ctx.gpr[i] = g(r);
    }
    ctx.rip = rec.address as u64;
    ctx.eflags = g(libc::REG_EFL) as u32;
    let segs = g(libc::REG_CSGSFS);
    ctx.seg_cs = segs as u16;
    ctx.seg_gs = (segs >> 16) as u16;
    ctx.seg_fs = (segs >> 32) as u16;
    ctx.seg_ds = 0x2B;
    ctx.seg_es = 0x2B;
    ctx.seg_ss = 0x2B;
    if !fp.is_null() {
        // SAFETY: the kernel's 512-byte FXSAVE image.
        unsafe { std::ptr::copy_nonoverlapping(fp, ctx.flt.as_mut_ptr(), 512) };
        ctx.mx_csr = u32::from_le_bytes([ctx.flt[FLT_MXCSR], ctx.flt[FLT_MXCSR + 1], ctx.flt[FLT_MXCSR + 2], ctx.flt[FLT_MXCSR + 3]]);
    }
    let xsave = if has_xsave { xsave_at as *mut u8 } else { std::ptr::null_mut() };
    let ex_at = ctx_at + size_of::<Context>();
    // SAFETY: the same stack area, laid out above.
    unsafe {
        if has_xsave {
            ctx.context_flags |= CONTEXT_XSTATE;
            std::ptr::copy_nonoverlapping(fp, xsave, xsave_len);
        }
        let end = if has_xsave { xsave_at + xsave_len } else { ex_at + size_of::<ContextEx>() };
        (ex_at as *mut ContextEx).write(ContextEx {
            all: Chunk { offset: -(size_of::<Context>() as i32), length: (end - ctx_at) as u32 },
            legacy: Chunk { offset: -(size_of::<Context>() as i32), length: size_of::<Context>() as u32 },
            xstate: if has_xsave {
                Chunk { offset: (xsave_at + 512) as i32 - ex_at as i32, length: (xsave_len - 512) as u32 }
            } else {
                Chunk::default()
            },
        });
        (frame_at as *mut Frame).write(Frame { ctx: ctx_at as *mut Context, rec: rec_at as *mut ExceptionRecord, xsave });
    }
    let entry_rsp = frame_at & !15;
    mc.gregs[libc::REG_RIP as usize] = super::dispatch::entry_address() as i64;
    mc.gregs[libc::REG_RSP as usize] = entry_rsp as i64;
    mc.gregs[libc::REG_RDI as usize] = frame_at as i64;
    // Direction, trap and alignment-check flags clear, as code expects at a call.
    mc.gregs[libc::REG_EFL as usize] &= !(0x400 | 0x100 | 0x4_0000);
}

/// The general registers, flags, segments and FXSAVE image of `uc` into
/// `ctx` (`CONTEXT_FULL | CONTEXT_SEGMENTS`). Async-signal-safe.
///
/// # Safety
/// `uc` is the kernel's context of a signal being handled.
pub(crate) unsafe fn context_from(uc: *const libc::ucontext_t, ctx: &mut Context) {
    // SAFETY: forwarded from the caller.
    let mc = unsafe { &(*uc).uc_mcontext };
    let g = |r: i32| mc.gregs[r as usize] as u64;
    for (i, r) in [
        libc::REG_RAX,
        libc::REG_RCX,
        libc::REG_RDX,
        libc::REG_RBX,
        libc::REG_RSP,
        libc::REG_RBP,
        libc::REG_RSI,
        libc::REG_RDI,
        libc::REG_R8,
        libc::REG_R9,
        libc::REG_R10,
        libc::REG_R11,
        libc::REG_R12,
        libc::REG_R13,
        libc::REG_R14,
        libc::REG_R15,
    ]
    .into_iter()
    .enumerate()
    {
        ctx.gpr[i] = g(r);
    }
    ctx.rip = g(libc::REG_RIP);
    ctx.eflags = g(libc::REG_EFL) as u32;
    let segs = g(libc::REG_CSGSFS);
    ctx.seg_cs = segs as u16;
    ctx.seg_gs = (segs >> 16) as u16;
    ctx.seg_fs = (segs >> 32) as u16;
    ctx.seg_ds = 0x2B;
    ctx.seg_es = 0x2B;
    ctx.seg_ss = 0x2B;
    ctx.context_flags = CONTEXT_FULL | CONTEXT_SEGMENTS;
    let fp = mc.fpregs as *const u8;
    if !fp.is_null() {
        // SAFETY: the kernel's 512-byte FXSAVE image.
        unsafe { std::ptr::copy_nonoverlapping(fp, ctx.flt.as_mut_ptr(), 512) };
        ctx.mx_csr = u32::from_le_bytes([ctx.flt[FLT_MXCSR], ctx.flt[FLT_MXCSR + 1], ctx.flt[FLT_MXCSR + 2], ctx.flt[FLT_MXCSR + 3]]);
    }
}

/// A fault at the bottom of the stack: the dispatcher would fault again.
fn stack_overflow(addr: usize, rsp: usize, page_fault: bool) -> bool {
    if !page_fault {
        return false;
    }
    if teb::gs_is_own_teb() {
        let (low, _) = teb::stack_limits();
        return addr < low + crate::sys::PAGE && addr + (1 << 20) > low;
    }
    // A thread with no TEB: a fault just below rsp is a push or a call.
    addr <= rsp + 64 && rsp - addr.min(rsp) < 64 * 1024
}

/// Hands a signal that is not ours to the handler there before.
///
/// # Safety
/// Called from `handle` with its arguments.
unsafe fn chain(signal: i32, info: *mut libc::siginfo_t, uc: *mut libc::ucontext_t) {
    // SAFETY: written once at install, before any signal.
    let old = unsafe { (OLD.0.get() as *const libc::sigaction).add(signal as usize).read() };
    match old.sa_sigaction {
        libc::SIG_DFL => {
            // Back to the default, and return: the instruction faults again
            // and ends the process with this signal (a core dump).
            // SAFETY: a valid action.
            unsafe {
                let mut default: libc::sigaction = std::mem::zeroed();
                default.sa_sigaction = libc::SIG_DFL;
                libc::sigaction(signal, &default, std::ptr::null_mut());
            }
            if code_sent(info) {
                // SAFETY: re-raises a signal that will not come back by itself.
                unsafe { libc::raise(signal) };
            }
        }
        libc::SIG_IGN => {}
        handler if old.sa_flags & libc::SA_SIGINFO != 0 => {
            // SAFETY: the previous handler, called as the kernel would.
            let f: unsafe extern "C" fn(i32, *mut libc::siginfo_t, *mut libc::c_void) = unsafe { std::mem::transmute(handler) };
            // SAFETY: as above.
            unsafe { f(signal, info, uc.cast()) };
        }
        handler => {
            // SAFETY: a plain handler.
            let f: unsafe extern "C" fn(i32) = unsafe { std::mem::transmute(handler) };
            // SAFETY: as above.
            unsafe { f(signal) };
        }
    }
}

fn code_sent(info: *mut libc::siginfo_t) -> bool {
    // SAFETY: the kernel's record.
    unsafe { (*info).si_code <= 0 }
}
