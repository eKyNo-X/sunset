//! Keys: SDL scancodes (USB HID usages) to Win32 virtual keys and PC scan
//! codes (set 1), the asynchronous key state (`GetAsyncKeyState`), and
//! `MapVirtualKey{,Ex}W`.
//!
//! Scan codes are positional; virtual keys follow the user's layout, as on
//! Windows: on AZERTY the key at the US Q place is `VK_A`, so a title or
//! Sunset polling `VK_Q` reads the key labelled Q. The layout is read from
//! SDL's keymap ([`refresh`]) and matched against the layouts known here,
//! en-US and fr-FR ([`Layout`]); any other keymap gets en-US, the one
//! layout reported before. Every path takes the same table: key messages
//! and the key state ([`from_scancode`]), `MapVirtualKeyExW` ([`map`]), the
//! characters ([`character`]) and `GetKeyboardLayout(List)`
//! ([`Layout::hkl`]). Sunset reads the stand-in pad's letters by place
//! (`sunset_core::pad::letter_in_layout` asks `MapVirtualKeyExW(scan,
//! MAPVK_VSC_TO_VK, layout)` which key the layout has at the US letter's
//! place), so movement stays on the same keys either way.
//!
//! `GetKeyboardLayoutList` lists en-US beside a user's other layout, and
//! `ActivateKeyboardLayout` of a listed one switches the table (F1's ENGLISH
//! KEYBOARD) until the next activation. `SUNSET_SDL_KEYBOARD_LAYOUT=us` or `fr`
//! overrides both the keymap and an activation.

use std::sync::atomic::{AtomicU8, Ordering};

use crate::sdl;

