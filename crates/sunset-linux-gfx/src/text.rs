//! Text for GDI (`crate::gdi`): the fonts Sunset asks for by Windows name,
//! drawn with installed Linux fonts by a pure-Rust rasteriser (ab_glyph on
//! ttf-parser), measured and outlined as GDI does.
//!
//! What Sunset asks of it: the F1 menu, the F3 panel, the start's notice
//! and the advisor draw their words with `TextOutW` into a 32-bit DIB
//! section, after measuring them (`GetTextExtentPoint32W`,
//! `GetTextExtentExPointW`), in Bahnschrift, Consolas and Microsoft YaHei UI
//! (`sunset_gpu::host::font`); the key caps' labels take glyph outlines from
//! Segoe UI and Segoe UI Symbol (`sunset_game::prompts::font`,
//! `GetGlyphIndicesW`, `GetGlyphOutlineW` in GDI's native format).
//!
//! Faces: a Windows name stands for a list of Linux families (Consolas: DejaVu
//! Sans Mono, Liberation Mono...; Bahnschrift: DejaVu Sans Condensed...;
//! Segoe UI: DejaVu Sans...; Microsoft YaHei UI: Noto Sans CJK SC...), the
//! first one installed is drawn, found through fontconfig's catalogue
//! (`fc-list`), else by a walk of the usual font folders
//! (`/run/current-system/sw/share/X11/fonts` on NixOS, `/usr/share/fonts`,
//! the user's). `SUNSET_FONT` and `SUNSET_FONT_MONO` name a font file to use
//! instead. Static faces are preferred; a variable one gets its weight axis
//! set. `GetTextFaceW` answers the face asked for (the stand-in draws it), so
//! Sunset keeps its own choice of face and its measures: Consolas' advance
//! (1126/2048 em, `sunset_gpu::host::font::consolas_advance`) is kept by
//! narrowing the monospaced stand-in to it.
//!
//! Metrics are GDI's: the height asked for is the em (negative) or the cell
//! (positive), the cell is the OS/2 table's Windows ascent and descent,
//! glyphs advance by whole pixels and nothing is kerned (`TextOutW` does not
//! kern). Grey-level antialiasing; a bold asked of a face without one is
//! drawn twice a pixel apart, one pixel wider, as Windows' emboldening is.
//! A character the face lacks is drawn from the CJK stand-in when that has
//! it, as Windows links fonts: the menu's Chinese strings carry CJK
//! punctuation (`、`, `（`, `：`) that no Latin stand-in has. Coverage of the
//! characters in `host/menu.rs`, `host/panel.rs` and `locales/` was checked
//! against DejaVu Sans Condensed and DejaVu Sans Mono with `fc-query`
//! (2026-12-05): only that punctuation was missing.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

use ab_glyph::{Font as _, FontVec, GlyphId, PxScale, VariableFont as _, point};

/// What `CreateFontW` was asked for.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Request {
    pub height: i32,
    pub width: i32,
    pub weight: i32,
    pub italic: bool,
    pub charset: u32,
    pub face: String,
}

/// One installed face, as the catalogue lists it.
#[derive(Clone, Debug)]
struct Installed {
    families: Vec<String>,
    style: String,
    path: PathBuf,
    /// The face's index in its file (a collection's), without fontconfig's
    /// named-instance bits.
    index: u32,
}

