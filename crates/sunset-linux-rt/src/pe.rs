//! The little of PE32+ the module system needs to map an image and answer
//! for it: headers, sections, data directories, base relocations, exports
//! and the TLS directory. (`sunset-pe` cannot be used here: it links the
//! `sunset_linux` crates, this one among them.)

pub const DIR_EXPORT: usize = 0;
pub const DIR_EXCEPTION: usize = 3;
pub const DIR_BASERELOC: usize = 5;
pub const DIR_TLS: usize = 9;

pub const SCN_MEM_EXECUTE: u32 = 0x2000_0000;
pub const SCN_MEM_READ: u32 = 0x4000_0000;
pub const SCN_MEM_WRITE: u32 = 0x8000_0000;

#[derive(Debug, Clone, Copy)]
pub struct Section {
    pub rva: u32,
    pub virtual_size: u32,
    pub file_offset: u32,
    pub file_size: u32,
    pub characteristics: u32,
}

#[derive(Debug, Clone)]
pub struct Headers {
    pub image_base: u64,
    pub size_of_image: u32,
    pub size_of_headers: u32,
    pub entry: u32,
    pub characteristics: u16,
    pub sections: Vec<Section>,
    pub dirs: [(u32, u32); 16],
}

fn u16_at(d: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(d.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(d: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(d.get(at..at + 4)?.try_into().ok()?))
}

fn u64_at(d: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(d.get(at..at + 8)?.try_into().ok()?))
}

/// Parses the headers of a PE32+ x86-64 image file.
/// The DLL name an image's export directory records (`MSVCP140.dll`), read from
/// the file. Sunset maps prepared copies named `sunset-image-<hash>.dll`; this is
/// the name the title and Sunset ask for.
pub fn export_name(data: &[u8], h: &Headers) -> Option<String> {
    let offset = |rva: u32| {
        h.sections
            .iter()
            .find(|s| rva >= s.rva && rva < s.rva + s.virtual_size.max(s.file_size))
            .map(|s| (rva - s.rva + s.file_offset) as usize)
    };
    let dir = h.dirs[0].0;
    if dir == 0 {
        return None;
    }
    let at = offset(dir)? + 12;
    let name_rva = u32::from_le_bytes(data.get(at..at + 4)?.try_into().ok()?);
    let start = offset(name_rva)?;
    let len = data.get(start..)?.iter().take(260).position(|&b| b == 0)?;
    let name = std::str::from_utf8(&data[start..start + len]).ok()?;
    (!name.is_empty()).then(|| name.to_owned())
}

/// Whether the image's import table names a DLL: its first descriptor has a name. A
/// prepared copy of sunset-loader's keeps the directory, aimed at the table's empty
/// terminator (Windows assigns static TLS only with one there), and so names none. A
/// table that cannot be read from the file counts as naming one.
pub fn imports_any(data: &[u8], h: &Headers) -> bool {
    let (rva, size) = h.dirs[1];
    if rva == 0 || size == 0 {
        return false;
    }
    let at = h
        .sections
        .iter()
        .find(|s| rva >= s.rva && rva < s.rva + s.virtual_size.max(s.file_size))
        .map(|s| (rva - s.rva + s.file_offset) as usize);
    // IMAGE_IMPORT_DESCRIPTOR: the DLL's name at +12, its first thunk at +16.
    match at.and_then(|at| data.get(at + 12..at + 20)) {
        Some(named) => named.iter().any(|&b| b != 0),
        None => true,
    }
}

pub fn parse(data: &[u8]) -> Result<Headers, &'static str> {
    if data.get(..2) != Some(b"MZ") {
        return Err("no MZ header");
    }
    let nt = u32_at(data, 0x3C).ok_or("truncated")? as usize;
    if data.get(nt..nt + 4) != Some(b"PE\0\0") {
        return Err("no PE signature");
    }
    let file = nt + 4;
    if u16_at(data, file) != Some(0x8664) {
        return Err("not an x86-64 image");
    }
    let sections_count = u16_at(data, file + 2).ok_or("truncated")? as usize;
    let optional_size = u16_at(data, file + 16).ok_or("truncated")? as usize;
    let characteristics = u16_at(data, file + 18).ok_or("truncated")?;
    let opt = file + 20;
    if u16_at(data, opt) != Some(0x20B) {
        return Err("not PE32+");
    }
    let entry = u32_at(data, opt + 16).ok_or("truncated")?;
    let image_base = u64_at(data, opt + 24).ok_or("truncated")?;
    let size_of_image = u32_at(data, opt + 56).ok_or("truncated")?;
    let size_of_headers = u32_at(data, opt + 60).ok_or("truncated")?;
    let dir_count = (u32_at(data, opt + 108).ok_or("truncated")? as usize).min(16);
    let mut dirs = [(0, 0); 16];
    for (i, dir) in dirs.iter_mut().enumerate().take(dir_count) {
        *dir = (u32_at(data, opt + 112 + i * 8).unwrap_or(0), u32_at(data, opt + 116 + i * 8).unwrap_or(0));
    }
    let mut sections = Vec::with_capacity(sections_count);
    let table = opt + optional_size;
    for i in 0..sections_count {
        let s = table + i * 40;
        sections.push(Section {
            virtual_size: u32_at(data, s + 8).ok_or("truncated section table")?,
            rva: u32_at(data, s + 12).ok_or("truncated section table")?,
            file_size: u32_at(data, s + 16).ok_or("truncated section table")?,
            file_offset: u32_at(data, s + 20).ok_or("truncated section table")?,
            characteristics: u32_at(data, s + 36).ok_or("truncated section table")?,
        });
    }
    if size_of_image == 0 {
        return Err("SizeOfImage is 0");
    }
    Ok(Headers { image_base, size_of_image, size_of_headers, entry, characteristics, sections, dirs })
}

