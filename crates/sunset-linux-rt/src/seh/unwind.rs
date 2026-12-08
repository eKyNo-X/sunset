//! Function tables (`.pdata`) and the x64 unwinder, over images we map:
//! `RtlLookupFunctionEntry`, `RtlVirtualUnwind`, `RtlAddFunctionTable` and
//! friends, with no Windows to ask. Pure computation over the images' bytes
//! and a [`Context`].
//!
//! Ported from Native-Victory-macOS (`native/seh/unwind.rs`, GPL-3.0), with
//! two changes from Wine's and Windows' behaviour: offsets of saved
//! registers count from the frame base (the frame register's value less its
//! offset once the prolog has set it, else `rsp`), so a function that moved
//! `rsp` after its prolog (`alloca`) unwinds right; and the frame base is
//! known before the codes run, as the establisher frame handlers get.

use std::sync::RwLock;

use super::{Context, RSP};
use crate::{CORE, Export, NT, win64};

/// `RUNTIME_FUNCTION`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RuntimeFunction {
    pub begin: u32,
    pub end: u32,
    pub unwind: u32,
}

pub const UNW_FLAG_EHANDLER: u32 = 1;
pub const UNW_FLAG_UHANDLER: u32 = 2;
const UNW_FLAG_CHAININFO: u32 = 4;

#[derive(Clone, Copy)]
enum Kind {
    /// A mapped image: its whole range, so a leaf function with no entry is
    /// still known as title code.
    Image { len: usize },
    /// `RtlAddFunctionTable`/`RtlAddGrowableFunctionTable`: the range its
    /// entries cover.
    Dynamic { low: usize, high: usize },
    /// `RtlInstallFunctionTableCallback`: entries come from the title's
    /// callback (win64), for `[base, base + len)`.
    Callback { len: usize, callback: usize, context: usize },
}

#[derive(Clone, Copy)]
struct Table {
    base: usize,
    entries: usize,
    count: usize,
    /// What the table was registered by (its entries' address, or the
    /// callback table's identifier).
    id: usize,
    kind: Kind,
}

static TABLES: RwLock<Vec<Table>> = RwLock::new(Vec::new());

fn tables() -> std::sync::RwLockReadGuard<'static, Vec<Table>> {
    TABLES.read().unwrap_or_else(|e| e.into_inner())
}

fn tables_mut() -> std::sync::RwLockWriteGuard<'static, Vec<Table>> {
    TABLES.write().unwrap_or_else(|e| e.into_inner())
}

/// Registers a mapped image; `pdata` is its exception directory (RVA, size).
pub fn add_image(base: usize, len: usize, pdata: Option<(u32, u32)>) {
    let (entries, count) = match pdata {
        Some((rva, size)) if rva != 0 => (base + rva as usize, size as usize / 12),
        _ => (0, 0),
    };
    tables_mut().push(Table { base, entries, count, id: base, kind: Kind::Image { len } });
}

pub fn remove_image(base: usize) {
    tables_mut().retain(|t| !(t.base == base && matches!(t.kind, Kind::Image { .. })));
}

/// The base of the image holding `pc`, if it is one we mapped.
pub fn image_base_of(pc: usize) -> Option<usize> {
    tables().iter().find_map(|t| match t.kind {
        Kind::Image { len } if (t.base..t.base + len).contains(&pc) => Some(t.base),
        _ => None,
    })
}

/// Whether `pc` is title code: in an image or a function table of the title.
pub fn is_title_code(pc: usize) -> bool {
    tables().iter().any(|t| match t.kind {
        Kind::Image { len } => (t.base..t.base + len).contains(&pc),
        Kind::Dynamic { low, high } => (low..high).contains(&pc),
        Kind::Callback { len, .. } => (t.base..t.base + len).contains(&pc),
    })
}

