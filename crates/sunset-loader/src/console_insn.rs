//! Instructions of the console's processor that the host's may lack, done in
//! software.
//!
//! The title was compiled for the console's processor (Zen 2) and uses some
//! of its instructions that other processors do not have: `clzero`, `rdpru`,
//! `monitorx` and `mwaitx`, SSE4a's `extrq` and `insertq`, and `rdpid` and
//! `clwb`, which older processors lack. On a host without one, the
//! instruction raises an illegal-instruction exception; [`emulate`], called
//! by the crate's vectored handler on the faulting thread, does its work on
//! the thread's context and steps over it. Everything else is left to the
//! caller (`ud2`, the title's own trap, among it).
//!
//! The handler runs very often: the title zeroes memory with a `clzero` loop
//! all through a frame, one exception per 64-byte line. So that loop is
//! recognised and done whole in one exception, and Windows is asked as little
//! as possible. Whether memory may be written is asked once per region and
//! remembered per thread ([`Regions`]): a `VirtualQuery` walks the pages of
//! the region it answers for and takes milliseconds in the title's large
//! heaps. Whether the page after the faulting instruction's may be read, once
//! per instruction address ([`Answers`]). Nothing on the path of every
//! exception allocates or blocks.
//!
//! The busiest ones are replaced in the title's code the first time they
//! fault (on by default; `0` turns each off), so that they never fault again (Gimzzy v4.0.4, ported from the
//! public larp-dilih package's `console_insn.rs`, which credits
//! DropItLikeItsHot): `monitorx` and `mwaitx` by a no-op and `pause`
//! (`SUNSET_PATCH_WAITS`), the zeroing loop by a jump to the same loop with
//! plain stores (`SUNSET_PATCH_CLZERO`). See [`patches_start`].
//!
//! The decoding, the bit-field arithmetic and the loop's arithmetic touch no
//! Windows interface; the rest is compiled for Windows only.

use iced_x86::{Code, Decoder, DecoderError, DecoderOptions, OpKind, Register};
#[cfg(any(windows, sunset_linux))]
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering::Relaxed};
#[cfg(any(windows, sunset_linux))]
use windows_sys::Win32::System::Diagnostics::Debug::{CONTEXT, FlushInstructionCache, M128A};
#[cfg(any(windows, sunset_linux))]
use windows_sys::Win32::System::Memory::{
    MEM_COMMIT, MEMORY_BASIC_INFORMATION, PAGE_EXECUTE_READ, PAGE_EXECUTE_READWRITE,
    PAGE_EXECUTE_WRITECOPY, PAGE_GUARD, PAGE_NOCACHE, PAGE_READONLY, PAGE_READWRITE,
    PAGE_WRITECOMBINE, PAGE_WRITECOPY, VirtualProtect, VirtualQuery,
};
#[cfg(any(windows, sunset_linux))]
use windows_sys::Win32::System::Performance::QueryPerformanceCounter;
#[cfg(any(windows, sunset_linux))]
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessorNumber};

/// The host's page size: the faulting instruction's page is readable, the
/// next one need not be.
const PAGE: u64 = 0x1000;
/// The line `clzero` zeroes.
const LINE: u64 = 64;
/// The bytes decoded at `Rip`: the zeroing loop's four instructions at their
/// longest (15 bytes each).
const WINDOW: usize = 64;
/// The most bytes one exception zeroes in a loop; the loop resumes with the
/// next exception.
const ZERO_BUDGET: u64 = 1 << 30;
/// The answers a remembered region gives before it is forgotten, so that a
/// region freed or protected meanwhile does not stay writable for long.
const REGION_USES: u32 = 4096;
/// The answers a remembered next page gives before it is forgotten, so that
/// a page freed or protected meanwhile does not stay readable for long: the
/// same allowance as a region's.
const ANSWER_USES: u32 = 4096;
/// The lengths a `clwb` with a memory operand can have.
const CLWB_LEN: std::ops::RangeInclusive<u64> = 4..=15;
/// The bytes left in the faulting instruction's page from which the caller
/// tells a `clwb` (it reads no further than the page).
const CALLER_READS: u64 = 15;
/// The emulated count from which every power of two is reported.
const REPORT_FROM: u64 = 1 << 16;

/// The arithmetic flags in RFLAGS.
const CF: u32 = 1 << 0;
const PF: u32 = 1 << 2;
const AF: u32 = 1 << 4;
const ZF: u32 = 1 << 6;
const SF: u32 = 1 << 7;
const OF: u32 = 1 << 11;
const ARITHMETIC: u32 = CF | PF | AF | ZF | SF | OF;

/// The instructions handled, by what they do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Op {
    /// `clzero`; with an address-size prefix the address is EAX.
    Clzero {
        addr32: bool,
    },
    /// The title's zeroing loop at `Rip`: `clzero` (64-bit address), `add rax,
    /// 40h`, `cmp rax, limit`, `jb` back to the `clzero`. `limit` is a general
    /// register's number.
    ZeroLoop {
        limit: usize,
    },
    Rdpru,
    /// `rdpid`, into the general register of this number.
    Rdpid {
        reg: usize,
    },
    Monitorx,
    Mwaitx,
    /// `clwb`. `plain`: encoded as the caller's own handling knows it (`66`,
    /// a REX prefix or none, `0F AE`).
    Clwb {
        plain: bool,
    },
    /// SSE4a `extrq` on XMM register `dst`.
    Extrq {
        dst: usize,
        field: Field,
    },
    /// SSE4a `insertq` of XMM register `src`'s low bits into `dst`.
    Insertq {
        dst: usize,
        src: usize,
        field: Field,
    },
    /// A short jump where an instruction faulted: another thread put it over
    /// a `clwb` ([`jump_over`]) after this one faulted on it, so the thread
    /// resumes at the same address. Only the jump that function writes
    /// counts: two bytes, to the end of an instruction a `clwb` can be.
    Replaced,
}

/// Where an `extrq` or `insertq` takes its field's length and index from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Field {
    /// The two immediates, length first.
    Immediate { len: u8, index: u8 },
    /// The source register: its low quadword for `extrq`, its high one for
    /// `insertq` (see [`field_of`]).
    Register(usize),
}

impl Op {
    /// The name in the log, and the bit that says it was logged once.
    fn kind(self) -> (&'static str, u32) {
        match self {
            Op::Clzero { .. } => ("clzero", 1 << 0),
            Op::ZeroLoop { .. } => ("clzero loop", 1 << 1),
            Op::Rdpru => ("rdpru", 1 << 2),
            Op::Rdpid { .. } => ("rdpid", 1 << 3),
            Op::Monitorx => ("monitorx", 1 << 4),
            Op::Mwaitx => ("mwaitx", 1 << 5),
            Op::Clwb { .. } => ("clwb", 1 << 6),
            Op::Extrq { .. } => ("extrq", 1 << 7),
            Op::Insertq { .. } => ("insertq", 1 << 8),
            Op::Replaced => ("replaced clwb", 1 << 9),
        }
    }
}

/// What the bytes at an address are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Decoded {
    /// None: nothing of this module's.
    op: Option<Op>,
    /// The address after the instruction, or after the loop's `jb`.
    next: u64,
    /// The bytes ended before the answer was certain: the instruction at
    /// the address, or the loop that may follow a `clzero`, runs past them.
    short: bool,
}

