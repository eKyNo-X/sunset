// Sunset (included in look.rs by tools/sunset/hooks.py): choices this machine cannot take, greyed in the
// option's list and skipped by left and right; and options hidden from the native menu. Frame generation: the counts above what the generator in use
// offers (`dlssfg::offered`: DLSS as many as NGX reports, 1 on an RTX 40, up to 5 on an RTX 50; MVFG and
// FSR as theirs). Where no generator can generate, nothing is greyed: the option's note says why.

/// The mark that starts the name of a greyed choice in the help's list (`sunset_choice_name`).
const SUNSET_GREY: char = '\u{1}';

/// Options not shown natively:
/// - NVAPI's colour (CVV) needs nvapi64.dll, which this build does not have (Reflex goes to vkd3d-proton's
///   low latency device natively since 2026-12-08, sunset-gpu/src/sunset_reflex_vk.rs, run sun-25);
/// - larp's performance panel rows: F3 shows Sunset's boxes instead and keeps that panel hidden
///   (overlay/sunset_panels.rs).
fn sunset_hidden(key: &str) -> bool {
    matches!(
        key,
        "nvapi_cvv" | "weather_fix" | "antilag2" | "perf_overlay" | "panel_shown" | "panel_scale" | "panel_corner" | "panel_opacity"
            | "panel_color" | "panel_small_detail"
    )
}

/// Whether value `index` of option `def` (0 the default, then the choices, as `values_of` counts) cannot be
/// taken on this machine.
fn sunset_unavailable(def: &sunset_game::settings::Setting, index: usize) -> bool {
    let choice = index.checked_sub(1).and_then(|i| def.choices.get(i));
    match def.key {
        // FSR and DittoSR upscale through Windows libraries (amd_fidelityfx_dx12.dll, DittoSR's folder),
        // which this native build cannot load: DLSS or none.
        "upscaler" => choice.is_some_and(|c| c.value == 2.0 || c.value == 3.0),
        // A choice's value is the frames generated to each of the title's (2x: 1, ... 6x: 5).
        "frame_generation" => match (index.checked_sub(1).and_then(|i| def.choices.get(i)), crate::dlssfg::offered()) {
            (Some(choice), Ok((_, most))) => choice.value as u32 > most,
            _ => false,
        },
        _ => false,
    }
}

/// The next value from `now` going back or on, past the ones this machine cannot take; the default always
/// can.
fn sunset_step(def: &sunset_game::settings::Setting, now: usize, count: usize, back: bool) -> usize {
    let mut next = now;
    for _ in 0..count {
        next = if back { (next + count - 1) % count } else { (next + 1) % count };
        if !sunset_unavailable(def, next) {
            break;
        }
    }
    next
}

/// The help list's name for value `index` of `def`: marked where it is greyed.
fn sunset_choice_name(def: &sunset_game::settings::Setting, index: usize, name: String) -> String {
    if sunset_unavailable(def, index) { format!("{SUNSET_GREY}{name}") } else { name }
}

/// A help list's name without its mark, and whether it is greyed.
fn sunset_choice_shown(name: &str) -> (&str, bool) {
    name.strip_prefix(SUNSET_GREY).map_or((name, false), |n| (n, true))
}

/// What is known of each option on this native build: checked in a run, not yet checked, or hidden
/// (`sunset_hidden`). tools/sunset/hooks.py reports an option upstream adds that is in none of the lists,
/// so that a merge cannot bring an option into the menu unclassified. (Read by that script only.)
#[allow(dead_code)]
const SUNSET_CHECKED: &[&str] = &[
    "language", "resolution", "frame_rate", "upscaler", "upscaler_mode", "dlss_preset", "frame_generation",
    "frame_generator", "controls", "advisor", "first_person", "reflex",
];
#[allow(dead_code)]
const SUNSET_UNCHECKED: &[&str] = &[
    "film_grain", "hdr", "hdr_paper_white", "hdr_peak_nits", "lens_flares", "vignette",
    "upscaler_sharpening", "hud_placement", "hud_scale", "exposure", "movie_frame_generation", "texture_detail",
    "skip_intro_movies", "no_aim_vignette", "no_lens_flare", "scaling_mode", "taa", "motion_blur", "motion_blur_limit",
    "motion_blur_scale", "gamma", "sync_interval", "vehicle_auto_center", "sensitivity", "invert_y", "wheel_invert",
    "prompts", "ds_triggers", "ds_trigger_strength", "ds_lightbar", "ds_haptics", "haptics_gain", "mfg_unlocker",
    "fg_backend", "display_mode", "stretch", "stream_budget", "card_budget", "graphics_preset", "ray_reconstruction",
];
