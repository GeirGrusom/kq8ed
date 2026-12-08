//! The game's own lighting, as its hardware renderers show it.
//!
//! - The world's lights: `light/SunlgtHW.kq` (a sun: colour and aim) and
//!   `light/AmblgtHW.kq` (light from everywhere). Models are lit by them.
//! - The ground's light map (`shadowmapName` in the terrain settings): a
//!   `u32` count, then that many `u16` points, a square grid over the
//!   world with `2^lightScale` points to a ground square, rows from the
//!   south. A point is four 4-bit numbers: brightness, red, green, blue.
//!   The ground's texture is multiplied by the colour (÷ 15).
//! - A building's light maps (`.dil`, class `ITRLighting`): one small map
//!   per surface of its `.dig`, of the same kind of points, one for every
//!   16 texture texels. Walls are lit by these alone.

use crate::game::WorldFiles;
use crate::interior::block;
use crate::kqtext::KqDoc;
use crate::terrain::Terrain;

fn rgb(value: u16) -> [u8; 3] {
    // 0-15 to 0-255.
    [(value >> 8 & 15) as u8 * 17, (value >> 4 & 15) as u8 * 17, (value & 15) as u8 * 17]
}

/// The lights that shine on models.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Lights {
    pub ambient: [f32; 3],
    pub sun: [f32; 3],
    /// The direction the sun shines in; its length counts (it is not 1).
    pub aim: [f32; 3],
}

impl Lights {
    /// The world's hardware lights. Parts whose file is missing are dark.
    pub fn load(files: &WorldFiles) -> Self {
        let read = |name: &str, keys: [&str; 3]| -> Option<[f32; 3]> {
            let doc = KqDoc::parse(&files.read(name)?);
            let section = doc.sections().next()?;
            Some(keys.map(|k| section.number(k).unwrap_or(0.0) as f32))
        };
        Lights {
            ambient: read("light/AmblgtHW.kq", ["intensity.red", "intensity.green", "intensity.blue"]).unwrap_or([0.0; 3]),
            sun: read("light/SunlgtHW.kq", ["tsLightIntensity.red", "tsLightIntensity.green", "tsLightIntensity.blue"]).unwrap_or([0.0; 3]),
            aim: read("light/SunlgtHW.kq", ["tsLightAim.x", "tsLightAim.y", "tsLightAim.z"]).unwrap_or([0.0, 0.0, -1.0]),
        }
    }

    /// The light on a surface facing `normal` (unit length), 0-1 a channel.
    pub fn on(&self, normal: [f32; 3]) -> [f32; 3] {
        let facing = (-(self.aim[0] * normal[0] + self.aim[1] * normal[1] + self.aim[2] * normal[2])).max(0.0);
        [0, 1, 2].map(|k| (self.ambient[k] + self.sun[k] * facing).clamp(0.0, 1.0))
    }
}

/// The light map laid over the ground.
#[derive(Debug, Clone)]
pub struct GroundLight {
    /// Points along each side.
    pub side: usize,
    /// Colours, rows from the south, 3 bytes a point.
    pub rgb: Vec<u8>,
}

impl GroundLight {
    /// The map the game shows with a hardware renderer and its shipped
    /// options, if the world has one (without one the ground is fully lit).
    pub fn load(files: &WorldFiles, terrain: &Terrain) -> Option<Self> {
        let section = terrain.settings.sections().next()?;
        let name = ["shadowmapName", "lightmapName"].iter().find_map(|k| section.get(k).filter(|n| !n.is_empty()))?;
        let scale = section.number("lightScale").unwrap_or(0.0).clamp(0.0, 4.0) as u32;
        let side = terrain.squares().0 * (1 << scale) + 1;
        Self::parse(&files.read(name)?, side)
    }

    pub fn parse(bytes: &[u8], side: usize) -> Option<Self> {
        let count = u32::from_le_bytes(bytes.get(..4)?.try_into().ok()?) as usize;
        let points = bytes.get(4..4 + count.checked_mul(2)?)?;
        if count != side * side {
            return None;
        }
        let rgb = points.chunks_exact(2).flat_map(|p| rgb(u16::from_le_bytes([p[0], p[1]]))).collect();
        Some(GroundLight { side, rgb })
    }
}

/// The light map of one building surface.
#[derive(Debug, Clone)]
pub struct SurfaceLight {
    pub width: usize,
    pub height: usize,
    /// Where the surface's texture starts in the map, in texture texels (0-15).
    pub offset: [u8; 2],
    /// Colours row by row, 3 bytes a point.
    pub rgb: Vec<u8>,
}

