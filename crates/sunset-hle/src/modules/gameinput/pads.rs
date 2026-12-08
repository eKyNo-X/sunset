//! Ported from Sunset's `gameinput.rs` (its host source's HID slots, the
//! trigger motors and the stop on exit).
//!
//! Pads without SDL: when `SDL3.dll` is not there (or `SUNSET_SDL=0`), the
//! pads come from XInput first, then from HID straight: the PlayStation pads
//! (DualSense, DualSense Edge, DualShock 4, USB or Bluetooth;
//! [`super::playstation`]), any other HID pad ([`super::generic`]) and the
//! Stadia controller ([`super::stadia`]). They take the slots XInput leaves
//! free, and keep their slot while they stay connected.
//!
//! Switches (read once):
//! - `SUNSET_DUALSENSE`: 0 reads no PlayStation pad; 1 reads them beside
//!   XInput's pads; unset, only while XInput lists none (a remapper such as
//!   Steam Input or DS4Windows can show one pad twice).
//! - `SUNSET_GENERIC_PADS=0`: no generic HID pads; `SUNSET_PAD_BUTTONS` sets
//!   their button numbers; `SUNSET_PAD_LOG=1` logs what they send.
//! - `SUNSET_HID_PADS=0`: no Stadia controller.
//! - `SUNSET_DS_TRIGGERS`: unset, on when a PlayStation pad is connected at
//!   the start: the title's DualSense trigger effects and light bar, the R2
//!   notch in vehicles and the PS5 rumble curve; 0 off; 2 and 3 test
//!   effects. `SUNSET_DS_LIGHTBAR` (`#RRGGBB`, red, amber, magenta, white)
//!   fixes the light bar; `SUNSET_DS_TRIGGER_RUMBLE=wall` gives trigger
//!   rumble as a wall rather than a vibration.
//!
//! The trigger effects reach a DualSense either way: through its HID reader
//! here, or through SDL (`super::sdl`) when SDL reads the pads.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use super::playstation::{self, Mode};
use super::{KeyState, PADS, Packets, PadState, Rumbler, Source, generic, host, lock, stadia};

/// A trigger at least this far down counts as down in the edge lines.
const TRIGGER_DOWN: f32 = 0.5;

/// The process is ending: motors stop, triggers are let go.
static STOPPING: AtomicBool = AtomicBool::new(false);

/// XInput's pads, then the HID pads in the slots it leaves free.
pub(super) struct Native {
    xinput: host::Host,
    /// Per slot, the HID pad holding it (its connection id); the rumbler
    /// reads it too.
    hid: Arc<Mutex<[Option<u64>; PADS]>>,
    /// The slots as read at the last poll's first slot.
    pads: [Option<PadState>; PADS],
    /// Per slot, the HID pad's state last read and the changes seen (the
    /// packet number HID does not give).
    last: [Option<PadState>; PADS],
    changes: [u32; PADS],
    packets: Packets,
}

impl Native {
    pub(super) fn new() -> Native {
        let sony = playstation::mode() != Mode::Off;
        let others = generic::enabled();
        tracing::info!(
            sony,
            others,
            "host pads: XInput, then DualSense, DualShock 4, Stadia and other HID pads read straight"
        );
        Native {
            xinput: host::Host::default(),
            hid: Arc::new(Mutex::new([None; PADS])),
            pads: [None; PADS],
            last: [None; PADS],
            changes: [0; PADS],
            packets: Packets::default(),
        }
    }

