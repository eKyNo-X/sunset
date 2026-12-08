//! What the F1 menu ([`super::f1`]) is drawn with: a canvas of Windows' own
//! text drawing (GDI, anti-aliased: Bahnschrift, Tahoma where it is
//! missing), the colours of its theme and the measures it is scaled by.
//! Ported from Sunset's sunset-gpu/src/host/font.rs (its canvas, faces and
//! theme; the swap-chain packing is CNF's own, [`super::encode`]).

use std::ffi::c_void;
use std::sync::OnceLock;

use super::Picture;

/// A colour (sRGB, 0 to 255 each).
pub type Rgb = (u8, u8, u8);

/// The menu's face (Windows' own; GDI falls back to another where it is missing).
const UI: &str = "Bahnschrift";
const CJK: &str = "Microsoft YaHei UI";
/// The stats panel's face (`super::stats`), as Sunset's: numbers line up.
const MONO: &str = "Consolas";

/// The colours of the menu.
pub mod theme {
    use super::Rgb;
    /// The box's background, its border, and the line between its parts.
    // Sunset palette (tools/sunset/hooks.py)
    pub const BG: Rgb = (21, 26, 21);
    pub const BORDER: Rgb = (64, 92, 56);
    pub const DIVIDER: Rgb = (44, 58, 42);
    /// The bar behind the row picked.
    pub const ROW_HI: Rgb = (40, 54, 38); // Sunset
    /// The two accents: the bar on top runs from one to the other.
    pub const PINK: Rgb = (124, 182, 104); // Sunset: the launcher's green
    pub const CYAN: Rgb = (166, 227, 161); // Sunset: its light green
    /// On and live; changed and notes; warnings.
    pub const MINT: Rgb = (92, 255, 184);
    pub const AMBER: Rgb = (255, 184, 92);
    pub const CORAL: Rgb = (255, 110, 140);
    /// Text, a label beside a value, and what matters less (hints, off, the link).
    pub const TEXT: Rgb = (226, 230, 224); // Sunset
    pub const LABEL: Rgb = (190, 204, 186);
    pub const MUTED: Rgb = (143, 160, 138);
    /// Behind a graph of the stats panel, and the shadow under its text.
    pub const GRAPH_BG: Rgb = (27, 34, 27); // Sunset
    pub const SHADOW: Rgb = (4, 6, 4);
}

/// `base` pixels at 100% at `pct` percent (Sunset's `s`).
pub(super) const fn s(base: u32, pct: u32) -> u32 {
    (base * pct + 50) / 100
}

/// The height of a text of `base` pixels (at 100%) at `pct` percent: never
/// under the smallest that still reads.
pub(super) const fn text_px(base: u32, pct: u32) -> u32 {
    let px = s(base, pct);
    if px < SMALLEST { SMALLEST } else { px }
}

/// How far the shadow under a text lies at `pct` percent.
pub(super) const fn shadow(pct: u32) -> i32 {
    if pct < 220 { 1 } else { (pct / 110) as i32 }
}

/// The scale of the menu in percent for a picture `height` lines high: 100 at
/// about 920 lines, never under 95 nor over 275. `SUNSET_UI_PCT` (50 or more)
/// replaces it.
pub(super) fn ui_scale(height: u32) -> u32 {
    static OVER: OnceLock<Option<u32>> = OnceLock::new();
    let over = *OVER.get_or_init(|| std::env::var("SUNSET_UI_PCT").ok().and_then(|v| v.trim().parse().ok()));
    over.filter(|&pct| pct >= 50).map_or_else(|| (height * 117 / 1080).clamp(95, 275), |pct| pct.min(400))
}

/// The scale the box's measures are taken at for `pct` percent: under 73 the
/// text would not read, so its room is not made smaller either.
pub(super) const fn layout_scale(pct: u32) -> u32 {
    if pct < 73 { 73 } else { pct }
}

/// How thick a border is at `pct` percent.
pub(super) const fn border(pct: u32) -> u32 {
    if pct < 200 { 1 } else { pct / 100 }
}

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels_per_meter: i32,
    y_pels_per_meter: i32,
    clr_used: u32,
    clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colors: [u32; 1],
}

#[repr(C)]
struct GdiSize {
    cx: i32,
    cy: i32,
}