/// The families that stand for a Windows face, in order of preference.
fn stand_ins(face: &str, charset: u32) -> (&'static [&'static str], Kind) {
    const MONO: &[&str] = &["DejaVu Sans Mono", "Liberation Mono", "Noto Sans Mono", "FreeMono"];
    const UI: &[&str] = &["DejaVu Sans", "Liberation Sans", "Noto Sans", "FreeSans"];
    const NARROW: &[&str] = &["DejaVu Sans Condensed", "Liberation Sans Narrow", "DejaVu Sans", "Liberation Sans", "Noto Sans"];
    const SYMBOLS: &[&str] = &["DejaVu Sans", "Noto Sans Symbols 2", "Noto Sans Symbols", "Noto Sans"];
    const CHINESE: &[&str] = &["Noto Sans CJK SC", "Noto Sans SC", "WenQuanYi Micro Hei", "Noto Sans CJK JP", "Droid Sans Fallback"];
    const JAPANESE: &[&str] = &["Noto Sans CJK JP", "Noto Sans JP", "Noto Sans CJK SC", "Droid Sans Fallback"];
    let lower = face.to_ascii_lowercase();
    match lower.as_str() {
        "consolas" => (MONO, Kind::Consolas),
        "courier new" | "lucida console" | "courier" | "cascadia mono" | "cascadia code" => (MONO, Kind::Mono),
        _ if lower.contains("mono") => (MONO, Kind::Mono),
        "bahnschrift" | "arial narrow" | "segoe ui semilight" => (NARROW, Kind::Proportional),
        "segoe ui symbol" | "segoe ui emoji" | "segoe mdl2 assets" | "symbol" => (SYMBOLS, Kind::Proportional),
        "ms gothic" | "ms ui gothic" | "meiryo" | "meiryo ui" | "yu gothic" | "yu gothic ui" => (JAPANESE, Kind::Proportional),
        _ if lower.contains("yahei") || lower.contains("simsun") || lower.contains("simhei") || lower.contains("dengxian") => {
            (CHINESE, Kind::Proportional)
        }
        _ if charset == 134 || charset == 136 => (CHINESE, Kind::Proportional), // GB2312, BIG5
        _ if charset == 128 => (JAPANESE, Kind::Proportional),                  // SHIFTJIS
        _ => (UI, Kind::Proportional),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Proportional,
    Mono,
    /// Monospaced, at Consolas' advance.
    Consolas,
}

/// A style name's weight (`Book` 400, `Bold` 700...) and whether it slants.
fn style_weight(style: &str) -> (i32, bool) {
    let lower = style.to_ascii_lowercase();
    const WEIGHTS: &[(&str, i32)] = &[
        ("extralight", 200),
        ("ultralight", 200),
        ("semibold", 600),
        ("demibold", 600),
        ("extrabold", 800),
        ("ultrabold", 800),
        ("thin", 100),
        ("light", 300),
        ("medium", 500),
        ("bold", 700),
        ("black", 900),
        ("heavy", 900),
    ];
    let weight = WEIGHTS.iter().find(|(word, _)| lower.contains(word)).map_or(400, |(_, w)| *w);
    (weight, lower.contains("italic") || lower.contains("oblique"))
}

/// fontconfig's catalogue, else a walk of the font folders.
fn catalogue() -> &'static [Installed] {
    static CATALOGUE: OnceLock<Vec<Installed>> = OnceLock::new();
    CATALOGUE.get_or_init(|| {
        let list = fc_list().unwrap_or_else(walk_folders);
        tracing::info!(faces = list.len(), "installed fonts catalogued for GDI text");
        list
    })
}

fn fc_list() -> Option<Vec<Installed>> {
    let out = std::process::Command::new("fc-list").args(["--format", "%{family}\t%{style}\t%{file}\t%{index}\n"]).output().ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let list: Vec<Installed> = text
        .lines()
        .filter_map(|line| {
            let mut parts = line.split('\t');
            let (families, style, path, index) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
            let index: u32 = index.trim().parse().ok()?;
            Some(Installed {
                families: families.split(',').map(|f| f.trim().to_owned()).filter(|f| !f.is_empty()).collect(),
                // The first of fontconfig's style names is the most specific.
                style: style.split(',').next().unwrap_or("").trim().to_owned(),
                path: PathBuf::from(path),
                index: index & 0xffff,
            })
        })
        .filter(|f| has_font_extension(&f.path))
        .collect();
    (!list.is_empty()).then_some(list)
}

fn has_font_extension(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| matches!(e.to_ascii_lowercase().as_str(), "ttf" | "otf" | "ttc"))
}

/// Where fonts are without fontconfig: the system's and the user's folders.
fn folders() -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("SUNSET_FONT_DIRS").map(|v| std::env::split_paths(&v).collect()).unwrap_or_default();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        dirs.push(home.join(".local/share/fonts"));
        dirs.push(home.join(".fonts"));
        dirs.push(home.join(".nix-profile/share/fonts"));
    }
    if let Ok(user) = std::env::var("USER") {
        dirs.push(PathBuf::from(format!("/etc/profiles/per-user/{user}/share/fonts")));
    }
    dirs.extend(["/run/current-system/sw/share/X11/fonts", "/run/current-system/sw/share/fonts", "/usr/share/fonts", "/usr/local/share/fonts"].map(PathBuf::from));
    dirs
}

