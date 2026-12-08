//! The player's own options and the F1 menu's actions that are not the
//! title's settings (`super::menu` shows them):
//!
//! Options, kept in the settings file's `[player]` section and changed at
//! once:
//! - English keyboard (`english_keyboard`, `SUNSET_IME_ENGLISH`): the game
//!   window gets an English keyboard layout and no input method, so another
//!   language's input method does not take the keys;
//! - Map key speed (`map_key_speed`, `SUNSET_KEY_STICK_MENU`): how far the
//!   keyboard's stand-in pad pushes the sticks while the title is paused, on
//!   a start screen or in a menu, so WASD moves a map's or menu's selection
//!   slower (`crate::modules::gameinput`); in play the keys stay full;
//! - Mouse capture (`mouse_capture`, `SUNSET_MOUSE_CAPTURE`): with a pad, the
//!   mouse pointer is held in the game window and hidden while the title
//!   plays (`crate::modules::gameinput::mnk`); mouse and keyboard always
//!   holds it.
//!
//! Clear shader cache asks the next start to delete the translated shaders
//! and the pipelines before they are opened ([`at_start`]). A restart ends
//! the title as closing its window does
//! (`crate::modules::lifecycle::end_title`: suspended first, with its
//! second to save), then starts it again ([`restart`]).
//!
//! Ported from Sunset's sunset-gpu/src/host/menu.rs (the player rows; its
//! rendering switches are not ported), sunset-gpu/src/lib.rs
//! (`key_stick_menu`), sunset-hle/src/modules/lifecycle.rs
//! (`english_input`) and sunset-hle/src/mousehook.rs (the pause flags).

use std::ffi::c_void;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};

use super::{State, file, save};

/// The settings file's section of the player's options.
const SECTION: &str = "player";

/// One of the player's options: its key in the file, its name and
/// description, the variable that wins over the file, its values as the
/// file writes them, and the one `default` stands for.
pub(super) struct Value {
    pub(super) key: &'static str,
    pub(super) label: &'static str,
    pub(super) about: &'static str,
    pub(super) env: &'static str,
    pub(super) choices: &'static [&'static str],
    pub(super) default: usize,
    pub(super) effect: &'static str,
}

pub(super) const IME: usize = 0;
pub(super) const KEY_SPEED: usize = 1;
pub(super) const MOUSE_CAPTURE: usize = 2;

pub(super) const VALUES: [Value; 3] = [
    Value {
        key: "english_keyboard",
        label: "English keyboard",
        about: "On: the game window uses an English keyboard layout and no input method (IME), so another \
                language's input method does not take the keys. Off leaves the window as Windows has it.",
        env: "SUNSET_IME_ENGLISH",
        choices: &["off", "on"],
        default: 0,
        effect: "Takes effect at once, in the game window.",
    },
    Value {
        key: "map_key_speed",
        label: "Map key speed",
        about: "How far the keys push the stand-in pad's sticks while the title is paused, on its map or in a \
                menu, so WASD moves the selection slower. 1 is full speed; in play the keys are not changed.",
        env: "SUNSET_KEY_STICK_MENU",
        choices: &["0.25", "0.4", "0.5", "0.75", "1"],
        default: 2,
        effect: "Takes effect at once.",
    },
    Value {
        key: "mouse_capture",
        label: "Mouse capture",
        about: "On: while you play with a pad, the mouse pointer stays in the game window and is hidden (let go in                 the title's menus, on its map, with F1 and in the background). Mouse and keyboard always holds it.",
        env: "SUNSET_MOUSE_CAPTURE",
        choices: &["off", "on"],
        default: 0,
        effect: "Takes effect at once.",
    },
];

/// A choice's number: off 0 and on 1, else the number it is.
fn number(v: &Value, i: usize) -> f32 {
    match v.choices[i] {
        "off" => 0.0,
        "on" => 1.0,
        t => t.parse().unwrap_or(1.0),
    }
}

/// The choice of `v` a file's value names: `Some(None)` for `default`.
fn parse(v: &Value, text: &str) -> Option<Option<usize>> {
    if text.eq_ignore_ascii_case("default") {
        return Some(None);
    }
    if let Some(i) = v.choices.iter().position(|c| c.eq_ignore_ascii_case(text)) {
        return Some(Some(i));
    }
    let n = text.parse::<f32>().ok()?;
    (0..v.choices.len()).find(|&i| (number(v, i) - n).abs() < 1e-4).map(Some)
}