#[cfg_attr(not(sunset_linux), link(name = "gdi32"))]
unsafe extern "system" {
    fn CreateCompatibleDC(hdc: *mut c_void) -> *mut c_void;
    fn DeleteDC(hdc: *mut c_void) -> i32;
    fn CreateDIBSection(
        hdc: *mut c_void,
        info: *const BitmapInfo,
        usage: u32,
        bits: *mut *mut c_void,
        section: *mut c_void,
        offset: u32,
    ) -> *mut c_void;
    fn SelectObject(hdc: *mut c_void, object: *mut c_void) -> *mut c_void;
    fn DeleteObject(object: *mut c_void) -> i32;
    fn CreateFontW(
        height: i32,
        width: i32,
        escapement: i32,
        orientation: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strikeout: u32,
        charset: u32,
        out_precision: u32,
        clip_precision: u32,
        quality: u32,
        pitch_and_family: u32,
        face: *const u16,
    ) -> *mut c_void;
    fn SetBkMode(hdc: *mut c_void, mode: i32) -> i32;
    fn SetTextColor(hdc: *mut c_void, color: u32) -> u32;
    fn TextOutW(hdc: *mut c_void, x: i32, y: i32, text: *const u16, count: i32) -> i32;
    fn GetTextExtentPoint32W(hdc: *mut c_void, text: *const u16, count: i32, size: *mut GdiSize) -> i32;
    fn GetTextExtentExPointW(
        hdc: *mut c_void,
        text: *const u16,
        count: i32,
        room: i32,
        fit: *mut i32,
        widths: *mut i32,
        size: *mut GdiSize,
    ) -> i32;
    fn GetTextFaceW(hdc: *mut c_void, count: i32, face: *mut u16) -> i32;
    fn GdiFlush() -> i32;
}

const TRANSPARENT: i32 = 1;
const ANTIALIASED_QUALITY: u32 = 4;
const FW_NORMAL: i32 = 400;
const FW_BOLD: i32 = 700;
/// The smallest text drawn, in pixels.
const SMALLEST: u32 = 8;

fn wide(name: &str) -> Vec<u16> {
    name.encode_utf16().chain([0]).collect()
}

/// The host's name for the first of `families` it has (Wine has no
/// Bahnschrift and draws another face in its place).
fn installed(families: &[&str]) -> Vec<u16> {
    // SAFETY: a device context and fonts of our own, each deleted after its
    // test; every name is a terminated string that outlives its call.
    let found = unsafe {
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        if dc.is_null() {
            return wide(families[0]);
        }
        let found = families.iter().copied().find(|family| {
            let asked = wide(family);
            let font = CreateFontW(-16, 0, 0, 0, FW_NORMAL, 0, 0, 0, 1, 0, 0, 0, 0, asked.as_ptr());
            if font.is_null() {
                return false;
            }
            let old = SelectObject(dc, font);
            if old.is_null() {
                DeleteObject(font);
                return false;
            }
            let mut got = [0u16; 64];
            let len = GetTextFaceW(dc, got.len() as i32, got.as_mut_ptr());
            SelectObject(dc, old);
            DeleteObject(font);
            let len = usize::try_from(len).unwrap_or(0).min(got.len());
            let got = String::from_utf16_lossy(&got[..len]);
            got.trim_end_matches('\0').eq_ignore_ascii_case(family)
        });
        DeleteDC(dc);
        found
    };
    wide(found.unwrap_or(families[0]))
}

/// The face drawn for `name` on this host, looked up once.
fn host_face(name: &'static str) -> &'static [u16] {
    static UI_FACE: OnceLock<Vec<u16>> = OnceLock::new();
    static CJK_FACE: OnceLock<Vec<u16>> = OnceLock::new();
    static MONO_FACE: OnceLock<Vec<u16>> = OnceLock::new();
    match name {
        CJK => CJK_FACE.get_or_init(|| installed(&[CJK, "Microsoft YaHei"])),
        MONO => MONO_FACE.get_or_init(|| installed(&[MONO, "Courier New", "Lucida Console"])),
        _ => UI_FACE.get_or_init(|| installed(&[UI, "Tahoma"])),
    }
}

fn colorref((r, g, b): Rgb) -> u32 {
    u32::from(r) | (u32::from(g) << 8) | (u32::from(b) << 16)
}

/// A text as it is drawn: its face, its height in pixels, and whether it is bold.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Face {
    name: &'static str,
    px: u32,
    bold: bool,
}

impl Face {
    pub(super) const fn ui(px: u32, bold: bool) -> Face {
        Face { name: UI, px, bold }
    }

    pub(super) const fn mono(px: u32, bold: bool) -> Face {
        Face { name: MONO, px, bold }
    }

    /// Its height in pixels.
    pub(super) const fn px(self) -> u32 {
        self.px
    }