/// What the bytes at `ip` are, decoded in 64-bit mode.
fn classify(bytes: &[u8], ip: u64) -> Decoded {
    let mut decoder = Decoder::with_ip(64, bytes, ip, DecoderOptions::NONE);
    let ins = decoder.decode();
    let short = decoder.last_error() == DecoderError::NoMoreBytes;
    let next = ins.next_ip();
    let xmm = |i: u32| xmm_number(ins.op_register(i));
    let op = match ins.code() {
        Code::Clzeroq => match zero_loop(&mut decoder, ip) {
            Tail::Loop { limit, end } => {
                return Decoded {
                    op: Some(Op::ZeroLoop { limit }),
                    next: end,
                    short: false,
                };
            }
            Tail::Not => Some(Op::Clzero { addr32: false }),
            Tail::Short => {
                return Decoded {
                    op: Some(Op::Clzero { addr32: false }),
                    next,
                    short: true,
                };
            }
        },
        Code::Clzerod => Some(Op::Clzero { addr32: true }),
        Code::Rdpru => Some(Op::Rdpru),
        Code::Rdpid_r64 => gpr_number(ins.op0_register()).map(|reg| Op::Rdpid { reg }),
        Code::Monitorxq | Code::Monitorxd => Some(Op::Monitorx),
        Code::Mwaitx => Some(Op::Mwaitx),
        Code::Clwb_m8 if ins.op0_kind() == OpKind::Memory => Some(Op::Clwb {
            plain: matches!(
                bytes,
                [0x66, 0x0f, 0xae, ..] | [0x66, 0x40..=0x4f, 0x0f, 0xae, ..]
            ),
        }),
        Code::Extrq_xmm_imm8_imm8 => xmm(0).map(|dst| Op::Extrq {
            dst,
            field: Field::Immediate {
                len: ins.immediate8(),
                index: ins.immediate8_2nd(),
            },
        }),
        Code::Extrq_xmm_xmm => match (xmm(0), xmm(1)) {
            (Some(dst), Some(src)) => Some(Op::Extrq {
                dst,
                field: Field::Register(src),
            }),
            _ => None,
        },
        Code::Insertq_xmm_xmm_imm8_imm8 => match (xmm(0), xmm(1)) {
            (Some(dst), Some(src)) => Some(Op::Insertq {
                dst,
                src,
                field: Field::Immediate {
                    len: ins.immediate8(),
                    index: ins.immediate8_2nd(),
                },
            }),
            _ => None,
        },
        Code::Insertq_xmm_xmm => match (xmm(0), xmm(1)) {
            (Some(dst), Some(src)) => Some(Op::Insertq {
                dst,
                src,
                field: Field::Register(src),
            }),
            _ => None,
        },
        Code::Jmp_rel8_64
            if ins.len() == 2 && CLWB_LEN.contains(&ins.near_branch_target().wrapping_sub(ip)) =>
        {
            Some(Op::Replaced)
        }
        // What replaces a wait or a zeroing loop (`SUNSET_PATCH_*`): another
        // thread wrote it after this one faulted on the old bytes.
        Code::Jmp_rel32_64 | Code::Pause if patches_live() => Some(Op::Replaced),
        Code::Nop_rm32 if ins.len() == 3 && patches_live() => Some(Op::Replaced),
        _ => None,
    };
    Decoded { op, next, short }
}

/// What follows a `clzero`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tail {
    /// The zeroing loop, with its limit register's number and the address
    /// after its `jb`.
    Loop {
        limit: usize,
        end: u64,
    },
    Not,
    /// The bytes end before the loop could be told from other code.
    Short,
}

/// Whether the instructions after the `clzero` at `at` (the decoder is past
/// it) are the rest of the zeroing loop.
fn zero_loop(decoder: &mut Decoder<'_>, at: u64) -> Tail {
    // Each step decodes one instruction and checks it; the bytes running out
    // at any step leave the answer open.
    let mut next = || {
        let ins = decoder.decode();
        (decoder.last_error() != DecoderError::NoMoreBytes).then_some(ins)
    };
    let Some(add) = next() else {
        return Tail::Short;
    };
    let adds = matches!(
        add.code(),
        Code::Add_rm64_imm8 | Code::Add_rm64_imm32 | Code::Add_RAX_imm32
    ) && add.op0_kind() == OpKind::Register
        && add.op0_register() == Register::RAX
        && add.try_immediate(1).is_ok_and(|v| v == LINE);
    if !adds {
        return Tail::Not;
    }
    let Some(cmp) = next() else {
        return Tail::Short;
    };
    let limit = match cmp.code() {
        Code::Cmp_rm64_r64 | Code::Cmp_r64_rm64
            if cmp.op0_kind() == OpKind::Register
                && cmp.op1_kind() == OpKind::Register
                && cmp.op0_register() == Register::RAX
                && cmp.op1_register() != Register::RAX =>
        {
            gpr_number(cmp.op1_register())
        }
        _ => None,
    };
    let Some(limit) = limit else { return Tail::Not };
    let Some(jb) = next() else { return Tail::Short };
    if matches!(jb.code(), Code::Jb_rel8_64 | Code::Jb_rel32_64) && jb.near_branch_target() == at {
        Tail::Loop {
            limit,
            end: jb.next_ip(),
        }
    } else {
        Tail::Not
    }
}

/// A 64-bit general register's number in the encoding (RAX 0 to R15 15).
fn gpr_number(reg: Register) -> Option<usize> {
    reg.is_gpr64().then(|| reg.number())
}

/// An XMM register's number, for the 16 a context holds.
fn xmm_number(reg: Register) -> Option<usize> {
    (reg.is_xmm() && reg.number() < 16).then(|| reg.number())
}

/// The mask of a field of this length (six bits; 0 means 64).
fn field_mask(len: u8) -> u64 {
    match len & 63 {
        0 => u64::MAX,
        n => (1 << n) - 1,
    }
}

/// `extrq`: the field of `value` at `index`, moved down to bit 0 and
/// zero-extended. A field that runs past bit 63 gives the bits up to 63.
fn extrq(value: u64, len: u8, index: u8) -> u64 {
    (value >> (index & 63)) & field_mask(len)
}

/// `insertq`: `dst` with its field at `index` replaced by the low bits of
/// `src`. The bits of a field that would run past bit 63 are dropped.
fn insertq(dst: u64, src: u64, len: u8, index: u8) -> u64 {
    let mask = field_mask(len);
    let at = index & 63;
    (dst & !(mask << at)) | ((src & mask) << at)
}

/// A field's length and index as a register holds them: bits 5:0 and 13:8
/// of the quadword (`extrq`'s source's low one, `insertq`'s source's high
/// one).
fn field_of(control: u64) -> (u8, u8) {
    ((control & 63) as u8, ((control >> 8) & 63) as u8)
}

/// The arithmetic flags of `cmp a, b` (of `a - b`).
fn cmp_flags(a: u64, b: u64) -> u32 {
    let r = a.wrapping_sub(b);
    let mut flags = 0;
    if a < b {
        flags |= CF;
    }
    if (r as u8).count_ones().is_multiple_of(2) {
        flags |= PF;
    }
    if (a ^ b ^ r) & 0x10 != 0 {
        flags |= AF;
    }
    if r == 0 {
        flags |= ZF;
    }
    if r >> 63 != 0 {
        flags |= SF;
    }
    if ((a ^ b) & (a ^ r)) >> 63 != 0 {
        flags |= OF;
    }
    flags
}

/// A stretch of the zeroing loop's iterations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Run {
    /// Iterations run, 1 or more.
    iterations: u64,
    /// RAX after them.
    rax: u64,
    /// The arithmetic flags of the last one's `cmp`.
    flags: u32,
    /// That `cmp` found RAX below the limit: the loop goes on.
    more: bool,
}

/// The loop's next iterations from `rax`, `max` (1 or more) at most, as the
/// processor runs them: iteration k zeroes the line of `rax + 64k`, then
/// compares `rax + 64(k + 1)` with `limit`, going on while it is below. The
/// lines zeroed are the `iterations` lines from `rax`'s.
fn zero_loop_run(rax: u64, limit: u64, max: u64) -> Run {
    let start = u128::from(rax);
    let line = u128::from(LINE);
    // The iteration whose `cmp` first finds RAX not below, counted without
    // wrapping. RAX cannot wrap before it (a wrap passes every limit), only
    // at it: then the wrapped value is compared, as the processor does, and
    // the loop may go on from there.
    let until_end = (u128::from(limit).saturating_sub(start))
        .div_ceil(line)
        .max(1);
    let iterations = until_end.min(u128::from(max.max(1)));
    let after = (start + line * iterations) as u64;
    Run {
        iterations: iterations as u64,
        rax: after,
        flags: cmp_flags(after, limit),
        more: after < limit,
    }
}

