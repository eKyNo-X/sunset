//! Sunset launcher, laid out like the Windows workspace's: the logo, the binary, one big Play
//! button, the display, picture and controls choices as buttons, and the saves as a table at the
//! bottom with their actions. Choices are written where the game reads them (settings.ini,
//! menu_style.ini, sunset-settings.txt), then `sunset play` starts.
//! Every choice stays changeable in game (F1).
#![cfg_attr(windows, windows_subsystem = "windows")]
use eframe::egui::{self, Color32, RichText};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::SystemTime;

mod i18n;
mod os;
use os::{copy_tree, desktop_azerty, open_folder, stamp, when_text};
/// The developers' test bench (left out of the public tree by tools/sunset/publish.sh).
#[cfg(feature = "bench")]
mod bench;

// Palette: Sunset's greens.
const BG: Color32 = Color32::from_rgb(0x1a, 0x1f, 0x1a);
const PANEL: Color32 = Color32::from_rgb(0x21, 0x28, 0x21);
const FIELD: Color32 = Color32::from_rgb(0x2b, 0x34, 0x2b);
const TEXT: Color32 = Color32::from_rgb(0xd4, 0xd4, 0xd4);
const SOFT: Color32 = Color32::from_rgb(0x8f, 0xa0, 0x8a);
const GREEN: Color32 = Color32::from_rgb(0x60, 0x8b, 0x4e);
const LIGHT: Color32 = Color32::from_rgb(0x7c, 0xb6, 0x68);
const RED: Color32 = Color32::from_rgb(0xf4, 0x47, 0x47);

/// The sizes the game's resolution option offers (`sunset_game` settings).
const GAME_SIZES: &[&str] = &["3840x2160", "5120x1440", "3440x1440", "2560x1440", "1920x1080", "1664x936", "1280x720"];
/// The game's language on Linux (its text and speech follow the locale it is started with): the
/// system's, or one asked for, as `LANG` / `LC_ALL` / `LANGUAGE` of the game's process.
const GAME_LANGS: &[(&str, &str, &str)] = &[
    ("system", "", ""), ("en", "English", "en_US.UTF-8"), ("fr", "Français", "fr_FR.UTF-8"), ("de", "Deutsch", "de_DE.UTF-8"),
    ("es", "Español", "es_ES.UTF-8"), ("it", "Italiano", "it_IT.UTF-8"), ("pt", "Português (Brasil)", "pt_BR.UTF-8"),
    ("pl", "Polski", "pl_PL.UTF-8"), ("ru", "Русский", "ru_RU.UTF-8"), ("ja", "日本語", "ja_JP.UTF-8"), ("ko", "한국어", "ko_KR.UTF-8"),
    ("zh", "简体中文", "zh_CN.UTF-8"), ("zh-tw", "繁體中文", "zh_TW.UTF-8"),
];

/// Gives the game's process the language chosen (none: the system's; nothing on Windows, where the
/// system's language is the game's).
fn game_lang_env(c: &mut Command, i: usize) {
    let (code, _, locale) = GAME_LANGS[i.min(GAME_LANGS.len() - 1)];
    if cfg!(not(windows)) && !locale.is_empty() {
        c.env("LANG", locale).env("LC_ALL", locale).env("LANGUAGE", code.replace('-', "_"));
    }
}

const RESOLUTIONS: &[(&str, &str)] = &[("default", "res_default"), ("2560x1440", "1440p"), ("1920x1080", "1080p"), ("3840x2160", "4K")];
const UPSCALERS: &[(&str, &str)] = &[("dlss", "DLSS"), ("fsr", "FSR"), ("off", "none")];
const MODES: &[(&str, &str)] = &[("quality", "quality"), ("balanced", "balanced"), ("performance", "performance"), ("ultra performance", "ultra_perf"), ("native", "native")];
const PRESETS: &[(&str, &str)] = &[("auto", "Auto"), ("k", "K"), ("l", "L"), ("m", "M"), ("j", "J")];
/// Frame generation (DLSS): 2x on any RTX 40; 3x to 6x where the card is an RTX 50 (F1 greys what NGX refuses).
const FRAME_GENS: &[(&str, &str)] = &[("default", "off"), ("2x", "2x")];
const FRAME_GENS_50: &[(&str, &str)] = &[("default", "off"), ("2x", "2x"), ("3x", "3x"), ("4x", "4x"), ("6x", "6x")];
const FRAME_RATES: &[(&str, &str)] = &[("unlocked", "unlocked"), ("60", "60"), ("30", "30")];
/// The picture's shape when the launcher runs on its own (players have one screen: auto follows it).
const ASPECTS: &[(&str, &str)] = &[("auto", "aspect_auto"), ("16:9", "16:9"), ("16:10", "16:10"), ("21:9", "21:9"), ("32:9", "32:9")];
const CONTROLS: &[(&str, &str)] = &[("mnk", "mnk"), ("pad", "pad"), ("auto", "Auto")];

/// The card's video memory in MB (NVIDIA's count), where `nvidia-smi` answers.
fn card_mb() -> Option<u64> {
    let o = os::command("nvidia-smi").args(["--query-gpu=memory.total", "--format=csv,noheader,nounits"]).output().ok()?;
    String::from_utf8_lossy(&o.stdout).lines().next()?.trim().parse().ok()
}

/// The frame generation counts this card can take, by its name (RTX 50: up to 6x).
fn frame_gens() -> &'static [(&'static str, &'static str)] {
    let name = os::command("nvidia-smi").args(["--query-gpu=name", "--format=csv,noheader"]).output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned()).unwrap_or_default();
    if name.contains("RTX 50") { FRAME_GENS_50 } else { FRAME_GENS }
}

