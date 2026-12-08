//! Images and palettes.
//!
//! - `.dib`: plain 8-bit Windows bitmaps, used as data grids (terrain
//!   heights and materials).
//! - `PBMP` (`.bmp` inside the archives, `.pbm`): 8-bit textures with
//!   mipmaps, stored as tagged chunks.
//! - `PPAL` (`.ppl`): 256-colour palettes, also tagged chunks.
//!
//! A chunk is a 4-byte ASCII tag, a little-endian `u32` size and that many
//! bytes. The file starts with the type tag and the total size.

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn i32_at(b: &[u8], at: usize) -> Option<i32> {
    u32_at(b, at).map(|v| v as i32)
}

/// An 8-bit grid with row 0 at the **bottom** of the picture, the way the
/// game maps pictures onto the world (row = Y).
#[derive(Debug, Clone, PartialEq)]
pub struct Grid {
    pub width: usize,
    pub height: usize,
    cells: Vec<u8>,
}

impl Grid {
    pub fn new(width: usize, height: usize) -> Self {
        Grid { width, height, cells: vec![0; width * height] }
    }

    /// Value at column `x`, row `y` (from the bottom); edges repeat.
    pub fn get(&self, x: usize, y: usize) -> u8 {
        self.cells[y.min(self.height - 1) * self.width + x.min(self.width - 1)]
    }

    pub fn set(&mut self, x: usize, y: usize, value: u8) {
        if x < self.width && y < self.height {
            self.cells[y * self.width + x] = value;
        }
    }

    /// Reads an uncompressed 8-bit Windows bitmap.
    pub fn from_dib(bytes: &[u8]) -> Result<Self, String> {
        if bytes.get(..2) != Some(b"BM") {
            return Err("not a Windows bitmap".into());
        }
        let bad = || "bitmap header is cut short".to_string();
        let pixels_at = u32_at(bytes, 10).ok_or_else(bad)? as usize;
        let width = i32_at(bytes, 18).ok_or_else(bad)?;
        let height = i32_at(bytes, 22).ok_or_else(bad)?;
        let bits = u16_at(bytes, 28).ok_or_else(bad)?;
        let compression = u32_at(bytes, 30).ok_or_else(bad)?;
        if bits != 8 || compression != 0 {
            return Err(format!("only plain 8-bit bitmaps are supported (bits {bits}, compression {compression})"));
        }
        if width <= 0 || height == 0 {
            return Err(format!("odd bitmap size {width} x {height}"));
        }
        let (w, h) = (width as usize, height.unsigned_abs() as usize);
        let stride = (w + 3) & !3;
        let mut grid = Grid::new(w, h);
        for row in 0..h {
            let at = pixels_at + row * stride;
            let line = bytes.get(at..at + w).ok_or("bitmap pixels are cut short")?;
            // Positive height: the file's first row is the bottom row.
            let y = if height > 0 { row } else { h - 1 - row };
            grid.cells[y * w..(y + 1) * w].copy_from_slice(line);
        }
        Ok(grid)
    }

    /// The bitmap `original` with its pixels replaced by this grid's; the
    /// header and palette stay exactly as they were. `None` if the bitmap
    /// is not of this grid's size.
    pub fn write_into_dib(&self, original: &[u8]) -> Option<Vec<u8>> {
        let pixels_at = u32_at(original, 10)? as usize;
        let width = i32_at(original, 18)?;
        let height = i32_at(original, 22)?;
        if width as usize != self.width || height.unsigned_abs() as usize != self.height {
            return None;
        }
        let stride = (self.width + 3) & !3;
        let mut out = original.to_vec();
        for row in 0..self.height {
            let y = if height > 0 { row } else { self.height - 1 - row };
            let at = pixels_at + row * stride;
            out.get_mut(at..at + self.width)?.copy_from_slice(&self.cells[y * self.width..(y + 1) * self.width]);
        }
        Some(out)
    }

    /// Writes the grid back as an 8-bit bitmap with a grey ramp palette.
    pub fn to_dib(&self) -> Vec<u8> {
        let stride = (self.width + 3) & !3;
        let pixels_at = 14 + 40 + 1024;
        let size = pixels_at + stride * self.height;
        let mut out = Vec::with_capacity(size);
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&(size as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(pixels_at as u32).to_le_bytes());
        out.extend_from_slice(&40u32.to_le_bytes());
        out.extend_from_slice(&(self.width as i32).to_le_bytes());
        out.extend_from_slice(&(self.height as i32).to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&8u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&((stride * self.height) as u32).to_le_bytes());
        out.extend_from_slice(&[0; 16]);
        for i in 0..=255u8 {
            out.extend_from_slice(&[i, i, i, 0]);
        }
        for y in 0..self.height {
            out.extend_from_slice(&self.cells[y * self.width..(y + 1) * self.width]);
            out.resize(out.len() + stride - self.width, 0);
        }
        out
    }
}

/// Walks the chunks of a tagged file whose type tag is `kind`.
fn chunks<'a>(bytes: &'a [u8], kind: &[u8; 4]) -> Result<Vec<(&'a [u8], &'a [u8])>, String> {
    if bytes.get(..4) != Some(kind.as_slice()) {
        return Err(format!("not a {} file", String::from_utf8_lossy(kind)));
    }
    let mut found = Vec::new();
    let mut at = 8;
    while at + 8 <= bytes.len() {
        let size = u32_at(bytes, at + 4).unwrap() as usize;
        let end = (at + 8 + size).min(bytes.len());
        found.push((&bytes[at..at + 4], &bytes[at + 8..end]));
        at = end + (size & 1);
    }
    Ok(found)
}

/// A 256-colour palette, as RGB.
#[derive(Debug, Clone)]
pub struct Palette {
    pub colors: [[u8; 3]; 256],
}