/// Writable regions Windows named, remembered by a thread.
#[derive(Debug, Clone, Copy)]
struct Regions {
    /// Start, end, answers left (0: the slot is empty).
    slots: [(u64, u64, u32); 4],
    /// The slot the next region takes.
    next: usize,
}

impl Regions {
    const EMPTY: Regions = Regions {
        slots: [(0, 0, 0); 4],
        next: 0,
    };

    /// The end of a remembered region that holds `at`; each answer is one of
    /// the region's [`REGION_USES`].
    fn find(&mut self, at: u64) -> Option<u64> {
        let slot = self
            .slots
            .iter_mut()
            .find(|(start, end, uses)| *uses > 0 && *start <= at && at < *end)?;
        slot.2 -= 1;
        Some(slot.1)
    }

    fn remember(&mut self, start: u64, end: u64) {
        let i = self
            .slots
            .iter()
            .position(|s| s.2 == 0)
            .unwrap_or(self.next % self.slots.len());
        if let Some(slot) = self.slots.get_mut(i) {
            *slot = (start, end, REGION_USES);
        }
        self.next = (i + 1) % self.slots.len();
    }
}

/// Answers Windows gave a thread about the page after an instruction's: the
/// instruction's address, whether that page is readable, and the answers left
/// (0: the slot is empty).
#[derive(Debug, Clone, Copy)]
struct Answers {
    slots: [(u64, bool, u32); 4],
    next: usize,
}

impl Answers {
    const EMPTY: Answers = Answers {
        slots: [(0, false, 0); 4],
        next: 0,
    };

    /// A remembered answer for `at`; each answer is one of its
    /// [`ANSWER_USES`], after which the slot is forgotten and the caller
    /// asks Windows again rather than trusting an aged positive.
    fn get(&mut self, at: u64) -> Option<bool> {
        let slot = self
            .slots
            .iter_mut()
            .find(|(a, _, uses)| *uses > 0 && *a == at)?;
        slot.2 -= 1;
        Some(slot.1)
    }

    fn put(&mut self, at: u64, readable: bool) {
        let i = self.next % self.slots.len();
        if let Some(slot) = self.slots.get_mut(i) {
            *slot = (at, readable, ANSWER_USES);
        }
        self.next = (i + 1) % self.slots.len();
    }
}

#[cfg(any(windows, sunset_linux))]
thread_local! {
    static REGIONS: std::cell::Cell<Regions> = const { std::cell::Cell::new(Regions::EMPTY) };
    static ANSWERS: std::cell::Cell<Answers> = const { std::cell::Cell::new(Answers::EMPTY) };
}

/// Exceptions handled (diagnostics).
#[cfg(any(windows, sunset_linux))]
static EMULATED: AtomicU64 = AtomicU64::new(0);
/// Questions to Windows about memory (diagnostics).
#[cfg(any(windows, sunset_linux))]
static QUERIES: AtomicU64 = AtomicU64::new(0);
/// Bytes the zeroing loops zeroed (diagnostics).
#[cfg(any(windows, sunset_linux))]
static ZEROED: AtomicU64 = AtomicU64::new(0);
/// The kinds of [`Op`] logged once, by [`Op::kind`]'s bits.
#[cfg(any(windows, sunset_linux))]
static LOGGED: AtomicU32 = AtomicU32::new(0);
/// Exceptions handled by kind (the place of [`Op::kind`]'s bit), and the addresses seen most: a
/// direct-mapped table of (address, count), an entry taken over by another address when they meet,
/// so the hottest sites stay. For the line at INFO: on a processor that lacks the console's
/// instructions each is an exception (some 270,000 a second in the world on an Intel i9-12900K,
/// measured 2026-12-07), and the release build's log did not say which instruction or where.
#[cfg(any(windows, sunset_linux))]
static BY_KIND: [AtomicU64; 16] = [const { AtomicU64::new(0) }; 16];
#[cfg(any(windows, sunset_linux))]
static SITES: [(AtomicU64, AtomicU64); 64] = [const { (AtomicU64::new(0), AtomicU64::new(0)) }; 64];
/// A thread is replacing a `clwb` (see [`jump_over`]).
#[cfg(any(windows, sunset_linux))]
static REPLACING: AtomicBool = AtomicBool::new(false);

/// Does the work of the instruction at `ctx.Rip` if it is one the console's
/// processor has and this one may lack. Returns -1
/// (`EXCEPTION_CONTINUE_EXECUTION`) when it did, `ctx` then holding the
/// state the instruction would have left; 0 when it did not, `ctx`
/// unchanged.
///
/// # Safety
/// `ctx` is the faulting thread's context, from the exception being dispatched.
#[cfg(any(windows, sunset_linux))]
pub(crate) unsafe fn emulate(ctx: &mut CONTEXT) -> i32 {
    let rip = ctx.Rip;
    let mut bytes = [0u8; WINDOW];
    let room = (PAGE - (rip & (PAGE - 1))).min(WINDOW as u64) as usize;
    // SAFETY: `room` bytes from `Rip` stay inside its page, which the
    // processor fetched the instruction from.
    unsafe { std::ptr::copy_nonoverlapping(rip as *const u8, bytes.as_mut_ptr(), room) };
    let mut decoded = classify(bytes.get(..room).unwrap_or(&[]), rip);
    if decoded.short && room < WINDOW && next_page_readable(rip) {
        // SAFETY: the rest of the window lies in the page after `Rip`'s,
        // which Windows said is readable.
        unsafe { std::ptr::copy_nonoverlapping(rip as *const u8, bytes.as_mut_ptr(), WINDOW) };
        decoded = classify(&bytes, rip);
    }
    let Some(op) = decoded.op else { return 0 };
    // `SUNSET_PATCH_*` set: the handler's time and the exceptions by kind.
    let counting = patches_counting();
    let began = if counting { now_ticks() } else { 0 };
    let len = (decoded.next.wrapping_sub(rip) as usize).min(WINDOW);
    // SAFETY: forwarded from the caller.
    if !unsafe { apply(ctx, op, decoded.next, bytes.get(..len).unwrap_or(&[])) } {
        return 0;
    }
    if counting {
        count_exception(op, now_ticks().saturating_sub(began));
    }
    let (name, bit) = op.kind();
    if LOGGED.fetch_or(bit, Relaxed) & bit == 0 {
        tracing::debug!(
            at = format_args!("{rip:#x}"),
            "console instruction: emulating {name}"
        );
    }
    BY_KIND[(bit.trailing_zeros() as usize).min(BY_KIND.len() - 1)].fetch_add(1, Relaxed);
    let site = &SITES[(rip.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 58) as usize];
    if site.0.load(Relaxed) == rip {
        site.1.fetch_add(1, Relaxed);
    } else {
        site.0.store(rip, Relaxed);
        site.1.store(1, Relaxed);
    }
    let count = EMULATED.fetch_add(1, Relaxed) + 1;
    if count >= REPORT_FROM && count.is_power_of_two() {
        const NAMES: [&str; 10] =
            ["clzero", "clzero loop", "rdpru", "rdpid", "monitorx", "mwaitx", "clwb", "extrq", "insertq", "replaced clwb"];
        let kinds: Vec<String> = NAMES
            .iter()
            .zip(BY_KIND.iter())
            .map(|(name, n)| (name, n.load(Relaxed)))
            .filter(|(_, n)| *n > 0)
            .map(|(name, n)| format!("{name} {n}"))
            .collect();
        let mut sites: Vec<(u64, u64)> =
            SITES.iter().map(|(at, n)| (n.load(Relaxed), at.load(Relaxed))).filter(|(n, _)| *n > 0).collect();
        sites.sort_unstable_by(|a, b| b.cmp(a));
        let sites: Vec<String> = sites.iter().take(8).map(|(n, at)| format!("{at:#x} {n}")).collect();
        tracing::info!(
            emulated = count,
            memory_queries = QUERIES.load(Relaxed),
            zeroed_mib = ZEROED.load(Relaxed) >> 20,
            "console instructions emulated since the start, by kind: {}; the addresses seen most (address count): {}",
            kinds.join(", "),
            sites.join(", ")
        );
    }
    -1
}