    fn for_text(self, text: &str) -> Face {
        if !text.is_ascii() && text.chars().any(|c| ('\u{3400}'..='\u{9fff}').contains(&c)) {
            Face { name: CJK, ..self }
        } else {
            self
        }
    }
}

/// `text` as UTF-16 with a terminating NUL.
fn utf16(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// `a` running into `b` by `t` (0 to 1).
pub(super) fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let m = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t.clamp(0.0, 1.0)).round() as u8;
    (m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

/// `colour` laid over the pixel `px` (blue, green, red, unused) by `alpha`.
fn over(px: &mut [u8], colour: Rgb, alpha: f32) {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let m = |old: u8, new: u8| (f32::from(old) + (f32::from(new) - f32::from(old)) * a).round() as u8;
    px[0] = m(px[0], colour.2);
    px[1] = m(px[1], colour.1);
    px[2] = m(px[2], colour.0);
    px[3] = 0xFF;
}

/// A picture in memory that GDI draws into: 32 bits a pixel (blue, green,
/// red, unused), the top row first.
pub(super) struct Canvas {
    hdc: *mut c_void,
    bitmap: *mut c_void,
    old_bitmap: *mut c_void,
    bits: *mut u8,
    pub(super) width: u32,
    pub(super) height: u32,
}

impl Canvas {
    pub(super) fn new(width: u32, height: u32) -> Option<Canvas> {
        if width == 0 || height == 0 {
            return None;
        }
        // SAFETY: a device context and a bitmap of our own, freed in `drop`;
        // the bitmap's memory is `width * height * 4` bytes for as long as
        // the bitmap lives.
        unsafe {
            let hdc = CreateCompatibleDC(std::ptr::null_mut());
            if hdc.is_null() {
                return None;
            }
            let info = BitmapInfo {
                header: BitmapInfoHeader {
                    size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                    width: width as i32,
                    // Negative: the top row first.
                    height: -(height as i32),
                    planes: 1,
                    bit_count: 32,
                    compression: 0,
                    size_image: 0,
                    x_pels_per_meter: 0,
                    y_pels_per_meter: 0,
                    clr_used: 0,
                    clr_important: 0,
                },
                colors: [0],
            };
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(hdc, &info, 0, &mut bits, std::ptr::null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                DeleteDC(hdc);
                return None;
            }
            let old_bitmap = SelectObject(hdc, bitmap);
            SetBkMode(hdc, TRANSPARENT);
            Some(Canvas { hdc, bitmap, old_bitmap, bits: bits.cast::<u8>(), width, height })
        }
    }

    fn pixels(&self) -> &[u8] {
        // SAFETY: the bitmap's memory (`new`); GDI has finished what it was asked to draw.
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts(self.bits, self.width as usize * self.height as usize * 4)
        }
    }

    fn pixels_mut(&mut self) -> &mut [u8] {
        // SAFETY: as `pixels`, and ours alone.
        unsafe {
            GdiFlush();
            std::slice::from_raw_parts_mut(self.bits, self.width as usize * self.height as usize * 4)
        }
    }

    pub(super) fn clear(&mut self, (r, g, b): Rgb) {
        let px = [b, g, r, 0xFF];
        for chunk in self.pixels_mut().chunks_exact_mut(4) {
            chunk.copy_from_slice(&px);
        }
    }

    /// Fills the pixels from `(x0, y0)` to before `(x1, y1)`, as far as they lie in the picture.
    pub(super) fn fill_rect(&mut self, x0: u32, y0: u32, x1: u32, y1: u32, (r, g, b): Rgb) {
        let (x0, x1) = (x0.min(self.width), x1.min(self.width));
        let (y0, y1) = (y0.min(self.height), y1.min(self.height));
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let w = self.width as usize;
        let px = [b, g, r, 0xFF];
        let buf = self.pixels_mut();
        for y in y0..y1 {
            let row = y as usize * w * 4;
            for chunk in buf[row + x0 as usize * 4..row + x1 as usize * 4].chunks_exact_mut(4) {
                chunk.copy_from_slice(&px);
            }
        }
    }

    /// A border `thickness` wide round the picture's first `height` rows.
    pub(super) fn stroke_border(&mut self, thickness: u32, height: u32, col: Rgb) {
        let t = thickness.max(1);
        let (w, h) = (self.width, height.min(self.height));
        self.fill_rect(0, 0, w, t, col);
        self.fill_rect(0, h.saturating_sub(t), w, h, col);
        self.fill_rect(0, 0, t, h, col);
        self.fill_rect(w.saturating_sub(t), 0, w, h, col);
    }

    /// The pixels from `x0` to `x1` and `y0` to `y1` (fractions of a pixel
    /// count, as far as they are covered), in a colour that runs from `left`
    /// to `right` across them and over what is there by `alpha_left` to
    /// `alpha_right`.
    pub(super) fn shade(&mut self, (x0, y0, x1, y1): (f32, f32, f32, f32), left: Rgb, right: Rgb, alpha_left: f32, alpha_right: f32) {
        let (w, h) = (self.width as i32, self.height as i32);
        let span = (x1 - x0).max(1.0);
        let buf = self.pixels_mut();
        for py in (y0.floor() as i32).max(0)..(y1.ceil() as i32).min(h) {
            let cover_y = ((py + 1) as f32).min(y1) - (py as f32).max(y0);
            for px in (x0.floor() as i32).max(0)..(x1.ceil() as i32).min(w) {
                let cover_x = ((px + 1) as f32).min(x1) - (px as f32).max(x0);
                let t = ((px as f32 + 0.5 - x0) / span).clamp(0.0, 1.0);
                let alpha =
                    (alpha_left + (alpha_right - alpha_left) * t) * cover_x.clamp(0.0, 1.0) * cover_y.clamp(0.0, 1.0);
                let at = (py * w + px) as usize * 4;
                over(&mut buf[at..at + 4], mix(left, right, t), alpha);
            }
        }
    }

    /// A rectangle with rounded corners of `radius` and smoothed edges, filled
    /// with a colour that runs from `left` to `right` across it (or only its
    /// outline, `line` wide), over what is there by `alpha`. In pixels.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn round_rect(
        &mut self,
        (x0, y0, x1, y1): (f32, f32, f32, f32),
        radius: f32,
        left: Rgb,
        right: Rgb,
        alpha: f32,
        line: Option<f32>,
    ) {
        let (w, h) = (self.width as i32, self.height as i32);
        let r = radius.min((x1 - x0) / 2.0).min((y1 - y0) / 2.0).max(0.0);
        let (cx, cy) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
        let (hx, hy) = ((x1 - x0) / 2.0 - r, (y1 - y0) / 2.0 - r);
        let span = (x1 - x0).max(1.0);
        let buf = self.pixels_mut();
        for py in ((y0.floor() as i32) - 1).max(0)..((y1.ceil() as i32) + 1).min(h) {
            for px in ((x0.floor() as i32) - 1).max(0)..((x1.ceil() as i32) + 1).min(w) {
                let (fx, fy) = (px as f32 + 0.5, py as f32 + 0.5);
                // How far outside the rounded rectangle the pixel's middle lies (negative: inside).
                let qx = (fx - cx).abs() - hx;
                let qy = (fy - cy).abs() - hy;
                let outside = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt() + qx.max(qy).min(0.0) - r;
                let inside = (0.5 - outside).clamp(0.0, 1.0);
                let cover = match line {
                    None => inside,
                    Some(l) => inside * (0.5 + outside + l).clamp(0.0, 1.0),
                };
                if cover > 0.0 {
                    let t = ((fx - x0) / span).clamp(0.0, 1.0);
                    let at = (py * w + px) as usize * 4;
                    over(&mut buf[at..at + 4], mix(left, right, t), cover * alpha);
                }
            }
        }
    }

    /// Runs `drawn` with `face` picked into the picture's device context.
    fn with_face<R>(&mut self, face: Face, drawn: impl FnOnce(*mut c_void) -> R) -> R {
        let name = host_face(face.name);
        let charset = if face.name == CJK { 134 } else { 0 }; // GB2312_CHARSET
        let px = face.px.max(SMALLEST);
        // SAFETY: a font of our own, picked for the call and deleted after it;
        // `name` is a terminated string that outlives the call.
        unsafe {
            let font = CreateFontW(
                -(px as i32),
                0,
                0,
                0,
                if face.bold { FW_BOLD } else { FW_NORMAL },
                0,
                0,
                0,
                charset,
                0,
                0,
                ANTIALIASED_QUALITY,
                0,
                name.as_ptr(),
            );
            let old = if font.is_null() { std::ptr::null_mut() } else { SelectObject(self.hdc, font) };
            let out = drawn(self.hdc);
            if !font.is_null() {
                SelectObject(self.hdc, old);
                DeleteObject(font);
            }
            out
        }
    }

    /// How wide and how high `text` is in `face`, in pixels.
    pub(super) fn text_size(&mut self, text: &str, face: Face) -> (i32, i32) {
        let measured = utf16(if text.is_empty() { "Hg" } else { text });
        let size = self.with_face(face.for_text(text), |hdc| {
            let mut size = GdiSize { cx: 0, cy: 0 };
            // SAFETY: the count excludes the terminating NUL; room for the answer.
            unsafe { GetTextExtentPoint32W(hdc, measured.as_ptr(), (measured.len() - 1) as i32, &mut size) };
            (size.cx, size.cy)
        });
        if text.is_empty() { (0, size.1) } else { size }
    }

    /// How wide `text` is in `face`, in pixels.
    pub(super) fn text_width(&mut self, text: &str, face: Face) -> i32 {
        if text.is_empty() { 0 } else { self.text_size(text, face).0 }
    }

    /// As much of `text` from its start as is at most `room` pixels wide in `face`.
    pub(super) fn fitted<'a>(&mut self, text: &'a str, face: Face, room: i32) -> &'a str {
        if text.is_empty() || room <= 0 {
            return "";
        }
        let selected = face.for_text(text);
        let units = utf16(text);
        let fit = self.with_face(selected, |hdc| {
            let mut fit = 0;
            let mut size = GdiSize { cx: 0, cy: 0 };
            // SAFETY: the count excludes the terminating NUL; both outputs have room.
            unsafe {
                GetTextExtentExPointW(
                    hdc,
                    units.as_ptr(),
                    (units.len() - 1) as i32,
                    room,
                    &mut fit,
                    std::ptr::null_mut(),
                    &mut size,
                );
            }
            fit.max(0) as usize
        });
        let mut left = fit;
        let end = text
            .char_indices()
            .find_map(|(at, c)| {
                let n = c.len_utf16();
                if n > left {
                    return Some(at);
                }
                left -= n;
                None
            })
            .unwrap_or(text.len());
        let prefix = &text[..end];
        // Clipping can remove the last CJK character and change the face used to draw.
        if prefix.len() < text.len() && selected != face.for_text(prefix) {
            return self.fitted(prefix, face, room);
        }
        prefix
    }

    /// Draws `text` with its middle at height `mid`, its left edge (or, with
    /// `from_right`, its right edge) at `x`. How wide it is.
    pub(super) fn text_mid(&mut self, x: i32, mid: i32, text: &str, face: Face, color: Rgb, from_right: bool) -> i32 {
        let (w, h) = self.text_size(text, face);
        let left = if from_right { x - w } else { x };
        if !text.is_empty() {
            let units = utf16(text);
            self.with_face(face.for_text(text), |hdc| {
                // SAFETY: the count excludes the terminating NUL; GDI clips to the picture.
                unsafe {
                    SetTextColor(hdc, colorref(color));
                    TextOutW(hdc, left, mid - h / 2, units.as_ptr(), (units.len() - 1) as i32);
                }
            });
        }
        w
    }

    /// Draws `text` with its upper left corner (or, with `from_right`, its
    /// upper right) at `(x, y)`, over a shadow `shadow` pixels down and right
    /// (none at 0).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn text_at(&mut self, x: i32, y: i32, text: &str, face: Face, color: Rgb, shadow: i32, from_right: bool) {
        if text.is_empty() {
            return;
        }
        let units = utf16(text);
        let count = (units.len() - 1) as i32;
        self.with_face(face.for_text(text), |hdc| {
            // SAFETY: the count excludes the terminating NUL; room for the
            // answer; GDI clips to the picture.
            unsafe {
                let x = if from_right {
                    let mut size = GdiSize { cx: 0, cy: 0 };
                    GetTextExtentPoint32W(hdc, units.as_ptr(), count, &mut size);
                    x - size.cx
                } else {
                    x
                };
                if shadow > 0 {
                    SetTextColor(hdc, colorref(theme::SHADOW));
                    TextOutW(hdc, x + shadow, y + shadow, units.as_ptr(), count);
                }
                SetTextColor(hdc, colorref(color));
                TextOutW(hdc, x, y, units.as_ptr(), count);
            }
        });
    }

    /// The picture as the overlay copies it: RGB, the top row first.
    pub(super) fn picture(&self) -> Picture {
        let pixels = self.pixels().chunks_exact(4).map(|p| [p[2], p[1], p[0]]).collect();
        Picture { width: self.width, height: self.height, pixels, rgba: None }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: the objects `new` made, given back in the order they were taken.
        unsafe {
            SelectObject(self.hdc, self.old_bitmap);
            DeleteObject(self.bitmap);
            DeleteDC(self.hdc);
        }
    }
}