/// The environment's value of `v`, if its variable is set to one it takes:
/// its text and number.
fn env(v: &Value) -> Option<(String, f32)> {
    let text = std::env::var(v.env).ok()?;
    let t = text.trim();
    let n = match t.to_ascii_lowercase().as_str() {
        "on" | "1" if v.choices[0] == "off" => Some(1.0),
        "off" | "0" if v.choices[0] == "off" => Some(0.0),
        _ if v.choices[0] == "off" => None,
        _ => t.parse::<f32>().ok().filter(|f| f.is_finite()).map(|f| f.clamp(0.1, 1.0)),
    };
    match n {
        Some(n) => Some((t.to_owned(), n)),
        None => {
            tracing::warn!("settings: {}={text} is not a value this option takes, not used", v.env);
            None
        }
    }
}

/// The player's options, in the settings' state.
#[derive(Default)]
pub(super) struct Player {
    /// Per option: the file's choice (`None`: default).
    pub(super) picks: [Option<usize>; VALUES.len()],
    /// Per option: the environment's value, when a variable fixes it.
    pub(super) env: [Option<(String, f32)>; VALUES.len()],
}

impl Player {
    /// The value option `i` has in this run.
    pub(super) fn value(&self, i: usize) -> f32 {
        let v = &VALUES[i];
        match &self.env[i] {
            Some((_, n)) => *n,
            None => number(v, self.picks[i].unwrap_or(v.default)),
        }
    }

    pub(super) fn text(&self, i: usize, pick: Option<usize>) -> String {
        let v = &VALUES[i];
        match pick {
            Some(c) => v.choices[c].to_owned(),
            None => format!("default ({})", v.choices[v.default]),
        }
    }
}

/// Whether `key` is one of the player's options (the settings' own load leaves
/// it to [`load`]).
pub(super) fn is_key(key: &str) -> bool {
    VALUES.iter().any(|v| v.key == key)
}

/// The player's options from the settings file (at `path`), given to
/// what reads them.
pub(super) fn load(file: &file::File, path: &Path) -> Player {
    let mut p = Player::default();
    for e in file.entries() {
        let Some(i) = VALUES.iter().position(|v| v.key == e.key) else { continue };
        match parse(&VALUES[i], e.value) {
            Some(pick) => p.picks[i] = pick,
            None => tracing::warn!(
                "settings: {} line {}: `{}` is not a value of {} (default, {}), ignored",
                path.display(),
                e.line,
                e.value,
                e.key,
                VALUES[i].choices.join(", ")
            ),
        }
    }
    for (i, v) in VALUES.iter().enumerate() {
        p.env[i] = env(v);
    }
    let mut said = Vec::new();
    for (i, v) in VALUES.iter().enumerate() {
        apply(i, p.value(i));
        said.push(match &p.env[i] {
            Some((text, _)) => format!("{}={text} ({})", v.key, v.env),
            None => format!("{}={}", v.key, p.text(i, p.picks[i])),
        });
    }
    println!("settings       player options: {}", said.join(", "));
    p
}

/// The player's options as the settings file is written when there is
/// none.
pub(super) fn default_text() -> String {
    let mut out = format!("\n; The player's own options (the F1 menu's CONTROLS page).\n[{SECTION}]\n");
    for v in &VALUES {
        out.push('\n');
        out.push_str(&format!("; {}. {}\n", v.label, v.about));
        out.push_str(&format!(
            "; Values: default ({}), {}. {} {} wins over it.\n",
            v.choices[v.default],
            v.choices.join(", "),
            v.effect,
            v.env
        ));
        out.push_str(&format!("{} = default\n", v.key));
    }
    out
}

// --- What the options change ---

/// English keyboard is on.
static IME_ON: AtomicBool = AtomicBool::new(false);
/// English keyboard changed the game window (a later off gives it back).
static IME_TAKEN: AtomicBool = AtomicBool::new(false);
/// Mouse capture is on.
static MOUSE_CAPTURE_ON: AtomicBool = AtomicBool::new(false);
/// Map key speed, as f32 bits (0: not loaded, [`DEFAULT_KEY_SPEED`]).
static KEY_SPEED_BITS: AtomicU32 = AtomicU32::new(0);
const DEFAULT_KEY_SPEED: f32 = 0.5;
/// The title's window ([`window_message`]).
static WINDOW: AtomicUsize = AtomicUsize::new(0);