/// Does `op`'s work on `ctx`, `next` the address after it. False when it
/// cannot be done (memory that may not be written), `ctx` then unchanged.
///
/// # Safety
/// As [`emulate`].
#[cfg(any(windows, sunset_linux))]
unsafe fn apply(ctx: &mut CONTEXT, op: Op, next: u64, code: &[u8]) -> bool {
    match op {
        Op::Clzero { addr32 } => {
            let address = if addr32 {
                ctx.Rax & 0xffff_ffff
            } else {
                ctx.Rax
            };
            let line = address & !(LINE - 1);
            if writable_end(line).is_none() {
                return false;
            }
            // SAFETY: the line lies in a region Windows said is writable
            // (lines are aligned, regions are whole pages).
            unsafe { std::ptr::write_bytes(line as *mut u8, 0, LINE as usize) };
        }
        Op::ZeroLoop { limit } => {
            let Some(limit) = gpr(ctx, limit).map(|r| *r) else {
                return false;
            };
            // `SUNSET_PATCH_CLZERO`: replaced by plain stores (1), the loop
            // does not fault again; this pass is still done here.
            match PATCH_CLZERO.load(Relaxed) {
                // SAFETY: the title's code, where the loop's `clzero` just faulted.
                LIVE => unsafe { patch_clzero(ctx.Rip, code) },
                REPORT => site_seen(SITES_ZERO, ctx.Rip, clzero_refusal(ctx.Rip, code).is_none()),
                _ => {}
            }
            // SAFETY: forwarded from the caller.
            return unsafe { zero(ctx, limit, next) };
        }
        Op::Rdpru => {
            // MPERF and APERF; any other register reads as zero.
            let value = if ctx.Rcx as u32 <= 1 {
                let mut count = 0i64;
                // SAFETY: writes the counter to a local.
                unsafe { QueryPerformanceCounter(&mut count) };
                count as u64
            } else {
                0
            };
            ctx.Rax = value & 0xffff_ffff;
            ctx.Rdx = value >> 32;
        }
        Op::Rdpid { reg } => {
            // SAFETY: no arguments; reads the thread's processor number.
            let processor = unsafe { GetCurrentProcessorNumber() };
            let Some(r) = gpr(ctx, reg) else { return false };
            *r = u64::from(processor);
        }
        Op::Monitorx | Op::Mwaitx => {
            // `SUNSET_PATCH_WAITS`: without a prefix (3 bytes) the instruction
            // is replaced by a wait for nothing, as the emulation is (1).
            match PATCH_WAITS.load(Relaxed) {
                // SAFETY: the title's code, where the instruction just faulted.
                LIVE => unsafe { patch_wait(op, ctx.Rip, code) },
                REPORT => {
                    let fits = code.len() == 3 && (ctx.Rip & 15) + 3 <= 16;
                    site_seen(SITES_WAIT, ctx.Rip, fits);
                }
                _ => {}
            }
            if op == Op::Mwaitx {
                std::hint::spin_loop();
            }
        }
        Op::Clwb { plain } => {
            let len = next.saturating_sub(ctx.Rip) as usize;
            // SAFETY: the instruction's bytes, which the processor fetched.
            let replaced = unsafe { jump_over(ctx.Rip, len) };
            // One that stays faults at every execution, and the title
            // writes whole buffers back with a loop of them: the caller
            // does such a loop in one exception, so it is left to the
            // caller wherever the caller knows it: in its plain encoding,
            // with enough of the page left for the caller to read.
            if !replaced && plain && PAGE - (ctx.Rip & (PAGE - 1)) >= CALLER_READS {
                return false;
            }
        }
        Op::Extrq { dst, field } => {
            // SAFETY: an exception's context carries the XMM registers.
            let xmm = unsafe { &mut ctx.Anonymous.FltSave.XmmRegisters };
            let (len, index) = match field {
                Field::Immediate { len, index } => (len, index),
                Field::Register(src) => match xmm.get(src) {
                    Some(s) => field_of(s.Low),
                    None => return false,
                },
            };
            let Some(d) = xmm.get_mut(dst) else {
                return false;
            };
            *d = M128A {
                Low: extrq(d.Low, len, index),
                High: 0,
            };
        }
        Op::Insertq { dst, src, field } => {
            // SAFETY: as above.
            let xmm = unsafe { &mut ctx.Anonymous.FltSave.XmmRegisters };
            let Some(&s) = xmm.get(src) else { return false };
            let (len, index) = match field {
                Field::Immediate { len, index } => (len, index),
                Field::Register(_) => field_of(s.High as u64),
            };
            let Some(d) = xmm.get_mut(dst) else {
                return false;
            };
            *d = M128A {
                Low: insertq(d.Low, s.Low, len, index),
                High: 0,
            };
        }
        Op::Replaced => return true,
    }
    ctx.Rip = next;
    true
}

/// The zeroing loop at `ctx.Rip`, `end` the address after its `jb`: runs
/// it to its end, region by region, or until a line that may not be written
/// or [`ZERO_BUDGET`]; then `Rip` stays at the `clzero` and the loop goes on
/// from there (with a fault of the processor's own at a line it may not
/// write). False when not even the first line may be written.
///
/// # Safety
/// As [`emulate`].
#[cfg(any(windows, sunset_linux))]
unsafe fn zero(ctx: &mut CONTEXT, limit: u64, end: u64) -> bool {
    let mut rax = ctx.Rax;
    let mut flags = None;
    let mut zeroed = 0u64;
    let mut done = false;
    while zeroed < ZERO_BUDGET {
        let line = rax & !(LINE - 1);
        let Some(region_end) = writable_end(line) else {
            break;
        };
        let fits = region_end.saturating_sub(line) / LINE;
        let run = zero_loop_run(rax, limit, fits.min((ZERO_BUDGET - zeroed) / LINE));
        let bytes = run.iterations * LINE;
        // SAFETY: `run.iterations` lines from `line`'s, which fit in the
        // writable region that holds it.
        unsafe { std::ptr::write_bytes(line as *mut u8, 0, bytes as usize) };
        zeroed += bytes;
        rax = run.rax;
        flags = Some(run.flags);
        if !run.more {
            done = true;
            break;
        }
    }
    let Some(flags) = flags else { return false };
    ZEROED.fetch_add(zeroed, Relaxed);
    ctx.Rax = rax;
    ctx.EFlags = (ctx.EFlags & !ARITHMETIC) | flags;
    if done {
        ctx.Rip = end;
    }
    true
}

/// The general register of this number in `ctx`.
#[cfg(any(windows, sunset_linux))]
fn gpr(ctx: &mut CONTEXT, number: usize) -> Option<&mut u64> {
    Some(match number {
        0 => &mut ctx.Rax,
        1 => &mut ctx.Rcx,
        2 => &mut ctx.Rdx,
        3 => &mut ctx.Rbx,
        4 => &mut ctx.Rsp,
        5 => &mut ctx.Rbp,
        6 => &mut ctx.Rsi,
        7 => &mut ctx.Rdi,
        8 => &mut ctx.R8,
        9 => &mut ctx.R9,
        10 => &mut ctx.R10,
        11 => &mut ctx.R11,
        12 => &mut ctx.R12,
        13 => &mut ctx.R13,
        14 => &mut ctx.R14,
        15 => &mut ctx.R15,
        _ => return None,
    })
}

