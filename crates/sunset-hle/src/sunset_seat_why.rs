//! Sunset: why [`super::seat`] found no seat, said when the seat changes (the pilot's seat was
//! seen to drop to none a few seconds after boarding a plane, 2026-12-10).
use super::*;

/// The first condition that failed, with the in-vehicle state of both components.
pub(super) fn why(base: usize) -> String {
    if base == 0 {
        return "no image base".into();
    }
    if crate::mapmouse::is_map_active() {
        return "map open".into();
    }
    // SAFETY: `.data` globals of the 1.0.2.1 image, then pointer-checked reads, as `seat` does.
    unsafe {
        let b = |off: usize| *((base + off) as *const u8);
        let (fe, up, mp, sp) = (b(UI_FRONTEND_ACTIVE), b(USER_PAUSE), b(MENU_PAUSE), b(SYS_PAUSE));
        let player = ((base + LOCAL_PLAYER) as *const u64).read_unaligned();
        let mut s = format!("frontend {fe} user_pause {up} menu_pause {mp} sys_pause {sp} player {:#x}", player);
        if !ptr_ok(player) {
            return s;
        }
        let ty = ((player + 0x30) as *const u8).read();
        let handle = ((player + 0x9c) as *const u32).read_unaligned();
        // the seat's own steps, evaluated again now (a difference with the seat just found = a value that changed between)
        let veh = vehicle_ped_is_in(base, player, handle);
        let driver = veh.is_some_and(|v| is_driver_of(base, v, player));
        s += &format!(" type {ty} handle {handle:#x} | now: in_play {} vehicle {:#x} driver {driver}", in_play(base), veh.unwrap_or(0));
        if let Some(comp) = ped_comp(base, handle, PED_COMP_VEHICLE) {
            let flags = ((comp + 0x10) as *const u32).read_unaligned();
            let veh = ((comp + 0x898) as *const u64).read_unaligned();
            let vty = if ptr_ok(veh) { ((veh + 0x30) as *const u8).read() } else { 0xff };
            s += &format!(" | comp47 flags {flags:#x} veh {veh:#x} veh_type {vty}");
        } else {
            s += " | comp47 none";
        }
        if let Some(comp) = ped_comp(base, handle, PED_COMP_VEH_ALT) {
            let bit = ((comp + 0xdb2) as *const u8).read();
            let veh = ((comp + 0xda0) as *const u64).read_unaligned();
            let vty = if ptr_ok(veh) { ((veh + 0x30) as *const u8).read() } else { 0xff };
            s += &format!(" | comp46 bit {bit:#x} veh {veh:#x} veh_type {vty}");
        } else {
            s += " | comp46 none";
        }
        s
    }
}

/// The seat the controls use: a seat is taken at once; leaving it for none waits until none has been
/// read for [`LEAVE_US`] in a row, as the in-vehicle state was seen to flicker for moments while the
/// player stayed seated (a garage, a plane after a checkpoint, 2026-12-10/11), which dropped the
/// vehicle keys (Ctrl as back, the pilot's keys) in the middle of use.
pub(super) fn steady(raw: Seat) -> Seat {
    use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
    const LEAVE_US: u64 = 1_500_000;
    static HELD: AtomicU8 = AtomicU8::new(0);
    static NONE_SINCE: AtomicU64 = AtomicU64::new(0);
    let now = now_us();
    if raw != Seat::None {
        NONE_SINCE.store(0, Ordering::Relaxed);
        HELD.store(raw as u8, Ordering::Relaxed);
        return raw;
    }
    let held = HELD.load(Ordering::Relaxed);
    if held == Seat::None as u8 {
        return Seat::None;
    }
    let since = match NONE_SINCE.compare_exchange(0, now, Ordering::Relaxed, Ordering::Relaxed) {
        Ok(_) => now,
        Err(t) => t,
    };
    if now.saturating_sub(since) < LEAVE_US {
        return seat_of(held);
    }
    HELD.store(Seat::None as u8, Ordering::Relaxed);
    Seat::None
}

fn seat_of(code: u8) -> Seat {
    [Seat::None, Seat::Driver, Seat::Passenger, Seat::AircraftPilot].into_iter().find(|s| *s as u8 == code).unwrap_or(Seat::None)
}
