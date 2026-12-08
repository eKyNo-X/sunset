//! GDI, as far as Sunset uses it: memory device contexts and bitmaps are
//! real (a DIB section's bits are memory Sunset draws into itself:
//! `sunset_gpu::host::font`'s canvas fills its boxes and gradients by hand),
//! brushes fill memory bitmaps (`FillRect`, `FrameRect`), `BitBlt` copies
//! between them, and text is drawn, measured and outlined with installed
//! fonts (`crate::text`): the F1 menu, the F3 panel and the start's notice
//! write their words with `TextOutW`, the key caps' labels take glyph
//! outlines (`GetGlyphOutlineW`, GDI's native format).
//!
//! Drawing on a window's device context (`GetDC`, `BeginPaint`) reaches no
//! screen: the preload window (`apps/sunset/src/preload_ui.rs`) stays blank.
//! Windows here present through swap chains only.

#![allow(non_snake_case)]
#![allow(clippy::not_unsafe_ptr_arg_deref)]
#![allow(clippy::too_many_arguments)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

use windows_sys::Win32::Foundation::{COLORREF, HANDLE, HWND, RECT, SIZE};
use windows_sys::Win32::Graphics::Gdi::{
    BITMAPINFO, DIB_USAGE, DRAW_TEXT_FORMAT, GET_GLYPH_OUTLINE_FORMAT, GET_STOCK_OBJECT_FLAGS, GLYPHMETRICS, HBITMAP, HBRUSH, HDC, HFONT,
    HGDIOBJ, MAT2, ROP_CODE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{HICON, ICONINFO};
use windows_sys::core::{BOOL, PCWSTR, PWSTR};

struct Bitmap {
    width: i32,
    height: i32,
    /// Bytes per row (4-byte aligned).
    stride: usize,
    bits_per_pixel: u16,
    /// Top row first.
    top_down: bool,
    pixels: Box<[u8]>,
}

struct Font {
    request: crate::text::Request,
}

struct Dc {
    window: usize,
    bitmap: usize,
    font: usize,
    brush: usize,
    text_colour: COLORREF,
    background_colour: COLORREF,
    background_mode: i32,
}

enum Object {
    Dc(Dc),
    Bitmap(Bitmap),
    Font(Font),
    Brush(COLORREF),
}

static OBJECTS: OnceLock<Mutex<HashMap<usize, Object>>> = OnceLock::new();
static NEXT: AtomicUsize = AtomicUsize::new(0x0080_0000);

/// Stock objects (`GetStockObject(i)`) are `STOCK + i`, never freed.
const STOCK: usize = 0x0090_0000;
const STOCK_COUNT: usize = 20;
const WHITE_BRUSH: usize = 0;
const BLACK_BRUSH: usize = 4;
const SYSTEM_FONT: usize = 13;
const DEFAULT_BITMAP: usize = 19;

fn objects() -> MutexGuard<'static, HashMap<usize, Object>> {
    OBJECTS.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner())
}

fn insert(object: Object) -> usize {
    let handle = NEXT.fetch_add(4, Ordering::Relaxed);
    objects().insert(handle, object);
    handle
}

fn is_stock(handle: usize) -> bool {
    (STOCK..STOCK + STOCK_COUNT).contains(&handle)
}

fn new_dc(window: usize) -> HDC {
    insert(Object::Dc(Dc {
        window,
        bitmap: STOCK + DEFAULT_BITMAP,
        font: STOCK + SYSTEM_FONT,
        brush: STOCK + WHITE_BRUSH,
        text_colour: 0,
        background_colour: 0x00ff_ffff,
        background_mode: 2, // OPAQUE
    })) as HDC
}

/// A device context for drawing on window `hwnd` (`BeginPaint`, `GetDC`).
pub fn window_dc(hwnd: usize) -> HDC {
    new_dc(hwnd)
}

/// Gives a window's device context back.
pub fn release_dc(dc: HDC) {
    let mut all = objects();
    if matches!(all.get(&(dc as usize)), Some(Object::Dc(_))) {
        all.remove(&(dc as usize));
    }
}

fn with_dc<R>(dc: HDC, f: impl FnOnce(&mut Dc) -> R) -> Option<R> {
    match objects().get_mut(&(dc as usize)) {
        Some(Object::Dc(d)) => Some(f(d)),
        _ => None,
    }
}