fn search(t: &Table, pc: usize) -> Option<*const RuntimeFunction> {
    let rva = u32::try_from(pc.checked_sub(t.base)?).ok()?;
    let (mut lo, mut hi) = (0, t.count);
    while lo < hi {
        let mid = (lo + hi) / 2;
        let entry = (t.entries as *const RuntimeFunction).wrapping_add(mid);
        // SAFETY: inside the table its owner registered.
        let e = unsafe { entry.read_unaligned() };
        if rva < e.begin {
            hi = mid;
        } else if rva >= e.end {
            lo = mid + 1;
        } else {
            return Some(entry);
        }
    }
    None
}

/// The function table entry covering `pc`, and the base its RVAs count from.
pub fn lookup(pc: usize) -> Option<(usize, *const RuntimeFunction)> {
    let found: Vec<Table> = tables().iter().copied().collect();
    for t in found {
        match t.kind {
            Kind::Image { len } if (t.base..t.base + len).contains(&pc) && t.count > 0 => {
                if let Some(e) = search(&t, pc) {
                    return Some((t.base, e));
                }
            }
            Kind::Dynamic { low, high } if (low..high).contains(&pc) => {
                if let Some(e) = search(&t, pc) {
                    return Some((t.base, e));
                }
            }
            Kind::Callback { len, callback, context } if (t.base..t.base + len).contains(&pc) => {
                type GetEntry = unsafe extern "win64" fn(u64, usize) -> *const RuntimeFunction;
                // SAFETY: the title's callback, as it registered it (not under
                // our lock: it may look entries up itself).
                let e = unsafe { std::mem::transmute::<usize, GetEntry>(callback)(pc as u64, context) };
                if !e.is_null() {
                    return Some((t.base, e));
                }
            }
            _ => {}
        }
    }
    None
}

/// What unwinding one frame found.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Unwound {
    /// The frame's language handler for the kind asked, if it has one.
    pub handler: usize,
    pub handler_data: usize,
    /// The establisher frame.
    pub frame: u64,
}

/// The stack memory the unwinder may read (`low..high`), or anywhere.
pub type Bounds = Option<(usize, usize)>;

fn read(addr: u64, bounds: Bounds) -> Option<u64> {
    let addr = addr as usize;
    if let Some((low, high)) = bounds
        && (addr < low || addr.checked_add(8)? > high)
    {
        return None;
    }
    // SAFETY: inside the bounds given, or memory the caller vouches for.
    Some(unsafe { (addr as *const u64).read_unaligned() })
}

fn read128(addr: u64, bounds: Bounds) -> Option<[u8; 16]> {
    let (a, b) = (read(addr, bounds)?, read(addr.checked_add(8)?, bounds)?);
    let mut out = [0u8; 16];
    out[..8].copy_from_slice(&a.to_le_bytes());
    out[8..].copy_from_slice(&b.to_le_bytes());
    Some(out)
}

/// An entry whose unwind RVA has its low bit set points at another entry.
///
/// # Safety
/// `entry` belongs to the image at `base`.
unsafe fn primary(base: usize, entry: *const RuntimeFunction) -> RuntimeFunction {
    // SAFETY: forwarded from the caller.
    let mut e = unsafe { entry.read_unaligned() };
    for _ in 0..8 {
        if e.unwind & 1 == 0 {
            break;
        }
        // SAFETY: an entry of the same image.
        e = unsafe { ((base + (e.unwind & !1) as usize) as *const RuntimeFunction).read_unaligned() };
    }
    e
}