/// What an export resolves to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Export {
    Address(usize),
    /// `DLL.Name` or `DLL.#ordinal`, resolved by the module system.
    Forward(String),
}

/// A view of a mapped image's memory, bounded by its size.
pub struct Mapped {
    pub base: usize,
    pub len: usize,
}

impl Mapped {
    fn u32(&self, rva: usize) -> Option<u32> {
        if rva.checked_add(4)? > self.len {
            return None;
        }
        // SAFETY: inside the mapping (checked); PE data may be unaligned.
        Some(unsafe { ((self.base + rva) as *const u32).read_unaligned() })
    }

    fn u16(&self, rva: usize) -> Option<u16> {
        if rva.checked_add(2)? > self.len {
            return None;
        }
        // SAFETY: as above.
        Some(unsafe { ((self.base + rva) as *const u16).read_unaligned() })
    }

    fn cstr(&self, rva: usize) -> Option<&[u8]> {
        if rva >= self.len {
            return None;
        }
        // SAFETY: inside the mapping; the scan stops at its end.
        let all = unsafe { std::slice::from_raw_parts((self.base + rva) as *const u8, self.len - rva) };
        Some(&all[..all.iter().position(|&b| b == 0)?])
    }

    /// The export named `name`, or of ordinal `ordinal` when `name` is None.
    pub fn export(&self, dir: (u32, u32), name: Option<&[u8]>, ordinal: u16) -> Option<Export> {
        let (rva, size) = (dir.0 as usize, dir.1 as usize);
        if rva == 0 {
            return None;
        }
        let ordinal_base = self.u32(rva + 16)?;
        let functions = self.u32(rva + 20)? as usize;
        let names = self.u32(rva + 24)? as usize;
        let (at_functions, at_names, at_ordinals) =
            (self.u32(rva + 28)? as usize, self.u32(rva + 32)? as usize, self.u32(rva + 36)? as usize);
        let index = match name {
            Some(name) => {
                let (mut lo, mut hi) = (0, names);
                let mut found = None;
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    let candidate = self.cstr(self.u32(at_names + mid * 4)? as usize)?;
                    match candidate.cmp(name) {
                        std::cmp::Ordering::Less => lo = mid + 1,
                        std::cmp::Ordering::Greater => hi = mid,
                        std::cmp::Ordering::Equal => {
                            found = Some(self.u16(at_ordinals + mid * 2)? as usize);
                            break;
                        }
                    }
                }
                found?
            }
            None => (ordinal as u32).checked_sub(ordinal_base)? as usize,
        };
        if index >= functions {
            return None;
        }
        let function = self.u32(at_functions + index * 4)? as usize;
        if function == 0 {
            return None;
        }
        if (rva..rva + size).contains(&function) {
            let text = self.cstr(function)?;
            return Some(Export::Forward(String::from_utf8_lossy(text).into_owned()));
        }
        Some(Export::Address(self.base + function))
    }

    /// Applies the base relocations for `delta`.
    pub fn relocate(&self, dir: (u32, u32), delta: usize) -> Result<(), &'static str> {
        let (rva, size) = (dir.0 as usize, dir.1 as usize);
        if delta == 0 {
            return Ok(());
        }
        if rva == 0 || size == 0 {
            return Err("not at its preferred base and has no relocations");
        }
        let end = rva.checked_add(size).filter(|&e| e <= self.len).ok_or("relocations past the image")?;
        let mut block = rva;
        while block + 8 <= end {
            let page = self.u32(block).ok_or("relocations past the image")? as usize;
            let block_size = self.u32(block + 4).ok_or("relocations past the image")? as usize;
            if block_size < 8 {
                break;
            }
            if block + block_size > end {
                return Err("relocation block past its directory");
            }
            for i in 0..(block_size - 8) / 2 {
                let entry = self.u16(block + 8 + i * 2).ok_or("relocations past the image")?;
                let target = page + usize::from(entry & 0xFFF);
                match entry >> 12 {
                    0 => {}
                    10 => {
                        if target + 8 > self.len {
                            return Err("relocation target past the image");
                        }
                        let p = (self.base + target) as *mut u64;
                        // SAFETY: inside the writable mapping (checked).
                        unsafe { p.write_unaligned(p.read_unaligned().wrapping_add(delta as u64)) };
                    }
                    3 => {
                        if target + 4 > self.len {
                            return Err("relocation target past the image");
                        }
                        let p = (self.base + target) as *mut u32;
                        // SAFETY: as above.
                        unsafe { p.write_unaligned(p.read_unaligned().wrapping_add(delta as u32)) };
                    }
                    _ => return Err("unsupported relocation type"),
                }
            }
            block += block_size;
        }
        Ok(())
    }

    /// The TLS directory's template and where the image keeps its index:
    /// (start, end, zero fill, index address), addresses relocated.
    pub fn tls(&self, dir: (u32, u32)) -> Option<(usize, usize, usize, usize)> {
        let rva = dir.0 as usize;
        if rva == 0 || rva + 40 > self.len {
            return None;
        }
        // SAFETY: the 40-byte directory inside the mapping (checked).
        let (start, end, index, zero_fill) = unsafe {
            let p = (self.base + rva) as *const u64;
            (p.read_unaligned() as usize, p.add(1).read_unaligned() as usize, p.add(2).read_unaligned() as usize, ((self.base + rva + 32) as *const u32).read_unaligned() as usize)
        };
        (end >= start).then_some((start, end, zero_fill, index))
    }
}