/// Every font file under the folders, named by its own name table.
fn walk_folders() -> Vec<Installed> {
    let mut files = Vec::new();
    let mut stack: Vec<(PathBuf, u32)> = folders().into_iter().map(|d| (d, 0)).collect();
    while let Some((dir, depth)) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() && depth < 8 {
                stack.push((path, depth + 1));
            } else if has_font_extension(&path) && files.len() < 4096 {
                files.push(path);
            }
        }
    }
    files.sort();
    files.dedup();
    files
        .into_iter()
        .filter_map(|path| {
            let data = std::fs::read(&path).ok().filter(|d| d.len() < 48 << 20)?;
            let face = ttf_parser::Face::parse(&data, 0).ok()?;
            let name = |ids: &[u16]| {
                ids.iter().find_map(|&id| face.names().into_iter().filter(|n| n.name_id == id).find_map(|n| n.to_string()))
            };
            Some(Installed {
                families: vec![name(&[16, 1])?],
                style: name(&[17, 2]).unwrap_or_default(),
                path,
                index: 0,
            })
        })
        .collect()
}

/// The installed face to draw `request` with: an override, else the first
/// installed stand-in family, at the nearest weight and slant. Whether it
/// still needs emboldening.
fn choose(request: &Request, kind: Kind, families: &[&str]) -> Option<(Installed, bool)> {
    let wanted_bold = request.weight >= 600;
    let forced = if kind == Kind::Proportional { std::env::var_os("SUNSET_FONT") } else { std::env::var_os("SUNSET_FONT_MONO") };
    if let Some(path) = forced.map(PathBuf::from).filter(|p| p.is_file()) {
        return Some((Installed { families: vec![request.face.clone()], style: String::new(), path, index: 0 }, wanted_bold));
    }
    let all = catalogue();
    let lower = request.face.to_ascii_lowercase();
    // The family asked for itself, when it is installed (DejaVu Sans, say).
    let asked = all.iter().any(|f| f.families.iter().any(|n| n.eq_ignore_ascii_case(&request.face))).then_some(lower.as_str());
    let names: Vec<String> = asked.map(str::to_owned).into_iter().chain(families.iter().map(|f| f.to_ascii_lowercase())).collect();
    for name in &names {
        let narrow = name.contains("condensed") || name.contains("narrow");
        let best = all
            .iter()
            .filter(|f| f.families.iter().any(|n| n.eq_ignore_ascii_case(name)))
            .filter(|f| !f.style.is_empty())
            .min_by_key(|f| {
                let (weight, italic) = style_weight(&f.style);
                let style = f.style.to_ascii_lowercase();
                let width_mismatch = narrow != (style.contains("condensed") || style.contains("narrow"));
                (weight - request.weight).abs() + if italic != request.italic { 1000 } else { 0 } + if width_mismatch { 2000 } else { 0 }
            });
        if let Some(found) = best {
            let bold_face = style_weight(&found.style).0 >= 600;
            return Some((found.clone(), wanted_bold && !bold_face));
        }
    }
    None
}

static FILES: Mutex<Option<HashMap<(PathBuf, u32), Arc<Vec<u8>>>>> = Mutex::new(None);

fn file_bytes(path: &Path, index: u32) -> Option<Arc<Vec<u8>>> {
    let mut files = FILES.lock().unwrap_or_else(|e| e.into_inner());
    let files = files.get_or_insert_with(HashMap::new);
    if let Some(bytes) = files.get(&(path.to_path_buf(), index)) {
        return Some(bytes.clone());
    }
    let bytes = Arc::new(std::fs::read(path).ok()?);
    files.insert((path.to_path_buf(), index), bytes.clone());
    Some(bytes)
}