impl Palette {
    pub fn from_ppl(bytes: &[u8]) -> Result<Self, String> {
        let chunks = chunks(bytes, b"PPAL")?;
        let data = chunks.iter().find(|(tag, _)| *tag == b"data").ok_or("palette has no data chunk")?.1;
        if data.len() < 1024 {
            return Err("palette data is cut short".into());
        }
        let mut colors = [[0u8; 3]; 256];
        for (i, c) in colors.iter_mut().enumerate() {
            c.copy_from_slice(&data[i * 4..i * 4 + 3]);
        }
        Ok(Palette { colors })
    }

    pub fn grey() -> Self {
        let mut colors = [[0u8; 3]; 256];
        for (i, c) in colors.iter_mut().enumerate() {
            *c = [i as u8; 3];
        }
        Palette { colors }
    }
}

/// An 8-bit texture with its smaller copies (mipmaps), largest first.
/// Rows run top to bottom.
#[derive(Debug, Clone)]
pub struct Texture {
    pub width: usize,
    pub height: usize,
    levels: Vec<Vec<u8>>,
}

impl Texture {
    /// Reads a texture in either of the game's forms: its own (`PBMP`) or
    /// a plain 8-bit Windows bitmap, whose colour table is not used.
    pub fn load(bytes: &[u8]) -> Result<Self, String> {
        if bytes.get(..2) != Some(b"BM") {
            return Self::from_pbmp(bytes);
        }
        let grid = Grid::from_dib(bytes)?;
        // The grid's first row is the bitmap's bottom row.
        let pixels = grid.cells.chunks_exact(grid.width).rev().flatten().copied().collect();
        Ok(Texture { width: grid.width, height: grid.height, levels: vec![pixels] })
    }

    pub fn from_pbmp(bytes: &[u8]) -> Result<Self, String> {
        let chunks = chunks(bytes, b"PBMP")?;
        let find = |t: &[u8; 4]| chunks.iter().find(|(tag, _)| *tag == t).map(|c| c.1);
        let head = find(b"head").ok_or("texture has no head chunk")?;
        let data = find(b"data").ok_or("texture has no data chunk")?;
        let bad = || "texture header is cut short".to_string();
        let width = u32_at(head, 4).ok_or_else(bad)? as usize;
        let height = u32_at(head, 8).ok_or_else(bad)? as usize;
        let bits = u32_at(head, 12).ok_or_else(bad)?;
        let count = u32_at(head, 16).unwrap_or(1).max(1) as usize;
        if bits != 8 {
            return Err(format!("only 8-bit textures are supported (this one has {bits} bits)"));
        }
        if width == 0 || height == 0 || width > 4096 || height > 4096 {
            return Err(format!("odd texture size {width} x {height}"));
        }
        let mut levels = Vec::new();
        let (mut w, mut h, mut at) = (width, height, 0);
        for _ in 0..count {
            let Some(level) = data.get(at..at + w * h) else { break };
            levels.push(level.to_vec());
            at += w * h;
            if w == 1 && h == 1 {
                break;
            }
            w = (w / 2).max(1);
            h = (h / 2).max(1);
        }
        if levels.is_empty() {
            return Err("texture pixels are cut short".into());
        }
        Ok(Texture { width, height, levels })
    }

    /// Number of stored copies; each is half the size of the one before.
    pub fn level_count(&self) -> usize {
        self.levels.len()
    }

    /// Copy number `index` (0 = full size), as (width, height, pixels).
    pub fn level(&self, index: usize) -> (usize, usize, &[u8]) {
        let i = index.min(self.levels.len() - 1);
        ((self.width >> i).max(1), (self.height >> i).max(1), &self.levels[i])
    }

    /// The smallest stored copy that is still at least `size` pixels wide,
    /// as (width, height, pixels).
    pub fn level_for(&self, size: usize) -> (usize, usize, &[u8]) {
        let (mut w, mut h, mut best) = (self.width, self.height, 0);
        for i in 1..self.levels.len() {
            let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
            if nw < size {
                break;
            }
            (w, h, best) = (nw, nh, i);
        }
        (w, h, &self.levels[best])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pixels_are_replaced_in_place() {
        let mut g = Grid::new(5, 3);
        let mut original = g.to_dib();
        original[60] = 77; // a palette byte that must survive
        g.set(1, 2, 200);
        let out = g.write_into_dib(&original).unwrap();
        assert_eq!(out[60], 77);
        assert_eq!(Grid::from_dib(&out).unwrap(), g);
        assert_eq!(Grid::new(4, 3).write_into_dib(&original), None);
    }

    #[test]
    fn dib_round_trip_keeps_rows_bottom_up() {
        let mut g = Grid::new(5, 3);
        g.set(0, 0, 7);
        g.set(4, 2, 9);
        let back = Grid::from_dib(&g.to_dib()).unwrap();
        assert_eq!(back, g);
        assert_eq!(back.get(0, 0), 7);
        assert_eq!(back.get(4, 2), 9);
    }

    #[test]
    fn texture_levels() {
        let mut f = b"PBMP\0\0\0\0head\x14\0\0\0".to_vec();
        for v in [2u32, 4, 4, 8, 3] {
            f.extend_from_slice(&v.to_le_bytes());
        }
        f.extend_from_slice(b"data\x15\0\0\0");
        f.extend((0..21u8).map(|i| i));
        let t = Texture::from_pbmp(&f).unwrap();
        assert_eq!(t.level_for(4).0, 4);
        assert_eq!(t.level_for(2), (2, 2, &[16u8, 17, 18, 19][..]));
        assert_eq!(t.level_for(1).2, &[20u8][..]);
    }
}