/// `RtlVirtualUnwind`: moves `ctx` from the frame of the function at `entry`
/// (`pc` inside it) to its caller's, and says which handler of `kind` the
/// frame has. `None` if the stack or the unwind data cannot be read.
///
/// # Safety
/// `entry` belongs to the image at `base`, which is mapped.
pub unsafe fn virtual_unwind(
    kind: u32,
    base: usize,
    pc: usize,
    entry: *const RuntimeFunction,
    ctx: &mut Context,
    bounds: Bounds,
) -> Option<Unwound> {
    // SAFETY: forwarded from the caller.
    let mut func = unsafe { primary(base, entry) };
    let offset = (pc.wrapping_sub(base) as u64).wrapping_sub(u64::from(func.begin));
    let info0 = base + func.unwind as usize;
    // SAFETY: the image's unwind info header.
    let (prolog, frame_info) = unsafe { (u64::from(*((info0 + 1) as *const u8)), *((info0 + 3) as *const u8)) };
    let frame_register = usize::from(frame_info & 0xF);
    let frame_offset = u64::from(frame_info >> 4) * 16;
    // Inside an epilogue the frame is already coming apart, and has no handler.
    // SAFETY: `pc` is in the mapped image.
    if offset >= prolog && unsafe { epilogue(pc, frame_register, ctx, bounds) }? {
        return Some(Unwound { frame: ctx.gpr[RSP], ..Unwound::default() });
    }
    let code = |info: usize, i: usize| -> u16 {
        // SAFETY: inside the unwind info (callers keep `i` below its count).
        unsafe { ((info + 4 + i * 2) as *const u16).read_unaligned() }
    };
    // The frame base: where saved registers are found from, and the
    // establisher frame handlers get.
    let mut frame = ctx.gpr[RSP];
    if frame_register != 0 {
        // SAFETY: the header's code count.
        let count = unsafe { *((info0 + 2) as *const u8) } as usize;
        let mut i = 0;
        while i < count {
            let c = code(info0, i);
            let op = (c >> 8) & 0xF;
            if op == 3 && offset >= u64::from(c & 0xFF) {
                frame = ctx.gpr[frame_register].wrapping_sub(frame_offset);
            }
            i += slots(op, c >> 12);
        }
    }
    let mut out = Unwound::default();
    let mut machine_frame = false;
    let mut applies_from = offset;
    loop {
        let info = base + func.unwind as usize;
        // SAFETY: the image's unwind info: a 4-byte header, then the codes.
        let (version_flags, count) = unsafe { (*(info as *const u8), *((info + 2) as *const u8) as usize) };
        if version_flags & 7 == 0 || version_flags & 7 > 2 {
            return None;
        }
        let flags = u32::from(version_flags >> 3);
        let mut i = 0;
        while i < count {
            let c = code(info, i);
            let applies = applies_from >= u64::from(c & 0xFF);
            let op = (c >> 8) & 0xF;
            let reg = usize::from(c >> 12);
            let rsp = ctx.gpr[RSP];
            let wide = |at: usize| u64::from(code(info, at)) | u64::from(code(info, at + 1)) << 16;
            match op {
                // UWOP_PUSH_NONVOL
                0 if applies => {
                    ctx.gpr[reg] = read(rsp, bounds)?;
                    ctx.gpr[RSP] = rsp + 8;
                }
                // UWOP_ALLOC_LARGE
                1 if applies => {
                    let size = if reg == 0 { u64::from(code(info, i + 1)) * 8 } else { wide(i + 1) };
                    ctx.gpr[RSP] = rsp.wrapping_add(size);
                }
                // UWOP_ALLOC_SMALL
                2 if applies => ctx.gpr[RSP] = rsp + reg as u64 * 8 + 8,
                // UWOP_SET_FPREG
                3 if applies => ctx.gpr[RSP] = frame,
                // UWOP_SAVE_NONVOL, _FAR
                4 | 5 if applies => {
                    let at = if op == 4 { u64::from(code(info, i + 1)) * 8 } else { wide(i + 1) };
                    ctx.gpr[reg] = read(frame.wrapping_add(at), bounds)?;
                }
                // UWOP_SAVE_XMM128, _FAR
                8 | 9 if applies => {
                    let at = if op == 8 { u64::from(code(info, i + 1)) * 16 } else { wide(i + 1) };
                    ctx.set_xmm(reg, read128(frame.wrapping_add(at), bounds)?);
                }
                // UWOP_PUSH_MACHFRAME
                10 if applies => {
                    let rsp = if reg != 0 { rsp + 8 } else { rsp };
                    ctx.rip = read(rsp, bounds)?;
                    ctx.gpr[RSP] = read(rsp + 24, bounds)?;
                    machine_frame = true;
                }
                0..=10 => {}
                _ => return None,
            }
            i += slots(op, c >> 12);
        }
        let after = info + 4 + count.next_multiple_of(2) * 2;
        if flags & UNW_FLAG_CHAININFO != 0 {
            // The parent's codes all apply.
            // SAFETY: a chained RUNTIME_FUNCTION follows the codes.
            func = unsafe { (after as *const RuntimeFunction).read_unaligned() };
            applies_from = u64::MAX;
            continue;
        }
        if flags & kind != 0 {
            // SAFETY: the handler's RVA follows the codes.
            let rva = unsafe { (after as *const u32).read_unaligned() };
            out.handler = base + rva as usize;
            out.handler_data = after + 4;
        }
        break;
    }
    if !machine_frame {
        let rsp = ctx.gpr[RSP];
        ctx.rip = read(rsp, bounds)?;
        ctx.gpr[RSP] = rsp + 8;
    }
    out.frame = frame;
    Some(out)
}