/// (SDL scancode, virtual key, scan code, extended).
const KEYS: &[(u32, u8, u16, bool)] = &[
    (4, b'A', 0x1e, false), (5, b'B', 0x30, false), (6, b'C', 0x2e, false), (7, b'D', 0x20, false),
    (8, b'E', 0x12, false), (9, b'F', 0x21, false), (10, b'G', 0x22, false), (11, b'H', 0x23, false),
    (12, b'I', 0x17, false), (13, b'J', 0x24, false), (14, b'K', 0x25, false), (15, b'L', 0x26, false),
    (16, b'M', 0x32, false), (17, b'N', 0x31, false), (18, b'O', 0x18, false), (19, b'P', 0x19, false),
    (20, b'Q', 0x10, false), (21, b'R', 0x13, false), (22, b'S', 0x1f, false), (23, b'T', 0x14, false),
    (24, b'U', 0x16, false), (25, b'V', 0x2f, false), (26, b'W', 0x11, false), (27, b'X', 0x2d, false),
    (28, b'Y', 0x15, false), (29, b'Z', 0x2c, false),
    (30, b'1', 0x02, false), (31, b'2', 0x03, false), (32, b'3', 0x04, false), (33, b'4', 0x05, false),
    (34, b'5', 0x06, false), (35, b'6', 0x07, false), (36, b'7', 0x08, false), (37, b'8', 0x09, false),
    (38, b'9', 0x0a, false), (39, b'0', 0x0b, false),
    (40, 0x0d, 0x1c, false), // Return
    (41, 0x1b, 0x01, false), // Escape
    (42, 0x08, 0x0e, false), // Backspace
    (43, 0x09, 0x0f, false), // Tab
    (44, 0x20, 0x39, false), // Space
    (45, 0xbd, 0x0c, false), // - (VK_OEM_MINUS)
    (46, 0xbb, 0x0d, false), // = (VK_OEM_PLUS)
    (47, 0xdb, 0x1a, false), // [ (VK_OEM_4)
    (48, 0xdd, 0x1b, false), // ] (VK_OEM_6)
    (49, 0xdc, 0x2b, false), // \ (VK_OEM_5)
    (50, 0xdc, 0x2b, false), // non-US # (same place)
    (51, 0xba, 0x27, false), // ; (VK_OEM_1)
    (52, 0xde, 0x28, false), // ' (VK_OEM_7)
    (53, 0xc0, 0x29, false), // ` (VK_OEM_3)
    (54, 0xbc, 0x33, false), // , (VK_OEM_COMMA)
    (55, 0xbe, 0x34, false), // . (VK_OEM_PERIOD)
    (56, 0xbf, 0x35, false), // / (VK_OEM_2)
    (57, 0x14, 0x3a, false), // Caps Lock
    (58, 0x70, 0x3b, false), (59, 0x71, 0x3c, false), (60, 0x72, 0x3d, false), (61, 0x73, 0x3e, false),
    (62, 0x74, 0x3f, false), (63, 0x75, 0x40, false), (64, 0x76, 0x41, false), (65, 0x77, 0x42, false),
    (66, 0x78, 0x43, false), (67, 0x79, 0x44, false), (68, 0x7a, 0x57, false), (69, 0x7b, 0x58, false),
    (70, 0x2c, 0x37, true),  // Print Screen
    (71, 0x91, 0x46, false), // Scroll Lock
    (72, 0x13, 0x45, false), // Pause
    (73, 0x2d, 0x52, true),  // Insert
    (74, 0x24, 0x47, true),  // Home
    (75, 0x21, 0x49, true),  // Page Up
    (76, 0x2e, 0x53, true),  // Delete
    (77, 0x23, 0x4f, true),  // End
    (78, 0x22, 0x51, true),  // Page Down
    (79, 0x27, 0x4d, true),  // Right
    (80, 0x25, 0x4b, true),  // Left
    (81, 0x28, 0x50, true),  // Down
    (82, 0x26, 0x48, true),  // Up
    (83, 0x90, 0x45, true),  // Num Lock
    (84, 0x6f, 0x35, true),  // keypad /
    (85, 0x6a, 0x37, false), // keypad *
    (86, 0x6d, 0x4a, false), // keypad -
    (87, 0x6b, 0x4e, false), // keypad +
    (88, 0x0d, 0x1c, true),  // keypad Enter
    (89, 0x61, 0x4f, false), (90, 0x62, 0x50, false), (91, 0x63, 0x51, false), (92, 0x64, 0x4b, false),
    (93, 0x65, 0x4c, false), (94, 0x66, 0x4d, false), (95, 0x67, 0x47, false), (96, 0x68, 0x48, false),
    (97, 0x69, 0x49, false), (98, 0x60, 0x52, false),
    (99, 0x6e, 0x53, false),  // keypad .
    (100, 0xe2, 0x56, false), // non-US \ (VK_OEM_102)
    (101, 0x5d, 0x5d, true),  // Application (menu)
    (104, 0x7c, 0x64, false), (105, 0x7d, 0x65, false), (106, 0x7e, 0x66, false), (107, 0x7f, 0x67, false),
    (108, 0x80, 0x68, false), (109, 0x81, 0x69, false), (110, 0x82, 0x6a, false), (111, 0x83, 0x6b, false),
    (112, 0x84, 0x6c, false), (113, 0x85, 0x6d, false), (114, 0x86, 0x6e, false), (115, 0x87, 0x76, false),
    (224, 0xa2, 0x1d, false), // left Ctrl
    (225, 0xa0, 0x2a, false), // left Shift
    (226, 0xa4, 0x38, false), // left Alt
    (227, 0x5b, 0x5b, true),  // left Windows
    (228, 0xa3, 0x1d, true),  // right Ctrl
    (229, 0xa1, 0x36, false), // right Shift
    (230, 0xa5, 0x38, true),  // right Alt
    (231, 0x5c, 0x5c, true),  // right Windows
];

pub const VK_LBUTTON: u8 = 0x01;
pub const VK_RBUTTON: u8 = 0x02;
pub const VK_MBUTTON: u8 = 0x04;
pub const VK_XBUTTON1: u8 = 0x05;
pub const VK_XBUTTON2: u8 = 0x06;
pub const VK_SHIFT: u8 = 0x10;
pub const VK_CONTROL: u8 = 0x11;
pub const VK_MENU: u8 = 0x12;