// On its own: `sunset play` started directly, with a profile in ~/.local/share/sunset. Developers'
// builds can also run through their test bench (feature `bench`), where it exists.
static BENCH: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
fn bench() -> bool { BENCH.load(std::sync::atomic::Ordering::Relaxed) }
fn bench_exists() -> bool {
    #[cfg(feature = "bench")]
    return bench::exists();
    #[cfg(not(feature = "bench"))]
    false
}

/// The launcher's own settings (`key=value` lines).
fn config_path() -> PathBuf { os::config_dir().join("launcher.ini") }
fn config(key: &str) -> Option<String> { ini_get(&config_path(), key).filter(|v| !v.is_empty()) }
fn set_config(key: &str, value: &str) {
    let _ = std::fs::create_dir_all(config_path().parent().unwrap());
    let _ = flat_set(&config_path(), key, value);
}
/// The profile Sunset plays with on its own: data, settings, caches and logs.
fn own_home() -> PathBuf { config("home").map(PathBuf::from).unwrap_or_else(os::data_home) }

fn user_home() -> PathBuf {
    #[cfg(feature = "bench")]
    if bench() { return bench::user_home(); }
    own_home()
}
/// The game's folder in the profile's data (named by the title's id): the first that holds saves or
/// settings (none yet: an empty folder name under data, no saves listed).
fn title_dir() -> PathBuf {
    let data = user_home().join("data");
    std::fs::read_dir(&data).into_iter().flatten().flatten().map(|e| e.path())
        .find(|p| p.join("saves").is_dir() || p.join("settings.ini").is_file())
        .unwrap_or_else(|| data.join("title"))
}
fn user_saves() -> PathBuf { title_dir().join("saves") }
fn backups() -> PathBuf {
    #[cfg(feature = "bench")]
    if bench() { return bench::backups(); }
    own_home().join("save-copies")
}

/// The binaries to choose from: the bench's (each with its shader replacement folder), or on its own
/// the one named in the settings, those a build beside the launcher made, and `sunset` on the PATH.
fn binaries() -> Vec<String> {
    #[cfg(feature = "bench")]
    if bench() { return bench::binaries(); }
    {
        // the one remembered, while it still exists (a package moved or deleted leaves a stale path)
        let mut v: Vec<String> = config("bin").into_iter().filter(|p| Path::new(p).is_file()).collect();
        // a package's layout (tools/linux/portable-build.sh): sunset beside the launcher
        if let Some(p) = std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join(os::GAME_BIN))).filter(|p| p.is_file()) {
            v.push(p.display().to_string());
        }
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
        for profile in ["fast", "release"] {
            let p = os::dev_build(&root, profile);
            if p.is_file() { v.push(p.canonicalize().unwrap_or(p).display().to_string()); }
        }
        if let Some(p) = os::on_path() { v.push(p); }
        v.dedup();
        v
    }
}

/// The picture behind the preload window, when one sits beside the logo (`assets/splash.png`, kept out
/// of the repository); else the game's own splash screen.
fn splash_picture() -> Option<PathBuf> {
    let p = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/splash.png");
    p.is_file().then_some(p)
}

/// A binary as shown: its name, with its build profile when it is a path in a build tree.
fn short(bin: &str) -> String {
    let p = Path::new(bin);
    match (p.parent().and_then(|d| d.file_name()), p.file_name()) {
        (Some(d), Some(f)) if bin.contains(['/', '\\']) => format!("{} ({})", f.to_string_lossy(), d.to_string_lossy()),
        _ => bin.to_owned(),
    }
}

/// The binary to offer first.
fn recommended(_list: &[String]) -> usize {
    #[cfg(feature = "bench")]
    if bench() { return bench::recommended(_list); }
    0
}

/// One row of the saves table.
/// A row of the saves table. On the bench: a whole saves folder. On its own: one save of the game's
/// single saves folder (`slot`: its container's folder name), or a copy of one.
struct SaveSet { name: String, dir: PathBuf, when: SystemTime, when_s: String, files: usize, bytes: u64, mine: bool, slot: Option<String> }

fn measure(dir: &Path) -> (SystemTime, usize, u64) {
    let (mut when, mut files, mut bytes) = (SystemTime::UNIX_EPOCH, 0, 0);
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let Ok(m) = e.metadata() else { continue };
            if m.is_dir() { stack.push(e.path()); continue; }
            files += 1; bytes += m.len();
            if let Ok(t) = m.modified() { when = when.max(t); }
        }
    }
    (when, files, bytes)
}

/// The player's own saves first, then Sunset's copies and the older backups, newest first.
fn save_sets() -> Vec<SaveSet> {
    let mut v = vec![];
    let row = |name: String, dir: PathBuf, mine: bool| { let (when, files, bytes) = measure(&dir); SaveSet { name, dir, when, when_s: when_text(when), files, bytes, mine, slot: None } };
    #[cfg(feature = "bench")]
    if bench() { return bench::save_sets(); }
    let mut others = vec![];
    {
        // the game's saves in its one folder, then the copies of them, newest first
        for (container, dir) in save_slots(&user_saves()) {
            let mut r = row(slot_title(&dir).unwrap_or_else(|| container.clone()), dir, true);
            r.slot = Some(container);
            v.push(r);
        }
        v.sort_by(|a, b| b.when.cmp(&a.when));
        for e in std::fs::read_dir(backups()).into_iter().flatten().flatten().filter(|e| e.file_name() != ".bin") {
            let n = e.file_name().to_string_lossy().into_owned();
            let Some((container, stamp)) = n.split_once('@') else { continue };
            let title = slot_title(&e.path()).unwrap_or_else(|| container.to_owned());
            let mut r = row(i18n::tf("copy_x", &[&format!("{title} ({stamp})")]), e.path(), false);
            r.slot = Some(container.to_owned());
            others.push(r);
        }
        others.sort_by(|a, b| b.when.cmp(&a.when));
        v.extend(others);
        if v.is_empty() { v.push(row(i18n::t("my_game").into(), user_saves(), true)); }
    }
    v
}