/// A font ready to draw: its face at its size, and GDI's metrics in pixels.
pub struct Sized {
    font: FontVec,
    bytes: Arc<Vec<u8>>,
    index: u32,
    scale: PxScale,
    /// Pixels per font unit, across and down.
    h_factor: f32,
    v_factor: f32,
    /// The cell above the baseline, and the cell's height.
    pub ascent: i32,
    pub height: i32,
    embolden: bool,
    /// Whether emboldening widens each glyph by a pixel (not in a monospaced face).
    widen: bool,
    /// What `GetTextFaceW` answers: the face asked for.
    pub face: String,
    /// What draws it (for logs).
    pub family: String,
    rasters: Mutex<HashMap<u16, Arc<Raster>>>,
    /// Where a character this face lacks is drawn from (Windows' font
    /// linking): the CJK stand-in at the same size, made when first needed.
    linked: OnceLock<Option<Arc<Sized>>>,
    /// This is itself a linked face (it links to nothing further).
    is_linked: bool,
}

/// One glyph's coverage, placed from the pen on the baseline.
struct Raster {
    left: i32,
    top: i32,
    width: usize,
    height: usize,
    coverage: Vec<u8>,
}

static SIZED: Mutex<Option<HashMap<Request, Option<Arc<Sized>>>>> = Mutex::new(None);

/// The drawn font for `request` (made once per request; `None` if no font
/// could be found at all).
pub fn sized(request: &Request) -> Option<Arc<Sized>> {
    let mut all = SIZED.lock().unwrap_or_else(|e| e.into_inner());
    let all = all.get_or_insert_with(HashMap::new);
    if let Some(found) = all.get(request) {
        return found.clone();
    }
    if all.len() > 512 {
        all.clear();
    }
    let made = make(request).map(Arc::new);
    match &made {
        Some(s) => tracing::debug!(face = %request.face, height = request.height, weight = request.weight, drawn_with = %s.family, cell = s.height, "GDI font"),
        None => tracing::warn!(face = %request.face, "no installed font to draw GDI text with (fc-list, SUNSET_FONT)"),
    }
    all.insert(request.clone(), made.clone());
    made
}

/// A 16-bit big-endian value of a raw table.
fn be16(table: Option<&[u8]>, at: usize) -> Option<i32> {
    let bytes = table?.get(at..at + 2)?;
    Some(i32::from(i16::from_be_bytes([bytes[0], bytes[1]])))
}

fn make(request: &Request) -> Option<Sized> {
    let (families, kind) = stand_ins(&request.face, request.charset);
    let (installed, embolden) = choose(request, kind, families)?;
    let bytes = file_bytes(&installed.path, installed.index)?;
    let mut font = FontVec::try_from_vec_and_index(bytes.to_vec(), installed.index).ok()?;
    // A variable face: its weight axis where it has one.
    font.set_variation(b"wght", request.weight.clamp(100, 900) as f32);
    let face = ttf_parser::Face::parse(&bytes, installed.index).ok()?;
    let upem = f32::from(face.units_per_em().max(1));
    let os2 = face.raw_face().table(ttf_parser::Tag::from_bytes(b"OS/2"));
    // GDI's cell: the OS/2 table's Windows ascent and descent (else hhea's;
    // ttf-parser gives both descents negative).
    let (win_ascent, win_descent) = match face.tables().os2.filter(|t| t.windows_ascender() > 0) {
        Some(t) => (f32::from(t.windows_ascender()), f32::from(t.windows_descender()).abs()),
        None => (f32::from(face.ascender()), f32::from(face.descender()).abs()),
    };
    let cell_units = (win_ascent + win_descent).max(1.0);
    let v_factor = match request.height {
        h if h < 0 => (-h) as f32 / upem,
        0 => 16.0 / cell_units,
        h => h as f32 / cell_units,
    };
    let zero_advance = face.glyph_index('0').and_then(|g| face.glyph_hor_advance(g)).map(f32::from).unwrap_or(upem / 2.0);
    let h_factor = if request.width > 0 {
        // An average width asked for: the OS/2 table's, else '0''s.
        let average = be16(os2, 2).map(|w| w as f32).filter(|&w| w > 0.0).unwrap_or(zero_advance);
        request.width as f32 / average
    } else if kind == Kind::Consolas {
        // Consolas advances 1126/2048 em (sunset_gpu::host::font).
        (v_factor * upem * 1126.0 / 2048.0) / zero_advance
    } else {
        v_factor
    };
    let height_unscaled = font.height_unscaled().max(1.0);
    let scale = PxScale { x: h_factor * height_unscaled, y: v_factor * height_unscaled };
    Some(Sized {
        font,
        bytes: bytes.clone(),
        index: installed.index,
        scale,
        h_factor,
        v_factor,
        ascent: (win_ascent * v_factor).round() as i32,
        height: ((win_ascent + win_descent) * v_factor).round().max(1.0) as i32,
        // A monospaced face keeps its columns: emboldened in place.
        embolden,
        widen: embolden && kind == Kind::Proportional,
        face: request.face.clone(),
        family: format!("{} {}", installed.families.first().map_or("", String::as_str), installed.style),
        rasters: Mutex::new(HashMap::new()),
        linked: OnceLock::new(),
        is_linked: false,
    })
}

