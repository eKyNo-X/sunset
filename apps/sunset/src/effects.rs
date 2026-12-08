//! Two screen effects a player may leave out, by patches of the title's
//! code placed before it runs (the settings' `no_aim_vignette` and
//! `no_lens_flare`, `SUNSET_NO_AIM_VIGNETTE=1` and `SUNSET_NO_LENS_FLARE=1`;
//! `sunset_hle::startup`). Where they go is in the build's hooks table
//! (`sunset_game::hooks::Effects`); another build is left alone.
//!
//! Ported from Sunset's `sunset-loader/src/vi_patch.rs` (two of ZiZc3's
//! VI-Patch effects, by way of VIda).
//!
//! No aim vignette: the function that applies the exposure spot meter's
//! modifiers by the camera's state skips `SPOTMETER_aiming`'s block when
//! aiming and `SPOTMETER_fast`'s when moving fast (each a black vignette
//! and a moved metering spot): the `jne` ahead of each becomes `jmp`. Both
//! sites are compared before either is written.
//!
//! No lens flare: the frame's post-effect modifiers call performance mode's
//! modifiers; that call is made to call [`post_effects`], which makes it and
//! then applies `PhotoMode_LensFlaresMin` (`postfx_lens_flares_intensity`
//! 0) at full strength, every frame.

use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use sunset_game::hooks::Effects;
use sunset_hle::startup::{self, Startup};

/// The call's own target (performance mode's modifiers), the modifier
/// lookup, the modifier apply and the modifier set, as addresses.
static SLOT: AtomicUsize = AtomicUsize::new(0);
static FIND: AtomicUsize = AtomicUsize::new(0);
static APPLY: AtomicUsize = AtomicUsize::new(0);
static SET: AtomicUsize = AtomicUsize::new(0);
/// The modifier's hash.
static HASH: AtomicU32 = AtomicU32::new(0);

/// Places the patches the settings ask for in the image at `base`, if it is
/// a build we have them for. Call after the settings file is read
/// (`sunset_hle::settings::load`) and before the title runs.
pub fn install(blake3_hex: &str, base: usize) {
    let asked: Vec<Startup> = [Startup::NoAimVignette, Startup::NoLensFlare]
        .into_iter()
        .filter(|&s| startup::wanted(s))
        .collect();
    if asked.is_empty() {
        return;
    }
    let Some(effects) = sunset_game::hooks::hooks(blake3_hex).and_then(|h| h.effects.as_ref()) else {
        for which in asked {
            say(which, Err("not for this build of the title".to_owned()));
        }
        return;
    };
    for which in asked {
        let done = match which {
            Startup::NoAimVignette => aim_vignette(effects, base),
            _ => lens_flare(effects, base),
        };
        say(which, done);
    }
}

fn say(which: Startup, done: Result<(), String>) {
    let what = match which {
        Startup::NoAimVignette => "no vignette when aiming or moving fast",
        _ => "no lens flare",
    };
    match done {
        Ok(()) => {
            println!("title patch    {what}");
            startup::report(which, "patched");
        }
        Err(why) => {
            println!("title patch    {what}: left out, {why}");
            startup::report(which, format!("not patched: {why}"));
        }
    }
}

/// The title's bytes at `base + rva`, `len` of them.
fn code(base: usize, rva: usize, len: usize) -> &'static [u8] {
    // SAFETY: the table is for this exact image (its hash), mapped at `base`;
    // its offsets lie inside it.
    unsafe { std::slice::from_raw_parts((base + rva) as *const u8, len) }
}

/// Both `jne` become `jmp` (`EB`), or neither.
fn aim_vignette(e: &Effects, base: usize) -> Result<(), String> {
    let sites = [e.aim_vignette, e.fast_vignette];
    for site in &sites {
        let len = site.bytes.len();
        if len < 2 || site.bytes[len - 2] != 0x75 || code(base, site.rva, len) != site.bytes {
            return Err(format!("the code at title+{:#x} is not the one expected", site.rva));
        }
    }
    let jmp = |bytes: &[u8]| {
        let mut new = bytes.to_vec();
        let at = new.len() - 2;
        new[at] = 0xEB;
        new
    };
    let mut done = Vec::new();
    for site in &sites {
        let new = jmp(site.bytes);
        // SAFETY: whole instructions of this exact image, compared above; the
        // same length; no title code runs yet.
        match unsafe { sunset_loader::patch(base + site.rva, site.bytes, &new) } {
            Ok(()) => done.push((site, new)),
            Err(e) => {
                for (site, new) in done {
                    // SAFETY: our own write just above, put back.
                    let _ = unsafe { sunset_loader::patch(base + site.rva, &new, site.bytes) };
                }
                return Err(format!("title+{:#x} not written: {e}", site.rva));
            }
        }
    }
    Ok(())
}

/// The call goes to [`post_effects`].
fn lens_flare(e: &Effects, base: usize) -> Result<(), String> {
    let call = e.lens_flare_call;
    if call.bytes[0] != 0xE8 || code(base, call.rva, 5) != call.bytes {
        return Err(format!("the call at title+{:#x} is not the one expected", call.rva));
    }
    let rel = i32::from_le_bytes([call.bytes[1], call.bytes[2], call.bytes[3], call.bytes[4]]);
    let slot = (base + call.rva + 5).wrapping_add_signed(rel as isize);
    SLOT.store(slot, Ordering::Release);
    FIND.store(base + e.find_modifier, Ordering::Release);
    APPLY.store(base + e.apply_modifier, Ordering::Release);
    SET.store(base + e.modifier_set, Ordering::Release);
    HASH.store(e.lens_flares_min, Ordering::Release);
    // SAFETY: a direct call of this exact image, compared above; the hook
    // takes the called function's argument registers and passes them on; no
    // title code runs yet.
    unsafe { sunset_loader::call_site(base + call.rva, &call.bytes, post_effects as *const () as usize) }
        .map_err(|e| format!("title+{:#x} not written: {e}", call.rva))
}

type Slot = extern "win64" fn(usize, usize, usize, usize) -> usize;
type Find = extern "win64" fn(usize, u32) -> usize;
type Apply = extern "win64" fn(usize, f32, i32) -> usize;

/// In place of the title's call of performance mode's modifiers: makes it
/// (every argument register passed on), then applies the no-flare modifier
/// at full strength (`apply(modifier, 1.0, -1)`) if the set has it.
extern "win64" fn post_effects(a: usize, b: usize, c: usize, d: usize) -> usize {
    // SAFETY (each): title functions of this build, with the signatures the
    // title's own calls of them use (`sunset_game::hooks::Effects`); stored
    // before the call was retargeted.
    let slot = unsafe { std::mem::transmute::<usize, Slot>(SLOT.load(Ordering::Acquire)) };
    let result = slot(a, b, c, d);
    let find = unsafe { std::mem::transmute::<usize, Find>(FIND.load(Ordering::Acquire)) };
    let modifier = find(SET.load(Ordering::Acquire), HASH.load(Ordering::Acquire));
    if modifier != 0 {
        let apply = unsafe { std::mem::transmute::<usize, Apply>(APPLY.load(Ordering::Acquire)) };
        apply(modifier, 1.0, -1);
    }
    result
}