/// The build shown in the header: the binary, and Sunset's branch with the upstream commit it is aligned on.
fn build_lines(bin: &str) -> Vec<String> {
    let git = |args: &[&str]| os::command("git").arg("-C").arg(concat!(env!("CARGO_MANIFEST_DIR"), "/..")).args(args).output().ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned()).unwrap_or_default();
    let upstream = git(&["log", "-1", "--format=%s", "amont/larp-sunset"]);
    let upstream = upstream.split(" (").next().unwrap_or("").to_owned();
    let mut v = vec![format!("{:<10}{}", i18n::t("hdr_binary"), short(bin))];
    // the branch, where the launcher runs from a clone (not in a package)
    let branch = git(&["rev-parse", "--abbrev-ref", "HEAD"]);
    if !branch.is_empty() {
        v.push(format!("{:<10}{branch} ({})", i18n::t("hdr_branch"), git(&["log", "-1", "--format=%h %cd", "--date=format:%d/%m %H:%M"])));
    }
    // the upstream commit the tree is aligned on, where the upstream branch is there (developers' clones)
    if !upstream.is_empty() { v.push(format!("{:<10}{upstream}", i18n::t("hdr_engine"))); }
    v.push(format!("{:<10}{}", i18n::t("hdr_base"), if cfg!(windows) { "Sunset" } else { i18n::t("hdr_base_value") }));
    v
}

// "ANSI Shadow" lettering, drawn cell by cell ([`draw_art`]): the blocks solid, the box-drawing
// strokes as the shadow, so no glyph depends on the font.
const ASCII: &str = "\
███████╗██╗   ██╗███╗   ██╗███████╗███████╗████████╗
██╔════╝██║   ██║████╗  ██║██╔════╝██╔════╝╚══██╔══╝
███████╗██║   ██║██╔██╗ ██║███████╗█████╗     ██║
╚════██║██║   ██║██║╚██╗██║╚════██║██╔══╝     ██║
███████║╚██████╔╝██║ ╚████║███████║███████╗   ██║
╚══════╝ ╚═════╝ ╚═╝  ╚═══╝╚══════╝╚══════╝   ╚═╝";

/// The size [`draw_art`] takes for `art` at `cell` (width, height of one character).
fn art_size(art: &str, cell: egui::Vec2) -> egui::Vec2 {
    let cols = art.lines().map(|l| l.chars().count()).max().unwrap_or(0);
    egui::vec2(cols as f32 * cell.x, art.lines().count() as f32 * cell.y)
}

/// Draws block lettering: a full block fills its cell; a box-drawing stroke is drawn as thin
/// lines from the cell's middle to the sides it names, in the shadow colour.
fn draw_art(ui: &mut egui::Ui, art: &str, cell: egui::Vec2, solid: Color32, shadow: Color32) {
    let (rect, _) = ui.allocate_exact_size(art_size(art, cell), egui::Sense::hover());
    let p = ui.painter();
    let t = (cell.x * 0.28).max(1.5);
    for (row, line) in art.lines().enumerate() {
        for (col, c) in line.chars().enumerate() {
            let min = rect.min + egui::vec2(col as f32 * cell.x, row as f32 * cell.y);
            let r = egui::Rect::from_min_size(min, cell);
            let m = r.center();
            // (left, right, up, down) strokes of each box-drawing character
            let sides = match c {
                '█' => { p.rect_filled(r, 0.0, solid); continue; }
                '═' => (true, true, false, false),
                '║' => (false, false, true, true),
                '╗' => (true, false, false, true),
                '╝' => (true, false, true, false),
                '╚' => (false, true, true, false),
                '╔' => (false, true, false, true),
                _ => continue,
            };
            let (l, rt, u, d) = sides;
            if l { p.rect_filled(egui::Rect::from_min_max(egui::pos2(r.left(), m.y - t / 2.0), egui::pos2(m.x + t / 2.0, m.y + t / 2.0)), 0.0, shadow); }
            if rt { p.rect_filled(egui::Rect::from_min_max(egui::pos2(m.x - t / 2.0, m.y - t / 2.0), egui::pos2(r.right(), m.y + t / 2.0)), 0.0, shadow); }
            if u { p.rect_filled(egui::Rect::from_min_max(egui::pos2(m.x - t / 2.0, r.top()), egui::pos2(m.x + t / 2.0, m.y + t / 2.0)), 0.0, shadow); }
            if d { p.rect_filled(egui::Rect::from_min_max(egui::pos2(m.x - t / 2.0, m.y - t / 2.0), egui::pos2(m.x + t / 2.0, r.bottom())), 0.0, shadow); }
        }
    }
}

/// The game's saves in a saves folder: its containers named SARC… (one per save), by folder name.
fn save_slots(saves: &Path) -> Vec<(String, PathBuf)> {
    let mut out = vec![];
    let mut stack = vec![saves.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            if !e.path().is_dir() { continue; }
            let n = e.file_name().to_string_lossy().into_owned();
            if n.starts_with("SARC") { out.push((n, e.path())); } else if stack.len() < 64 { stack.push(e.path()); }
        }
    }
    out
}

