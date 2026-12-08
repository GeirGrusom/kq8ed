//! Building shapes (`.dig`, class `ITRGeometry`) and material lists
//! (`.dml`, class `TS::MaterialList`).
//!
//! Both are `PERS` blocks: `"PERS"`, a `u32` size, a `u16` class-name
//! length, the name padded to an even length, then the class data
//! starting with an `i32` version.
//!
//! `.dig` data: build id (`u32`), texture scale (`f32`), bounding box
//! (6 `f32`), eight counts (`i32`), then eight tables with records of 20,
//! 8, 48, 1, 4, 12, 8 and 16 bytes: surfaces, BSP nodes, BSP leaves,
//! visibility bits, corners (point index, texture-coordinate index),
//! points, texture coordinates and planes. A surface is one flat polygon.
//!
//! `.dml` data: detail levels (`i32`), count (`i32`), then per material
//! flags, alpha, palette, colour and a texture file name of 16 (version 1)
//! or 32 (version 2) bytes.

use crate::bounds::Bounds;

struct Reader<'a> {
    bytes: &'a [u8],
}

impl Reader<'_> {
    fn slice(&self, at: usize, len: usize) -> Option<&[u8]> {
        self.bytes.get(at..at.checked_add(len)?)
    }
    fn u16(&self, at: usize) -> Option<u16> {
        Some(u16::from_le_bytes(self.slice(at, 2)?.try_into().ok()?))
    }
    fn u32(&self, at: usize) -> Option<u32> {
        Some(u32::from_le_bytes(self.slice(at, 4)?.try_into().ok()?))
    }
    fn f32(&self, at: usize) -> Option<f32> {
        self.u32(at).map(f32::from_bits)
    }
}

/// Offset of the class data (at its version number) of a `PERS` block of
/// class `class` at the start of `bytes`.
fn pers_data(bytes: &[u8], class: &str) -> Option<usize> {
    if bytes.get(..4)? != b"PERS" {
        return None;
    }
    let len = u16::from_le_bytes(bytes.get(8..10)?.try_into().ok()?) as usize;
    (bytes.get(10..10 + len)? == class.as_bytes()).then_some(10 + len + (len & 1))
}

/// One flat polygon of a building.
#[derive(Debug, Clone)]
pub struct Surface {
    /// Index into the building's material list.
    pub material: u8,
    /// Texture area the polygon shows: size and offset in texels.
    pub tex_size: [f32; 2],
    pub tex_offset: [f32; 2],
    /// Unit normal pointing out of the visible side.
    pub normal: [f32; 3],
    /// Corners in order: point index and texture coordinate (0-1).
    pub corners: Vec<(u32, [f32; 2])>,
}

#[derive(Debug, Clone)]
pub struct Interior {
    pub bounds: Bounds,
    pub points: Vec<[f32; 3]>,
    pub surfaces: Vec<Surface>,
    /// For each of `surfaces`, its number in the file (light maps go by it).
    pub surface_numbers: Vec<usize>,
    /// Surfaces in the file, including ones that cannot be drawn.
    pub surface_count: usize,
}

impl Interior {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        let at = pers_data(bytes, "ITRGeometry")?;
        let r = Reader { bytes };
        let f3 = |o: usize| Some([r.f32(o)?, r.f32(o + 4)?, r.f32(o + 8)?]);
        let bounds = Bounds { min: f3(at + 12)?, max: f3(at + 24)? };
        const SIZES: [usize; 8] = [20, 8, 48, 1, 4, 12, 8, 16];
        let mut starts = [0usize; 8];
        let mut counts = [0usize; 8];
        let mut offset = at + 68;
        for k in 0..8 {
            counts[k] = r.u32(at + 36 + k * 4)? as usize;
            starts[k] = offset;
            offset = offset.checked_add(counts[k].checked_mul(SIZES[k])?)?;
        }
        if offset > bytes.len() {
            return None;
        }
        let points: Vec<[f32; 3]> = (0..counts[5]).map(|i| f3(starts[5] + i * 12)).collect::<Option<_>>()?;
        let mut surfaces = Vec::with_capacity(counts[0]);
        let mut surface_numbers = Vec::with_capacity(counts[0]);
        for i in 0..counts[0] {
            let s = r.slice(starts[0] + i * 20, 20)?;
            let plane = u16::from_le_bytes([s[6], s[7]]) as usize;
            let first = u32::from_le_bytes([s[8], s[9], s[10], s[11]]) as usize;
            let count = s[16] as usize;
            if plane >= counts[7] || first + count > counts[4] || count < 3 {
                continue;
            }
            let n = f3(starts[7] + plane * 16)?;
            // Flag 0x80: the surface faces the way its plane's normal points.
            let sign = if s[0] & 0x80 != 0 { 1.0 } else { -1.0 };
            let mut corners = Vec::with_capacity(count);
            for c in first..first + count {
                let point = r.u16(starts[4] + c * 4)? as usize;
                let coord = r.u16(starts[4] + c * 4 + 2)? as usize;
                if point >= points.len() || coord >= counts[6] {
                    return None;
                }
                corners.push((point as u32, [r.f32(starts[6] + coord * 8)?, r.f32(starts[6] + coord * 8 + 4)?]));
            }
            surface_numbers.push(i);
            surfaces.push(Surface {
                material: s[1],
                tex_size: [s[2] as f32 + 1.0, s[3] as f32 + 1.0],
                tex_offset: [s[4] as f32, s[5] as f32],
                normal: [n[0] * sign, n[1] * sign, n[2] * sign],
                corners,
            });
        }
        Some(Interior { bounds, points, surfaces, surface_numbers, surface_count: counts[0] })
    }
}