/// What Windows says of the region that holds `at`.
#[cfg(any(windows, sunset_linux))]
fn query(at: u64) -> Option<MEMORY_BASIC_INFORMATION> {
    QUERIES.fetch_add(1, Relaxed);
    // SAFETY: the structure is plain data, which VirtualQuery fills.
    let mut info: MEMORY_BASIC_INFORMATION = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<MEMORY_BASIC_INFORMATION>();
    // SAFETY: asks about an address, any address, into a local.
    (unsafe { VirtualQuery(at as *const _, &mut info, size) } != 0).then_some(info)
}

/// The end of the writable region that holds `at`, or None if `at` may not
/// be written. Writable: committed, read-write or execute-read-write (a
/// caching modifier aside; a guard page is not). Asks Windows only when the
/// thread remembers no such region.
#[cfg(any(windows, sunset_linux))]
fn writable_end(at: u64) -> Option<u64> {
    let remembered = REGIONS.try_with(|r| {
        let mut regions = r.get();
        let end = regions.find(at);
        r.set(regions);
        end
    });
    if let Ok(Some(end)) = remembered {
        return Some(end);
    }
    let info = query(at)?;
    let protect = info.Protect & !(PAGE_NOCACHE | PAGE_WRITECOMBINE);
    if info.State != MEM_COMMIT || (protect != PAGE_READWRITE && protect != PAGE_EXECUTE_READWRITE)
    {
        return None;
    }
    let start = info.BaseAddress as u64;
    let end = start.saturating_add(info.RegionSize as u64);
    let _ = REGIONS.try_with(|r| {
        let mut regions = r.get();
        regions.remember(start, end);
        r.set(regions);
    });
    Some(end)
}

/// Whether the page after the one holding `rip` is readable, asked once per
/// address and thread.
#[cfg(any(windows, sunset_linux))]
fn next_page_readable(rip: u64) -> bool {
    let remembered = ANSWERS.try_with(|a| {
        let mut answers = a.get();
        let readable = answers.get(rip);
        a.set(answers);
        readable
    });
    if let Ok(Some(readable)) = remembered {
        return readable;
    }
    let page = (rip & !(PAGE - 1)).wrapping_add(PAGE);
    let readable = query(page).is_some_and(|info| {
        let readable = [
            PAGE_READONLY,
            PAGE_READWRITE,
            PAGE_WRITECOPY,
            PAGE_EXECUTE_READ,
            PAGE_EXECUTE_READWRITE,
            PAGE_EXECUTE_WRITECOPY,
        ];
        info.State == MEM_COMMIT
            && info.Protect & PAGE_GUARD == 0
            && readable.contains(&(info.Protect & 0xff))
    });
    let _ = ANSWERS.try_with(|a| {
        let mut answers = a.get();
        answers.put(rip, readable);
        a.set(answers);
    });
    readable
}

/// Puts a short jump to the next instruction over the first two bytes of
/// the `len`-byte instruction at `at`, so that a `clwb` there does not fault
/// again. Another thread may be running the same code, so the two bytes
/// change in one atomic store, which it sees whole or not at all (one that
/// faulted before it finds the jump and resumes: [`Op::Replaced`]); that
/// needs them inside one aligned 8-byte word, as they are at seven addresses
/// of eight. One thread replaces at a time, so that each gives the page back
/// the protection it found. False where any of this cannot be had: the
/// instruction is as it was.
///
/// # Safety
/// `len` bytes at `at` are code of the process.
#[cfg(any(windows, sunset_linux))]
unsafe fn jump_over(at: u64, len: usize) -> bool {
    let word = at & !7;
    let shift = 8 * (at - word);
    // `EB rel8`: the displacement counts from the jump's end.
    let Some(Ok(displacement)) = len.checked_sub(2).map(i8::try_from) else {
        return false;
    };
    if shift > 48 {
        return false;
    }
    if REPLACING.swap(true, std::sync::atomic::Ordering::Acquire) {
        return false;
    }
    let jump = (0xeb | u64::from(displacement as u8) << 8) << shift;
    let mask = 0xffff << shift;
    let mut old = 0;
    // SAFETY: an aligned word of code, made writable while it changes and
    // given its protection back; the store is atomic, so a thread running
    // the code sees the old instruction or the jump.
    let replaced = unsafe {
        let writable = VirtualProtect(word as *const _, 8, PAGE_EXECUTE_READWRITE, &mut old) != 0;
        if writable {
            let cell = AtomicU64::from_ptr(word as *mut u64);
            let _ = cell.fetch_update(Relaxed, Relaxed, |v| Some((v & !mask) | jump));
            VirtualProtect(word as *const _, 8, old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), at as *const _, 2);
        }
        writable
    };
    REPLACING.store(false, std::sync::atomic::Ordering::Release);
    replaced
}

// ---------------------------------------------------------------------------
// `SUNSET_PATCH_CLZERO` and `SUNSET_PATCH_WAITS` (6 Dec; ported from the public
// sunset-dilih package's console_insn.rs, which credits DropItLikeItsHot).
// Off by default: unset, nothing below runs but two relaxed loads per
// exception (and one in `classify` for a short or near jump, a `pause` or
// a 3-byte no-op, which never fault of themselves).
// ---------------------------------------------------------------------------

/// The switch's values.
const OFF: u8 = 0;
const REPORT: u8 = 1;
const LIVE: u8 = 2;
/// `SUNSET_PATCH_CLZERO` and `SUNSET_PATCH_WAITS`, read once by [`patches_start`]
/// before title code runs.
static PATCH_CLZERO: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(OFF);
static PATCH_WAITS: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(OFF);

/// Whether either switch patches: only then can an exception find what a
/// patch writes where an instruction faulted ([`Op::Replaced`]).
fn patches_live() -> bool {
    use std::sync::atomic::Ordering::Relaxed as R;
    PATCH_CLZERO.load(R) == LIVE || PATCH_WAITS.load(R) == LIVE
}

/// Whether either switch is set (the handler is timed and counted).
#[cfg(any(windows, sunset_linux))]
fn patches_counting() -> bool {
    PATCH_CLZERO.load(Relaxed) != OFF || PATCH_WAITS.load(Relaxed) != OFF
}

/// Reads the two switches (`report` or `1`; anything else is off) and, if
/// either is set, starts the 5 s line (and the one at exit); with
/// `SUNSET_PATCH_CLZERO=1` takes the room for the loops' replacements within
/// a near jump's reach of `image` (the title exe's base). Call once, before
/// title code runs. Unset: nothing changes.
#[cfg(any(windows, sunset_linux))]
pub fn patches_start(image: usize) {
    // Sunset: on unless `0` or `off` (2026-12-09: exceptions 61,000 -> 1,850 a
    // second on an Intel host, fewer long frames, no fault in 8 boat drives).
    fn read(name: &str) -> u8 {
        match std::env::var(name).as_deref().map(str::trim) {
            Ok("report") => REPORT,
            Ok("0") | Ok("off") => OFF,
            _ => LIVE,
        }
    }
    let (zero, waits) = (read("SUNSET_PATCH_CLZERO"), read("SUNSET_PATCH_WAITS"));
    if zero == OFF && waits == OFF {
        return;
    }
    if zero == LIVE {
        match near(image as u64) {
            Some(room) => ROOM_AT.store(room, Relaxed),
            None => tracing::warn!("console instruction patches: no room for the zeroing loops' replacements near the title (refused, counted)"),
        }
    }
    if zero == LIVE || waits == LIVE {
        // The replacements need the 16-byte compare-exchange.
        if !std::is_x86_feature_detected!("cmpxchg16b") {
            tracing::warn!("console instruction patches: this processor lacks cmpxchg16b; nothing is replaced (refused, counted)");
        }
    }
    PATCH_CLZERO.store(zero, Relaxed);
    PATCH_WAITS.store(waits, Relaxed);
    let mut frequency = 0i64;
    // SAFETY: writes the frequency to a local.
    unsafe { windows_sys::Win32::System::Performance::QueryPerformanceFrequency(&mut frequency) };
    TICKS_PER_SECOND.store(frequency.max(1) as u64, Relaxed);
    let _ = START.set(now_ticks());
    let _ = std::thread::Builder::new().name("sunset-console-patches".into()).spawn(|| {
        let mut since = Snap::now();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(5));
            let now = Snap::now();
            tracing::info!("{}", patches_line("5 s", &since, &now));
            since = now;
        }
    });
    unsafe extern "C" {
        fn atexit(f: extern "C" fn()) -> i32;
    }
    extern "C" fn at_exit() {
        let _ = std::panic::catch_unwind(|| tracing::info!("{}", patches_line("at exit (whole run)", &Snap::zero(), &Snap::now())));
    }
    // SAFETY: registers a function of ours with the C runtime.
    unsafe { atexit(at_exit) };
    tracing::info!(
        clzero = ["off", "report", "1"][usize::from(zero)],
        waits = ["off", "report", "1"][usize::from(waits)],
        room = format_args!("{:#x}", ROOM_AT.load(Relaxed)),
        "console instruction patches: on"
    );
}