/// A 32-bit picture to draw into (a DIB section's bits).
pub struct Target<'a> {
    pub pixels: &'a mut [u8],
    pub width: i32,
    pub height: i32,
    pub stride: usize,
    pub top_down: bool,
}

impl Target<'_> {
    /// Lays `colour` (COLORREF, 0x00BBGGRR) over pixel (`x`, `y`) by `cover`
    /// (0..=255); its fourth byte stays, as GDI leaves it.
    fn blend(&mut self, x: i32, y: i32, colour: u32, cover: u8) {
        if cover == 0 || x < 0 || y < 0 || x >= self.width || y >= self.height {
            return;
        }
        let row = if self.top_down { y } else { self.height - 1 - y } as usize;
        let at = row * self.stride + x as usize * 4;
        let Some(px) = self.pixels.get_mut(at..at + 3) else { return };
        let a = u32::from(cover);
        for (i, channel) in [(colour >> 16) & 0xff, (colour >> 8) & 0xff, colour & 0xff].into_iter().enumerate() {
            let old = u32::from(px[i]);
            px[i] = ((old * (255 - a) + channel * a + 127) / 255) as u8;
        }
    }
}

/// The characters of UTF-16 `text`, each with the index of its first unit.
fn characters(text: &[u16]) -> impl Iterator<Item = (usize, char)> + '_ {
    let mut at = 0usize;
    char::decode_utf16(text.iter().copied()).map(move |c| {
        let c = c.unwrap_or(char::REPLACEMENT_CHARACTER);
        let first = at;
        at += c.len_utf16();
        (first, c)
    })
}

impl Sized {
    fn glyph(&self, c: char) -> GlyphId {
        self.font.glyph_id(c)
    }

    /// The face that draws `c` and its glyph: this one, else the linked one
    /// when it has the character (CJK punctuation in a Latin face, say).
    fn source(&self, c: char) -> (&Sized, GlyphId) {
        let glyph = self.glyph(c);
        if glyph.0 != 0 || self.is_linked {
            return (self, glyph);
        }
        let linked = self.linked.get_or_init(|| {
            let request = Request {
                height: -((self.v_factor * self.font.units_per_em().unwrap_or(1000.0)).round() as i32),
                width: 0,
                weight: if self.embolden { 700 } else { 400 },
                italic: false,
                charset: 134,
                face: "Microsoft YaHei UI".into(),
            };
            let mut linked = make(&request)?;
            linked.is_linked = true;
            Some(Arc::new(linked))
        });
        match linked.as_deref() {
            Some(other) if other.glyph(c).0 != 0 => (other, other.glyph(c)),
            _ => (self, glyph),
        }
    }

    /// How far the pen moves past `glyph`, in whole pixels.
    fn advance_of(&self, glyph: GlyphId) -> i32 {
        (self.font.h_advance_unscaled(glyph) * self.h_factor).round() as i32 + i32::from(self.widen)
    }

    /// The pen positions after each UTF-16 unit of `text` (the second unit of
    /// a pair adds nothing), as `GetTextExtentExPointW`'s widths.
    pub fn widths(&self, text: &[u16]) -> Vec<i32> {
        let mut widths = Vec::with_capacity(text.len());
        let mut pen = 0;
        for (_, c) in characters(text) {
            let (face, glyph) = self.source(c);
            pen += face.advance_of(glyph);
            widths.extend(std::iter::repeat_n(pen, c.len_utf16()));
        }
        widths
    }

    /// How wide `text` is.
    pub fn width(&self, text: &[u16]) -> i32 {
        characters(text)
            .map(|(_, c)| {
                let (face, glyph) = self.source(c);
                face.advance_of(glyph)
            })
            .sum()
    }