/// A save's title as the game wrote it in its header (the newest version's file `1`), e.g. "(Auto) Prologue".
fn slot_title(container: &Path) -> Option<String> {
    let newest = std::fs::read_dir(container).ok()?.flatten().map(|e| e.path()).filter(|p| p.is_dir()).max()?;
    let bytes = std::fs::read(newest.join("1")).ok()?;
    // the title is UTF-16 (little-endian), at an even or odd offset: the longest run of readable
    // Latin characters at either
    let mut best = String::new();
    for start in 0..2 {
        let units: Vec<u16> = bytes[start..].chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let mut cur = String::new();
        for u in units.into_iter().chain([0]) {
            match char::from_u32(u as u32).filter(|c| u >= 0x20 && u < 0x250 && (c.is_alphanumeric() || " ()-_.,:'!?&".contains(*c))) {
                Some(c) => cur.push(c),
                None => {
                    if cur.trim().len() > best.trim().len() { best = cur.clone(); }
                    cur.clear();
                }
            }
        }
    }
    let best = best.trim().to_owned();
    (best.len() >= 4).then_some(best)
}





/// Sets `key = value` in `[section]` of an ini file, keeping every other line.
fn ini_set(path: &Path, section: &str, key: &str, value: &str) -> std::io::Result<()> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let (mut out, mut cur, mut done) = (vec![], String::new(), false);
    let header = format!("[{section}]");
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            if cur == header && !done { out.push(format!("{key} = {value}")); done = true; }
            cur = t.to_owned();
        } else if cur == header && t.split('=').next().map(str::trim) == Some(key) {
            if !done { out.push(format!("{key} = {value}")); done = true; }
            continue;
        }
        out.push(line.to_owned());
    }
    if !done {
        if cur != header { out.push(header); }
        out.push(format!("{key} = {value}"));
    }
    std::fs::write(path, out.join("\n") + "\n")
}

/// Sets `key=value` in a flat file, keeping comments and other lines.
fn flat_set(path: &Path, key: &str, value: &str) -> std::io::Result<()> {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut out: Vec<String> = text.lines().filter(|l| l.split('=').next().map(str::trim) != Some(key)).map(str::to_owned).collect();
    out.push(format!("{key}={value}"));
    std::fs::write(path, out.join("\n") + "\n")
}

fn ini_get(path: &Path, key: &str) -> Option<String> {
    std::fs::read_to_string(path).ok()?.lines().find_map(|l| {
        let (k, v) = l.split_once('=')?;
        (k.trim() == key).then(|| v.trim().to_owned())
    })
}


fn pick(list: &[(&str, &str)], v: Option<String>, def: usize) -> usize {
    v.and_then(|v| list.iter().position(|x| x.0 == v)).unwrap_or(def)
}


/// The native libraries' folder offered first (vkd3d-proton, SDL3, the Vulkan loader, DXC).
fn default_libs() -> String {
    #[cfg(feature = "bench")]
    return bench::libs();
    // a package's layout (tools/linux/portable-build.sh): lib/ beside the launcher
    #[cfg(not(feature = "bench"))]
    std::env::current_exe().ok().and_then(|e| Some(e.parent()?.join("lib"))).filter(|d| d.is_dir())
        .map(|d| d.display().to_string()).unwrap_or_default()
}

struct App {
    binaries: Vec<String>, binary: usize,
    fit_h: f32, aspect_own: usize, resolution: usize,
    #[cfg(feature = "bench")]
    second_screen: bool,
    #[cfg(feature = "bench")]
    main_169: bool,
    upscaler: usize, mode: usize, preset: usize, frame_rate: usize, frame_gen: usize, frame_gens: &'static [(&'static str, &'static str)], rt: bool, low_mem: bool, game_lang: usize, controls: usize, kb_drive: bool, azerty: bool,
    saves: Vec<SaveSet>, save: usize,
    status: String, logo: Option<egui::TextureHandle>,
    /// The size in pixels of the screen the launcher is on ("default" resolution: the game's on that one).
    screen: Option<(u32, u32)>,
    build: (String, Vec<String>),
    /// On its own: the game's executable and the folder of the native libraries.
    game: String, libs: String,
    /// Whether the bench exists here (looked at once).
    has_bench: bool,
}