/// Option `i` takes the value `v` in this run.
fn apply(i: usize, v: f32) {
    match i {
        IME => {
            IME_ON.store(v != 0.0, Ordering::Relaxed);
            // On the window's own thread: the keyboard layout is a thread's.
            let hwnd = WINDOW.load(Ordering::Relaxed);
            if hwnd != 0 {
                // SAFETY: a message to a window of ours; a window gone takes none.
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(hwnd as _, english_message(), 0, 0)
                };
            }
        }
        KEY_SPEED => KEY_SPEED_BITS.store(v.clamp(0.1, 1.0).to_bits(), Ordering::Relaxed),
        MOUSE_CAPTURE => MOUSE_CAPTURE_ON.store(v != 0.0, Ordering::Relaxed),
        _ => {}
    }
}

/// Mouse capture: the pointer held in the game window while a pad plays
/// (`crate::modules::gameinput::mnk`).
pub fn mouse_capture() -> bool {
    MOUSE_CAPTURE_ON.load(Ordering::Relaxed)
}

/// Our window message that applies English keyboard on the window's
/// thread.
fn english_message() -> u32 {
    static ID: OnceLock<u32> = OnceLock::new();
    // SAFETY: a constant, terminated name.
    *ID.get_or_init(|| unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::RegisterWindowMessageW(windows_sys::core::w!(
            "sunset.english_keyboard"
        ))
    })
}

/// A message to the title's window (`crate::modules::lifecycle`), before
/// the title's procedure: true if it was ours and is not to be passed on.
/// Its focus and our own message apply English keyboard.
pub fn window_message(hwnd: windows_sys::Win32::Foundation::HWND, message: u32) -> bool {
    use windows_sys::Win32::UI::WindowsAndMessaging::WM_SETFOCUS;
    if message == WM_SETFOCUS {
        WINDOW.store(hwnd as usize, Ordering::Relaxed);
        english_input(hwnd);
        return false;
    }
    if message >= 0xC000 && message == english_message() {
        english_input(hwnd);
        return true;
    }
    false
}

/// The title made a top-level window (`crate::modules::lifecycle`).
pub fn window_made(hwnd: windows_sys::Win32::Foundation::HWND) {
    WINDOW.store(hwnd as usize, Ordering::Relaxed);
    english_input(hwnd);
}

/// English keyboard on the window `hwnd`, on its thread: no input method
/// and the US English layout while it is on; the window's own input
/// method back when it is turned off.
fn english_input(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse as kb;
    #[cfg_attr(not(sunset_linux), link(name = "imm32"))]
    unsafe extern "system" {
        fn ImmAssociateContextEx(hwnd: windows_sys::Win32::Foundation::HWND, himc: *mut c_void, flags: u32) -> i32;
    }
    /// `IACE_DEFAULT`: the window's default input context back.
    const IACE_DEFAULT: u32 = 0x10;
    if hwnd.is_null() {
        return;
    }
    if !IME_ON.load(Ordering::Relaxed) {
        if IME_TAKEN.swap(false, Ordering::Relaxed) {
            // SAFETY: the title's window, on its thread.
            unsafe { ImmAssociateContextEx(hwnd, std::ptr::null_mut(), IACE_DEFAULT) };
        }
        return;
    }
    IME_TAKEN.store(true, Ordering::Relaxed);
    static ENGLISH: OnceLock<usize> = OnceLock::new();
    // SAFETY: detaches the input method from the game window only (other
    // windows keep theirs), and makes US English this thread's layout if
    // the PC has it.
    unsafe {
        ImmAssociateContextEx(hwnd, std::ptr::null_mut(), 0);
        let layout = *ENGLISH.get_or_init(|| {
            let mut layouts = vec![std::ptr::null_mut(); kb::GetKeyboardLayoutList(0, std::ptr::null_mut()).max(0) as usize];
            let count = kb::GetKeyboardLayoutList(layouts.len() as i32, layouts.as_mut_ptr()).max(0) as usize;
            let found = layouts.iter().take(count).find(|&&h| h as usize & 0xffff_ffff == 0x0409_0409).copied();
            found.unwrap_or(std::ptr::null_mut()) as usize
        });
        if layout != 0 {
            kb::ActivateKeyboardLayout(layout as kb::HKL, 0);
        }
    }
}

/// The title's image, when it is the build the pause flags below are of.
static TITLE_BASE: AtomicUsize = AtomicUsize::new(0);
/// The title's flags, as RVAs in its `.data` (the build `sunset_game::hooks`
/// has a table for): its front end shows, the player paused it, a menu
/// paused it, the system paused it; and its local player (none on its
/// start screens).
const UI_FRONTEND_ACTIVE: usize = 0x0984_8c01;
const USER_PAUSE: usize = 0x0abb_e2e0;
const MENU_PAUSE: usize = 0x0abb_e2e1;
const SYS_PAUSE: usize = 0x0744_6278;
const LOCAL_PLAYER: usize = 0x0ab5_6e38;