    /// Reads every slot: XInput's, then the HID pads'.
    fn read_all(&mut self) {
        let xinput: [Option<PadState>; PADS] = std::array::from_fn(|slot| self.xinput.pad(slot));
        let sony = playstation::mode();
        let generic = generic::enabled();
        let mode = if sony == Mode::Off && generic { Mode::Auto } else { sony };
        let mut owners = *lock(&self.hid);
        let mut pads = playstation::slots(mode, xinput, &mut owners, || {
            let mut pads = if sony == Mode::Off { Vec::new() } else { let mut v = Vec::new(); playstation::pads_into(&mut v); v };
            if generic {
                pads.extend(generic::pads());
            }
            pads
        });
        // A Stadia controller takes the first slot left empty.
        if let Some(stadia) = stadia::latest()
            && let Some(free) = pads.iter_mut().find(|p| p.is_none())
        {
            *free = Some(stadia);
        }
        *lock(&self.hid) = owners;
        // The packets of the slots XInput does not have.
        for slot in 0..PADS {
            if xinput[slot].is_some() {
                self.last[slot] = None;
                continue;
            }
            match pads[slot] {
                Some(pad) => {
                    if self.last[slot] != Some(pad) {
                        self.last[slot] = Some(pad);
                        self.changes[slot] = self.changes[slot].wrapping_add(1);
                    }
                    let down = u32::from(host::xinput_buttons(pad.buttons))
                        | u32::from(pad.left_trigger >= TRIGGER_DOWN) << 16
                        | u32::from(pad.right_trigger >= TRIGGER_DOWN) << 17;
                    self.packets.read(slot, self.changes[slot], down, &pad);
                }
                None => {
                    self.last[slot] = None;
                    self.packets.gone(slot);
                }
            }
        }
        self.pads = pads;
    }
}

impl Source for Native {
    fn pad(&mut self, slot: usize) -> Option<PadState> {
        // The hub asks for the slots in order: all are read at the first.
        if slot == 0 {
            self.read_all();
        }
        self.pads[slot]
    }

    fn keys(&mut self) -> Vec<KeyState> {
        host::keys()
    }

    /// A slot a PlayStation pad holds rumbles through its reader; one a
    /// generic pad or the Stadia controller holds does not rumble; XInput's
    /// as before.
    fn rumbler(&self) -> Rumbler {
        let hid = self.hid.clone();
        let mut xinput = self.xinput.rumbler();
        Box::new(move |slot, low, high| {
            let owner = lock(&hid)[slot];
            match owner {
                Some(id) if id & generic::ID == 0 => playstation::rumble(id, low, high),
                Some(_) => {}
                None => xinput(slot, low, high),
            }
        })
    }
}

/// `GameInputRumbleMotor` the pads claim: low and high frequency, and the
/// two trigger motors while the trigger effects are on (the title builds
/// its trigger effects only for a pad that has them).
pub(super) fn rumble_motors() -> u32 {
    if playstation::enabled() { 0xF } else { 0x3 }
}

/// The trigger levels the title sent with its motor levels.
pub(super) fn set_trigger_levels(left: f32, right: f32) {
    if playstation::enabled() {
        playstation::set_levels(left, right);
    }
}

/// Points the title at the DualSense effect hooks (once the title image is
/// known; a call before that does nothing, a later one installs them).
pub(super) fn install_hooks() {
    playstation::install_hook();
}

/// Stops the motors of the HID PlayStation pads and lets their triggers go
/// (SDL's too), before the process ends; XInput's pads stop by themselves.
pub(crate) fn stop_rumble() {
    if STOPPING.swap(true, Ordering::AcqRel) {
        return;
    }
    let hid = playstation::stop_rumble();
    if hid || playstation::enabled() {
        // Their readers (and SDL's thread) send it within a few
        // milliseconds.
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// The process is ending ([`stop_rumble`]).
pub(super) fn stopping() -> bool {
    STOPPING.load(Ordering::Acquire)
}

/// The size of the image mapped at `base` (its `SizeOfImage`), 0 when its
/// headers are not a PE32+ image's.
pub(super) fn image_size(base: usize) -> usize {
    // SAFETY: a mapped image keeps its headers in its first page; each read
    // is inside them.
    unsafe {
        let u16_at = |at: usize| ((base + at) as *const u16).read_unaligned();
        let u32_at = |at: usize| ((base + at) as *const u32).read_unaligned();
        if u16_at(0) != 0x5A4D {
            return 0;
        }
        let pe = u32_at(0x3C) as usize;
        if pe > 0x800 || u32_at(pe) != 0x4550 || u16_at(pe + 24) != 0x20B {
            return 0;
        }
        u32_at(pe + 24 + 56) as usize
    }
}