/// fr-FR (`KBDFR`): the virtual keys at the scan codes where it differs
/// from the US layout (keys without the extended bit). The letters are
/// those of `sunset_core::pad`'s AZERTY spec; the punctuation keys are
/// Windows' French layout as recalled, not checked against a table on disk.
const FR: &[(u16, u8)] = &[
    (0x10, b'A'), (0x11, b'Z'), (0x1e, b'Q'), (0x2c, b'W'), (0x27, b'M'),
    (0x29, 0xde), // ² (VK_OEM_7)
    (0x0c, 0xdb), // ) ° (VK_OEM_4)
    (0x0d, 0xbb), // = + (VK_OEM_PLUS)
    (0x1a, 0xdd), // ^ ¨ (VK_OEM_6)
    (0x1b, 0xba), // $ £ (VK_OEM_1)
    (0x28, 0xc0), // ù % (VK_OEM_3)
    (0x2b, 0xdc), // * µ (VK_OEM_5)
    (0x32, 0xbc), // , ? (VK_OEM_COMMA)
    (0x33, 0xbe), // ; . (VK_OEM_PERIOD)
    (0x34, 0xbf), // : / (VK_OEM_2)
    (0x35, 0xdf), // ! § (VK_OEM_8)
];

/// A keyboard layout Sunset Linux knows: its virtual keys, characters and HKL.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layout {
    Us,
    Fr,
}

impl Layout {
    /// The layout's handle as Windows gives it (language and layout ids).
    pub fn hkl(self) -> usize {
        match self {
            Layout::Us => 0x0409_0409,
            Layout::Fr => 0x040c_040c,
        }
    }

    /// The virtual key of a [`KEYS`] entry in this layout.
    fn vk(self, key: &(u32, u8, u16, bool)) -> u8 {
        match self {
            Layout::Fr if !key.3 => FR.iter().find(|f| f.0 == key.2).map_or(key.1, |f| f.1),
            _ => key.1,
        }
    }

    fn from_name(name: &str) -> Option<Layout> {
        match name.trim().to_ascii_lowercase().as_str() {
            "us" | "en-us" => Some(Layout::Us),
            "fr" | "fr-fr" => Some(Layout::Fr),
            _ => None,
        }
    }

    /// The layout a keymap is: `key_at` gives the keymap's unshifted key
    /// code (SDL's, a character for printing keys) at an SDL scancode. The
    /// letters decide: AZERTY has Q, A, Z, W and M at the US A, Q, W, Z and
    /// ; places. Anything else is taken as en-US.
    pub fn of_keymap(key_at: impl Fn(u32) -> u32) -> Layout {
        const AZERTY: [(u32, u8); 5] = [(4, b'q'), (20, b'a'), (26, b'z'), (29, b'w'), (51, b'm')];
        if AZERTY.iter().all(|&(scancode, c)| key_at(scancode) == u32::from(c)) { Layout::Fr } else { Layout::Us }
    }
}

/// Which layout is in use: the keymap's (`detected`), unless
/// `ActivateKeyboardLayout` picked another loaded one (`activated`, kept
/// across the keymap's re-reads until the next activation);
/// `SUNSET_SDL_KEYBOARD_LAYOUT` (`forced`) above both.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Choice {
    detected: Option<Layout>,
    activated: Option<Layout>,
}

impl Choice {
    /// The user's own layout: the forced one, else the keymap's.
    fn base(&self, forced: Option<Layout>) -> Layout {
        forced.or(self.detected).unwrap_or(Layout::Us)
    }

    fn in_use(&self, forced: Option<Layout>) -> Layout {
        forced.or(self.activated).or(self.detected).unwrap_or(Layout::Us)
    }

    /// `GetKeyboardLayoutList`: the user's layout, and en-US beside it (F1's
    /// ENGLISH KEYBOARD activates en-US when the list has it).
    fn loaded(&self, forced: Option<Layout>) -> Vec<Layout> {
        match self.base(forced) {
            Layout::Us => vec![Layout::Us],
            base => vec![base, Layout::Us],
        }
    }

    /// `ActivateKeyboardLayout`: the layout in use before, or `None` (0)
    /// for a layout the list does not have.
    fn activate(&mut self, forced: Option<Layout>, hkl: usize) -> Option<Layout> {
        let asked = self.loaded(forced).into_iter().find(|l| l.hkl() == hkl & 0xffff_ffff)?;
        let previous = self.in_use(forced);
        self.activated = Some(asked);
        Some(previous)
    }

    /// A new reading of the keymap; an activation stays while it is loaded.
    fn detect(&mut self, forced: Option<Layout>, layout: Layout) {
        self.detected = Some(layout);
        if self.activated.is_some_and(|a| !self.loaded(forced).contains(&a)) {
            self.activated = None;
        }
    }
}