/// Slots an unwind code takes.
fn slots(op: u16, info: u16) -> usize {
    match op {
        1 if info == 0 => 2,
        1 => 3,
        4 | 8 => 2,
        5 | 9 => 3,
        6 => 2,
        7 => 3,
        _ => 1,
    }
}

/// If the code at `pc` is the rest of an epilogue (`add rsp`/`lea rsp`, pops,
/// then `ret` or a jump out), moves `ctx` to the caller as running it would
/// and returns `Some(true)`.
///
/// # Safety
/// `pc` is in mapped code.
unsafe fn epilogue(pc: usize, frame_register: usize, ctx: &mut Context, bounds: Bounds) -> Option<bool> {
    enum Step {
        AddRsp(i64),
        LeaRsp(usize, i64),
        Pop(usize),
    }
    let p = pc as *const u8;
    // SAFETY: code at `pc`; the scan stops at the first byte that is not an
    // epilogue's, within a few bytes.
    let byte = |i: usize| unsafe { p.add(i).read() };
    let word = |i: usize| i64::from(i32::from_le_bytes([byte(i), byte(i + 1), byte(i + 2), byte(i + 3)]));
    let mut steps = Vec::with_capacity(8);
    let mut i = 0;
    let mut tail = false;
    while steps.len() < 16 {
        let (rex, at) = match byte(i) {
            r @ 0x48..=0x4F => (r, i + 1),
            _ => (0, i),
        };
        match (rex, byte(at)) {
            (0x48, 0x83) if byte(at + 1) == 0xC4 => {
                steps.push(Step::AddRsp(i64::from(byte(at + 2) as i8)));
                i = at + 3;
            }
            (0x48, 0x81) if byte(at + 1) == 0xC4 => {
                steps.push(Step::AddRsp(word(at + 2)));
                i = at + 6;
            }
            (0x48 | 0x49, 0x8D) if byte(at + 1) & 0x38 == 0x20 && frame_register != 0 => {
                // lea rsp, [frame + disp]
                let modrm = byte(at + 1);
                let base_reg = usize::from(modrm & 7) | if rex & 1 != 0 { 8 } else { 0 };
                if base_reg != frame_register || base_reg & 7 == 4 {
                    break;
                }
                match modrm >> 6 {
                    1 => {
                        steps.push(Step::LeaRsp(base_reg, i64::from(byte(at + 2) as i8)));
                        i = at + 3;
                    }
                    2 => {
                        steps.push(Step::LeaRsp(base_reg, word(at + 2)));
                        i = at + 6;
                    }
                    _ => break,
                }
            }
            (0, r @ 0x58..=0x5F) => {
                steps.push(Step::Pop(usize::from(r - 0x58)));
                i = at + 1;
            }
            (0x41, r @ 0x58..=0x5F) => {
                steps.push(Step::Pop(8 + usize::from(r - 0x58)));
                i = at + 1;
            }
            (0, 0xC3) | (0, 0xC2) => {
                tail = true;
                break;
            }
            (0, 0xF3) if byte(at + 1) == 0xC3 => {
                tail = true;
                break;
            }
            // A jump ends an epilogue only after something was undone (a
            // jump in a function's body is not one).
            (0, 0xE9 | 0xEB) if !steps.is_empty() => {
                tail = true;
                break;
            }
            (0 | 0x48, 0xFF) if byte(at + 1) == 0x25 && !steps.is_empty() => {
                tail = true;
                break;
            }
            _ => break,
        }
    }
    if !tail {
        return Some(false);
    }
    for step in steps {
        let rsp = ctx.gpr[RSP];
        match step {
            Step::AddRsp(n) => ctx.gpr[RSP] = rsp.wrapping_add_signed(n),
            Step::LeaRsp(r, n) => ctx.gpr[RSP] = ctx.gpr[r].wrapping_add_signed(n),
            Step::Pop(r) => {
                ctx.gpr[r] = read(rsp, bounds)?;
                if r != RSP {
                    ctx.gpr[RSP] = rsp + 8;
                }
            }
        }
    }
    let rsp = ctx.gpr[RSP];
    ctx.rip = read(rsp, bounds)?;
    ctx.gpr[RSP] = rsp + 8;
    Some(true)
}