/// The kinds of [`Op`], in [`Op::kind`]'s bit order.
const KINDS: usize = 10;
const KIND_NAMES: [&str; KINDS] = [
    "clzero", "clzero loop", "rdpru", "rdpid", "monitorx", "mwaitx", "clwb", "extrq", "insertq", "replaced meanwhile",
];
/// Exceptions emulated by kind, and the handler's ticks for them.
#[cfg(any(windows, sunset_linux))]
static PATCH_BY_KIND: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
#[cfg(any(windows, sunset_linux))]
static TICKS_BY_KIND: [AtomicU64; KINDS] = [const { AtomicU64::new(0) }; KINDS];
/// The longest one exception took, in ticks.
#[cfg(any(windows, sunset_linux))]
static TICKS_MOST: AtomicU64 = AtomicU64::new(0);
#[cfg(any(windows, sunset_linux))]
static TICKS_PER_SECOND: AtomicU64 = AtomicU64::new(1);

#[cfg(any(windows, sunset_linux))]
fn now_ticks() -> u64 {
    let mut t = 0i64;
    // SAFETY: writes the counter to a local.
    unsafe { QueryPerformanceCounter(&mut t) };
    t as u64
}

#[cfg(any(windows, sunset_linux))]
fn count_exception(op: Op, ticks: u64) {
    let i = (op.kind().1.trailing_zeros() as usize).min(KINDS - 1);
    PATCH_BY_KIND[i].fetch_add(1, Relaxed);
    TICKS_BY_KIND[i].fetch_add(ticks, Relaxed);
    TICKS_MOST.fetch_max(ticks, Relaxed);
}

/// Distinct places seen, per kind of site (zeroing loops, waits): an
/// address each, bit 63 set when it can be replaced. Open addressing, no
/// lock, no allocation; full tables stop counting new places.
const SITES_ZERO: usize = 0;
const SITES_WAIT: usize = 1;
const SITE_SLOTS: usize = 512;
#[cfg(any(windows, sunset_linux))]
static PATCH_SITES: [[AtomicU64; SITE_SLOTS]; 2] = [const { [const { AtomicU64::new(0) }; SITE_SLOTS] }; 2];
/// Per kind of site: seen, could be replaced (report) or replaced (1).
#[cfg(any(windows, sunset_linux))]
static SITE_COUNTS: [[AtomicU64; 3]; 2] = [const { [const { AtomicU64::new(0) }; 3] }; 2];

/// Notes `at` as a place of `kind` (once per place); `ok`: it can be replaced.
#[cfg(any(windows, sunset_linux))]
fn site_seen(kind: usize, at: u64, ok: bool) {
    let Some(table) = PATCH_SITES.get(kind) else { return };
    let key = at | (u64::from(ok) << 63);
    let mut i = (at.wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 55) as usize % SITE_SLOTS;
    for _ in 0..SITE_SLOTS {
        let slot = &table[i];
        match slot.compare_exchange(0, key, Relaxed, Relaxed) {
            Ok(_) => {
                SITE_COUNTS[kind][0].fetch_add(1, Relaxed);
                if ok {
                    SITE_COUNTS[kind][1].fetch_add(1, Relaxed);
                }
                return;
            }
            Err(held) if held & !(1 << 63) == at => return,
            Err(_) => i = (i + 1) % SITE_SLOTS,
        }
    }
}

/// Why a place was not replaced.
const REFUSALS: usize = 7;
const R_BYTES: usize = 0;
const R_CROSSES: usize = 1;
const R_REACH: usize = 2;
const R_FULL: usize = 3;
const R_BUSY: usize = 4;
const R_CHANGED: usize = 5;
const R_NO_CX16: usize = 6;
const REFUSAL_NAMES: [&str; REFUSALS] = [
    "bytes not as expected",
    "crosses 16 aligned bytes",
    "no room within reach",
    "room full",
    "another thread replacing",
    "bytes changed or page not writable",
    "no cmpxchg16b",
];
#[cfg(any(windows, sunset_linux))]
static REFUSED: [AtomicU64; REFUSALS] = [const { AtomicU64::new(0) }; REFUSALS];
/// The first refused places: address, reason in the top byte.
#[cfg(any(windows, sunset_linux))]
static REFUSED_AT: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
#[cfg(any(windows, sunset_linux))]
static REFUSED_TAKEN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
/// The first place replaced, per kind of site (for the line).
#[cfg(any(windows, sunset_linux))]
static FIRST_PATCHED: [AtomicU64; 2] = [const { AtomicU64::new(0) }; 2];

#[cfg(any(windows, sunset_linux))]
fn refuse(kind: usize, reason: usize, at: u64) {
    site_seen(kind, at, false);
    REFUSED[reason.min(REFUSALS - 1)].fetch_add(1, Relaxed);
    let i = REFUSED_TAKEN.fetch_add(1, Relaxed);
    if let Some(slot) = REFUSED_AT.get(i) {
        slot.store(at | ((reason as u64) << 56), Relaxed);
    }
}

#[cfg(any(windows, sunset_linux))]
fn patched(kind: usize, at: u64) {
    site_seen(kind, at, true);
    SITE_COUNTS[kind][2].fetch_add(1, Relaxed);
    let _ = FIRST_PATCHED[kind].compare_exchange(0, at, Relaxed, Relaxed);
}

/// Room for [`clzero_stub`]s within a near jump of the title's code: its
/// address (0: none) and the bytes handed out.
#[cfg(any(windows, sunset_linux))]
static ROOM_AT: AtomicU64 = AtomicU64::new(0);
#[cfg(any(windows, sunset_linux))]
static ROOM_USED: AtomicU64 = AtomicU64::new(0);
const ROOM_LEN: u64 = 256 << 10;
/// Bytes a stub takes in the room (the stub is 87).
const STUB_SLOT: u64 = 96;

/// Memory for code within reach of a `jmp rel32` at `at`, executable and
/// writable (stubs are added while the title runs).
#[cfg(any(windows, sunset_linux))]
fn near(at: u64) -> Option<u64> {
    use windows_sys::Win32::System::Memory::{MEM_COMMIT, MEM_RESERVE, VirtualAlloc};
    let at = at & !0xffff;
    (0x10_0000..0x7000_0000u64)
        .step_by(0x10_0000)
        .flat_map(|d| [at.checked_sub(d), at.checked_add(d)])
        .flatten()
        .find_map(|place| {
            // SAFETY: reserves free memory at that address or fails.
            let got = unsafe {
                VirtualAlloc(place as *const _, ROOM_LEN as usize, MEM_COMMIT | MEM_RESERVE, PAGE_EXECUTE_READWRITE)
            } as u64;
            (got != 0).then_some(got)
        })
}