    fn raster(&self, glyph: GlyphId) -> Option<Arc<Raster>> {
        let mut rasters = self.rasters.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(r) = rasters.get(&glyph.0) {
            return Some(r.clone());
        }
        if rasters.len() > 4096 {
            rasters.clear();
        }
        let outlined = self.font.outline_glyph(glyph.with_scale_and_position(self.scale, point(0.0, 0.0)));
        let raster = match outlined {
            Some(o) => {
                let bounds = o.px_bounds();
                let (width, height) = (bounds.width().max(0.0) as usize, bounds.height().max(0.0) as usize);
                let mut coverage = vec![0u8; width * height];
                o.draw(|x, y, c| {
                    if let Some(px) = coverage.get_mut(y as usize * width + x as usize) {
                        *px = (c.clamp(0.0, 1.0) * 255.0).round() as u8;
                    }
                });
                Raster { left: bounds.min.x as i32, top: bounds.min.y as i32, width, height, coverage }
            }
            // No outline (a space): nothing to draw.
            None => Raster { left: 0, top: 0, width: 0, height: 0, coverage: Vec::new() },
        };
        let raster = Arc::new(raster);
        rasters.insert(glyph.0, raster.clone());
        Some(raster)
    }

    /// Draws `text` with the top of its cell at `y` and its pen starting at
    /// `x`, in `colour`, over what is there; returns how far the pen went.
    pub fn draw(&self, target: &mut Target, x: i32, y: i32, text: &[u16], colour: u32) -> i32 {
        let baseline = y + self.ascent;
        let mut pen = x;
        for (_, c) in characters(text) {
            let (face, glyph) = self.source(c);
            if let Some(r) = face.raster(glyph) {
                for pass in 0..=i32::from(face.embolden) {
                    for row in 0..r.height {
                        for column in 0..r.width {
                            let cover = r.coverage[row * r.width + column];
                            target.blend(pen + r.left + column as i32 + pass, baseline + r.top + row as i32, colour, cover);
                        }
                    }
                }
            }
            pen += face.advance_of(glyph);
        }
        pen - x
    }

    /// The glyph index of `c`, if the face has it.
    pub fn glyph_index(&self, c: char) -> Option<u16> {
        let g = self.glyph(c);
        (g.0 != 0).then_some(g.0)
    }

    /// GDI's native outline of `c` (or of glyph `c` with `by_index`): polygon
    /// records of lines and quadratic splines in 16.16 pixels, y up from the
    /// glyph's origin; and the glyph's metrics.
    pub fn outline(&self, c: u32, by_index: bool) -> Option<(Vec<u8>, GlyphMetrics)> {
        let face = ttf_parser::Face::parse(&self.bytes, self.index).ok()?;
        let glyph = if by_index { ttf_parser::GlyphId(c as u16) } else { face.glyph_index(char::from_u32(c)?)? };
        let mut builder = Native { h: self.h_factor, v: self.v_factor, out: Vec::new(), polygon: None, start: (0, 0), last: (0, 0) };
        let bounds = face.outline_glyph(glyph, &mut builder);
        builder.close();
        let advance = (f32::from(face.glyph_hor_advance(glyph).unwrap_or(0)) * self.h_factor).round() as i32 + i32::from(self.widen);
        let metrics = match bounds {
            Some(b) => {
                let (x0, x1) = ((f32::from(b.x_min) * self.h_factor).floor(), (f32::from(b.x_max) * self.h_factor).ceil());
                let (y0, y1) = ((f32::from(b.y_min) * self.v_factor).floor(), (f32::from(b.y_max) * self.v_factor).ceil());
                GlyphMetrics { black_box: ((x1 - x0).max(1.0) as u32, (y1 - y0).max(1.0) as u32), origin: (x0 as i32, y1 as i32), advance }
            }
            None => GlyphMetrics { black_box: (1, 1), origin: (0, 0), advance },
        };
        Some((builder.out, metrics))
    }
}

/// `GLYPHMETRICS`' contents.
#[derive(Clone, Copy, Debug)]
pub struct GlyphMetrics {
    pub black_box: (u32, u32),
    pub origin: (i32, i32),
    pub advance: i32,
}