/// What `dc`'s font was asked as (the stock system font if none was picked).
fn font_request(dc: HDC) -> crate::text::Request {
    let all = objects();
    let font = match all.get(&(dc as usize)) {
        Some(Object::Dc(d)) => d.font,
        _ => 0,
    };
    match all.get(&font) {
        Some(Object::Font(f)) => f.request.clone(),
        _ => crate::text::Request { height: 16, width: 0, weight: 700, italic: false, charset: 0, face: "System".into() },
    }
}

/// The drawn font of `dc`.
fn dc_font(dc: HDC) -> Option<std::sync::Arc<crate::text::Sized>> {
    crate::text::sized(&font_request(dc))
}

fn new_bitmap(width: i32, height: i32, bits_per_pixel: u16, top_down: bool) -> Option<Bitmap> {
    if width <= 0 || height <= 0 || width > 32768 || height > 32768 || bits_per_pixel == 0 || bits_per_pixel > 32 {
        return None;
    }
    let stride = (width as usize * bits_per_pixel as usize).div_ceil(32) * 4;
    Some(Bitmap { width, height, stride, bits_per_pixel, top_down, pixels: vec![0u8; stride * height as usize].into_boxed_slice() })
}

#[unsafe(no_mangle)]
pub extern "system" fn CreateCompatibleDC(_dc: HDC) -> HDC {
    new_dc(0)
}