/// What replaces the 3 bytes of a wait instruction: `nop dword [rax]`, and
/// `pause; nop; nop`.
fn wait_patch(op: Op) -> Option<[u8; 3]> {
    match op {
        Op::Monitorx => Some([0x0f, 0x1f, 0x00]),
        Op::Mwaitx => Some([0xf3, 0x90, 0x90]),
        _ => None,
    }
}

/// `jmp rel32` at `at` to `to`, if it reaches.
fn jump(at: u64, to: u64) -> Option<[u8; 5]> {
    let rel = i32::try_from((to as i64).wrapping_sub((at as i64).wrapping_add(5))).ok()?;
    let [a, b, c, d] = rel.to_le_bytes();
    Some([0xe9, a, b, c, d])
}

/// The 12-byte zeroing loop at `at` (`clzero`, `add rax, 40h`, `cmp rax,
/// reg`, `jb` back) with plain stores, as code at `stub`, and its length:
/// every register and the flags come out as the loop leaves them. `cmp` is
/// the loop's `cmp rax, reg` (`48|4c 39 /r`, the register not RAX); None for
/// another form. RCX is the scratch register, saved on the stack and back
/// before the compare (whose register it may be).
fn clzero_stub(at: u64, stub: u64, cmp: [u8; 3]) -> Option<([u8; STUB_SLOT as usize], usize)> {
    if !matches!(cmp[0], 0x48 | 0x4c) || cmp[1] != 0x39 || cmp[2] & 0xc7 != 0xc0 || (cmp[0] == 0x48 && cmp[2] == 0xc0) {
        return None;
    }
    fn put(code: &mut [u8], n: &mut usize, bytes: &[u8]) {
        if let Some(to) = code.get_mut(*n..*n + bytes.len()) {
            to.copy_from_slice(bytes);
        }
        *n += bytes.len();
    }
    let mut code = [0u8; STUB_SLOT as usize];
    let mut n = 0;
    put(&mut code, &mut n, &[0x51]); // push rcx
    put(&mut code, &mut n, &[0x48, 0x89, 0xc1]); // mov rcx, rax
    put(&mut code, &mut n, &[0x48, 0x83, 0xe1, 0xc0]); // and rcx, -64
    for k in 0..8u8 {
        put(&mut code, &mut n, &[0x48, 0xc7, 0x41, k * 8, 0, 0, 0, 0]); // mov qword [rcx + 8k], 0
    }
    put(&mut code, &mut n, &[0x59]); // pop rcx
    put(&mut code, &mut n, &[0x48, 0x83, 0xc0, 0x40]); // add rax, 40h
    put(&mut code, &mut n, &cmp);
    let back = i8::try_from(-(n as i64 + 2)).ok()?;
    put(&mut code, &mut n, &[0x72, back as u8]); // jb the stub's start
    let end = stub + n as u64;
    put(&mut code, &mut n, &jump(end, at + 12)?); // on to after the loop
    (n <= code.len()).then_some((code, n))
}

/// The aligned 16 bytes `word` around address `at` with the bytes at `at`
/// replaced; None where they do not all lie in those 16.
fn with_patch(word: u128, at: u64, patch: &[u8]) -> Option<u128> {
    let offset = (at & 15) as usize;
    let mut bytes = word.to_le_bytes();
    bytes.get_mut(offset..offset + patch.len())?.copy_from_slice(patch);
    Some(u128::from_le_bytes(bytes))
}

/// Why the zeroing loop at `at`, `code` its bytes, cannot be replaced;
/// None if it can (room and reach aside). Only the exact 12-byte form:
/// `clzero` (`0f 01 fc`), `add rax, 40h` (`48 83 c0 40`), `cmp rax, reg`
/// (`48|4c 39 /r`), `jb` back 12 (`72 f4`).
fn clzero_refusal(at: u64, code: &[u8]) -> Option<usize> {
    let &[0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40, x, y, z, 0x72, 0xf4] = code else {
        return Some(R_BYTES);
    };
    if clzero_stub(at, at, [x, y, z]).is_none() {
        return Some(R_BYTES);
    }
    ((at & 15) + 5 > 16).then_some(R_CROSSES)
}

/// Replaces the zeroing loop at `at`, whose bytes are `code`, by a jump to
/// a [`clzero_stub`] (counted either way). No thread is inside the loop's
/// other instructions: none runs `clzero` natively, and the emulation does
/// the whole loop or leaves `Rip` at the `clzero`; so the jump's five bytes
/// may cover the `add`'s first two. (A loop entered at its `cmp` is fine:
/// bytes 5 to 11 do not change.)
///
/// # Safety
/// `at` is in the title's code, which stays mapped.
#[cfg(any(windows, sunset_linux))]
unsafe fn patch_clzero(at: u64, code: &[u8]) {
    if let Some(reason) = clzero_refusal(at, code) {
        return refuse(SITES_ZERO, reason, at);
    }
    let room = ROOM_AT.load(Relaxed);
    if room == 0 || jump(at, room).is_none() || jump(at, room + ROOM_LEN).is_none() {
        return refuse(SITES_ZERO, R_REACH, at);
    }
    let offset = ROOM_USED.fetch_add(STUB_SLOT, Relaxed);
    if offset + STUB_SLOT > ROOM_LEN {
        return refuse(SITES_ZERO, R_FULL, at);
    }
    let stub = room + offset;
    let (Some((body, n)), Some(to_stub), Some(was)) =
        (clzero_stub(at, stub, [code[7], code[8], code[9]]), jump(at, stub), code.first_chunk::<5>())
    else {
        return refuse(SITES_ZERO, R_BYTES, at);
    };
    // SAFETY: our own room, which nothing runs until the jump to it is in
    // place (the store below orders these bytes before it).
    unsafe {
        std::ptr::copy_nonoverlapping(body.as_ptr(), stub as *mut u8, n);
        FlushInstructionCache(GetCurrentProcess(), stub as *const _, n);
    }
    // SAFETY: forwarded from the caller; the jump does what the loop does.
    match unsafe { patch(at, *was, to_stub) } {
        Ok(()) => patched(SITES_ZERO, at),
        Err(reason) => refuse(SITES_ZERO, reason, at),
    }
}

/// Replaces the wait instruction `op` at `at`, `code` its bytes (counted
/// either way).
///
/// # Safety
/// `at` is in the title's code, which stays mapped.
#[cfg(any(windows, sunset_linux))]
unsafe fn patch_wait(op: Op, at: u64, code: &[u8]) {
    let (&[a, b, c], Some(new)) = (code, wait_patch(op)) else {
        return refuse(SITES_WAIT, R_BYTES, at);
    };
    // SAFETY: forwarded from the caller; the new bytes wait for nothing, as
    // the emulation does.
    match unsafe { patch(at, [a, b, c], new) } {
        Ok(()) => patched(SITES_WAIT, at),
        Err(reason) => refuse(SITES_WAIT, reason, at),
    }
}