// ---- The Win32 face ----------------------------------------------------------------

/// Sunset's crash reporter walks title frames with it.
#[unsafe(no_mangle)]
pub extern "system" fn RtlLookupFunctionEntry(pc: u64, image_base: *mut u64, _history: *mut libc::c_void) -> *const RuntimeFunction {
    let found = lookup(pc as usize);
    if !image_base.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { image_base.write(found.map_or(0, |(b, _)| b as u64)) };
    }
    found.map_or(std::ptr::null(), |(_, e)| e)
}

/// Returns the frame's handler (0 for none).
///
/// # Safety
/// As Windows' `RtlVirtualUnwind`.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn RtlVirtualUnwind(
    kind: u32,
    base: u64,
    pc: u64,
    entry: *const RuntimeFunction,
    ctx: *mut Context,
    handler_data: *mut usize,
    frame: *mut u64,
    _pointers: *mut libc::c_void,
) -> usize {
    if ctx.is_null() || entry.is_null() {
        return 0;
    }
    // SAFETY: the caller's context and an entry it looked up.
    let Some(u) = (unsafe { virtual_unwind(kind, base as usize, pc as usize, entry, &mut *ctx, None) }) else {
        return 0;
    };
    // SAFETY: the caller's out pointers, or null.
    unsafe {
        if !handler_data.is_null() {
            handler_data.write(u.handler_data);
        }
        if !frame.is_null() {
            frame.write(u.frame);
        }
    }
    u.handler
}

/// # Safety
/// `entries` is `count` sorted entries relative to `base`, kept alive.
pub unsafe extern "system" fn RtlAddFunctionTable(entries: *const RuntimeFunction, count: u32, base: u64) -> u8 {
    if entries.is_null() || count == 0 {
        return 0;
    }
    // SAFETY: forwarded from the caller.
    let (first, last) = unsafe { (entries.read_unaligned(), entries.add(count as usize - 1).read_unaligned()) };
    let base = base as usize;
    tables_mut().push(Table {
        base,
        entries: entries as usize,
        count: count as usize,
        id: entries as usize,
        kind: Kind::Dynamic { low: base + first.begin as usize, high: base + last.end as usize },
    });
    1
}

pub extern "system" fn RtlDeleteFunctionTable(entries: *const RuntimeFunction) -> u8 {
    let mut all = tables_mut();
    let before = all.len();
    all.retain(|t| !(t.id == entries as usize && !matches!(t.kind, Kind::Image { .. })));
    u8::from(all.len() != before)
}