static CHOICE: std::sync::Mutex<Choice> = std::sync::Mutex::new(Choice { detected: None, activated: None });

fn choice() -> std::sync::MutexGuard<'static, Choice> {
    CHOICE.lock().unwrap_or_else(|e| e.into_inner())
}

/// `SUNSET_SDL_KEYBOARD_LAYOUT`, read once.
fn forced() -> Option<Layout> {
    static FORCED: std::sync::OnceLock<Option<Layout>> = std::sync::OnceLock::new();
    *FORCED.get_or_init(|| std::env::var("SUNSET_SDL_KEYBOARD_LAYOUT").ok().and_then(|v| Layout::from_name(&v)))
}

/// The layout in use, for the key paths: 0 not read yet, else 1 + its
/// [`Layout`] index.
static LAYOUT: AtomicU8 = AtomicU8::new(0);

fn store(layout: Layout) {
    let code = match layout {
        Layout::Us => 1,
        Layout::Fr => 2,
    };
    let old = LAYOUT.swap(code, Ordering::Relaxed);
    if old != code {
        if old != 0 {
            // Keys held under the old table would stay down under their old names.
            release_all();
        }
        tracing::info!(layout = ?layout, hkl = format_args!("{:#010x}", layout.hkl()), "keyboard layout");
    }
}

/// Reads the layout again from SDL's keymap. On SDL's thread:
/// `SDL_GetKeyFromScancode` is not thread-safe.
pub fn refresh(api: &sdl::Api) {
    // SAFETY: SDL's thread, after SDL_Init; plain lookups in SDL's keymap.
    let read = Layout::of_keymap(|scancode| unsafe { (api.SDL_GetKeyFromScancode)(scancode, 0, false) });
    let mut c = choice();
    c.detect(forced(), read);
    store(c.in_use(forced()));
}

/// Read the keymap once if SDL had not read it yet (`GetKeyboardLayout` can
/// come before the first window).
fn ensure_read() {
    if choice().detected.is_none() {
        #[cfg(not(test))]
        if let Some(sdl) = sdl::get() {
            sdl.call(refresh);
        }
    }
}

/// The layout in use.
pub fn current() -> Layout {
    match LAYOUT.load(Ordering::Relaxed) {
        1 => Layout::Us,
        2 => Layout::Fr,
        _ => {
            ensure_read();
            choice().in_use(forced())
        }
    }
}

/// `GetKeyboardLayoutList`'s handles.
pub fn loaded() -> Vec<usize> {
    ensure_read();
    choice().loaded(forced()).into_iter().map(Layout::hkl).collect()
}

/// `ActivateKeyboardLayout`: `hkl` in use if it is loaded; the handle in use
/// before, or 0.
pub fn activate(hkl: usize) -> usize {
    ensure_read();
    let mut c = choice();
    match c.activate(forced(), hkl) {
        Some(previous) => {
            store(c.in_use(forced()));
            previous.hkl()
        }
        None => 0,
    }
}

/// The key an SDL scancode is: (virtual key, scan code, extended).
pub fn from_scancode(scancode: u32) -> Option<(u8, u16, bool)> {
    from_scancode_in(current(), scancode)
}

fn from_scancode_in(layout: Layout, scancode: u32) -> Option<(u8, u16, bool)> {
    KEYS.iter().find(|k| k.0 == scancode).map(|k| (layout.vk(k), k.2, k.3))
}

/// The virtual key messages carry: Windows names Shift, Ctrl and Alt
/// without their side in `WM_KEYDOWN`'s `wParam`.
pub fn message_key(vk: u8) -> u8 {
    match vk {
        0xa0 | 0xa1 => VK_SHIFT,
        0xa2 | 0xa3 => VK_CONTROL,
        0xa4 | 0xa5 => VK_MENU,
        other => other,
    }
}

/// Bit 7: down. Indexed by virtual key; the side-less Shift, Ctrl and Alt
/// are down while either side is.
static STATE: [AtomicU8; 256] = [const { AtomicU8::new(0) }; 256];