/// A building's light maps, one per surface of its shape (`None` for a
/// surface without one).
pub fn building_light(bytes: &[u8]) -> Option<Vec<Option<SurfaceLight>>> {
    let (data, end) = block(bytes, 0, "ITRLighting")?;
    let u32_at = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?) as usize);
    // Version, build id, scale, an unused number, then five counts.
    let counts: Vec<usize> = (0..5).map(|k| u32_at(data + 16 + k * 4)).collect::<Option<_>>()?;
    let records = data + 36 + counts[0].checked_mul(16)? + counts[1].checked_mul(8)? + counts[2].checked_mul(24)?;
    // A few files store short records; the size of the block tells.
    let rest = end.min(bytes.len()).checked_sub(records)?.checked_sub(counts[4])?;
    let record = if counts[3] == 0 { 48 } else { rest / counts[3] };
    let record = if record >= 48 { 48 } else if record >= 12 { 12 } else { return None };
    let texels = records + counts[3] * record;
    let mut maps = Vec::with_capacity(counts[3]);
    for i in 0..counts[3] {
        let r = bytes.get(records + i * record..records + i * record + 12)?;
        let start = u32::from_le_bytes([r[0], r[1], r[2], r[3]]);
        let (width, height) = (r[8] as usize, r[9] as usize);
        let points = (start != u32::MAX && width > 0 && height > 0)
            .then(|| bytes.get(texels + start as usize..texels + start as usize + width * height * 2))
            .flatten();
        maps.push(points.map(|points| SurfaceLight {
            width,
            height,
            offset: [r[10], r[11]],
            rgb: points.chunks_exact(2).flat_map(|p| rgb(u16::from_le_bytes([p[0], p[1]]))).collect(),
        }));
    }
    Some(maps)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sun_and_ambient_add_up_and_are_capped() {
        let l = Lights { ambient: [0.3; 3], sun: [0.1; 3], aim: [0.0, 1.0, -0.66] };
        assert!((l.on([0.0, 0.0, 1.0])[0] - 0.366).abs() < 1e-6, "facing up");
        assert_eq!(l.on([0.0, 1.0, 0.0])[0], 0.3, "facing away");
        let bright = Lights { ambient: [0.8; 3], sun: [0.9; 3], aim: [0.0, 0.0, -1.0] };
        assert_eq!(bright.on([0.0, 0.0, 1.0]), [1.0; 3]);
    }

    #[test]
    fn ground_map_reads_colours_and_checks_its_size() {
        let mut f = 4u32.to_le_bytes().to_vec();
        for v in [0x7777u16, 0x4444, 0xF0F0, 0x0123] {
            f.extend_from_slice(&v.to_le_bytes());
        }
        let map = GroundLight::parse(&f, 2).unwrap();
        assert_eq!(map.rgb, [119, 119, 119, 68, 68, 68, 0, 255, 0, 17, 34, 51]);
        assert!(GroundLight::parse(&f, 3).is_none());
    }

    #[test]
    fn building_maps_come_out_per_surface() {
        let mut f = b"PERS\0\0\0\0\x0b\0ITRLighting\0".to_vec();
        for v in [4u32, 9, 4, 0, 0, 0, 0, 2, 8] {
            f.extend_from_slice(&v.to_le_bytes());
        }
        // Two surfaces: a 2 x 2 map at byte 0 shifted by (3, 5), and one without a map.
        let mut first = [0u8; 48];
        first[8..12].copy_from_slice(&[2, 2, 3, 5]);
        let mut second = [0u8; 48];
        second[..4].copy_from_slice(&u32::MAX.to_le_bytes());
        f.extend_from_slice(&first);
        f.extend_from_slice(&second);
        for v in [0x0F00u16, 0x00F0, 0x000F, 0x0FFF] {
            f.extend_from_slice(&v.to_le_bytes());
        }
        f.extend_from_slice(&0u32.to_le_bytes());
        let size = (f.len() - 8) as u32;
        f[4..8].copy_from_slice(&size.to_le_bytes());
        let maps = building_light(&f).unwrap();
        assert_eq!(maps.len(), 2);
        let m = maps[0].as_ref().unwrap();
        assert_eq!((m.width, m.height, m.offset), (2, 2, [3, 5]));
        assert_eq!(m.rgb, [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255]);
        assert!(maps[1].is_none());
    }
}