/// `TableIdentifier` has its low two bits set, as Windows requires.
pub extern "system" fn RtlInstallFunctionTableCallback(
    id: u64,
    base: u64,
    len: u32,
    callback: usize,
    context: usize,
    _dll: *const u16,
) -> u8 {
    if id & 3 != 3 || callback == 0 {
        return 0;
    }
    tables_mut().push(Table {
        base: base as usize,
        entries: 0,
        count: 0,
        id: id as usize,
        kind: Kind::Callback { len: len as usize, callback, context },
    });
    1
}

/// # Safety
/// As Windows' `RtlAddGrowableFunctionTable`.
pub unsafe extern "system" fn RtlAddGrowableFunctionTable(
    handle: *mut usize,
    entries: *const RuntimeFunction,
    count: u32,
    _max: u32,
    low: usize,
    high: usize,
) -> u32 {
    tables_mut().push(Table {
        base: low,
        entries: entries as usize,
        count: count as usize,
        id: entries as usize,
        kind: Kind::Dynamic { low, high },
    });
    if !handle.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { handle.write(entries as usize) };
    }
    0
}

pub extern "system" fn RtlGrowFunctionTable(handle: usize, count: u32) {
    for t in tables_mut().iter_mut() {
        if t.id == handle && matches!(t.kind, Kind::Dynamic { .. }) {
            t.count = count as usize;
        }
    }
}

pub extern "system" fn RtlDeleteGrowableFunctionTable(handle: usize) {
    RtlDeleteFunctionTable(handle as *const RuntimeFunction);
}

/// The base of the image holding `pc` (what `RtlPcToFileHeader` answers).
pub extern "system" fn RtlPcToFileHeader(pc: usize, base: *mut usize) -> usize {
    let found = image_base_of(pc).unwrap_or(0);
    if !base.is_null() {
        // SAFETY: the caller's out pointer.
        unsafe { base.write(found) };
    }
    found
}