/// Records `vk` (a sided virtual key or a mouse button) going down or up.
pub fn set(vk: u8, down: bool) {
    STATE[vk as usize].store(if down { 0x80 } else { 0 }, Ordering::Relaxed);
    let pair = match vk {
        0xa0 | 0xa1 => Some((VK_SHIFT, 0xa0, 0xa1)),
        0xa2 | 0xa3 => Some((VK_CONTROL, 0xa2, 0xa3)),
        0xa4 | 0xa5 => Some((VK_MENU, 0xa4, 0xa5)),
        _ => None,
    };
    if let Some((both, left, right)) = pair {
        let any = is_down(left) || is_down(right);
        STATE[both as usize].store(if any { 0x80 } else { 0 }, Ordering::Relaxed);
    }
}

pub fn is_down(vk: u8) -> bool {
    STATE[vk as usize].load(Ordering::Relaxed) & 0x80 != 0
}

/// Every key up (the window lost the keyboard: no key may stay held).
pub fn release_all() {
    for key in &STATE {
        key.store(0, Ordering::Relaxed);
    }
}

/// The layout's character for `vk`, with Shift or not.
pub fn character(vk: u8, shift: bool) -> Option<u16> {
    character_in(current(), vk, shift)
}

/// fr-FR's characters for the digit row and the punctuation keys, (plain,
/// with Shift); the dead keys (^ and ¨, `VK_OEM_6`) give none here.
fn character_fr(vk: u8, shift: bool) -> Option<Option<u16>> {
    let (plain, shifted): (u16, u16) = match vk {
        b'0'..=b'9' => {
            const ROW: [u16; 10] = [0xe0, b'&' as u16, 0xe9, b'"' as u16, b'\'' as u16, b'(' as u16, b'-' as u16, 0xe8, b'_' as u16, 0xe7];
            (ROW[(vk - b'0') as usize], u16::from(vk))
        }
        0xde => return Some((!shift).then_some(0xb2)),
        0xdb => (u16::from(b')'), 0xb0),
        0xbb => (u16::from(b'='), u16::from(b'+')),
        0xdd => return Some(None),
        0xba => (u16::from(b'$'), 0xa3),
        0xc0 => (0xf9, u16::from(b'%')),
        0xdc => (u16::from(b'*'), 0xb5),
        0xbc => (u16::from(b','), u16::from(b'?')),
        0xbe => (u16::from(b';'), u16::from(b'.')),
        0xbf => (u16::from(b':'), u16::from(b'/')),
        0xdf => (u16::from(b'!'), 0xa7),
        0xe2 => (u16::from(b'<'), u16::from(b'>')),
        _ => return None,
    };
    Some(Some(if shift { shifted } else { plain }))
}

fn character_in(layout: Layout, vk: u8, shift: bool) -> Option<u16> {
    if layout == Layout::Fr
        && let Some(c) = character_fr(vk, shift)
    {
        return c;
    }
    let c = match vk {
        b'A'..=b'Z' => if shift { vk } else { vk + 32 },
        b'0'..=b'9' if shift => b")!@#$%^&*("[(vk - b'0') as usize],
        b'0'..=b'9' => vk,
        0x20 => b' ',
        0x0d => b'\r',
        0x08 => 0x08,
        0x09 => b'\t',
        0x1b => 0x1b,
        0xbd => if shift { b'_' } else { b'-' },
        0xbb => if shift { b'+' } else { b'=' },
        0xdb => if shift { b'{' } else { b'[' },
        0xdd => if shift { b'}' } else { b']' },
        0xdc => if shift { b'|' } else { b'\\' },
        0xba => if shift { b':' } else { b';' },
        0xde => if shift { b'"' } else { b'\'' },
        0xc0 => if shift { b'~' } else { b'`' },
        0xbc => if shift { b'<' } else { b',' },
        0xbe => if shift { b'>' } else { b'.' },
        0xbf => if shift { b'?' } else { b'/' },
        0x60..=0x69 => b'0' + (vk - 0x60),
        0x6a => b'*',
        0x6b => b'+',
        0x6d => b'-',
        0x6e => b'.',
        0x6f => b'/',
        _ => return None,
    };
    Some(u16::from(c))
}

const MAPVK_VK_TO_VSC: u32 = 0;
const MAPVK_VSC_TO_VK: u32 = 1;
const MAPVK_VK_TO_CHAR: u32 = 2;
const MAPVK_VSC_TO_VK_EX: u32 = 3;
const MAPVK_VK_TO_VSC_EX: u32 = 4;

