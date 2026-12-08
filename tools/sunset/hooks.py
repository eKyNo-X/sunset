#!/usr/bin/env python3
"""hooks.py: Sunset's one-line hooks in upstream files. Re-run after every upstream merge (after
the rename, tools/sunset/rename.py); idempotent. Each hook is (file, upstream text, Sunset text); a hook whose upstream text
is gone is reported, to be looked at by hand. Sunset's own code lives in files upstream lacks."""
import pathlib, sys

ROOT = pathlib.Path(__file__).resolve().parents[2]
HOOKS = [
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
    # Test sweep of the untested F1 options, off unless SUNSET_SETTINGS_SWEEP is set (settings/sunset_sweep.rs).
    ("crates/sunset-hle/src/settings.rs",
     "include!(\"settings/sunset_settle.rs\"); // Sunset (tools/sunset/hooks.py)\n",
     "include!(\"settings/sunset_settle.rs\"); // Sunset (tools/sunset/hooks.py)\ninclude!(\"settings/sunset_sweep.rs\"); // Sunset (tools/sunset/hooks.py)\n"),
    ("crates/sunset-hle/src/settings.rs",
     "        s.manager = Some(manager);\n        s.live = live;\n    }\n",
     "        s.manager = Some(manager);\n        s.live = live;\n    }\n    sunset_sweep_start(); // Sunset (tools/sunset/hooks.py)\n"),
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
    ("crates/sunset-hle/src/settings/extra.rs",
     'places.push(root.join("data").join("0000ABCD").join("controls.ini"));',
     'places.push(root.join("data").join(crate::sunset_title_dir::title_folder(&root.join("data"))).join("controls.ini")); // Sunset (tools/sunset/hooks.py)'),
    ("crates/sunset-hle/src/modules/gameinput/mouse.rs",
     'candidates.push(root.join("data").join("0000ABCD").join("controls.ini"));',
     'candidates.push(root.join("data").join(crate::sunset_title_dir::title_folder(&root.join("data"))).join("controls.ini")); // Sunset (tools/sunset/hooks.py)'),
    ("apps/sunset/src/ziplogs.rs",
     '            root.join("data").join("0000ABCD").join("controls.ini"),\n',
     '            root.join("data").join(sunset_hle::sunset_title_dir::title_folder(&root.join("data"))).join("controls.ini"), // Sunset (tools/sunset/hooks.py)\n'),
    # Freed host textures held a while before their last release (sunset_late_free.rs, SUNSET_LATE_FREE).
    ("crates/sunset-gpu/src/lib.rs",
     "mod texheap;\n",
     "mod texheap;\nmod sunset_late_free; // Sunset (tools/sunset/hooks.py)\n"),
    ("crates/sunset-gpu/src/resource.rs",
     "impl Drop for HostTexture {\n    fn drop(&mut self) {\n",
     "impl Drop for HostTexture {\n    fn drop(&mut self) {\n        crate::sunset_late_free::hold(&self.texture, self.bytes); // Sunset (tools/sunset/hooks.py)\n"),
    # The title's own options: every one is taken by the title (sweeps sun-10/sun-12, 2026-12-08), so their
    # tabs no longer say "untested" (section titled by the tab; the "effect unknown" note left out).
    ("crates/sunset-hle/src/settings/look.rs",
     'tabs.push(Tab { name, sections: vec![Section { title: "look.section.untested", items }] });',
     'tabs.push(Tab { name, sections: vec![Section { title: name, items }] }); // Sunset (tools/sunset/hooks.py)'),
    ("crates/sunset-hle/src/settings/look.rs",
     '        notes.push(format!("\\t{}", t("menu.page_about.untested")));\n',
     '        // Sunset: no "effect unknown" note: the title takes every one of these (tools/sunset/hooks.py)\n'),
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