pub(crate) fn exports() -> Vec<Export> {
    type Rf = *const RuntimeFunction;
    vec![
        (NT, "RtlLookupFunctionEntry", win64!(RtlLookupFunctionEntry; fn(pc: u64, b: *mut u64, h: *mut libc::c_void) -> Rf)),
        (
            NT,
            "RtlVirtualUnwind",
            win64!(RtlVirtualUnwind; fn(k: u32, b: u64, pc: u64, e: Rf, c: *mut Context, d: *mut usize, f: *mut u64, p: *mut libc::c_void) -> usize),
        ),
        (NT, "RtlAddFunctionTable", win64!(RtlAddFunctionTable; fn(e: Rf, n: u32, b: u64) -> u8)),
        (NT, "RtlDeleteFunctionTable", win64!(RtlDeleteFunctionTable; fn(e: Rf) -> u8)),
        (
            NT,
            "RtlInstallFunctionTableCallback",
            win64!(RtlInstallFunctionTableCallback; fn(i: u64, b: u64, l: u32, c: usize, x: usize, d: *const u16) -> u8),
        ),
        (
            NT,
            "RtlAddGrowableFunctionTable",
            win64!(RtlAddGrowableFunctionTable; fn(h: *mut usize, e: Rf, n: u32, m: u32, l: usize, h2: usize) -> u32),
        ),
        (NT, "RtlGrowFunctionTable", win64!(RtlGrowFunctionTable; fn(h: usize, n: u32))),
        (NT, "RtlDeleteGrowableFunctionTable", win64!(RtlDeleteGrowableFunctionTable; fn(h: usize))),
        (CORE, "RtlPcToFileHeader", win64!(RtlPcToFileHeader; fn(pc: usize, b: *mut usize) -> usize)),
    ]
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A fake image: `push rbx; sub rsp, 0x20; ...; add rsp, 0x20; pop rbx;
    /// ret` and its unwind info, laid out as a linker does.
    pub(crate) struct Fake {
        mem: Vec<u8>,
    }

    impl Fake {
        pub(crate) fn new() -> Fake {
            let mut mem = vec![0u8; 0x1000];
            let code = [0x53, 0x48, 0x83, 0xEC, 0x20, 0x90, 0x90, 0x48, 0x83, 0xC4, 0x20, 0x5B, 0xC3];
            mem[0x100..0x100 + code.len()].copy_from_slice(&code);
            for (i, v) in [0x100u32, 0x10D, 0x300].iter().enumerate() {
                mem[0x200 + i * 4..0x204 + i * 4].copy_from_slice(&v.to_le_bytes());
            }
            // Version 1, prolog 5, 2 codes: alloc small 0x20 at 5, push rbx at 1.
            mem[0x300..0x304].copy_from_slice(&[1, 5, 2, 0]);
            mem[0x304..0x306].copy_from_slice(&((3u16 << 12) | (2 << 8) | 5).to_le_bytes());
            mem[0x306..0x308].copy_from_slice(&((3u16 << 12) | 1).to_le_bytes());
            Fake { mem }
        }

        pub(crate) fn base(&self) -> usize {
            self.mem.as_ptr() as usize
        }
    }

    fn unwind_at(fake: &Fake, rip: usize, stack: &mut [u64; 8]) -> Context {
        let mut ctx = Context::zeroed();
        ctx.rip = rip as u64;
        ctx.gpr[RSP] = stack.as_mut_ptr() as u64;
        let entry = (fake.base() + 0x200) as *const RuntimeFunction;
        // SAFETY: the fake image above.
        let r = unsafe { virtual_unwind(0, fake.base(), rip, entry, &mut ctx, None) };
        assert!(r.is_some());
        ctx
    }

    #[test]
    fn unwinds_a_body_a_prologue_and_an_epilogue() {
        let fake = Fake::new();
        let mut stack = [0u64; 8];
        stack[4] = 0xB0B;
        stack[5] = 0xDEAD;
        let ctx = unwind_at(&fake, fake.base() + 0x105, &mut stack);
        assert_eq!((ctx.rip, ctx.gpr[3]), (0xDEAD, 0xB0B));
        assert_eq!(ctx.gpr[RSP], stack.as_ptr() as u64 + 48);
        let mut stack = [0u64; 8];
        stack[0] = 0xB0B;
        stack[1] = 0xBEEF;
        let ctx = unwind_at(&fake, fake.base() + 0x10B, &mut stack);
        assert_eq!((ctx.rip, ctx.gpr[3]), (0xBEEF, 0xB0B));
        let mut stack = [0u64; 8];
        stack[0] = 0xCAFE;
        let ctx = unwind_at(&fake, fake.base() + 0x100, &mut stack);
        assert_eq!(ctx.rip, 0xCAFE);
        assert_eq!(ctx.gpr[RSP], stack.as_ptr() as u64 + 8);
    }

    #[test]
    fn looks_entries_up_by_address() {
        let fake = Fake::new();
        add_image(fake.base(), 0x1000, Some((0x200, 12)));
        let (base, entry) = lookup(fake.base() + 0x105).unwrap();
        assert_eq!(base, fake.base());
        // SAFETY: the entry just found.
        assert_eq!(unsafe { entry.read_unaligned() }.begin, 0x100);
        assert!(lookup(fake.base() + 0x10D).is_none());
        assert_eq!(image_base_of(fake.base() + 0x10D), Some(fake.base()));
        remove_image(fake.base());
        assert!(lookup(fake.base() + 0x105).is_none());
    }

    #[test]
    fn a_dynamic_table_covers_only_its_range() {
        let entry = RuntimeFunction { begin: 0x100, end: 0x110, unwind: 0x200 };
        let base = 0x1000_0000_0000u64;
        // SAFETY: one entry, alive for the test.
        assert_eq!(unsafe { RtlAddFunctionTable(&entry, 1, base) }, 1);
        assert!(lookup(base as usize + 0x105).is_some());
        assert!(lookup(base as usize + 0x105 + (1 << 32)).is_none());
        assert_eq!(RtlDeleteFunctionTable(&entry), 1);
        assert!(lookup(base as usize + 0x105).is_none());
    }
}