impl App {
    fn new(cc: &eframe::CreationContext) -> Self {
        let mut style = (*cc.egui_ctx.style()).clone();
        style.visuals = egui::Visuals::dark();
        style.visuals.panel_fill = BG;
        style.visuals.window_fill = PANEL;
        style.visuals.extreme_bg_color = FIELD;
        style.visuals.override_text_color = Some(TEXT);
        style.visuals.selection.bg_fill = GREEN;
        style.visuals.selection.stroke = (1.0, LIGHT).into();
        for w in [&mut style.visuals.widgets.inactive, &mut style.visuals.widgets.noninteractive] {
            w.bg_fill = FIELD; w.weak_bg_fill = FIELD;
        }
        style.visuals.widgets.hovered.weak_bg_fill = GREEN;
        style.visuals.widgets.active.weak_bg_fill = LIGHT;
        style.spacing.item_spacing = egui::vec2(8.0, 4.0);
        style.spacing.button_padding = egui::vec2(10.0, 5.0);
        // every control of a row one height, so that buttons and combo boxes line up
        style.spacing.interact_size.y = 28.0;
        style.text_styles.insert(egui::TextStyle::Body, egui::FontId::proportional(15.0));
        style.text_styles.insert(egui::TextStyle::Button, egui::FontId::proportional(15.0));
        cc.egui_ctx.set_style(style);
        // A font for Chinese (the system's Noto Sans CJK, where fontconfig finds it), after the default ones.
        if let Some(path) = os::cjk_font() {
            if let Ok(bytes) = std::fs::read(&path) {
                let mut fonts = egui::FontDefinitions::default();
                fonts.font_data.insert("cjk".into(), std::sync::Arc::new(egui::FontData::from_owned(bytes)));
                for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
                    fonts.families.entry(family).or_default().push("cjk".into());
                }
                cc.egui_ctx.set_fonts(fonts);
            }
        }
        i18n::set(i18n::index_of(&config("lang").unwrap_or_else(|| "en".into())));
        let logo = std::env::current_exe().ok().and_then(|e| {
            let places = [e.parent()?.join("logo.png"), PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("assets/logo.png")];
            let p = places.into_iter().find(|p| p.is_file())?;
            let img = image::open(p).ok()?.to_rgba8();
            let size = [img.width() as usize, img.height() as usize];
            let c = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
            Some(cc.egui_ctx.load_texture("logo", c, Default::default()))
        });
        BENCH.store(bench_exists() && config("mode").as_deref() != Some("own"), std::sync::atomic::Ordering::Relaxed);
        let ini = title_dir().join("settings.ini");
        let menu = title_dir().join("menu_style.ini");
        let flat = user_home().join("local/sunset/sunset-settings.txt");
        let list = binaries();
        Self {
            binary: recommended(&list), binaries: list,
            fit_h: 0.0,
            #[cfg(feature = "bench")]
            second_screen: false,
            #[cfg(feature = "bench")]
            main_169: false,
            aspect_own: config("aspect").and_then(|a| ASPECTS.iter().position(|(v, _)| *v == a)).unwrap_or(0),
            resolution: pick(RESOLUTIONS, ini_get(&ini, "resolution"), 0),
            upscaler: pick(UPSCALERS, ini_get(&ini, "upscaler"), 0),
            mode: pick(MODES, ini_get(&ini, "upscaler_mode"), 0),
            preset: pick(PRESETS, ini_get(&ini, "dlss_preset"), 0),
            frame_rate: pick(FRAME_RATES, ini_get(&ini, "frame_rate"), 0),
            frame_gen: pick(frame_gens(), ini_get(&ini, "frame_generation"), 0),
            frame_gens: frame_gens(),
            rt: ini_get(&flat, "SUNSET_RT").map_or(true, |v| v != "off"),
            // the Series S profile (less video memory): what was chosen, else on for cards of 8 GB or less
            game_lang: config("game_lang").and_then(|v| GAME_LANGS.iter().position(|l| l.0 == v)).unwrap_or(0),
            low_mem: ini_get(&flat, "SUNSET_CONSOLE").map_or_else(|| card_mb().is_some_and(|mb| mb <= 8192), |v| v == "series-s"),
            controls: pick(CONTROLS, ini_get(&menu, "controls"), 0),
            kb_drive: true,
            azerty: desktop_azerty(),
            saves: save_sets(), save: 0,
            status: String::new(), logo, screen: None, build: Default::default(),
            game: config("game").unwrap_or_default(),
            libs: config("libs").filter(|d| Path::new(d).is_dir()).unwrap_or_else(default_libs),
            has_bench: bench_exists(),
        }
    }

    /// The picture's shape.
    fn aspect(&self) -> &'static str {
        #[cfg(feature = "bench")]
        if bench() { return self.bench_aspect(); }
        ASPECTS[self.aspect_own].0
    }

    /// Writes the choices where the game reads them, in the player's own profile only.
    fn write(&self) -> std::io::Result<()> {
        if !self.saves[self.save].mine { return Ok(()); }
        let ini = title_dir().join("settings.ini");
        if !bench() && !ini.is_file() { return Ok(()); } // before the first start: the game makes it
        ini_set(&ini, "picture", "resolution", RESOLUTIONS[self.resolution].0)?;
        ini_set(&ini, "picture", "upscaler", UPSCALERS[self.upscaler].0)?;
        ini_set(&ini, "picture", "upscaler_mode", MODES[self.mode].0)?;
        ini_set(&ini, "picture", "dlss_preset", PRESETS[self.preset].0)?;
        ini_set(&ini, "picture", "frame_rate", FRAME_RATES[self.frame_rate].0)?;
        ini_set(&ini, "picture", "frame_generation", self.frame_gens[self.frame_gen].0)?;
        flat_set(&title_dir().join("menu_style.ini"), "controls", CONTROLS[self.controls].0)?;
        let rt = if self.rt { "hardware" } else { "off" };
        let sunset = user_home().join("local/sunset/sunset-settings.txt");
        std::fs::create_dir_all(sunset.parent().unwrap())?;
        flat_set(&sunset, "SUNSET_ASPECT", self.aspect())?;
        flat_set(&sunset, "SUNSET_RT", rt)?;
        flat_set(&sunset, "SUNSET_CONSOLE", if self.low_mem { "series-s" } else { "series-x" })?;
        #[cfg(feature = "bench")]
        if bench() { bench::write_older(self.aspect(), rt)?; }
        Ok(())
    }

    /// On its own: `sunset play <game>` with the profile, the native libraries and the choices.
    fn play_own(&mut self, bin: &str) {
        if !Path::new(&self.game).is_file() { self.status = i18n::t("choose_game").into(); return; }
        set_config("game", &self.game);
        set_config("libs", &self.libs);
        set_config("bin", bin);
        if let Err(e) = self.write() { self.status = i18n::tf("settings_failed", &[&e.to_string()]); return; }
        let home = own_home();
        for d in ["data", "local", "cache", "tmp", "vkd3d-cache", "nvidia-cache", "logs"] { let _ = std::fs::create_dir_all(home.join(d)); }
        let mut c = Command::new(bin);
        game_lang_env(&mut c, self.game_lang);
        if let Some(splash) = splash_picture() { c.env("SUNSET_PRELOAD_SPLASH", splash); }
        c.arg("play").arg(&self.game);
        // "Default" resolution: the screen the launcher is on, where the game's size is one the game offers.
        if let (true, Some((w, h))) = (RESOLUTIONS[self.resolution].0 == "default", self.screen) {
            let size = format!("{w}x{h}");
            if GAME_SIZES.contains(&size.as_str()) { c.arg("--res").arg(size); }
        }
        c
            .args(["--set", "SUNSET_UPDATE_CHECK=0", "--set", "SUNSET_PRELOAD=1"])
            .arg("--set").arg(format!("SUNSET_ASPECT={}", self.aspect()))
            .arg("--set").arg(format!("SUNSET_KEYBOARD_DRIVING={}", u8::from(self.kb_drive)))
            .arg("--set").arg(format!("SUNSET_KEYBOARD_LAYOUT={}", if self.azerty { "azerty" } else { "qwerty" }))
            .env("SUNSET_DATA_DIR", home.join("data")).env("SUNSET_CACHE_DIR", home.join("cache"))
            .env("LOCALAPPDATA", home.join("local")).env("TMPDIR", home.join("tmp"))
            .env("VKD3D_SHADER_CACHE_PATH", home.join("vkd3d-cache")).env("__GL_SHADER_DISK_CACHE_PATH", home.join("nvidia-cache"))
            .env("VKD3D_CONFIG", "no_descriptor_heap,fault").env("VKD3D_DISABLE_EXTENSIONS", "VK_NV_raw_access_chains")
            .env("SUNSET_LIB", &self.libs).env("SDL_APP_ID", "sunset");
        if cfg!(not(windows)) {
            let lib_path = format!("{}{}", self.libs, std::env::var("LD_LIBRARY_PATH").map(|v| format!(":{v}")).unwrap_or_default());
            c.env("LD_LIBRARY_PATH", lib_path);
        }
        if !self.saves[self.save].mine {
            self.status = i18n::t("restore_first").into();
            return;
        }
        let stamp = stamp();
        let log = home.join("logs").join(format!("sunset-{stamp}.log"));
        if let Ok(f) = std::fs::File::create(&log) {
            if let Ok(g) = f.try_clone() { c.stdout(f).stderr(g); }
        }
        self.status = match c.spawn() {
            Ok(_) => i18n::tf("started", &[&log.display().to_string()]),
            Err(e) => i18n::tf("start_failed", &[&e.to_string()]),
        };
    }

    fn play(&mut self) {
        let Some(bin) = self.binaries.get(self.binary).cloned() else { self.status = i18n::t("no_binary").into(); return };
        #[cfg(feature = "bench")]
        if bench() { return self.play_bench(&bin); }
        self.play_own(&bin)
    }

    fn backup(&mut self) {
        #[cfg(feature = "bench")]
        if bench() { return self.backup_bench(); }
        {
            let set = &self.saves[self.save];
            let (Some(slot), true) = (set.slot.clone(), set.mine) else { self.status = i18n::t("choose_save").into(); return };
            let stamp = stamp();
            let r = std::fs::create_dir_all(backups()).and_then(|_| copy_tree(&set.dir, &backups().join(format!("{slot}@{stamp}"))));
            self.status = match r { Ok(_) => i18n::tf("copied", &[&stamp]), Err(e) => i18n::tf("copy_failed", &[&e.to_string()]) };
            self.saves = save_sets();
        }
    }

    /// Moves the selected copy to the bin beside the copies (`.bin`), never erasing it. The player's
    /// own saves, the profile backups and the reference cannot be deleted from here.
    fn delete(&mut self) {
        let set = &self.saves[self.save];
        if set.mine || !set.dir.starts_with(backups()) { self.status = i18n::t("cannot_delete").into(); return; }
        let bin = backups().join(".bin");
        let to = bin.join(set.dir.file_name().unwrap_or_default());
        let r = std::fs::create_dir_all(&bin).and_then(|_| std::fs::rename(&set.dir, &to));
        self.status = match r {
            Ok(_) => i18n::tf("deleted", &[&set.name, &bin.display().to_string()]),
            Err(e) => i18n::tf("copy_failed", &[&e.to_string()]),
        };
        self.saves = save_sets();
        self.save = 0;
    }

    fn restore(&mut self) {
        #[cfg(feature = "bench")]
        if bench() { return self.restore_bench(); }
        let set = &self.saves[self.save];
        {
            let Some(slot) = set.slot.clone().filter(|_| !set.mine) else { self.status = i18n::t("choose_copy").into(); return };
            // the save in place goes beside the copies first, never deleted
            let live = save_slots(&user_saves()).into_iter().find(|(n, _)| *n == slot).map(|(_, d)| d);
            let target = live.clone().unwrap_or_else(|| user_saves().join(&slot));
            let keep = backups().join(format!("{slot}@before-restore-{}", stamp()));
            let r = (|| -> std::io::Result<()> {
                if let Some(d) = &live { std::fs::rename(d, &keep)?; }
                copy_tree(&set.dir, &target)
            })();
            self.status = match r {
                Ok(_) => i18n::tf("restored", &[&set.name, &keep.display().to_string()]),
                Err(e) => i18n::tf("restore_failed", &[&e.to_string()]),
            };
            self.saves = save_sets();
        }
    }
}

