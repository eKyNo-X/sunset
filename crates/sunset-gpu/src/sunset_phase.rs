//! Sunset: a jitter phase count the FSR runtime left unset (Broadside-RT 87b2798, GPL-3.0). When the shipping
//! FSR refuses a size it has no tables for, or has no context, it writes nothing: the title keeps a jitter ring of
//! length 0 and divides by zero in its next frame. Then `crate::dlss::query` answers with FidelityFX's own formula.
//! Declared by lib.rs and called from dlss.rs (tools/sunset/hooks.py).

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Whether FSR's answer `code` to the phase count query `desc` left the title's count unset (or not positive).
pub(crate) fn unset(desc: *mut u8, code: u32) -> bool {
    // SAFETY: a phase count query (its type was read by the caller): the answer slot at +0x18.
    let out = unsafe { desc.add(0x18).cast::<*mut i32>().read_unaligned() };
    if out.is_null() {
        return false;
    }
    // SAFETY: the title's answer slot, which it passed for this call.
    let given = unsafe { out.read_unaligned() };
    let unset = code != crate::ffx::OK || given <= 0;
    static SAID: AtomicBool = AtomicBool::new(false);
    if unset && !SAID.swap(true, Relaxed) {
        tracing::warn!(code, given, "FSR gave no jitter phase count: answered with FidelityFX's own formula");
    }
    unset
}