/// Whether the title is paused, on a start screen or in a menu (read only).
fn title_in_menu() -> bool {
    let base = TITLE_BASE.load(Ordering::Acquire);
    if base == 0 {
        return false;
    }
    // SAFETY: set only for the build these RVAs are of, mapped at `base`;
    // plain reads of its globals.
    unsafe {
        [UI_FRONTEND_ACTIVE, USER_PAUSE, MENU_PAUSE, SYS_PAUSE].iter().any(|&at| ((base + at) as *const u8).read_volatile() != 0)
            || ((base + LOCAL_PLAYER) as *const u64).read_unaligned() == 0
    }
}

/// The factor for the stand-in pad's sticks the keys push
/// (`crate::modules::gameinput`): Map key speed while the title is paused,
/// on a start screen or in a menu, else 1.
pub fn key_stick_factor() -> f32 {
    let bits = KEY_SPEED_BITS.load(Ordering::Relaxed);
    let f = if bits == 0 { DEFAULT_KEY_SPEED } else { f32::from_bits(bits) };
    if f >= 1.0 || !title_in_menu() { 1.0 } else { f }
}

// --- The start ---

/// The cache's folder (`SUNSET_CACHE_DIR`), for Clear shader cache.
static CACHE: OnceLock<PathBuf> = OnceLock::new();
/// The mark in the cache's folder that asks the next start to clear the
/// shaders.
const CLEAR_MARK: &str = "clear-shaders";

/// At the start, before the shader cache is opened: the cache's folder
/// noted, and the translated shaders and the pipelines deleted if Clear
/// shader cache asked for it.
pub fn at_start(cache: &Path) {
    let _ = CACHE.set(cache.to_path_buf());
    let mark = cache.join(CLEAR_MARK);
    if !mark.exists() {
        return;
    }
    for sub in ["shaders", "pipelines"] {
        let dir = cache.join(sub);
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => println!("shader cache   {} deleted (Clear shader cache)", dir.display()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => tracing::warn!("shader cache: {} not deleted ({e})", dir.display()),
        }
    }
    if let Err(e) = std::fs::remove_file(&mark) {
        tracing::warn!("shader cache: {} not removed ({e})", mark.display());
    }
}

/// At the start, once the title is mapped at `base` and before it runs: the
/// pause flags read for Map key speed if this is their build. (A staged
/// save import is put in place by `crate::save_share::start`.)
pub fn start(blake3_hex: &str, base: usize) {
    if sunset_game::hooks::hooks(blake3_hex).is_some() {
        TITLE_BASE.store(base, Ordering::Release);
    }
}

// --- What the menu changes and runs ---

/// Option `i`'s file value becomes `to`: written at once, and given at once.
pub(super) fn set(s: &mut State, i: usize, to: Option<usize>) -> Result<(), String> {
    if s.player.picks[i] == to {
        return Ok(());
    }
    let v = &VALUES[i];
    let was = s.player.text(i, s.player.picks[i]);
    s.player.picks[i] = to;
    s.file.set_in(v.key, to.map_or("default", |c| v.choices[c]), SECTION);
    let saved = save(&s.path, &s.file.text());
    apply(i, s.player.value(i));
    let said = match &saved {
        Ok(()) => format!("written to {}", s.path.display()),
        Err(e) => format!("not written to {} ({e})", s.path.display()),
    };
    println!("settings       menu: {} {was} -> {}, at once; {said}", v.key, s.player.text(i, to));
    saved.map_err(|e| e.to_string())
}

/// Asks the next start to clear the shader cache ([`at_start`]).
pub(super) fn ask_clear() -> Result<(), String> {
    let Some(cache) = CACHE.get() else {
        return Err("the shader cache's folder is not known in this run".to_owned());
    };
    std::fs::write(cache.join(CLEAR_MARK), "cleared at the next start\r\n").map_err(|e| e.to_string())
}

/// Ends the title and starts it again: as `sunset play` started it
/// (`crate::modules::lifecycle::restart_play`, the switches file read
/// again), else `sunset` again with this run's arguments.
pub(super) fn restart(why: &'static str) -> Result<(), String> {
    use crate::modules::lifecycle;
    if lifecycle::can_restart() {
        return lifecycle::restart_play("");
    }
    let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
    lifecycle::end_title(why, Box::new(move || lifecycle::relaunch(args)));
    Ok(())
}