/// A row of buttons, one per choice, the chosen one lit.
fn choice(ui: &mut egui::Ui, label: &str, list: &[(&str, &str)], i: &mut usize) {
    ui.label(RichText::new(label).color(SOFT));
    ui.horizontal(|ui| {
        for (n, (_, name)) in list.iter().enumerate() {
            let on = *i == n;
            let shown = { let s = i18n::t(name); if s.is_empty() { *name } else { s } };
            let b = egui::Button::new(RichText::new(shown).color(if on { BG } else { TEXT }))
                .fill(if on { LIGHT } else { FIELD }).stroke((1.0, if on { LIGHT } else { GREEN }));
            if ui.add(b).clicked() { *i = n; }
        }
    });
    ui.end_row();
}

fn group(ui: &mut egui::Ui, title: &str, f: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::new().fill(PANEL).stroke((1.0, GREEN)).corner_radius(6.0).inner_margin(8.0).show(ui, |ui| {
        ui.set_width(ui.available_width());
        ui.label(RichText::new(title).strong().color(LIGHT));
        egui::Grid::new(title).num_columns(2).spacing([14.0, 5.0]).show(ui, f);
    });
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        if let Some(m) = ctx.input(|i| i.viewport().monitor_size) {
            let px = ctx.pixels_per_point();
            self.screen = Some(((m.x * px).round() as u32, (m.y * px).round() as u32));
        }
        // The saves, always in front at the bottom.
        let content = egui::CentralPanel::default().show(ctx, |ui| egui::ScrollArea::vertical().id_salt("page").auto_shrink(false).show(ui, |ui| {
            ui.horizontal(|ui| {
                if let Some(t) = &self.logo { ui.add(egui::Image::new(t).max_height(165.0).max_width(330.0)); }
                // at the right of the window; the build lines start on the lettering's left edge
                let cell = egui::vec2(7.0, 12.0);
                let width = art_size(ASCII, cell).x;
                ui.add_space((ui.available_width() - width - 4.0).max(0.0));
                ui.vertical(|ui| {
                    ui.add_space(6.0);
                    draw_art(ui, ASCII, cell, LIGHT, GREEN);
                    ui.add_space(4.0);
                    let bin = self.binaries.get(self.binary).cloned().unwrap_or_default();
                    if self.build.0 != bin { self.build = (bin.clone(), build_lines(&bin)); }
                    for l in &self.build.1 { ui.label(RichText::new(l).monospace().size(11.0).color(SOFT)); }
                });
            });
            // one row, its controls centred on one line (the combo boxes and buttons differ in height)
            ui.allocate_ui_with_layout(egui::vec2(ui.available_width(), 30.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                ui.label(RichText::new(i18n::t("binary")).color(SOFT));
                let names: Vec<&str> = self.binaries.iter().map(String::as_str).collect();
                if names.is_empty() { ui.colored_label(RED, i18n::t("no_binary_listed")); }
                else {
                    egui::ComboBox::from_id_salt("bin").selected_text(short(names[self.binary])).width(240.0).show_ui(ui, |ui| {
                        for (n, v) in names.iter().enumerate() { ui.selectable_value(&mut self.binary, n, *v).on_hover_text(*v); }
                    });
                }
                if ui.button(i18n::t("refresh")).clicked() { self.binaries = binaries(); self.saves = save_sets(); }
                if ui.button(i18n::t("logs")).clicked() {
                    #[cfg(feature = "bench")]
                    let logs = if bench() { bench::runs() } else { own_home().join("logs") };
                    #[cfg(not(feature = "bench"))]
                    let logs = own_home().join("logs");
                    open_folder(&logs);
                }
                let mut lang = i18n::current();
                egui::ComboBox::from_id_salt("lang").selected_text(i18n::LANGS[lang].1).width(150.0).show_ui(ui, |ui| {
                    for (n, (_, name)) in i18n::LANGS.iter().enumerate() { ui.selectable_value(&mut lang, n, *name); }
                });
                if lang != i18n::current() {
                    i18n::set(lang);
                    set_config("lang", i18n::LANGS[lang].0);
                    self.build = Default::default();
                    self.saves = save_sets();
                }
                if self.has_bench {
                    let mut on = bench();
                    if ui.checkbox(&mut on, i18n::t("bench")).changed() {
                        BENCH.store(on, std::sync::atomic::Ordering::Relaxed);
                        set_config("mode", if on { "bench" } else { "own" });
                        self.binaries = binaries(); self.binary = recommended(&self.binaries); self.saves = save_sets(); self.save = 0;
                    }
                }
            });
            if !bench() {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(i18n::t("game")).color(SOFT));
                    ui.add(egui::TextEdit::singleline(&mut self.game).hint_text(i18n::t("game_hint")).desired_width(560.0));
                });
                // the native libraries' folder: Linux only (Windows has them beside the game or in the system)
                if cfg!(not(windows)) { ui.horizontal(|ui| {
                    ui.label(RichText::new(i18n::t("libs")).color(SOFT));
                    ui.add(egui::TextEdit::singleline(&mut self.libs).hint_text(i18n::t("libs_hint")).desired_width(500.0));
                }); }
            }
            let (r, _) = ui.allocate_exact_size(egui::vec2(ui.available_width(), 2.0), egui::Sense::hover());
            ui.painter().rect_filled(r, 0.0, GREEN);
            let play = egui::Button::new(RichText::new(i18n::t("play")).size(24.0).strong().color(BG)).fill(LIGHT)
                .min_size(egui::vec2(ui.available_width(), 46.0));
            if ui.vertical_centered_justified(|ui| ui.add(play)).inner.clicked() { self.play(); }
            if !self.status.is_empty() { ui.label(RichText::new(&self.status).color(SOFT)); }
            ui.add_space(4.0);
            group(ui, i18n::t("display"), |ui| {
                #[cfg(feature = "bench")]
                let screen = bench() && { self.bench_screen(ui); true };
                #[cfg(not(feature = "bench"))]
                let screen = false;
                if !screen {
                    let was = self.aspect_own;
                    choice(ui, i18n::t("aspect"), ASPECTS, &mut self.aspect_own);
                    if was != self.aspect_own { set_config("aspect", ASPECTS[self.aspect_own].0); }
                }
                choice(ui, i18n::t("resolution"), RESOLUTIONS, &mut self.resolution);
                if cfg!(not(windows)) {
                    ui.label(RichText::new(i18n::t("game_lang")).color(SOFT));
                    let was = self.game_lang;
                    let name = |i: usize| if i == 0 { i18n::t("game_lang_system").to_owned() } else { GAME_LANGS[i].1.to_owned() };
                    egui::ComboBox::from_id_salt("game_lang").selected_text(name(self.game_lang)).width(200.0).show_ui(ui, |ui| {
                        for i in 0..GAME_LANGS.len() { ui.selectable_value(&mut self.game_lang, i, name(i)); }
                    });
                    if was != self.game_lang { set_config("game_lang", GAME_LANGS[self.game_lang].0); }
                    ui.end_row();
                }
            });
            group(ui, i18n::t("picture"), |ui| {
                choice(ui, i18n::t("upscaler"), UPSCALERS, &mut self.upscaler);
                choice(ui, i18n::t("mode"), MODES, &mut self.mode);
                choice(ui, i18n::t("dlss_model"), PRESETS, &mut self.preset);
                choice(ui, i18n::t("frame_rate"), FRAME_RATES, &mut self.frame_rate);
                choice(ui, i18n::t("frame_gen"), self.frame_gens, &mut self.frame_gen);
                ui.label(RichText::new(i18n::t("rt")).color(SOFT));
                ui.checkbox(&mut self.rt, i18n::t("hardware"));
                ui.end_row();
                ui.label(RichText::new(i18n::t("vram")).color(SOFT));
                ui.checkbox(&mut self.low_mem, i18n::t("vram_low"));
                ui.end_row();
            });
            group(ui, i18n::t("controls"), |ui| {
                choice(ui, i18n::t("controls_game"), CONTROLS, &mut self.controls);
                ui.label(RichText::new(i18n::t("vehicles")).color(SOFT));
                ui.checkbox(&mut self.kb_drive, i18n::t("kb_drive"));
                ui.end_row();
                ui.label(RichText::new(i18n::t("keyboard")).color(SOFT));
                ui.horizontal(|ui| {
                    ui.radio_value(&mut self.azerty, true, "AZERTY (ZQSD)");
                    ui.radio_value(&mut self.azerty, false, "QWERTY (WASD)");
                });
                ui.end_row();
            });
            ui.label(RichText::new(i18n::t("f1_note")).small().color(GREEN));
            // The saves, with the rest: only their list scrolls.
            egui::Frame::new().fill(PANEL).stroke((1.0, GREEN)).corner_radius(6.0).inner_margin(8.0).show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.label(RichText::new(i18n::t("saves")).strong().color(LIGHT));
                egui::ScrollArea::vertical().max_height(92.0).id_salt("saves").show(ui, |ui| {
                    egui::Grid::new("saves").num_columns(4).striped(true).spacing([14.0, 4.0]).min_col_width(60.0).max_col_width(360.0).show(ui, |ui| {
                        for h in [i18n::t(if bench() { "save_set" } else { "save_col" }), i18n::t("last_write"), i18n::t("files"), i18n::t("size")] { ui.label(RichText::new(h).color(SOFT)); }
                        ui.end_row();
                        for (n, s) in self.saves.iter().enumerate() {
                            if ui.selectable_label(self.save == n, &s.name).clicked() { self.save = n; }
                            ui.label(&s.when_s);
                            ui.label(s.files.to_string());
                            ui.label(format!("{:.1} {}", s.bytes as f64 / 1e6, i18n::t("mb")));
                            ui.end_row();
                        }
                    });
                });
                ui.horizontal(|ui| {
                    if ui.button(i18n::t(if bench() { "copy_mine" } else { "copy_save" })).clicked() { self.backup(); }
                    if ui.button(i18n::t("restore")).clicked() { self.restore(); }
                    if ui.button(i18n::t("delete")).clicked() { self.delete(); }
                    if ui.button(i18n::t("open_folder")).clicked() { open_folder(&self.saves[self.save].dir); }
                });
                let set = &self.saves[self.save];
                let note = if !bench() { i18n::t("own_saves_note") } else if set.mine { i18n::t("mine_note") }
                    else { i18n::t("copy_note") };
                ui.label(RichText::new(note).small().color(SOFT));
                    });
            ui.add_space(6.0);
        }).content_size.y).inner;
        // The window fits the page (groups opened or closed included): no page scroll bar while the screen has room.
        let want = (content + 16.0).clamp(400.0, 1040.0).round();
        if (want - self.fit_h).abs() > 1.0 {
            self.fit_h = want;
            if std::env::var_os("SUNSET_LAUNCHER_DEBUG").is_some() { eprintln!("fit {want}"); }
            // not resizable: its bounds move with it (the compositor keeps a fixed-size window floating)
            let size = egui::vec2(760.0, want);
            ctx.send_viewport_cmd(egui::ViewportCommand::MinInnerSize(size));
            ctx.send_viewport_cmd(egui::ViewportCommand::MaxInnerSize(size));
            ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(size));
        }
    }
}

fn main() -> eframe::Result {
    if std::env::args().any(|a| a == "--self-test") {
        println!("binaries: {:?}", binaries());
        for s in save_sets() { println!("save: {} | {} | {} files | {} bytes", s.name, when_text(s.when), s.files, s.bytes); }
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_title("Sunset").with_app_id("sunset-launcher")
            .with_inner_size([760.0, 960.0]).with_resizable(false),
        // No wait on the compositor's frame callbacks: hidden behind the game's window, a vsynced
        // swap blocks the event loop and the desktop reports the launcher as not responding.
        vsync: false,
        ..Default::default()
    };
    eframe::run_native("Sunset", options, Box::new(|cc| Ok(Box::new(App::new(cc)))))
}
