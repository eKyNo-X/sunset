#!/usr/bin/env python3
"""hooks.py: Sunset's one-line hooks in upstream files. Re-run after every upstream merge (after
the rename, tools/sunset/rename.py); idempotent. Each hook is (file, upstream text, Sunset text); a hook whose upstream text
is gone is reported, to be looked at by hand. Sunset's own code lives in files upstream lacks."""
import pathlib, sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
HOOKS = [
    # The key prompts name letters as an AZERTY keyboard prints them (sunset_keys.rs `sunset_printed_letters`).
    ("apps/sunset/src/run.rs",
     "            if let Some(b) = build {\n                match unsafe { sunset_game::prompts::hook::install(",
     "            if let Some(printed) = sunset_hle::modules::gameinput::sunset_printed_letters() { sunset_game::prompts::use_printed_letters(printed); } // Sunset (tools/sunset/hooks.py)\n            if let Some(b) = build {\n                match unsafe { sunset_game::prompts::hook::install("),
    # Title fence waits on Linux: sunset-linux-rt's WaitOnAddress / WakeByAddressAll (no API-set module on the host;
    # without them each wait slept larp's 25 ms timeout, frames alternating 39/18 ms, 12/12).
    ("crates/sunset-gpu/src/fence.rs",
     '    static API: OnceLock<AddressWait> = OnceLock::new();\n    API.get_or_init(|| {\n',
     '    static API: OnceLock<AddressWait> = OnceLock::new();\n    API.get_or_init(|| {\n        // Sunset Linux: the host has no API-set module to look these up in (both came back\n        // None, so every title fence wait slept its whole timeout, 25 ms since larp 3e9fdb0d):\n        // sunset-linux-rt\'s own, called directly (12/12). Sunset (tools/sunset/hooks.py)\n        #[cfg(sunset_linux)]\n        return AddressWait {\n            // SAFETY: the same signatures (libc\'s c_void for std\'s), both extern "system".\n            wake: Some(unsafe { std::mem::transmute::<usize, WakeAddress>(sunset_linux::sunset_linux_rt::locks::WakeByAddressAll as usize) }),\n            wait: Some(unsafe { std::mem::transmute::<usize, WaitAddress>(sunset_linux::sunset_linux_rt::locks::WaitOnAddress as usize) }),\n        };\n        #[allow(unreachable_code)]\n'),
    # The window the swap chain is made for, with the process's other visible windows (sunset_window_diag.rs, Windows).
    ("crates/sunset-gpu/src/lib.rs",
     "mod sunset_spares; // Sunset (tools/sunset/hooks.py)\n",
     "mod sunset_spares; // Sunset (tools/sunset/hooks.py)\n#[cfg(not(sunset_linux))]\nmod sunset_window_diag; // Sunset (tools/sunset/hooks.py)\n"),
    ("crates/sunset-gpu/src/host.rs",
     "            None => (window(width, height)?, true),\n        };\n        self.log_video_memory(\"right before the swap chain is made\");\n",
     "            None => (window(width, height)?, true),\n        };\n        #[cfg(not(sunset_linux))]\n        crate::sunset_window_diag::chosen(hwnd); // Sunset (tools/sunset/hooks.py)\n        self.log_video_memory(\"right before the swap chain is made\");\n"),
    # Progressive throttle from keys (driving) and the left mouse button (pilot's seat): sunset_throttle.rs.
    ("crates/sunset-hle/src/modules/gameinput.rs",
     "pub mod mouse;\n",
     "pub mod mouse;\nmod sunset_throttle; // Sunset (tools/sunset/hooks.py)\n"),
    ("crates/sunset-hle/src/modules/gameinput/mouse.rs",
     "            *right_trigger = on(cfg.right_trigger_vk).max(held_f32(keys, mb, &cfg.move_up));\n",
     "            *right_trigger = super::sunset_throttle::gas(on(cfg.right_trigger_vk).max(held_f32(keys, mb, &cfg.move_up))); // Sunset (tools/sunset/hooks.py)\n"),
    ("crates/sunset-hle/src/modules/gameinput/mouse.rs",
     "        trigger_for_seat(keys, mb, cfg.right_trigger_vk, MB_LEFT, 0x01, flying, &cfg.flight);\n",
     "        trigger_for_seat(keys, mb, cfg.right_trigger_vk, MB_LEFT, 0x01, flying, &cfg.flight);\n    if seat == crate::vehicle::Seat::AircraftPilot {\n        right_trigger = super::sunset_throttle::gas(right_trigger); // Sunset (tools/sunset/hooks.py)\n    }\n"),
    # The menu's start options (display mode, budgets, controls...) read the title's id from its manifest,
    # whose name keeps its case on Linux (`MicrosoftGame.Config`): looked up without it, as run.rs does.
    ("apps/sunset/src/run.rs",
     '    let manifest = std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();\n',
     '    #[cfg(sunset_linux)] // Sunset (tools/sunset/hooks.py)\n    let manifest = std::fs::read_to_string(::sunset_linux::sunset_linux_host::resolve_path(&title_dir.join("MicrosoftGame.config"))).unwrap_or_default();\n    #[cfg(not(sunset_linux))]\n    let manifest = std::fs::read_to_string(title_dir.join("MicrosoftGame.config")).unwrap_or_default();\n'),
    ("apps/sunset/src/run.rs",
     "    let with_dlls = sunset_hle::modules::bink::SkipMovies { inner: &with_dlls };\n",
     "    crate::sunset_skip_intro::from_settings(&sunset_hle::runtime::title().settings_file()); // Sunset (tools/sunset/hooks.py)\n    let with_dlls = sunset_hle::modules::bink::SkipMovies { inner: &with_dlls };\n"),
    # The seat the controls read, said at INFO (players' logs show whether a plane is read as one).
    ("crates/sunset-hle/src/vehicle.rs",
     'tracing::debug!(?seat, "vehicle controls: seat changed");',
     'tracing::info!(?seat, why = %if seat == Seat::None { sunset_seat_why::why(base) } else { String::new() }, "vehicle controls: seat changed"); // Sunset (tools/sunset/hooks.py)'),
    # The seat the controls use waits 1.5 s of none before leaving a seat (sunset_seat_why.rs `steady`).
    ("crates/sunset-hle/src/vehicle.rs",
     "    let code = seat as u8;\n",
     "    let seat = sunset_seat_why::steady(seat); // Sunset (tools/sunset/hooks.py)\n    let code = seat as u8;\n"),
    # Why no seat was found, with that line (sunset_seat_why.rs, a child module: it reads this file's offsets).
    ("crates/sunset-hle/src/vehicle.rs",
     "static BASE: AtomicUsize = AtomicUsize::new(0);\n",
     "static BASE: AtomicUsize = AtomicUsize::new(0);\n#[path = \"sunset_seat_why.rs\"]\nmod sunset_seat_why; // Sunset (tools/sunset/hooks.py)\n"),
    # Each title frame also feeds the frame-rate line's 1% low (overlay/sunset_fps.rs).
    ("crates/sunset-gpu/src/host.rs",
     "        crate::overlay::stats::frame();\n",
     "        crate::overlay::stats::frame();\n        crate::overlay::sunset_fps::frame(); // Sunset (tools/sunset/hooks.py)\n"),
    # Sunset's own setting targets (Ray Reconstruction, Darner's rows) in upstream's env_values: their names.
    ("crates/sunset-hle/src/settings.rs",
     '        Target::Language => format!("auto, system, {}", names()),\n    }\n',
     '        Target::Language => format!("auto, system, {}", names()),\n        #[allow(unreachable_patterns)]\n        _ => names(), // Sunset (tools/sunset/hooks.py)\n    }\n'),
    # Empty heaps of ours kept per kind before one goes back to the driver (sunset_spares.rs heap_spares).
    ("crates/sunset-gpu/src/heaps.rs",
     "        if pool.heaps[heap].as_ref().is_some_and(Heap::empty) && other_empty() {\n",
     "        if pool.heaps[heap].as_ref().is_some_and(Heap::empty) && other_empty()\n            && pool.heaps.iter().filter(|h| h.as_ref().is_some_and(Heap::empty)).count() > crate::sunset_spares::heap_spares(kind) // Sunset (tools/sunset/hooks.py)\n        {\n"),
    # Upstream's own name, turned into "SunsetCity" by the rename, shown to players: Sunset's.
    ("crates/sunset-gpu/src/host.rs",
     '"SunsetCity (github.com/sunsetcity/sunset): sunset build {}"',
     '"Sunset (github.com/eKyNo-X/sunset): sunset build {}" /* Sunset (tools/sunset/hooks.py) */'),
    ("crates/sunset-gpu/src/host.rs",
     'format!(" | SunsetCity {} {fps:.0} fps',
     'format!(" | Sunset {} {fps:.0} fps'),
    ("crates/sunset-hle/src/settings/share.rs",
     '"; SunsetCity settings export (F10 menu).',
     '"; Sunset settings export (F10 menu).'),
    # The package's dlss/ folder holds NVIDIA's Linux libraries: no "No NVIDIA DLSS files" at the start.
    ("apps/sunset/src/play.rs",
     "fn has_dlss(dir: &Path) -> bool {\n",
     "fn has_dlss(dir: &Path) -> bool {\n    #[cfg(sunset_linux)] // Sunset: NVIDIA's Linux libraries (tools/sunset/hooks.py)\n    if std::fs::read_dir(dir).is_ok_and(|d| d.flatten().any(|e| e.file_name().to_string_lossy().starts_with(\"libnvidia-ngx-dlss.so\"))) {\n        return true;\n    }\n"),
    ("apps/sunset/src/play.rs",
     'chain([bin(here.join("nvidia-sdk")), here.to_path_buf()])',
     'chain([bin(here.join("nvidia-sdk")), here.to_path_buf(), here.join("dlss")]) /* Sunset: the package\'s dlss/ (tools/sunset/hooks.py) */'),
    # zlib chunks through libdeflate first, zlib-rs for what it refuses (Darner a2f351d8, sunset_inflate.rs).
    ("crates/sunset-hle/src/modules/dstorage.rs",
     "fn inflate(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {\n",
     "mod sunset_inflate; // Sunset (tools/sunset/hooks.py)\nfn inflate(source: &[u8], out: &mut [u8]) -> Result<usize, HRESULT> {\n"),
    ("crates/sunset-hle/src/modules/dstorage.rs",
     "stats::timed(Phase::Inflate, || inflate_into(source, out))",
     "stats::timed(Phase::Inflate, || sunset_inflate::on().then(|| sunset_inflate::inflate(source, out)).flatten().map_or_else(|| inflate_into(source, out), Ok)) // Sunset (tools/sunset/hooks.py)"),
    ("crates/sunset-hle/src/modules/dstorage.rs",
     "        sunset_gpu::on_report(stats::report);\n",
     "        sunset_gpu::on_report(stats::report);\n        #[cfg(feature = \"diagnostics\")]\n        sunset_gpu::on_report(sunset_inflate::report); // Sunset (tools/sunset/hooks.py)\n"),
    # Empty texture heaps kept while the card is over its target (sunset_spares.rs).
    ("crates/sunset-gpu/src/cardmem.rs",
     "        _ => SPARES_TIGHT,\n",
     "        _ => crate::sunset_spares::tight(), // Sunset (tools/sunset/hooks.py)\n"),
    # Title textures in heaps that stay (larp release/linux-v1.2.6-rc.2 55628c21, #1181): on by default on Linux (no off-by-default switches).
    ("crates/sunset-gpu/src/texheap.rs",
     'let asked = sunset_core::switch::on("SUNSET_TITLE_TEXTURES_IN_HEAPS");',
     'let asked = sunset_core::switch::asked("SUNSET_TITLE_TEXTURES_IN_HEAPS").unwrap_or(cfg!(sunset_linux)); // Sunset: on by default on Linux (tools/sunset/hooks.py)'),
    # dstorage's reader-per-worker test asks Windows for the volume's seek penalty; on Linux, sysfs answers (sunset_seek.rs).
    ("crates/sunset-hle/src/modules/dstorage.rs",
     "fn seek_penalty(file: &std::fs::File) -> Option<bool> {\n",
     "#[cfg(sunset_linux)]\n#[path = \"sunset_seek.rs\"]\nmod sunset_seek; // Sunset (tools/sunset/hooks.py)\n#[cfg_attr(sunset_linux, allow(unreachable_code, unused_imports))]\nfn seek_penalty(file: &std::fs::File) -> Option<bool> {\n    #[cfg(sunset_linux)]\n    return sunset_seek::seek_penalty(file); // Sunset (tools/sunset/hooks.py)\n"),
    # F9 lets the mouse go (as in Sunset), as F6 does in larp; the performance panel keeps F4.
    ("crates/sunset-hle/src/modules/gameinput/mouse.rs",
     "} else if wparam == 0x75 /* VK_F6 */ {",
     "} else if wparam == 0x75 /* VK_F6 */ || wparam == 0x78 /* VK_F9: Sunset, tools/sunset/hooks.py */ {"),
    ("crates/sunset-hle/src/modules/gameinput.rs",
     "sunset_gpu::overlay::perf::key(keys.iter().any(|k| k.virtual_key == F9));",
     "sunset_gpu::overlay::perf::key(false); // Sunset: F9 is the mouse's (tools/sunset/hooks.py)"),
    ("crates/sunset-gpu/src/overlay/perf.rs",
     "key(unsafe { GetAsyncKeyState(0x78) } as u16 & 0x8000 != 0);",
     "key(false && unsafe { GetAsyncKeyState(0x78) } as u16 & 0x8000 != 0); // Sunset: F9 is the mouse's, the panel keeps F4 (tools/sunset/hooks.py)"),
    # F1 opens Sunset's look (larp's port of it, painted) unless the menu file asks for the classic panel.
    ("crates/sunset-hle/src/settings/menu.rs",
     'value(s, "style").as_deref() != Some("new")',
     'value(s, "style").as_deref() == Some("classic") // Sunset: the new look by default (tools/sunset/hooks.py)'),
    # The menu's colours: Sunset's (the NixOS desktop greens, as the launcher), in place of the plum ones.
    ("crates/sunset-hle/src/settings/look.rs",
     """const PLUM_TL: Rgb = (0x5A, 0x2E, 0x63);
const PLUM_BL: Rgb = (0x45, 0x24, 0x56);
const PLUM_TR: Rgb = (0x92, 0x4D, 0x8A);
const PLUM_BR: Rgb = (0x5B, 0x25, 0x65);
const WHITE: Rgb = (0xFF, 0xFF, 0xFF);
const IVORY: Rgb = (0xFB, 0xF3, 0xED);
const LILAC: Rgb = (0xD5, 0xA2, 0xD4);
const INK: Rgb = (0x24, 0x00, 0x38);
const PINK: Rgb = (0xFD, 0x74, 0xAF);
const DIM: Rgb = (0xB8, 0x9C, 0xC0);""",
     """// Sunset palette (tools/sunset/hooks.py): the launcher's greens; names kept from upstream.
const PLUM_TL: Rgb = (0x23, 0x2E, 0x23);
const PLUM_BL: Rgb = (0x1A, 0x1F, 0x1A);
const PLUM_TR: Rgb = (0x34, 0x4A, 0x30);
const PLUM_BR: Rgb = (0x1E, 0x26, 0x1E);
const WHITE: Rgb = (0xFF, 0xFF, 0xFF);
const IVORY: Rgb = (0xD4, 0xD4, 0xD4);
const LILAC: Rgb = (0xA6, 0xE3, 0xA1);
const INK: Rgb = (0x12, 0x18, 0x12);
const PINK: Rgb = (0x7C, 0xB6, 0x68);
const DIM: Rgb = (0x8F, 0xA0, 0x8A);"""),
    # F3 cycles the performance overlays (overlay/sunset_panels.rs); F4 is left free.
    ("crates/sunset-gpu/src/overlay.rs",
     "pub mod stats;\n",
     "pub mod stats;\npub mod sunset_panels; // Sunset (tools/sunset/hooks.py)\n"),
    ("crates/sunset-hle/src/modules/gameinput.rs",
     "        (F4, sunset_gpu::overlay::perf::toggle),\n        (F3, sunset_gpu::overlay::stats::toggle),",
     "        (F4, || {}), // Sunset: F4 left free, F3 cycles the panels (tools/sunset/hooks.py)\n        (F3, sunset_gpu::overlay::sunset_panels::cycle),"),
    # F10 is left free: F1 opens the menu, F9 and F6 let the mouse go.
    ("crates/sunset-hle/src/modules/gameinput.rs",
     "        (0x79, menu::TOGGLE),\n",
     "        (0x07, 0), // F10 (0x79) left free by Sunset (tools/sunset/hooks.py); 0x07 is no key\n"),
    ("crates/sunset-hle/src/modules/gameinput/mouse.rs",
     "            if wparam == 0x79 /* VK_F10 */ && owns_capture(target) && !menu_open {",
     "            if false && wparam == 0x79 /* VK_F10: left free by Sunset, tools/sunset/hooks.py */ && owns_capture(target) && !menu_open {"),
    ("crates/sunset-hle/src/modules/gameinput/mouse.rs",
     "            if wparam == 0x79 /* VK_F10 */ {",
     "            if false && wparam == 0x79 /* VK_F10: left free by Sunset, tools/sunset/hooks.py */ {"),
    # The overlays' colours: Sunset's greens (the accents and the boxes); status colours kept.
    ("crates/sunset-gpu/src/overlay/canvas.rs",
     """    pub const BG: Rgb = (17, 13, 28);
    pub const BORDER: Rgb = (58, 43, 82);
    pub const DIVIDER: Rgb = (42, 32, 61);""",
     """    // Sunset palette (tools/sunset/hooks.py)
    pub const BG: Rgb = (21, 26, 21);
    pub const BORDER: Rgb = (64, 92, 56);
    pub const DIVIDER: Rgb = (44, 58, 42);"""),
    ("crates/sunset-gpu/src/overlay/canvas.rs",
     "    pub const ROW_HI: Rgb = (35, 26, 56);",
     "    pub const ROW_HI: Rgb = (40, 54, 38); // Sunset"),
    ("crates/sunset-gpu/src/overlay/canvas.rs",
     """    pub const PINK: Rgb = (255, 79, 163);
    pub const CYAN: Rgb = (92, 235, 255);""",
     """    pub const PINK: Rgb = (124, 182, 104); // Sunset: the launcher's green
    pub const CYAN: Rgb = (166, 227, 161); // Sunset: its light green"""),
    ("crates/sunset-gpu/src/overlay/canvas.rs",
     """    pub const TEXT: Rgb = (232, 226, 244);
    pub const LABEL: Rgb = (198, 190, 218);
    pub const MUTED: Rgb = (146, 136, 172);""",
     """    pub const TEXT: Rgb = (226, 230, 224); // Sunset
    pub const LABEL: Rgb = (190, 204, 186);
    pub const MUTED: Rgb = (143, 160, 138);"""),
    ("crates/sunset-gpu/src/overlay/canvas.rs",
     """    pub const GRAPH_BG: Rgb = (24, 18, 40);
    pub const SHADOW: Rgb = (5, 3, 10);""",
     """    pub const GRAPH_BG: Rgb = (27, 34, 27); // Sunset
    pub const SHADOW: Rgb = (4, 6, 4);"""),
    # The menu title: the name in the accent colour, a dot, then the rest ("SUNSET · PARAMÈTRES").
    ("crates/sunset-hle/src/settings/look.rs",
     "    c.text(geo.x(33.0), geo.y(45.0), &v.title, (TITLE_FACE, geo.px(37.0), 400), WHITE);",
     "    sunset_title(&mut c, geo, &v.title); // Sunset (tools/sunset/hooks.py, settings/sunset_title.rs)"),
    ("crates/sunset-hle/src/settings/look.rs",
     "const DIM: Rgb = (0x8F, 0xA0, 0x8A);\n",
     "const DIM: Rgb = (0x8F, 0xA0, 0x8A);\ninclude!(\"sunset_title.rs\"); // Sunset (tools/sunset/hooks.py)\n"),
    # F3's full step shows Darner's stats box alone, headed SUNSET (overlay/sunset_panels.rs).
    ("crates/sunset-gpu/src/overlay/stats.rs",
     "            groups_out.push(vec![\n                StatRow::Metric { label: \"FPS\".to_owned(),",
     "            groups_out.push(vec![\n                StatRow::Metric { label: SUNSET_LETTERING.to_owned(), value: String::new(), color: theme::PINK, bold: true, small: false }, // Sunset (tools/sunset/hooks.py)\n                StatRow::Metric { label: \"FPS\".to_owned(),"),
    ("crates/sunset-gpu/src/overlay/stats.rs",
     "const OVER_BG: Rgb = (64, 22, 40);",
     "const OVER_BG: Rgb = (30, 46, 30); // Sunset (tools/sunset/hooks.py)"),
    # Frame generation, natively (feature/framegen, run fg-g02): no Streamline backend nor MFG unlocker (Windows DLLs,
    # the unlocker patches NVIDIA's), and as generators DLSS and MVFG only (FSR's and DittoSR's runtimes are AMD's Windows DLLs).
    ("crates/sunset-hle/src/settings/look.rs",
     '            ("look.section.generation", &["frame_generation", "frame_generator", "+fg_backend"]),\n            ("look.section.compat", &["+mfg_unlocker"]),\n',
     '            ("look.section.generation", &["frame_generation", "frame_generator"]), // Sunset: no Streamline backend nor MFG unlocker natively (tools/sunset/hooks.py)\n'),
    ("crates/sunset-game/src/settings.rs",
     'choices: &[c("dlss", 1.0), c("fsr", 2.0), c("mvfg", 3.0), c("ditto", 4.0)],',
     'choices: &[c("MVFG", 3.0)], // Sunset: DLSS is the default; FSR and DittoSR are Windows DLLs (tools/sunset/hooks.py)'),
    # The boxes drawn in Darner's style (the small FPS box, notices, the classic menu): Sunset's greens.
    ("crates/sunset-gpu/src/overlay.rs",
     """const BACKGROUND: [u8; 3] = [16, 18, 24];
const BORDER: [u8; 3] = [58, 74, 102];
const TITLE_BAND: [u8; 3] = [26, 32, 46];
const SELECTED_BAND: [u8; 3] = [36, 54, 86];
const RULE: [u8; 3] = [46, 54, 70];""",
     """// Sunset palette (tools/sunset/hooks.py)
const BACKGROUND: [u8; 3] = [21, 26, 21];
const BORDER: [u8; 3] = [64, 92, 56];
const TITLE_BAND: [u8; 3] = [30, 40, 30];
const SELECTED_BAND: [u8; 3] = [44, 64, 40];
const RULE: [u8; 3] = [44, 58, 42];"""),
    ("crates/sunset-gpu/src/overlay.rs",
     """        Tone::Dim => [128, 138, 152],
        Tone::Value => [146, 210, 255],""",
     """        Tone::Dim => [143, 160, 138], // Sunset (tools/sunset/hooks.py)
        Tone::Value => [166, 227, 161],"""),
    # Choices this machine cannot take, greyed and skipped (settings/sunset_choices.rs): frame generation's counts
    # above what the generator offers (2x on an RTX 40, up to 6x on an RTX 50).
    ("crates/sunset-hle/src/settings/look.rs",
     'include!("sunset_title.rs"); // Sunset (tools/sunset/hooks.py)\n',
     'include!("sunset_title.rs"); // Sunset (tools/sunset/hooks.py)\ninclude!("sunset_choices.rs"); // Sunset (tools/sunset/hooks.py)\n'),
    ("crates/sunset-hle/src/settings/look.rs",
     "                    let next = if back { (now + count - 1) % count } else { (now + 1) % count };\n                    menu::change(s, o, menu::pick(next));",
     "                    let next = sunset_step(s.opts[o].def, now, count, back); // Sunset (tools/sunset/hooks.py)\n                    menu::change(s, o, menu::pick(next));"),
    ("crates/sunset-hle/src/settings/look.rs",
     "        Item::Opt(o) => {\n            if menu::index(s.opts[o].wanted) != to {",
     "        Item::Opt(o) => {\n            if menu::index(s.opts[o].wanted) != to && !sunset_unavailable(s.opts[o].def, to) { // Sunset (tools/sunset/hooks.py)"),
    ("crates/sunset-hle/src/settings/look.rs",
     "options.extend((0..opt.def.choices.len()).map(|i| (with_size(s, opt, Some(i), opt.display_text(Some(i))), opt.wanted == Some(i))));",
     "options.extend((0..opt.def.choices.len()).map(|i| (sunset_choice_name(opt.def, i + 1, with_size(s, opt, Some(i), opt.display_text(Some(i)))), opt.wanted == Some(i)))); // Sunset (tools/sunset/hooks.py)"),
    ("crates/sunset-hle/src/settings/look.rs",
     "            c.text(geo.x(hx0 + 26.0), geo.y(hy), o, if *current { help_strong } else { help_font }, if *current { IVORY } else { WHITE });",
     "            let (o, grey) = sunset_choice_shown(o); // Sunset (tools/sunset/hooks.py)\n            c.text(geo.x(hx0 + 26.0), geo.y(hy), o, if *current { help_strong } else { help_font }, if grey { DIM } else if *current { IVORY } else { WHITE });"),
    # Frame generation's rows read "Mode" (off is the default, not a second entry) and "Technologie" (DLSS is the
    # default, MVFG the other): one entry a value, no "default (off)" beside "off". Reflex hidden (no nvapi64.dll).
    ("crates/sunset-game/src/settings.rs",
     'choices: &[c("off", 0.0), c("2x", 1.0), c("3x", 2.0), c("4x", 3.0), c("5x", 4.0), c("6x", 5.0)],',
     'choices: &[c("2x", 1.0), c("3x", 2.0), c("4x", 3.0), c("5x", 4.0), c("6x", 5.0)], // Sunset: off is the default (tools/sunset/hooks.py)'),
    ("crates/sunset-hle/src/settings.rs",
     "                format!(\"{default_word} ({ours_label})\")\n",
     "                match self.def.key { \"frame_generation\" => ours_label.to_string(), \"frame_generator\" => \"DLSS\".to_owned(), _ => format!(\"{default_word} ({ours_label})\") } // Sunset (tools/sunset/hooks.py)\n"),
    ("crates/sunset-hle/src/settings/look.rs",
     "                            let o = find(k).filter(|&o| s.opts[o].def.page == Page::Picture)?;",
     "                            let o = find(k).filter(|&o| s.opts[o].def.page == Page::Picture && !sunset_hidden(k))?; // Sunset (tools/sunset/hooks.py)"),
    ("crates/sunset-hle/src/settings/look.rs",
     "        .filter(|&o| !placed[o] && s.opts[o].def.page == Page::Picture)\n",
     "        .filter(|&o| !placed[o] && s.opts[o].def.page == Page::Picture && !sunset_hidden(s.opts[o].def.key)) // Sunset (tools/sunset/hooks.py)\n"),
    ("locales/fr.json",
     '"setting.frame_generation.about": "Images générées entre chaque image du titre : 1 à 3 (2x à 4x ; FSR en génère 1). Nécessite DLSS ou FSR.",',
     '"setting.frame_generation.about": "Images générées entre deux images du jeu : 2x double les images affichées. Le maximum dépend de la carte (2x sur RTX 40, jusqu\'à 6x sur RTX 50) ; les autres sont grisés. Nécessite l\'upscaler DLSS.",'),
    ("locales/fr.json",
     '"setting.frame_generation.label": "Génération d\'images",',
     '"setting.frame_generation.label": "Mode",'),
    ("locales/fr.json",
     '"setting.frame_generator.about": "Générateur d\'images intermédiaires : NVIDIA DLSS ou AMD FSR. Compatible avec les deux upscalers.",',
     '"setting.frame_generator.about": "Ce qui génère les images : NVIDIA DLSS (cartes RTX 40 et plus) ou MVFG, le générateur de Sunset (toute carte).",'),
    ("locales/fr.json",
     '"setting.frame_generator.label": "Générateur d\'images",',
     '"setting.frame_generator.label": "Technologie",'),
    # In those two rows' help, the default entry reads as its value ("désactivé", "DLSS"), without the note on defaults.
    ("crates/sunset-hle/src/settings/look.rs",
     "            let mut options = vec![(with_size(s, opt, None, default_text), opt.wanted.is_none())];\n",
     "            let default_text = if matches!(opt.def.key, \"frame_generation\" | \"frame_generator\") { shown.to_string() } else { default_text }; // Sunset (tools/sunset/hooks.py)\n            let mut options = vec![(with_size(s, opt, None, default_text), opt.wanted.is_none())];\n"),
    ("crates/sunset-hle/src/settings/look.rs",
     "            if opt.env.is_none() {\n                // What the first value, the default, is.",
     "            if opt.env.is_none() && !matches!(opt.def.key, \"frame_generation\" | \"frame_generator\") { // Sunset (tools/sunset/hooks.py)\n                // What the first value, the default, is."),
    # The stats box (stats.rs): the lettering's row, the lows and the pools of larp's panel (overlay/sunset_stats.rs).
    ("crates/sunset-gpu/src/overlay/stats.rs",
     "fn metric(label: &str, value: String, color: Rgb) -> StatRow {",
     "include!(\"sunset_stats.rs\"); // Sunset (tools/sunset/hooks.py)\n\nfn metric(label: &str, value: String, color: Rgb) -> StatRow {"),
    ("crates/sunset-gpu/src/overlay/stats.rs",
     "        self.worst = self.worst.max((now - self.last).as_secs_f64() * 1e3);",
     "        self.worst = self.worst.max((now - self.last).as_secs_f64() * 1e3);\n        sunset_frame_ms((now - self.last).as_secs_f64() * 1e3); // Sunset (tools/sunset/hooks.py)"),
    ("crates/sunset-gpu/src/overlay/stats.rs",
     "                metric(\"LONGEST\", format!(\"{:.0} MS\", self.worst), theme::MUTED),\n            ]);",
     "                metric(\"LONGEST\", format!(\"{:.0} MS\", self.worst), theme::MUTED),\n            ]);\n            if let Some(group) = groups_out.last_mut() { sunset_low_rows(group); } // Sunset (tools/sunset/hooks.py)"),
    ("crates/sunset-gpu/src/overlay/stats.rs",
     "            group.push(metric(\"SHARED\", format!(\"{:.1} GB\", gb(shared[1])), theme::MUTED));\n            groups_out.push(group);",
     "            group.push(metric(\"SHARED\", format!(\"{:.1} GB\", gb(shared[1])), theme::MUTED));\n            group.extend(sunset_pool_rows()); // Sunset (tools/sunset/hooks.py)\n            groups_out.push(group);"),
    ("crates/sunset-gpu/src/overlay/stats.rs",
     "        StatRow::Metric { small: false, .. } => m.step,",
     "        StatRow::Metric { label, .. } if label == SUNSET_LETTERING => sunset_lettering_step(m), // Sunset\n        StatRow::Metric { small: false, .. } => m.step,"),
    ("crates/sunset-gpu/src/overlay/stats.rs",
     "    let (left, right) = (m.pad as i32, (w - m.pad) as i32);\n    match row {",
     "    let (left, right) = (m.pad as i32, (w - m.pad) as i32);\n    if let StatRow::Metric { label, .. } = row && label == SUNSET_LETTERING { sunset_draw_lettering(c, y, w, &m); return; } // Sunset\n    match row {"),
    # The menu's letter keys by keyboard layout (modules/sunset_keys.rs): ZQSD on AZERTY, WASD on QWERTY.
    ("crates/sunset-hle/src/modules/gameinput.rs",
     "        .fold(0, |all, (_, action)| all | action);\n",
     "        .fold(0, |all, (_, action)| all | action);\n    let mut held = sunset_menu_keys(held, keys); // Sunset (tools/sunset/hooks.py, modules/sunset_keys.rs)\n"),
    ("crates/sunset-hle/src/modules/gameinput.rs",
     "fn menu_poll_state(",
     "include!(\"sunset_keys.rs\"); // Sunset (tools/sunset/hooks.py)\n\nfn menu_poll_state("),
    # The rows the menu starts take (extra.rs) are hidden as the others (sunset_choices.rs `sunset_hidden`).
    ("crates/sunset-hle/src/settings/look.rs",
     "                                return super::extra::start(key).map(Item::Start);",
     "                                return super::extra::start(key).filter(|_| !sunset_hidden(key)).map(Item::Start); // Sunset (tools/sunset/hooks.py)"),
    # Frame-reset changes (VSync, resolution...) settle before they reach the title (settings/sunset_settle.rs):
    # rows clicked fast piled up rebuilds and once hung the NVIDIA driver (user-26).
    ("crates/sunset-hle/src/settings.rs",
     "static QUEUED: AtomicBool = AtomicBool::new(false);\n",
     "static QUEUED: AtomicBool = AtomicBool::new(false);\ninclude!(\"settings/sunset_settle.rs\"); // Sunset (tools/sunset/hooks.py)\n"),
    ("crates/sunset-hle/src/settings/menu.rs",
     "            opt.queued = Some(to);\n",
     "            opt.queued = Some(to);\n            if w == When::Reset { super::sunset_settle_touched(); } // Sunset (tools/sunset/hooks.py)\n"),
    ("crates/sunset-hle/src/settings.rs",
     "        count::held();\n        return;\n    }\n",
     "        count::held();\n        return;\n    }\n    if sunset_settle_hold() { return; } // Sunset (tools/sunset/hooks.py)\n"),
    ("crates/sunset-hle/src/settings.rs",
     "            When::Now | When::Reset if !live && self.def.target.in_block() => {\n",
     "            When::Reset if sunset_reset_at_start(self.def.key) => When::Start(\"a frame reset here hangs the NVIDIA driver (Sunset)\"), // Sunset (tools/sunset/hooks.py)\n            When::Now | When::Reset if !live && self.def.target.in_block() => {\n"),
    # Sunset's own releases and docs, in place of the upstream's (update check, refused-GPU message).
    ("apps/sunset/src/play.rs",
     'const DOWNLOAD_AT: &str = "https://fluxer.gg/tvbi7U5D";',
     'const DOWNLOAD_AT: &str = "https://github.com/eKyNo-X/sunset/releases"; // Sunset (tools/sunset/hooks.py)'),
    ("apps/sunset/src/play.rs",
     'const LATEST_RELEASE_API: &str = "<upstream forge URL>";',
     'const LATEST_RELEASE_API: &str = "https://api.github.com/repos/eKyNo-X/sunset/releases/latest"; // Sunset (tools/sunset/hooks.py)'),
    ("crates/sunset-gpu/src/host.rs",
     'const SUPPORTED_GPUS: &str = "https://github.com/darnercity/darner/blob/main/docs/troubleshooting-and-crashes.md";',
     'const SUPPORTED_GPUS: &str = "https://github.com/eKyNo-X/sunset#readme"; // Sunset (tools/sunset/hooks.py)'),
    # Sunset Linux: letters by their place (ZQSD on AZERTY drives as WASD), and the bindings file Sunset's
    # menu kept beside the title's settings (lost once by a merge that took upstream's mouse.rs, 2026-12-07).
    ("crates/sunset-hle/src/modules/gameinput/mouse.rs",
     "        _ => keys.iter().any(|k| k.virtual_key == vk),\n",
     "        // Sunset Linux: letters by their place (`super::bound_key`), not by what the layout prints.\n        _ => keys.iter().any(|k| super::bound_key(k) == vk),\n"),
    ("crates/sunset-hle/src/modules/gameinput/mouse.rs",
     "        if let Ok(cwd) = std::env::current_dir() {\n            candidates.push(cwd.join(\"controls.ini\"));\n        }\n",
     "        if let Ok(cwd) = std::env::current_dir() {\n            candidates.push(cwd.join(\"controls.ini\"));\n        }\n        // Sunset Linux: last, the bindings file Sunset's menu kept beside the title's settings file (this\n        // parser reads its names too): a player's keys from before the alignment on larp main stay\n        // theirs. Not when no title is known (the default title has no storage folder).\n        let beside_settings = crate::runtime::title().settings_file().with_file_name(\"bindings.ini\");\n        if beside_settings.parent().is_some_and(|p| !p.as_os_str().is_empty()) {\n            candidates.push(beside_settings);\n        }\n"),
    # The title's data folder by the id the manifest gives (sunset_title_dir.rs), not written in the code.
    ("crates/sunset-hle/src/lib.rs",
     "pub mod zip;\n",
     "pub mod zip;\npub mod sunset_title_dir; // Sunset (tools/sunset/hooks.py)\n"),
    ("crates/sunset-hle/src/modules/gameinput/mouse.rs",
     'candidates.push(root.join("data").join("0000ABCD").join("controls.ini"));',
     'candidates.push(root.join("data").join(crate::sunset_title_dir::title_folder(&root.join("data"))).join("controls.ini")); // Sunset (tools/sunset/hooks.py)'),
    ("apps/sunset/src/ziplogs.rs",
     '            root.join("data").join("0000ABCD").join("controls.ini"),\n',
     '            root.join("data").join(sunset_hle::sunset_title_dir::title_folder(&root.join("data"))).join("controls.ini"), // Sunset (tools/sunset/hooks.py)\n'),
    # The title's own options: every one is taken by the title (sweeps sun-10/sun-12, 2026-12-08), so their
    # tabs no longer say "untested" (section titled by the tab; the "effect unknown" note left out).
    ("crates/sunset-hle/src/settings/look.rs",
     'tabs.push(Tab { name, sections: vec![Section { title: "look.section.untested", items }] });',
     'tabs.push(Tab { name, sections: vec![Section { title: name, items }] }); // Sunset (tools/sunset/hooks.py)'),
    ("crates/sunset-hle/src/settings/look.rs",
     '        notes.push(format!("\\t{}", t("menu.page_about.untested")));\n',
     '        // Sunset: no "effect unknown" note: the title takes every one of these (tools/sunset/hooks.py)\n'),
    # Dynamic weather fixes (sov87/larp-weather-fix as Gimzzy v4 took it), opt-in SUNSET_WEATHER_FIX=1:
    # the title's table in sunset-game/src/sunset_weather.rs, the fixes in apps/sunset/src/sunset_weather.rs.
    ("crates/sunset-game/src/lib.rs",
     "pub mod hooks;\n",
     "pub mod hooks;\npub mod sunset_weather; // Sunset (tools/sunset/hooks.py)\n"),
    ("apps/sunset/src/main.rs",
     "mod hooks;\n",
     "mod hooks;\nmod sunset_weather; // Sunset (tools/sunset/hooks.py)\n"),
    ("apps/sunset/src/run.rs",
     "    crate::hooks::rain_height_range(&hash, image.base());\n",
     "    crate::hooks::rain_height_range(&hash, image.base());\n    crate::sunset_weather::install(&hash, image.base()); // Sunset (tools/sunset/hooks.py)\n"),
    # Stability lot from Gimzzy v4.0.4: bounded card waits, opt-in SUNSET_CARD_WAIT (host/sunset_cardwait.rs).
    ("crates/sunset-gpu/src/host.rs",
     "mod copy_stream;\n",
     "mod copy_stream;\nmod sunset_cardwait; // Sunset (tools/sunset/hooks.py)\n"),
    ("crates/sunset-gpu/src/host.rs",
     "                            match WaitSlice::from_win32(WaitForSingleObject(self.event, 5000)) {\n",
     "                            match (if sunset_cardwait::mode() != 0 { let _ = sunset_cardwait::wait(self.event, \"a synchronous submission\"); WaitSlice::Signaled } else { WaitSlice::from_win32(WaitForSingleObject(self.event, 5000)) }) { // Sunset (tools/sunset/hooks.py)\n"),
    ("crates/sunset-gpu/src/host.rs",
     "    let _noted = crate::stall::doing(crate::stall::Doing::CardWait, 0);\n",
     "    let _noted = crate::stall::doing(crate::stall::Doing::CardWait, 0);\n    #[cfg(not(feature = \"diagnostics\"))]\n    {\n        // Sunset (tools/sunset/hooks.py): SUNSET_CARD_WAIT bounds the wait\n        if sunset_cardwait::mode() != 0 {\n            if sunset_cardwait::wait(event, what) == sunset_cardwait::Ended::Removed { fail(format_args!(\"host GPU device removed while {what} waited for the card\")); }\n            return;\n        }\n    }\n"),
    # Stability lot from Gimzzy v4.0.4: the view finish guard, opt-in SUNSET_VIEW_FINISH_GUARD (sunset_view_guard.rs).
    ("apps/sunset/src/heap_events.rs",
     "use std::cell::Cell;\n",
     "use std::cell::Cell;\n#[path = \"sunset_view_guard.rs\"]\nmod view_guard; // Sunset (tools/sunset/hooks.py)\n"),
    ("apps/sunset/src/heap_events.rs",
     "    sunset_hle::reflex::frame_built();\n    if !heapfeed::on() {\n",
     "    sunset_hle::reflex::frame_built();\n    view_guard::flipped(); // Sunset (tools/sunset/hooks.py)\n    if !heapfeed::on() {\n"),
    ("apps/sunset/src/heap_events.rs",
     "pub fn heap_events(blake3_hex: &str, base: usize) {\n",
     "pub fn heap_events(blake3_hex: &str, base: usize) {\n    // SAFETY: the image is mapped at `base` and no title code runs yet. Sunset (tools/sunset/hooks.py)\n    unsafe { view_guard::install(blake3_hex, base) };\n"),
    # A jitter phase count FSR left unset is answered (sunset_phase.rs, from Broadside-RT): the title divided by zero.
    ("crates/sunset-gpu/src/lib.rs",
     "mod texheap;\n",
     "mod texheap;\nmod sunset_phase; // Sunset (tools/sunset/hooks.py)\n"),
    ("crates/sunset-gpu/src/dlss.rs",
     "            QUERIES[i].fetch_add(1, Relaxed);\n            return code;\n",
     "            QUERIES[i].fetch_add(1, Relaxed);\n            if !(i == 0 && crate::sunset_phase::unset(desc, code)) { return code; } // Sunset (tools/sunset/hooks.py)\n"),
    ("crates/sunset-gpu/src/dlss.rs",
     "            if render == 0 || out.is_null() {\n                return FFX_PARAMETER;\n            }\n",
     "            if out.is_null() {\n                return FFX_PARAMETER;\n            }\n            if render == 0 { unsafe { out.write(8) }; return FFX_OK; } // Sunset: never a count of 0 (tools/sunset/hooks.py)\n"),
    # Reflex natively, through vkd3d-proton's low latency device instead of NVAPI (sunset_reflex_vk.rs).
    ("crates/sunset-gpu/src/reflex.rs",
     "const _: () = assert!(size_of::<SleepMode>() == 44 && size_of::<Marker>() == 88);\n",
     "const _: () = assert!(size_of::<SleepMode>() == 44 && size_of::<Marker>() == 88);\n#[cfg(sunset_linux)]\ninclude!(\"sunset_reflex_vk.rs\"); // Sunset (tools/sunset/hooks.py)\n"),
    ("crates/sunset-gpu/src/reflex.rs",
     "    let name: Vec<u16> = \"nvapi64.dll\\0\".encode_utf16().collect();\n",
     "    #[cfg(sunset_linux)]\n    return sunset_low_latency(&host.device); // Sunset (tools/sunset/hooks.py)\n    #[allow(unreachable_code)]\n    let name: Vec<u16> = \"nvapi64.dll\\0\".encode_utf16().collect();\n"),
    ("crates/sunset-gpu/src/lib.rs",
     "mod sunset_phase; // Sunset (tools/sunset/hooks.py)\n",
     "mod sunset_phase; // Sunset (tools/sunset/hooks.py)\nmod sunset_spares; // Sunset (tools/sunset/hooks.py)\n"),
    # Console instructions replaced at their first fault (Gimzzy v4.0.4 console_insn.rs patches).
    ("crates/sunset-loader/src/lib.rs",
     "mod console_insn;\n",
     "mod console_insn;\npub use console_insn::patches_start; // Sunset (tools/sunset/hooks.py)\n"),
    ("apps/sunset/src/run.rs",
     "    sunset_loader::report_crashes();\n",
     "    sunset_loader::report_crashes();\n    sunset_loader::patches_start(image.base()); // Sunset: console instructions replaced at their first fault (tools/sunset/hooks.py)\n"),
    # Render and depth targets in the heaps that stay too (Linux): the title also reads targets it released, 10 s to
    # over 2 min later (video session 2026-12-09, larp #1181 reports); vkd3d-proton discards a placed target at its first use.
    ("crates/sunset-gpu/src/texheap.rs",
     "    if target {\n        return None;\n    }\n",
     "    if target && !cfg!(sunset_linux) {\n        return None; // Sunset: targets too on Linux (tools/sunset/hooks.py)\n    }\n"),
    # F1's "Skip intro movies" applied at the next start (sunset_skip_intro.rs).
    ("apps/sunset/src/main.rs",
     "mod sunset_weather; // Sunset (tools/sunset/hooks.py)\n",
     "mod sunset_weather; // Sunset (tools/sunset/hooks.py)\nmod sunset_skip_intro; // Sunset (tools/sunset/hooks.py)\n"),
]
bad = 0
for path, old, new in HOOKS:
    p = ROOT / path; s = p.read_text(encoding="utf-8")
    if new in s: continue
    if s.count(old) != 1:
        print(f"hooks.py: {path}: upstream text found {s.count(old)} times: look at it by hand", file=sys.stderr); bad += 1; continue
    p.write_text(s.replace(old, new), encoding="utf-8"); print(f"hooks.py: {path}")
# Every option of the menu classified (crates/sunset-hle/src/settings/sunset_choices.rs).
import re
keys = re.findall(r'key: "([a-z0-9_]+)"', (ROOT / "crates/sunset-game/src/settings.rs").read_text(encoding="utf-8"))
keys += re.findall(r'key: "([a-z0-9_]+)"', (ROOT / "crates/sunset-hle/src/settings/extra.rs").read_text(encoding="utf-8"))
choices = (ROOT / "crates/sunset-hle/src/settings/sunset_choices.rs").read_text(encoding="utf-8")
known = set(re.findall(r'"([a-z0-9_]+)"', choices[choices.index("fn sunset_hidden"):choices.index("fn sunset_unavailable")]))
for name in ("SUNSET_CHECKED", "SUNSET_UNCHECKED"):
    at = choices.index("const " + name); known |= set(re.findall(r'"([a-z0-9_]+)"', choices[at:choices.index("];", at)]))
missing = sorted(set(keys) - known)
if missing:
    print(f"hooks.py: menu options not classified in sunset_choices.rs: {missing}", file=sys.stderr); bad += 1
sys.exit(1 if bad else 0)