/// Replaces the bytes at `at`, which are `was`, by `new`, in one locked
/// 16-byte compare-exchange that other threads see whole (a thread that
/// faulted on the old bytes finds the new ones: [`Op::Replaced`]). Refused
/// where they cross 16 aligned bytes, another thread is replacing, the page
/// cannot be made writable or the bytes are neither `was` nor `new`.
///
/// # Safety
/// `at` is in code that stays mapped, and `new` does there what `was` does.
#[cfg(any(windows, sunset_linux))]
unsafe fn patch<const N: usize>(at: u64, was: [u8; N], new: [u8; N]) -> Result<(), usize> {
    use std::sync::atomic::Ordering::{Acquire, Release, SeqCst};
    if (at & 15) as usize + N > 16 {
        return Err(R_CROSSES);
    }
    if !std::is_x86_feature_detected!("cmpxchg16b") {
        return Err(R_NO_CX16);
    }
    // One thread at a time, so that each gives the page back the protection
    // it found (shared with `jump_over`).
    if REPLACING.swap(true, Acquire) {
        return Err(R_BUSY);
    }
    let word = (at & !15) as *mut u128;
    let here = (at & 15) as usize..(at & 15) as usize + N;
    let mut old = 0;
    // SAFETY: the aligned 16 bytes around the instruction lie in one page of
    // mapped code, made writable for the store and given back its
    // protection; the processor has the instruction (asked above).
    let done = unsafe {
        if VirtualProtect(word.cast(), 16, PAGE_EXECUTE_READWRITE, &mut old) == 0 {
            false
        } else {
            let mut now = std::arch::x86_64::cmpxchg16b(word, 0, 0, SeqCst, SeqCst);
            let done = loop {
                let bytes = &now.to_le_bytes()[here.clone()];
                if bytes == new {
                    break true;
                }
                let Some(next) = (bytes == was).then(|| with_patch(now, at, &new)).flatten() else {
                    break false;
                };
                let there = std::arch::x86_64::cmpxchg16b(word, now, next, SeqCst, SeqCst);
                if there == now {
                    break true;
                }
                now = there;
            };
            VirtualProtect(word.cast(), 16, old, &mut old);
            FlushInstructionCache(GetCurrentProcess(), word.cast(), 16);
            done
        }
    };
    REPLACING.store(false, Release);
    if done { Ok(()) } else { Err(R_CHANGED) }
}

/// The counters at one moment, for the line's rates.
#[cfg(any(windows, sunset_linux))]
struct Snap {
    at: u64,
    kinds: [u64; KINDS],
    ticks: [u64; KINDS],
    queries: u64,
}

#[cfg(any(windows, sunset_linux))]
impl Snap {
    fn now() -> Snap {
        Snap {
            at: now_ticks(),
            kinds: PATCH_BY_KIND.each_ref().map(|c| c.load(Relaxed)),
            ticks: TICKS_BY_KIND.each_ref().map(|c| c.load(Relaxed)),
            queries: QUERIES.load(Relaxed),
        }
    }
    fn zero() -> Snap {
        Snap { at: START.get().copied().unwrap_or(0), kinds: [0; KINDS], ticks: [0; KINDS], queries: 0 }
    }
}

/// When the switches were read (the whole run's line counts from it).
#[cfg(any(windows, sunset_linux))]
static START: std::sync::OnceLock<u64> = std::sync::OnceLock::new();

/// The line, every 5 s and at exit.
#[cfg(any(windows, sunset_linux))]
fn patches_line(label: &str, from: &Snap, to: &Snap) -> String {
    let _ = START.get_or_init(now_ticks);
    let tps = TICKS_PER_SECOND.load(Relaxed).max(1) as f64;
    let seconds = (to.at.saturating_sub(from.at) as f64 / tps).max(1e-3);
    let mode = |m: &std::sync::atomic::AtomicU8| ["off", "report", "1"][usize::from(m.load(Relaxed)).min(2)];
    let kinds: Vec<String> = (0..KINDS)
        .filter(|&i| to.kinds[i] > from.kinds[i])
        .map(|i| format!("{} {:.0}", KIND_NAMES[i], (to.kinds[i] - from.kinds[i]) as f64 / seconds))
        .collect();
    let ticks: u64 = (0..KINDS).map(|i| to.ticks[i].saturating_sub(from.ticks[i])).sum();
    let sites = |k: usize, what: &str| {
        let [seen, able, done] = SITE_COUNTS[k].each_ref().map(|c| c.load(Relaxed));
        let first = FIRST_PATCHED[k].load(Relaxed);
        format!("{what} seen {seen} (could be replaced {able}, replaced {done}{})", if first != 0 { format!(", first at {first:#x}") } else { String::new() })
    };
    let refused: Vec<String> = (0..REFUSALS)
        .filter_map(|i| {
            let n = REFUSED[i].load(Relaxed);
            (n != 0).then(|| format!("{} {n}", REFUSAL_NAMES[i]))
        })
        .collect();
    let first_refused: Vec<String> = REFUSED_AT
        .iter()
        .map(|c| c.load(Relaxed))
        .filter(|&v| v != 0)
        .map(|v| format!("{:#x} ({})", v & ((1 << 56) - 1), REFUSAL_NAMES[((v >> 56) as usize).min(REFUSALS - 1)]))
        .collect();
    format!(
        "console instruction patches (SUNSET_PATCH_CLZERO={}, SUNSET_PATCH_WAITS={}) {label}: exceptions a second by kind: {}; \
         handler {:.3} ms a second (longest one {:.1} us since the start); memory queries a second {:.1} (since the start {}); \
         places: {}; {}; refused: {}; first refused: {}; replacement room {:#x}, {} of {} bytes used",
        mode(&PATCH_CLZERO),
        mode(&PATCH_WAITS),
        if kinds.is_empty() { "none".to_owned() } else { kinds.join(", ") },
        ticks as f64 / tps * 1e3 / seconds,
        TICKS_MOST.load(Relaxed) as f64 / tps * 1e6,
        to.queries.saturating_sub(from.queries) as f64 / seconds,
        to.queries,
        sites(SITES_ZERO, "zeroing loops"),
        sites(SITES_WAIT, "waits (monitorx/mwaitx)"),
        if refused.is_empty() { "none".to_owned() } else { refused.join(", ") },
        if first_refused.is_empty() { "none".to_owned() } else { first_refused.join(", ") },
        ROOM_AT.load(Relaxed),
        ROOM_USED.load(Relaxed).min(ROOM_LEN),
        ROOM_LEN,
    )
}

#[cfg(test)]
mod patch_tests {
    use super::*;

    #[test]
    fn replacements_stay_inside_sixteen_aligned_bytes() {
        let word = u128::from_le_bytes([1, 2, 3, 4, 5, 6, 7, 0x0f, 0x01, 0xfb, 11, 12, 13, 14, 15, 16]);
        let new = with_patch(word, 0x1007, &[0xf3, 0x90, 0x90]).unwrap();
        assert_eq!(new.to_le_bytes(), [1, 2, 3, 4, 5, 6, 7, 0xf3, 0x90, 0x90, 11, 12, 13, 14, 15, 16]);
        assert!(with_patch(word, 0x100d, &[0; 3]).is_some());
        assert!(with_patch(word, 0x100e, &[0; 3]).is_none(), "crosses into the next sixteen");
        assert!(clzero_stub(0x1000, 0x2000, [0x48, 0x39, 0xc0]).is_none(), "against rax itself");
        assert!(jump(0x1000, 0x9000_0000_0000).is_none(), "out of reach");
        assert_eq!(jump(0x1000, 0x1000), Some([0xe9, 0xfb, 0xff, 0xff, 0xff]));
        let loop_bytes = [0x0f, 0x01, 0xfc, 0x48, 0x83, 0xc0, 0x40, 0x48, 0x39, 0xd0, 0x72, 0xf4];
        assert_eq!(clzero_refusal(0x1000, &loop_bytes), None);
        assert_eq!(clzero_refusal(0x100c, &loop_bytes), Some(R_CROSSES));
        assert_eq!(clzero_stub(0x1000, 0x2000, [0x48, 0x39, 0xd0]).map(|(_, n)| n), Some(87));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_answer_is_forgotten_after_its_uses() {
        // Both answers are cached, so both must decay: a stale "unreadable"
        // keeps the emulator off a page that has since become readable.
        for readable in [true, false] {
            let mut answers = Answers::EMPTY;
            answers.put(0x1_000, readable);
            for _ in 0..ANSWER_USES {
                assert_eq!(answers.get(0x1_000), Some(readable));
            }
            // Spent: the caller asks Windows again instead of trusting it,
            // and the fresh answer it stores is the one given from then on.
            assert_eq!(answers.get(0x1_000), None);
            answers.put(0x1_000, !readable);
            assert_eq!(answers.get(0x1_000), Some(!readable));
        }
    }
}