#[unsafe(no_mangle)]
pub extern "system" fn DeleteDC(dc: HDC) -> BOOL {
    let mut all = objects();
    match all.get(&(dc as usize)) {
        Some(Object::Dc(_)) => {
            all.remove(&(dc as usize));
            1
        }
        _ => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn GetDC(hwnd: HWND) -> HDC {
    new_dc(hwnd as usize)
}

#[unsafe(no_mangle)]
pub extern "system" fn ReleaseDC(_hwnd: HWND, dc: HDC) -> i32 {
    release_dc(dc);
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn CreateDIBSection(_dc: HDC, info: *const BITMAPINFO, _usage: DIB_USAGE, bits: *mut *mut c_void, _section: HANDLE, _offset: u32) -> HBITMAP {
    // SAFETY: the caller's bitmap description.
    let Some(info) = (unsafe { info.as_ref() }) else { return std::ptr::null_mut() };
    let header = &info.bmiHeader;
    let Some(mut bitmap) = new_bitmap(header.biWidth, header.biHeight.abs(), header.biBitCount, header.biHeight < 0) else {
        return std::ptr::null_mut();
    };
    let address = bitmap.pixels.as_mut_ptr();
    let handle = insert(Object::Bitmap(bitmap));
    if !bits.is_null() {
        // SAFETY: the caller's out-pointer; the pixels live until DeleteObject
        // (a boxed slice never moves).
        unsafe { *bits = address.cast() };
    }
    handle as HBITMAP
}

#[unsafe(no_mangle)]
pub extern "system" fn CreateBitmap(width: i32, height: i32, _planes: u32, bits_per_pixel: u32, bits: *const c_void) -> HBITMAP {
    let Some(mut bitmap) = new_bitmap(width, height, bits_per_pixel as u16, true) else { return std::ptr::null_mut() };
    if !bits.is_null() {
        // CreateBitmap's rows are WORD-aligned.
        let row = (width as usize * bits_per_pixel as usize).div_ceil(16) * 2;
        for y in 0..height as usize {
            let n = row.min(bitmap.stride);
            // SAFETY: the caller's bits hold `height` rows of `row` bytes.
            let source = unsafe { std::slice::from_raw_parts(bits.cast::<u8>().add(y * row), n) };
            bitmap.pixels[y * bitmap.stride..y * bitmap.stride + n].copy_from_slice(source);
        }
    }
    insert(Object::Bitmap(bitmap)) as HBITMAP
}

#[unsafe(no_mangle)]
pub extern "system" fn CreateCompatibleBitmap(_dc: HDC, width: i32, height: i32) -> HBITMAP {
    new_bitmap(width, height, 32, true).map_or(std::ptr::null_mut(), |b| insert(Object::Bitmap(b)) as HBITMAP)
}

#[unsafe(no_mangle)]
pub extern "system" fn CreateSolidBrush(colour: COLORREF) -> HBRUSH {
    insert(Object::Brush(colour)) as HBRUSH
}

#[unsafe(no_mangle)]
pub extern "system" fn CreateFontW(
    height: i32,
    width: i32,
    _escapement: i32,
    _orientation: i32,
    weight: i32,
    italic: u32,
    _underline: u32,
    _strikeout: u32,
    charset: u32,
    _out_precision: u32,
    _clip_precision: u32,
    _quality: u32,
    _pitch_and_family: u32,
    face: PCWSTR,
) -> HFONT {
    let face = String::from_utf16_lossy(&crate::window::wide(face));
    let request = crate::text::Request {
        height,
        width: width.max(0),
        weight: if weight <= 0 { 400 } else { weight },
        italic: italic != 0,
        charset,
        face: if face.is_empty() { "Segoe UI".into() } else { face },
    };
    insert(Object::Font(Font { request })) as HFONT
}

#[unsafe(no_mangle)]
pub extern "system" fn GetStockObject(index: GET_STOCK_OBJECT_FLAGS) -> HGDIOBJ {
    if (index as usize) < STOCK_COUNT { (STOCK + index as usize) as HGDIOBJ } else { std::ptr::null_mut() }
}

#[unsafe(no_mangle)]
pub extern "system" fn SelectObject(dc: HDC, object: HGDIOBJ) -> HGDIOBJ {
    let handle = object as usize;
    let mut all = objects();
    let kind = if is_stock(handle) {
        match handle - STOCK {
            i if i <= BLACK_BRUSH + 1 => 2, // the stock brushes
            10..=17 => 1,                   // the stock fonts
            DEFAULT_BITMAP => 0,
            _ => return std::ptr::null_mut(),
        }
    } else {
        match all.get(&handle) {
            Some(Object::Bitmap(_)) => 0,
            Some(Object::Font(_)) => 1,
            Some(Object::Brush(_)) => 2,
            _ => return std::ptr::null_mut(),
        }
    };
    match all.get_mut(&(dc as usize)) {
        Some(Object::Dc(d)) => {
            let slot = match kind {
                0 => &mut d.bitmap,
                1 => &mut d.font,
                _ => &mut d.brush,
            };
            std::mem::replace(slot, handle) as HGDIOBJ
        }
        _ => std::ptr::null_mut(),
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn DeleteObject(object: HGDIOBJ) -> BOOL {
    let handle = object as usize;
    if is_stock(handle) {
        return 1;
    }
    let mut all = objects();
    match all.get(&handle) {
        Some(Object::Bitmap(_) | Object::Font(_) | Object::Brush(_)) => {
            all.remove(&handle);
            1
        }
        _ => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn SetBkMode(dc: HDC, mode: i32) -> i32 {
    with_dc(dc, |d| std::mem::replace(&mut d.background_mode, mode)).unwrap_or(0)
}

#[unsafe(no_mangle)]
pub extern "system" fn SetTextColor(dc: HDC, colour: COLORREF) -> COLORREF {
    with_dc(dc, |d| std::mem::replace(&mut d.text_colour, colour)).unwrap_or(0xffff_ffff) // CLR_INVALID
}

#[unsafe(no_mangle)]
pub extern "system" fn GdiFlush() -> BOOL {
    1
}

fn brush_colour(all: &HashMap<usize, Object>, brush: usize) -> Option<COLORREF> {
    if is_stock(brush) {
        return match brush - STOCK {
            0 => Some(0x00ff_ffff),
            1 => Some(0x00c0_c0c0),
            2 => Some(0x0080_8080),
            3 => Some(0x0040_4040),
            4 => Some(0),
            _ => None,
        };
    }
    match all.get(&brush) {
        Some(Object::Brush(c)) => Some(*c),
        _ => None,
    }
}

/// Fills `rect` of `dc`'s 32-bit bitmap with `colour` (COLORREF: 0x00BBGGRR).
fn fill(dc: HDC, rect: RECT, colour: COLORREF) {
    let mut all = objects();
    let Some(Object::Dc(d)) = all.get(&(dc as usize)) else { return };
    let bitmap = d.bitmap;
    let Some(Object::Bitmap(b)) = all.get_mut(&bitmap) else { return };
    if b.bits_per_pixel != 32 {
        return;
    }
    let pixel = [(colour >> 16) as u8, (colour >> 8) as u8, colour as u8, 0xff];
    let (x0, x1) = (rect.left.clamp(0, b.width) as usize, rect.right.clamp(0, b.width) as usize);
    let (y0, y1) = (rect.top.clamp(0, b.height), rect.bottom.clamp(0, b.height));
    for y in y0..y1 {
        let row = if b.top_down { y } else { b.height - 1 - y } as usize * b.stride;
        for x in x0..x1 {
            b.pixels[row + x * 4..row + x * 4 + 4].copy_from_slice(&pixel);
        }
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn FillRect(dc: HDC, rect: *const RECT, brush: HBRUSH) -> i32 {
    // SAFETY: the caller's rectangle.
    let Some(&rect) = (unsafe { rect.as_ref() }) else { return 0 };
    let Some(colour) = brush_colour(&objects(), brush as usize) else { return 0 };
    fill(dc, rect, colour);
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn FrameRect(dc: HDC, rect: *const RECT, brush: HBRUSH) -> i32 {
    // SAFETY: the caller's rectangle.
    let Some(&r) = (unsafe { rect.as_ref() }) else { return 0 };
    let Some(colour) = brush_colour(&objects(), brush as usize) else { return 0 };
    for side in [
        RECT { left: r.left, top: r.top, right: r.right, bottom: r.top + 1 },
        RECT { left: r.left, top: r.bottom - 1, right: r.right, bottom: r.bottom },
        RECT { left: r.left, top: r.top, right: r.left + 1, bottom: r.bottom },
        RECT { left: r.right - 1, top: r.top, right: r.right, bottom: r.bottom },
    ] {
        fill(dc, side, colour);
    }
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn BitBlt(dst: HDC, x: i32, y: i32, cx: i32, cy: i32, src: HDC, x1: i32, y1: i32, _rop: ROP_CODE) -> BOOL {
    let mut all = objects();
    let bitmap_of = |all: &HashMap<usize, Object>, dc: HDC| match all.get(&(dc as usize)) {
        Some(Object::Dc(d)) if d.window == 0 => Some(d.bitmap),
        _ => None,
    };
    let (Some(to), Some(from)) = (bitmap_of(&all, dst), bitmap_of(&all, src)) else {
        // A window's device context: nothing reaches the screen here.
        return 1;
    };
    let copied: Option<Vec<(usize, Vec<u8>)>> = match all.get(&from) {
        Some(Object::Bitmap(s)) if s.bits_per_pixel == 32 => Some(
            (0..cy.max(0))
                .filter_map(|row| {
                    let sy = y1 + row;
                    if sy < 0 || sy >= s.height || x1 < 0 {
                        return None;
                    }
                    let start = if s.top_down { sy } else { s.height - 1 - sy } as usize * s.stride + x1 as usize * 4;
                    let n = (cx.max(0) as usize).min((s.width - x1).max(0) as usize) * 4;
                    Some((row as usize, s.pixels[start..start + n].to_vec()))
                })
                .collect(),
        ),
        _ => None,
    };
    let (Some(rows), Some(Object::Bitmap(d))) = (copied, all.get_mut(&to)) else { return 1 };
    if d.bits_per_pixel != 32 || x < 0 {
        return 1;
    }
    for (row, bytes) in rows {
        let dy = y + row as i32;
        if dy < 0 || dy >= d.height {
            continue;
        }
        let start = if d.top_down { dy } else { d.height - 1 - dy } as usize * d.stride + x as usize * 4;
        let n = bytes.len().min(((d.width - x).max(0) as usize) * 4);
        d.pixels[start..start + n].copy_from_slice(&bytes[..n]);
    }
    1
}

/// `count` UTF-16 units of `text` (all of it up to its NUL when negative).
fn units(text: PCWSTR, count: i32) -> Vec<u16> {
    if text.is_null() {
        return Vec::new();
    }
    if count < 0 {
        return crate::window::wide(text);
    }
    // SAFETY: the caller's string holds `count` units.
    unsafe { std::slice::from_raw_parts(text, count as usize) }.to_vec()
}

/// Runs `draw` on `dc`'s memory bitmap, if it is a 32-bit one.
fn with_target<R>(dc: HDC, draw: impl FnOnce(&mut crate::text::Target, &Dc) -> R) -> Option<R> {
    let mut all = objects();
    let (bitmap, state) = match all.get(&(dc as usize)) {
        Some(Object::Dc(d)) => (d.bitmap, Dc { ..*d }),
        _ => return None,
    };
    let Some(Object::Bitmap(b)) = all.get_mut(&bitmap) else { return None };
    if b.bits_per_pixel != 32 {
        return None;
    }
    let mut target = crate::text::Target { pixels: &mut b.pixels, width: b.width, height: b.height, stride: b.stride, top_down: b.top_down };
    Some(draw(&mut target, &state))
}

#[unsafe(no_mangle)]
pub extern "system" fn TextOutW(dc: HDC, x: i32, y: i32, text: PCWSTR, count: i32) -> BOOL {
    if with_dc(dc, |_| ()).is_none() {
        return 0;
    }
    let text = units(text, count);
    let Some(font) = dc_font(dc) else { return 1 };
    with_target(dc, |target, state| {
        if state.background_mode == 2 {
            // OPAQUE: the text's cell in the background colour first.
            let width = font.width(&text);
            let c = state.background_colour;
            let bg = [(c >> 16) as u8, (c >> 8) as u8, c as u8];
            for row in y.max(0)..(y + font.height).min(target.height) {
                for column in x.max(0)..(x + width).min(target.width) {
                    let at = if target.top_down { row } else { target.height - 1 - row } as usize * target.stride + column as usize * 4;
                    if let Some(px) = target.pixels.get_mut(at..at + 3) {
                        px.copy_from_slice(&bg);
                    }
                }
            }
        }
        font.draw(target, x, y, &text, state.text_colour);
    });
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn GetTextExtentPoint32W(dc: HDC, text: PCWSTR, count: i32, size: *mut SIZE) -> BOOL {
    let text = units(text, count);
    let (cx, cy) = dc_font(dc).map_or((0, 16), |f| (f.width(&text), f.height));
    // SAFETY: the caller's size.
    match unsafe { size.as_mut() } {
        Some(out) => {
            *out = SIZE { cx, cy };
            1
        }
        None => 0,
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn GetTextExtentExPointW(dc: HDC, text: PCWSTR, count: i32, max_extent: i32, fit: *mut i32, widths: *mut i32, size: *mut SIZE) -> BOOL {
    let text = units(text, count);
    let Some(font) = dc_font(dc) else { return 0 };
    let partial = font.widths(&text);
    // SAFETY: the caller's outputs; `widths` holds `count` entries when given.
    unsafe {
        if !widths.is_null() {
            for (i, w) in partial.iter().enumerate() {
                *widths.add(i) = *w;
            }
        }
        if !fit.is_null() {
            *fit = partial.iter().take_while(|&&w| w <= max_extent).count() as i32;
        }
        if let Some(out) = size.as_mut() {
            *out = SIZE { cx: partial.last().copied().unwrap_or(0), cy: font.height };
        }
    }
    1
}

#[unsafe(no_mangle)]
pub extern "system" fn GetTextFaceW(dc: HDC, count: i32, name: PWSTR) -> i32 {
    if with_dc(dc, |_| ()).is_none() {
        return 0;
    }
    // The face asked for: an installed stand-in draws it (crate::text).
    let face: Vec<u16> = font_request(dc).face.encode_utf16().collect();
    if name.is_null() || count <= 0 {
        return face.len() as i32 + 1;
    }
    let n = face.len().min(count as usize - 1);
    // SAFETY: the caller's buffer of `count` characters.
    unsafe {
        std::ptr::copy_nonoverlapping(face.as_ptr(), name, n);
        *name.add(n) = 0;
    }
    n as i32
}

const DT_CENTER: u32 = 0x1;
const DT_RIGHT: u32 = 0x2;
const DT_VCENTER: u32 = 0x4;
const DT_BOTTOM: u32 = 0x8;
const DT_CALCRECT: u32 = 0x400;

#[unsafe(no_mangle)]
pub extern "system" fn DrawTextW(dc: HDC, text: PCWSTR, count: i32, rect: *mut RECT, format: DRAW_TEXT_FORMAT) -> i32 {
    let text = units(text, count);
    let Some(font) = dc_font(dc) else { return 0 };
    let width = font.width(&text);
    // SAFETY: the caller's rectangle.
    let Some(r) = (unsafe { rect.as_mut() }) else { return font.height };
    if format & DT_CALCRECT != 0 {
        r.right = r.left + width;
        r.bottom = r.top + font.height;
        return font.height;
    }
    let x = if format & DT_CENTER != 0 {
        r.left + (r.right - r.left - width) / 2
    } else if format & DT_RIGHT != 0 {
        r.right - width
    } else {
        r.left
    };
    let y = if format & DT_VCENTER != 0 {
        r.top + (r.bottom - r.top - font.height) / 2
    } else if format & DT_BOTTOM != 0 {
        r.bottom - font.height
    } else {
        r.top
    };
    let colour = with_dc(dc, |d| d.text_colour).unwrap_or(0);
    with_target(dc, |target, _| font.draw(target, x, y, &text, colour));
    font.height
}

const GGO_METRICS: u32 = 0;
const GGO_NATIVE: u32 = 2;
const GGO_GLYPH_INDEX: u32 = 0x80;
const GGI_MARK_NONEXISTING_GLYPHS: u32 = 1;
const GDI_ERROR: u32 = u32::MAX;

#[unsafe(no_mangle)]
pub extern "system" fn GetGlyphIndicesW(dc: HDC, text: PCWSTR, count: i32, indices: *mut u16, flags: u32) -> u32 {
    if text.is_null() || indices.is_null() || count < 0 {
        return GDI_ERROR;
    }
    let font = dc_font(dc);
    let missing = if flags & GGI_MARK_NONEXISTING_GLYPHS != 0 { 0xffff } else { 0 };
    // SAFETY: the caller's arrays of `count` entries.
    let units = unsafe { std::slice::from_raw_parts(text, count as usize) };
    for (i, &unit) in units.iter().enumerate() {
        let index = char::from_u32(u32::from(unit)).and_then(|c| font.as_ref()?.glyph_index(c)).unwrap_or(missing);
        // SAFETY: as above.
        unsafe { *indices.add(i) = index };
    }
    count as u32
}

#[unsafe(no_mangle)]
pub extern "system" fn GetGlyphOutlineW(dc: HDC, character: u32, format: GET_GLYPH_OUTLINE_FORMAT, metrics: *mut GLYPHMETRICS, size: u32, buffer: *mut c_void, _matrix: *const MAT2) -> u32 {
    // The identity transform is the one Sunset gives (sunset_game::prompts::font).
    let kind = format & 0x7f & !0x40;
    if kind != GGO_NATIVE && kind != GGO_METRICS {
        return GDI_ERROR;
    }
    let Some(font) = dc_font(dc) else { return GDI_ERROR };
    let Some((outline, m)) = font.outline(character, format & GGO_GLYPH_INDEX != 0) else { return GDI_ERROR };
    // SAFETY: the caller's metrics.
    if let Some(out) = unsafe { metrics.as_mut() } {
        *out = GLYPHMETRICS {
            gmBlackBoxX: m.black_box.0,
            gmBlackBoxY: m.black_box.1,
            gmptGlyphOrigin: windows_sys::Win32::Foundation::POINT { x: m.origin.0, y: m.origin.1 },
            gmCellIncX: m.advance as i16,
            gmCellIncY: 0,
        };
    }
    if kind == GGO_METRICS {
        return 1;
    }
    let needed = outline.len() as u32;
    if buffer.is_null() || size == 0 {
        return needed;
    }
    if size < needed {
        return GDI_ERROR;
    }
    // SAFETY: the caller's buffer of `size` bytes.
    unsafe { std::ptr::copy_nonoverlapping(outline.as_ptr(), buffer.cast::<u8>(), outline.len()) };
    needed
}

/// Icons made from bitmaps are accepted (the window icon is the compositor's
/// business under Wayland); the handle is only ever given back to us.
#[unsafe(no_mangle)]
pub extern "system" fn CreateIconIndirect(info: *const ICONINFO) -> HICON {
    if info.is_null() {
        return std::ptr::null_mut();
    }
    insert(Object::Brush(0)) as HICON
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::Graphics::Gdi::BITMAPINFOHEADER;

    /// The canvas `sunset_gpu::host::font` makes: a 32-bit top-down DIB
    /// section in a memory DC; the bits are writable memory, brushes fill
    /// it, and BitBlt copies between two of them.
    #[test]
    fn dib_sections_are_memory_that_brushes_fill_and_bitblt_copies() {
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        assert!(!dc.is_null());
        // SAFETY: an all-zero BITMAPINFO is valid; the fields used are set.
        let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
        info.bmiHeader = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: 4, biHeight: -2, biPlanes: 1, biBitCount: 32, ..info.bmiHeader };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bitmap = CreateDIBSection(dc, &info, 0, &mut bits, std::ptr::null_mut(), 0);
        assert!(!bitmap.is_null() && !bits.is_null());
        // SAFETY: 4 x 2 pixels of 4 bytes.
        unsafe { *bits.cast::<u8>().add(4 * 4) = 9 };
        let old = SelectObject(dc, bitmap);
        assert_eq!(old as usize, STOCK + DEFAULT_BITMAP);
        let brush = CreateSolidBrush(0x0011_2233);
        assert_eq!(FillRect(dc, &RECT { left: 1, top: 0, right: 2, bottom: 1 }, brush), 1);
        // SAFETY: as above.
        let px = unsafe { std::slice::from_raw_parts(bits.cast::<u8>(), 32) };
        assert_eq!(&px[4..8], &[0x11, 0x22, 0x33, 0xff], "blue, green, red, then alpha");
        assert_eq!(px[16], 9, "the second row is the caller's");
        let other = CreateCompatibleDC(std::ptr::null_mut());
        let copy = CreateCompatibleBitmap(other, 4, 2);
        SelectObject(other, copy);
        assert_eq!(BitBlt(other, 0, 0, 4, 2, dc, 0, 0, 0x00cc_0020), 1);
        let mut size = SIZE { cx: 0, cy: 0 };
        let font = CreateFontW(-20, 0, 0, 0, 400, 0, 0, 0, 0, 0, 0, 0, 0, std::ptr::null());
        SelectObject(dc, font);
        assert_eq!(GetTextExtentPoint32W(dc, [0x41u16, 0x42].as_ptr(), 2, &mut size), 1);
        let mut face = [0u16; 16];
        let n = GetTextFaceW(dc, 16, face.as_mut_ptr());
        assert_eq!(String::from_utf16_lossy(&face[..n as usize]), "Segoe UI", "the face asked for");
        SelectObject(dc, old);
        assert_eq!(DeleteObject(bitmap), 1);
        assert_eq!(DeleteObject(brush), 1);
        assert_eq!(DeleteDC(dc), 1);
        assert_eq!(DeleteDC(other), 1);
        assert_eq!(DeleteObject(GetStockObject(4)), 1, "stock objects stay");
    }

    /// `sunset_gpu::host::font`'s own test (`text_is_drawn_and_measured`),
    /// through these calls: Consolas at 16 pixels measures "HELLO 123" as
    /// wide as it draws it, every character as wide, bold too; the fit count
    /// cuts at the last character that fits; the text lights pixels only
    /// where it was put, some in its full colour. Needs an installed font.
    #[test]
    fn sunset_s_canvas_text_test_holds() {
        let wide = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
        let face: Vec<u16> = "Consolas\0".encode_utf16().collect();
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        // SAFETY: an all-zero BITMAPINFO is valid; the fields used are set.
        let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
        info.bmiHeader = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: 200, biHeight: -40, biPlanes: 1, biBitCount: 32, ..info.bmiHeader };
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bitmap = CreateDIBSection(dc, &info, 0, &mut bits, std::ptr::null_mut(), 0);
        let old_bitmap = SelectObject(dc, bitmap);
        let font = |weight| CreateFontW(-16, 0, 0, 0, weight, 0, 0, 0, 0, 0, 0, 4, 0, face.as_ptr());
        let (regular, bold) = (font(400), font(700));
        SelectObject(dc, regular);
        if crate::text::sized(&font_request(dc)).is_none() {
            eprintln!("no monospaced font installed: nothing to draw");
            return;
        }
        let width = |f: HFONT, text: &str| {
            SelectObject(dc, f);
            let mut size = SIZE { cx: 0, cy: 0 };
            let t = wide(text);
            GetTextExtentPoint32W(dc, t.as_ptr(), t.len() as i32, &mut size);
            size.cx
        };
        let w = width(regular, "HELLO 123");
        assert!(w > 40 && w < 120, "{w}");
        assert_eq!(width(regular, "MMMMM"), width(regular, "iiiii"));
        assert_eq!(width(bold, "MMMMM"), width(regular, "MMMMM"));
        SelectObject(dc, regular);
        let text = wide("HELLO 123");
        let (mut fit, mut size) = (0, SIZE { cx: 0, cy: 0 });
        GetTextExtentExPointW(dc, text.as_ptr(), text.len() as i32, w - 1, &mut fit, std::ptr::null_mut(), &mut size);
        assert_eq!((fit, size.cx), (8, w));
        let background = [28u8, 13, 17, 0xff]; // theme::BG (17, 13, 28) as blue, green, red
        // SAFETY: 200 x 40 pixels of 4 bytes.
        let px = unsafe { std::slice::from_raw_parts_mut(bits.cast::<u8>(), 200 * 40 * 4) };
        for p in px.chunks_exact_mut(4) {
            p.copy_from_slice(&background);
        }
        SetBkMode(dc, 1); // TRANSPARENT
        SetTextColor(dc, 0x00f4_e2e8); // theme::TEXT (232, 226, 244)
        assert_eq!(TextOutW(dc, 10, 10, text.as_ptr(), text.len() as i32), 1);
        let lit = |x0: i32, x1: i32| (x0..x1).any(|x| (0..40).any(|y| px[(y * 200 + x) as usize * 4..][..4] != background));
        assert!(lit(10, 10 + w));
        assert!(!lit(0, 10) && !lit(11 + w, 200));
        assert!(px.chunks_exact(4).any(|p| p == [0xf4, 0xe2, 0xe8, 0xff]), "no pixel of the full colour");
        SelectObject(dc, old_bitmap);
        DeleteObject(regular);
        DeleteObject(bold);
        DeleteObject(bitmap);
        DeleteDC(dc);
    }

    /// `sunset_game::prompts::font`'s use: Segoe UI bold at 1024 pixels, the
    /// glyph index of a character (missing ones marked), then its native
    /// outline asked twice (size, bytes): polygons of lines and quadratic
    /// splines only, each record inside its polygon. Needs an installed font.
    #[test]
    fn native_outlines_parse_as_sunset_game_reads_them() {
        let face: Vec<u16> = "Segoe UI\0".encode_utf16().collect();
        let dc = CreateCompatibleDC(std::ptr::null_mut());
        let font = CreateFontW(-1024, 0, 0, 0, 700, 0, 0, 0, 1, 0, 0, 0, 0, face.as_ptr());
        SelectObject(dc, font);
        if crate::text::sized(&font_request(dc)).is_none() {
            eprintln!("no installed font: nothing to outline");
            return;
        }
        let mut index = 0u16;
        assert_eq!(GetGlyphIndicesW(dc, &u16::from(b'R'), 1, &mut index, GGI_MARK_NONEXISTING_GLYPHS), 1);
        assert_ne!(index, 0xffff);
        let missing = 0xe000u16; // a private-use character no stand-in has
        let mut none = 0u16;
        GetGlyphIndicesW(dc, &missing, 1, &mut none, GGI_MARK_NONEXISTING_GLYPHS);
        assert_eq!(none, 0xffff);
        // SAFETY: zeroed metrics and an identity matrix are valid inputs.
        let (mut metrics, identity): (GLYPHMETRICS, MAT2) = unsafe { (std::mem::zeroed(), std::mem::zeroed()) };
        let format = GGO_NATIVE | 0x100; // GGO_UNHINTED
        let size = GetGlyphOutlineW(dc, u32::from(b'R'), format, &mut metrics, 0, std::ptr::null_mut(), &identity);
        assert!(size != GDI_ERROR && size > 16, "{size}");
        let mut bytes = vec![0u8; size as usize];
        assert_eq!(GetGlyphOutlineW(dc, u32::from(b'R'), format, &mut metrics, size, bytes.as_mut_ptr().cast(), &identity), size);
        assert!(metrics.gmCellIncX > 400 && metrics.gmBlackBoxY > 600, "{} {}", metrics.gmCellIncX, metrics.gmBlackBoxY);
        let (word, long) = (|at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]), |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()));
        let (mut at, mut polygons) = (0usize, 0);
        while at < bytes.len() {
            let end = at + long(at) as usize;
            assert!(end <= bytes.len() && end >= at + 16);
            assert_eq!(long(at + 4), 24, "TT_POLYGON_TYPE");
            let mut record = at + 16;
            while record < end {
                let (kind, count) = (word(record), word(record + 2) as usize);
                assert!(kind == 1 || kind == 2, "only lines and quadratic splines");
                record += 4 + count * 8;
            }
            assert_eq!(record, end);
            at = end;
            polygons += 1;
        }
        assert!(polygons >= 2, "R has an outside and a hole");
        DeleteObject(font);
        DeleteDC(dc);
    }
}