/// `MapVirtualKeyExW` in the layout in use; 0 where there is no translation.
pub fn map(code: u32, kind: u32) -> u32 {
    map_in(current(), code, kind)
}

fn map_in(layout: Layout, code: u32, kind: u32) -> u32 {
    match kind {
        MAPVK_VK_TO_VSC | MAPVK_VK_TO_VSC_EX => {
            let vk = match code as u8 {
                VK_SHIFT => 0xa0,
                VK_CONTROL => 0xa2,
                VK_MENU => 0xa4,
                vk => vk,
            };
            if code > 0xff {
                return 0;
            }
            KEYS.iter()
                .find(|k| layout.vk(k) == vk)
                .map_or(0, |k| u32::from(k.2) | if kind == MAPVK_VK_TO_VSC_EX && k.3 { 0xe000 } else { 0 })
        }
        MAPVK_VSC_TO_VK | MAPVK_VSC_TO_VK_EX => {
            let extended = code & 0xff00 == 0xe000 || code & 0xff00 == 0xe100;
            let scan = (code & 0xff) as u16;
            let key = KEYS.iter().find(|k| k.2 == scan && k.3 == extended).or_else(|| KEYS.iter().find(|k| k.2 == scan));
            key.map_or(0, |k| u32::from(if kind == MAPVK_VSC_TO_VK { message_key(layout.vk(k)) } else { layout.vk(k) }))
        }
        MAPVK_VK_TO_CHAR => match code as u8 {
            vk @ b'A'..=b'Z' if code <= 0xff => u32::from(vk),
            // A dead key: its character with the top bit set.
            0xdd if layout == Layout::Fr && code <= 0xff => 0x8000_005e,
            vk if code <= 0xff => character_in(layout, vk, false).map_or(0, u32::from),
            _ => 0,
        },
        _ => 0,
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    /// The US positions: a scancode's key, its scan code both ways, the
    /// side-less name in messages.
    #[test]
    fn scancodes_scan_codes_and_virtual_keys_agree() {
        assert_eq!(from_scancode_in(Layout::Us, 4), Some((b'A', 0x1e, false)));
        assert_eq!(from_scancode_in(Layout::Us, 82), Some((0x26, 0x48, true)));
        assert_eq!(map_in(Layout::Us, u32::from(b'W'), MAPVK_VK_TO_VSC), 0x11);
        assert_eq!(map_in(Layout::Us, 0x11, MAPVK_VSC_TO_VK), u32::from(b'W'));
        assert_eq!(map_in(Layout::Us, 0x2a, MAPVK_VSC_TO_VK), u32::from(VK_SHIFT));
        assert_eq!(map_in(Layout::Us, 0x36, MAPVK_VSC_TO_VK_EX), 0xa1);
        assert_eq!(map_in(Layout::Us, 0xe04b, MAPVK_VSC_TO_VK_EX), 0x25);
        assert_eq!(map_in(Layout::Us, 0x4b, MAPVK_VSC_TO_VK_EX), 0x64);
        assert_eq!(map_in(Layout::Us, 0x26, MAPVK_VK_TO_VSC_EX), 0xe048);
        assert_eq!(map_in(Layout::Us, u32::from(b'q'), MAPVK_VK_TO_CHAR), 0, "lower case is no virtual key");
        assert_eq!(map_in(Layout::Us, u32::from(b'Q'), MAPVK_VK_TO_CHAR), u32::from(b'Q'));
        assert_eq!(message_key(0xa3), VK_CONTROL);
    }

    #[test]
    fn either_side_holds_the_sideless_key() {
        set(0xa0, true);
        set(0xa1, true);
        set(0xa0, false);
        assert!(is_down(VK_SHIFT), "right Shift still down");
        set(0xa1, false);
        assert!(!is_down(VK_SHIFT));
    }

    /// The scan codes of `sunset_core::pad::LETTER_POSITIONS` (sunset-core
    /// cannot be a dependency here: it links this crate a second time).
    const LETTER_POSITIONS: [(u32, u8); 17] = [
        (0x10, b'Q'), (0x11, b'W'), (0x12, b'E'), (0x13, b'R'), (0x15, b'Y'), (0x17, b'I'), (0x1e, b'A'),
        (0x1f, b'S'), (0x20, b'D'), (0x21, b'F'), (0x23, b'H'), (0x24, b'J'), (0x25, b'K'), (0x26, b'L'),
        (0x2c, b'Z'), (0x2d, b'X'), (0x2e, b'C'),
    ];

    /// fr-FR: the keys at the stand-in pad's places are those of
    /// `sunset_core::pad`'s AZERTY spec (its `azerty` test layout: W/A/S/D
    /// read as Z/Q/S/D, Q as A, Z as W, a comma at the US M place), and
    /// every key's virtual key leads back to its own scan code.
    #[test]
    fn azerty_moves_the_virtual_keys_not_the_places() {
        let fr = |scan| map_in(Layout::Fr, scan, MAPVK_VSC_TO_VK);
        let spec = [(0x10, u32::from(b'A')), (0x11, u32::from(b'Z')), (0x1e, u32::from(b'Q')), (0x2c, u32::from(b'W')),
            (0x32, 0xbc), (0x12, u32::from(b'E')), (0x1f, u32::from(b'S')), (0x20, u32::from(b'D'))];
        for (scan, vk) in spec {
            assert_eq!(fr(scan), vk, "scan {scan:#x}");
        }
        // The other places of the stand-in pad keep their US letter.
        for (scan, letter) in LETTER_POSITIONS.iter().filter(|p| !spec.iter().any(|s| s.0 == p.0)) {
            assert_eq!(fr(*scan), u32::from(*letter), "scan {scan:#x}");
        }
        assert_eq!(fr(0x27), u32::from(b'M'));
        for key in KEYS.iter().filter(|k| !k.3 && (4..=56).contains(&k.0) && k.0 != 50) {
            let vk = Layout::Fr.vk(key);
            assert_eq!(map_in(Layout::Fr, u32::from(vk), MAPVK_VK_TO_VSC), u32::from(key.2), "VK {vk:#x}");
        }
        assert_eq!(map_in(Layout::Fr, 0xbd, MAPVK_VK_TO_VSC), 0, "no VK_OEM_MINUS on AZERTY");
        assert_eq!(from_scancode_in(Layout::Fr, 20), Some((b'A', 0x10, false)), "the key at the US Q place");
        assert_eq!(from_scancode_in(Layout::Fr, 84), Some((0x6f, 0x35, true)), "keypad / keeps its key");
        // Keys that are no letters are where they were.
        assert_eq!(from_scancode_in(Layout::Fr, 41), from_scancode_in(Layout::Us, 41));
        assert_eq!(from_scancode_in(Layout::Fr, 30), Some((b'1', 0x02, false)));
        assert_eq!(map_in(Layout::Fr, u32::from(b'Q'), MAPVK_VK_TO_VSC), 0x1e);
        // US letters stay where they are.
        assert!(LETTER_POSITIONS.iter().all(|&(scan, l)| map_in(Layout::Us, scan, MAPVK_VSC_TO_VK) == u32::from(l)));
        assert!(KEYS.iter().all(|k| from_scancode_in(Layout::Us, k.0) == Some((k.1, k.2, k.3))));
    }

    #[test]
    fn azerty_characters() {
        assert_eq!(character_in(Layout::Fr, b'A', false), Some(u16::from(b'a')));
        assert_eq!(character_in(Layout::Fr, b'2', false), Some(0xe9));
        assert_eq!(character_in(Layout::Fr, b'2', true), Some(u16::from(b'2')));
        assert_eq!(character_in(Layout::Fr, 0xdd, false), None, "a dead key");
        assert_eq!(character_in(Layout::Us, b'2', true), Some(u16::from(b'@')));
        assert_eq!(map_in(Layout::Fr, u32::from(b'1'), MAPVK_VK_TO_CHAR), u32::from(b'&'));
        assert_eq!(map_in(Layout::Fr, 0xdd, MAPVK_VK_TO_CHAR), 0x8000_005e);
    }

    /// A keymap is AZERTY by its letters; anything else is en-US.
    #[test]
    fn keymaps_are_told_by_their_letters() {
        let us = |scancode: u32| if (4..=29).contains(&scancode) { u32::from(b'a') + scancode - 4 } else if scancode == 51 { u32::from(b';') } else { 0 };
        let azerty = |scancode: u32| match scancode {
            4 => u32::from(b'q'),
            20 => u32::from(b'a'),
            26 => u32::from(b'z'),
            29 => u32::from(b'w'),
            51 => u32::from(b'm'),
            other => us(other),
        };
        let qwertz = |scancode: u32| match scancode {
            28 => u32::from(b'z'),
            29 => u32::from(b'y'),
            other => us(other),
        };
        assert_eq!(Layout::of_keymap(us), Layout::Us);
        assert_eq!(Layout::of_keymap(azerty), Layout::Fr);
        assert_eq!(Layout::of_keymap(qwertz), Layout::Us);
        assert_eq!(Layout::Fr.hkl(), 0x040c_040c);
        assert_eq!(Layout::from_name(" FR "), Some(Layout::Fr));
    }

    #[test]
    #[ignore = "needs a desktop session and SDL3 (SUNSET_LIB): prints the layout read from SDL's keymap"]
    fn the_session_s_keymap() {
        let Some(sdl) = sdl::get() else { return };
        let at_start = current();
        std::thread::sleep(std::time::Duration::from_millis(500));
        sdl.call(refresh);
        println!("layout at SDL_Init: {at_start:?}, 0.5 s later: {:?}", current());
        println!("loaded: {:x?}", loaded());
        let previous = activate(Layout::Us.hkl());
        sdl.call(refresh);
        println!("en-US activated (previous {previous:#x}), after a keymap re-read: {:?}", current());
        let previous = activate(Layout::Fr.hkl());
        println!("fr-FR activated (previous {previous:#x}): {:?}", current());
    }

    /// F1's ENGLISH KEYBOARD on AZERTY: en-US is listed beside fr-FR, its
    /// activation gives the US virtual keys at the same scan codes, survives
    /// the keymap's re-reads, and fr-FR comes back by its own activation.
    #[test]
    fn english_keyboard_switches_the_table_and_back() {
        let mut c = Choice::default();
        c.detect(None, Layout::Fr);
        assert_eq!(c.loaded(None), [Layout::Fr, Layout::Us]);
        assert_eq!(c.activate(None, 0x0409_0409), Some(Layout::Fr), "the previous layout");
        let used = c.in_use(None);
        assert_eq!(from_scancode_in(used, 20), Some((b'Q', 0x10, false)), "US Q at the US Q place");
        assert_eq!(map_in(used, 0x11, MAPVK_VSC_TO_VK), u32::from(b'W'));
        assert_eq!(map_in(used, u32::from(b'Z'), MAPVK_VK_TO_VSC), 0x2c);
        c.detect(None, Layout::Fr);
        assert_eq!(c.in_use(None), Layout::Us, "kept across a keymap re-read");
        assert_eq!(c.activate(None, 0x0000_0000_040c_040c), Some(Layout::Us));
        let used = c.in_use(None);
        assert_eq!(used, Layout::Fr);
        assert_eq!(from_scancode_in(used, 20), Some((b'A', 0x10, false)));
        // A layout the list does not have: refused (0), nothing changes.
        assert_eq!(c.activate(None, 0x0407_0407), None);
        assert_eq!(c.in_use(None), Layout::Fr);
        // On en-US only en-US is listed; a forced layout stays above an activation.
        let mut us = Choice::default();
        us.detect(None, Layout::Us);
        assert_eq!(us.loaded(None), [Layout::Us]);
        assert_eq!(us.activate(None, 0x040c_040c), None);
        assert_eq!(c.activate(Some(Layout::Fr), 0x0409_0409), Some(Layout::Fr));
        assert_eq!(c.in_use(Some(Layout::Fr)), Layout::Fr);
        // A keymap change that drops the activated layout drops the activation.
        let mut gone = Choice::default();
        gone.detect(None, Layout::Fr);
        gone.activate(None, 0x040c_040c);
        gone.detect(None, Layout::Us);
        assert_eq!(gone.in_use(None), Layout::Us);
    }

    #[test]
    fn characters_follow_shift() {
        assert_eq!(character(b'A', false), Some(u16::from(b'a')));
        assert_eq!(character(b'2', true), Some(u16::from(b'@')));
        assert_eq!(character(0x70, false), None, "F1 has none");
    }
}
