//! Boxes around objects, for drawing their outline on the map.
//!
//! Two sources: the header of a building's `.dig` file, and the game's
//! collision table `BOUNDS.KQ`, whose rows are
//! `itemN=<name> xmin ymin zmin xmax ymax zmax` keyed by model file or
//! object name.

use std::collections::HashMap;

use crate::kqtext::KqDoc;

/// A box in the object's own axes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    pub min: [f32; 3],
    pub max: [f32; 3],
}

#[derive(Debug, Default)]
pub struct BoundsTable {
    by_name: HashMap<String, Bounds>,
}

impl BoundsTable {
    pub fn parse(doc: &KqDoc) -> Self {
        let mut by_name = HashMap::new();
        for section in doc.sections() {
            for (key, value) in section.entries() {
                if !key.to_ascii_lowercase().starts_with("item") {
                    continue;
                }
                let mut parts = value.split_whitespace();
                let Some(name) = parts.next() else { continue };
                let n: Vec<f32> = parts.map_while(|p| p.parse().ok()).collect();
                if n.len() >= 6 {
                    // The game uses the first row for a name.
                    by_name
                        .entry(name.to_ascii_lowercase())
                        .or_insert(Bounds { min: [n[0], n[1], n[2]], max: [n[3], n[4], n[5]] });
                }
            }
        }
        BoundsTable { by_name }
    }

    pub fn get(&self, name: &str) -> Option<Bounds> {
        self.by_name.get(&name.to_ascii_lowercase()).copied()
    }

    pub fn len(&self) -> usize {
        self.by_name.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }
}

/// The bounding box stored at the start of a building's `.dig` file: a
/// `PERS` block of class `ITRGeometry` holding version, build id, texture
/// scale, then min x y z and max x y z as `f32`.
pub fn dig_bounds(bytes: &[u8]) -> Option<Bounds> {
    if bytes.get(..4)? != b"PERS" {
        return None;
    }
    let name_len = u16::from_le_bytes(bytes.get(8..10)?.try_into().ok()?) as usize;
    if bytes.get(10..10 + name_len)? != b"ITRGeometry" {
        return None;
    }
    let at = 10 + name_len + (name_len & 1) + 12;
    let f = |i: usize| -> Option<f32> {
        let v = f32::from_le_bytes(bytes.get(at + i * 4..at + i * 4 + 4)?.try_into().ok()?);
        v.is_finite().then_some(v)
    };
    Some(Bounds { min: [f(0)?, f(1)?, f(2)?], max: [f(3)?, f(4)?, f(5)?] })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_table_rows() {
        let doc = KqDoc::parse(b"[b]\nnItems=2\nitem0=Rat -1 -2 0 1 2 3\nitem1=rat 9 9 9 9 9 9\nitem2=bad 1 2\n");
        let t = BoundsTable::parse(&doc);
        assert_eq!(t.len(), 1);
        assert_eq!(t.get("RAT"), Some(Bounds { min: [-1.0, -2.0, 0.0], max: [1.0, 2.0, 3.0] }));
    }

    #[test]
    fn reads_dig_header() {
        let mut f = b"PERS\0\0\0\0\x0b\0ITRGeometry\0".to_vec();
        f.extend_from_slice(&[0; 12]);
        for v in [-1.0f32, -2.0, 0.0, 4.0, 5.0, 6.0] {
            f.extend_from_slice(&v.to_le_bytes());
        }
        assert_eq!(dig_bounds(&f), Some(Bounds { min: [-1.0, -2.0, 0.0], max: [4.0, 5.0, 6.0] }));
        assert_eq!(dig_bounds(b"PERS"), None);
    }
}