/// The `PERS` block of class `class` at `at`: where its data (the version
/// number) starts and where the next block starts.
pub(crate) fn block(bytes: &[u8], at: usize, class: &str) -> Option<(usize, usize)> {
    let rest = bytes.get(at..)?;
    let data = pers_data(rest, class)?;
    let size = (u32::from_le_bytes(rest.get(4..8)?.try_into().ok()?) & 0x7FFF_FFFF) as usize;
    Some((at + data, at + 8 + size + (size & 1)))
}

/// What a surface is drawn with.
#[derive(Debug, Clone, PartialEq)]
pub struct Material {
    /// Low 4 bits: 0 nothing, 2 plain colour, 3 texture. `0x1000`: black
    /// texels are see-through.
    pub flags: u32,
    pub rgb: [u8; 3],
    /// Texture file name; may be empty.
    pub texture: String,
}

/// The material list block at `at`.
pub(crate) fn materials_at(bytes: &[u8], at: usize) -> Option<Vec<Material>> {
    let (at, _) = block(bytes, at, "TS::MaterialList")?;
    let r = Reader { bytes };
    let name_len = match r.u32(at)? {
        1 => 16,
        2 => 32,
        _ => return None,
    };
    let count = r.u32(at + 8)? as usize;
    let record = 16 + name_len;
    let mut list = Vec::new();
    // The first detail level's materials are the ones shown up close.
    for i in 0..count.min(4096) {
        let m = r.slice(at + 12 + i * record, record)?;
        let name = &m[16..];
        let end = name.iter().position(|&b| b == 0).unwrap_or(name_len);
        list.push(Material {
            flags: u32::from_le_bytes([m[0], m[1], m[2], m[3]]),
            rgb: [m[12], m[13], m[14]],
            texture: String::from_utf8_lossy(&name[..end]).into_owned(),
        });
    }
    Some(list)
}

/// Texture file names of a material list file, by material index (empty
/// for materials without a texture).
pub fn material_textures(bytes: &[u8]) -> Option<Vec<String>> {
    Some(materials_at(bytes, 0)?.into_iter().map(|m| m.texture).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_a_one_triangle_building() {
        let mut f = b"PERS\0\0\0\0\x0b\0ITRGeometry\0".to_vec();
        f.extend_from_slice(&4i32.to_le_bytes());
        f.extend_from_slice(&[0; 8]);
        for v in [0.0f32, 0.0, 0.0, 1.0, 1.0, 0.0] {
            f.extend_from_slice(&v.to_le_bytes());
        }
        for count in [1i32, 0, 0, 0, 3, 3, 1, 1] {
            f.extend_from_slice(&count.to_le_bytes());
        }
        // Surface: facing against its plane, material 7, texture 16 x 8 at (2, 3), 3 corners from 0.
        f.extend_from_slice(&[0, 7, 15, 7, 2, 3, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0]);
        for point in 0..3u16 {
            f.extend_from_slice(&point.to_le_bytes());
            f.extend_from_slice(&0u16.to_le_bytes());
        }
        for p in [[0.0f32, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
            p.iter().for_each(|v| f.extend_from_slice(&v.to_le_bytes()));
        }
        [0.5f32, 0.25].iter().for_each(|v| f.extend_from_slice(&v.to_le_bytes()));
        [0.0f32, 0.0, 1.0, 0.0].iter().for_each(|v| f.extend_from_slice(&v.to_le_bytes()));
        let b = Interior::parse(&f).unwrap();
        assert_eq!((b.points.len(), b.surfaces.len()), (3, 1));
        let s = &b.surfaces[0];
        assert_eq!((s.material, s.tex_size, s.tex_offset), (7, [16.0, 8.0], [2.0, 3.0]));
        assert_eq!(s.normal, [0.0, 0.0, -1.0]);
        assert_eq!(s.corners[2], (2, [0.5, 0.25]));
        assert!(Interior::parse(&f[..f.len() - 4]).is_none());
    }

    #[test]
    fn reads_material_names() {
        let mut f = b"PERS\0\0\0\0\x10\0TS::MaterialList".to_vec();
        for v in [1i32, 1, 2] {
            f.extend_from_slice(&v.to_le_bytes());
        }
        for name in ["wood2.BMP", ""] {
            f.extend_from_slice(&[0; 16]);
            let mut n = [0u8; 16];
            n[..name.len()].copy_from_slice(name.as_bytes());
            f.extend_from_slice(&n);
        }
        assert_eq!(material_textures(&f).unwrap(), ["wood2.BMP", ""]);
    }
}