/// Builds GDI's native outline (`TTPOLYGONHEADER`, `TTPOLYCURVE`).
struct Native {
    h: f32,
    v: f32,
    out: Vec<u8>,
    /// Where the open polygon's header is.
    polygon: Option<usize>,
    start: (i32, i32),
    last: (i32, i32),
}

const TT_POLYGON_TYPE: u32 = 24;
const TT_PRIM_LINE: u16 = 1;
const TT_PRIM_QSPLINE: u16 = 2;

impl Native {
    /// A point in 16.16 fixed-point pixels.
    fn fixed(&self, x: f32, y: f32) -> (i32, i32) {
        ((x * self.h * 65536.0).round() as i32, (y * self.v * 65536.0).round() as i32)
    }

    fn point(&mut self, p: (i32, i32)) {
        self.out.extend_from_slice(&p.0.to_le_bytes());
        self.out.extend_from_slice(&p.1.to_le_bytes());
    }

    fn record(&mut self, kind: u16, points: &[(i32, i32)]) {
        self.out.extend_from_slice(&kind.to_le_bytes());
        self.out.extend_from_slice(&(points.len() as u16).to_le_bytes());
        for &p in points {
            self.point(p);
        }
        if let Some(&p) = points.last() {
            self.last = p;
        }
    }

    fn close(&mut self) {
        if let Some(at) = self.polygon.take() {
            let size = (self.out.len() - at) as u32;
            self.out[at..at + 4].copy_from_slice(&size.to_le_bytes());
        }
    }
}

impl ttf_parser::OutlineBuilder for Native {
    fn move_to(&mut self, x: f32, y: f32) {
        self.close();
        let p = self.fixed(x, y);
        self.polygon = Some(self.out.len());
        self.out.extend_from_slice(&0u32.to_le_bytes());
        self.out.extend_from_slice(&TT_POLYGON_TYPE.to_le_bytes());
        self.point(p);
        self.start = p;
        self.last = p;
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let p = self.fixed(x, y);
        self.record(TT_PRIM_LINE, &[p]);
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        let (c, p) = (self.fixed(x1, y1), self.fixed(x, y));
        self.record(TT_PRIM_QSPLINE, &[c, p]);
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        // A cubic (CFF faces) as four quadratics, each from its quarter of it.
        let p0 = (self.last.0 as f32 / 65536.0 / self.h, self.last.1 as f32 / 65536.0 / self.v);
        let at = |t: f32| {
            let u = 1.0 - t;
            let w = [u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t];
            (w[0] * p0.0 + w[1] * x1 + w[2] * x2 + w[3] * x, w[0] * p0.1 + w[1] * y1 + w[2] * y2 + w[3] * y)
        };
        let slope = |t: f32| {
            let u = 1.0 - t;
            (
                3.0 * (u * u * (x1 - p0.0) + 2.0 * u * t * (x2 - x1) + t * t * (x - x2)),
                3.0 * (u * u * (y1 - p0.1) + 2.0 * u * t * (y2 - y1) + t * t * (y - y2)),
            )
        };
        for i in 0..4 {
            let (t0, t1) = (i as f32 / 4.0, (i + 1) as f32 / 4.0);
            let (a, b) = (at(t0), at(t1));
            let (da, db) = (slope(t0), slope(t1));
            let dt = t1 - t0;
            // The control point where the two end tangents meet (their middle when parallel).
            let control = {
                let (ax, ay, bx, by) = (da.0 * dt, da.1 * dt, db.0 * dt, db.1 * dt);
                let det = ax * by - ay * bx;
                if det.abs() < 1e-6 {
                    ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0)
                } else {
                    let s = ((b.0 - a.0) * by - (b.1 - a.1) * bx) / det;
                    (a.0 + ax * s, a.1 + ay * s)
                }
            };
            let (c, p) = (self.fixed(control.0, control.1), self.fixed(b.0, b.1));
            self.record(TT_PRIM_QSPLINE, &[c, p]);
        }
    }

    fn close(&mut self) {
        if self.last != self.start {
            let start = self.start;
            self.record(TT_PRIM_LINE, &[start]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(face: &str, px: i32, weight: i32) -> Request {
        Request { height: -px, width: 0, weight, italic: false, charset: 0, face: face.into() }
    }

    #[test]
    fn style_names_give_weights() {
        assert_eq!(style_weight("Book"), (400, false));
        assert_eq!(style_weight("Condensed Bold"), (700, false));
        assert_eq!(style_weight("SemiBold Italic"), (600, true));
        assert_eq!(style_weight("Bold Oblique"), (700, true));
        assert_eq!(stand_ins("Consolas", 0).1, Kind::Consolas);
        assert_eq!(stand_ins("Microsoft YaHei UI", 134).0[0], "Noto Sans CJK SC");
    }

    /// Glyphs rasterised from an installed font (on a machine with none,
    /// nothing to check): the cell and the advances are GDI's, text covers
    /// pixels in its colour and leaves the fourth byte, Consolas keeps its
    /// advance, and a native outline is well formed.
    #[test]
    fn installed_fonts_draw_measure_and_outline_text() {
        let Some(ui) = sized(&request("Bahnschrift", 20, 400)) else {
            eprintln!("no installed font: nothing rasterised");
            return;
        };
        let text: Vec<u16> = "Sunset F1".encode_utf16().collect();
        let width = ui.width(&text);
        assert!(width > 40 && width < 200, "{width}");
        assert!(ui.height >= 20 && ui.height <= 32, "{}", ui.height);
        assert_eq!(*ui.widths(&text).last().unwrap(), width);
        let (w, h) = (128, 32);
        let mut pixels = vec![0u8; w * h * 4];
        for px in pixels.chunks_exact_mut(4) {
            px[3] = 0x7f;
        }
        let drawn = ui.draw(&mut Target { pixels: &mut pixels, width: w as i32, height: h as i32, stride: w * 4, top_down: true }, 2, 2, &text, 0x00ff_ffff);
        assert_eq!(drawn, width);
        let lit = pixels.chunks_exact(4).filter(|p| p[0] > 128 && p[1] > 128 && p[2] > 128).count();
        assert!(lit > 60, "{lit} pixels lit");
        assert!(pixels.chunks_exact(4).all(|p| p[3] == 0x7f), "the fourth byte is left as it was");
        // A monospaced stand-in, where one is installed, at Consolas' advance.
        if let Some(mono) = sized(&request("Consolas", 22, 400)) {
            let zero = mono.width(&[u16::from(b'0')]);
            assert_eq!(zero, (22 * 1126 + 1024) / 2048, "Consolas' advance");
            assert_eq!(mono.width(&"0000".encode_utf16().collect::<Vec<_>>()), 4 * zero);
            println!("Consolas drawn with {}", mono.family);
        }
        if let Some(letters) = sized(&request("Segoe UI", 1024, 700)) {
            let (outline, metrics) = letters.outline(u32::from('A'), false).expect("an outline of A");
            assert!(metrics.advance > 400 && metrics.black_box.1 > 500, "{metrics:?}");
            let size = u32::from_le_bytes(outline[..4].try_into().unwrap()) as usize;
            assert!(size >= 16 && size <= outline.len());
            assert_eq!(u32::from_le_bytes(outline[4..8].try_into().unwrap()), TT_POLYGON_TYPE);
            assert!(letters.glyph_index('A').is_some());
            println!("Segoe UI drawn with {}", letters.family);
        }
        println!("Bahnschrift drawn with {}", ui.family);
        // A character the face lacks comes from the linked CJK face, if one is installed.
        let comma: Vec<u16> = "\u{ff0c}".encode_utf16().collect();
        if let Some(cjk) = sized(&request("Microsoft YaHei UI", 20, 400)) {
            if ui.glyph_index('\u{ff0c}').is_none() {
                assert!(ui.width(&comma) > 0, "linked from the CJK face");
            }
            // The menu's Chinese ("settings"), drawn in the CJK stand-in.
            let chinese: Vec<u16> = "\u{8bbe}\u{7f6e}".encode_utf16().collect();
            let mut pixels = vec![0u8; 64 * 32 * 4];
            let drawn = cjk.draw(&mut Target { pixels: &mut pixels, width: 64, height: 32, stride: 64 * 4, top_down: true }, 1, 1, &chinese, 0x00ff_ffff);
            assert!(drawn >= 30, "{drawn}");
            assert!(pixels.chunks_exact(4).filter(|p| p[0] > 128).count() > 40, "CJK glyphs drawn");
            println!("Microsoft YaHei UI drawn with {}", cjk.family);
        }
    }
}
