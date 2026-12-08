//! Outdoor ground (`KQTerrain`).
//!
//! `Terrain/TERRAIN.KQ` names the pictures that make up the ground:
//!
//! - a height picture with one pixel per grid **point** (129 x 129 points
//!   make 128 x 128 squares); height = pixel value x `heightBMPScale`;
//! - an optional floor picture, the ground under water, built the same way;
//! - a material picture with one pixel per **square**, whose value indexes
//!   the material direction table (texture name and how it is turned).
//!
//! A square is 2^`groundScale` units wide. Picture column = X, picture row
//! counted from the bottom = Y, with the grid's corner at (0, 0).

use crate::game::WorldFiles;
use crate::image::Grid;
use crate::kqtext::KqDoc;

/// One entry of the material direction table.
#[derive(Debug, Clone, PartialEq)]
pub struct GroundMaterial {
    /// Texture file, e.g. `stone1.bmp`. Empty for unused entries.
    pub texture: String,
    /// How the texture is laid on a square, 0-7 (see [`orient`]).
    pub orientation: u8,
}

/// Which of the terrain's pictures a change is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Layer {
    Heights,
    Floor,
    Materials,
}

/// One changed cell of a terrain picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellChange {
    pub layer: Layer,
    pub x: u16,
    pub y: u16,
    pub before: u8,
    pub after: u8,
}

/// The terrain's pictures at one moment, to compare against later.
#[derive(Clone)]
pub struct Snapshot {
    heights: Grid,
    floor: Option<Grid>,
    materials: Option<Grid>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SculptMode {
    Raise,
    Lower,
    /// Evens out bumps.
    Smooth,
    /// Pulls the ground towards the height where the stroke began.
    Flatten,
    /// Raises the water's surface and leaves its bed: more, or new, water.
    Fill,
    /// Lowers the water's surface, at most down to its bed.
    Drain,
    /// Pulls the water's surface towards its height where the stroke
    /// began, flooding lower land and never going below the bed.
    Level,
}

impl SculptMode {
    /// Whether the mode moves only the surface of the water.
    pub fn is_water(self) -> bool {
        matches!(self, SculptMode::Fill | SculptMode::Drain | SculptMode::Level)
    }
}

/// A height-editing stroke in progress. Heights are whole steps, so the
/// stroke keeps the fractional change built up so far.
pub struct SculptStroke {
    base: Snapshot,
    delta: Vec<f32>,
    level: Option<f32>,
}

/// A picture file as loaded: its stored name and bytes.
struct PictureFile {
    name: String,
    original: Vec<u8>,
}

pub struct Terrain {
    /// The files behind `heights`, `floor` and `materials`.
    files: [Option<PictureFile>; 3],
    /// The settings file, kept whole so it can be edited and saved.
    pub settings: KqDoc,
    /// Name the settings were loaded by, e.g. `terrain/terrain.kq`.
    pub settings_file: String,
    pub ground_scale: u32,
    pub height_scale: f64,
    pub heights: Grid,
    /// Ground under water, where the world has one.
    pub floor: Option<Grid>,
    pub materials: Option<Grid>,
    pub material_table: Vec<GroundMaterial>,
}

impl Terrain {
    pub fn load(files: &WorldFiles, settings_file: &str) -> Result<Self, String> {
        let bytes = files.read(settings_file).ok_or_else(|| format!("{settings_file} not found"))?;
        let settings = KqDoc::parse(&bytes);
        let section = settings
            .sections()
            .find(|s| s.get("classType").is_some_and(|c| c.eq_ignore_ascii_case("KQTerrain")))
            .ok_or_else(|| format!("{settings_file} has no KQTerrain section"))?;
        let name = |key: &str, default: &str| -> String {
            section.get(key).filter(|v| !v.is_empty()).unwrap_or(default).to_string()
        };
        let grid = |file: &str| -> Result<(Grid, PictureFile), String> {
            let resource = files.get(file).ok_or_else(|| format!("{file} not found"))?;
            let original = resource.read().map_err(|e| format!("{file}: {e}"))?;
            let grid = Grid::from_dib(&original).map_err(|e| format!("{file}: {e}"))?;
            Ok((grid, PictureFile { name: resource.name.clone(), original }))
        };
        let ground_scale = section.number("groundScale").unwrap_or(12.0) as u32;
        if ground_scale > 20 {
            return Err(format!("groundScale={ground_scale} is out of range"));
        }
        let (heights, heights_file) = grid(&name("heightBMP", "terrh.dib"))?;
        if heights.width < 2 || heights.height < 2 {
            return Err("height picture is too small".into());
        }
        // A floor of another size could not follow the surface; leave it alone.
        let (floor, floor_file) = section
            .get("floorBMPName")
            .filter(|v| !v.is_empty())
            .and_then(|f| grid(f).ok())
            .filter(|(g, _)| g.width == heights.width && g.height == heights.height)
            .unzip();
        let (materials, materials_file) = grid(&name("materialBMP", "terrm.dib")).ok().unzip();
        let material_table = section
            .get("materialDirection")
            .and_then(|f| files.read(f))
            .map(|b| parse_material_table(&b))
            .unwrap_or_default();
        Ok(Terrain {
            files: [Some(heights_file), floor_file, materials_file],
            ground_scale,
            height_scale: section.number("heightBMPScale").unwrap_or(60.0),
            heights,
            floor,
            materials,
            material_table,
            settings_file: settings_file.to_string(),
            settings,
        })
    }

    /// Width of one grid square in world units.
    pub fn square(&self) -> f64 {
        (1u64 << self.ground_scale) as f64
    }

    /// Squares along X and Y.
    pub fn squares(&self) -> (usize, usize) {
        (self.heights.width - 1, self.heights.height - 1)
    }

    /// World size along X and Y.
    pub fn extent(&self) -> (f64, f64) {
        let (w, h) = self.squares();
        (w as f64 * self.square(), h as f64 * self.square())
    }

    /// Surface height at a world position, `None` outside the grid.
    pub fn height_at(&self, x: f64, y: f64) -> Option<f64> {
        self.sample(&self.heights, x, y)
    }

    /// Height of the ground under water (the surface where there is no
    /// separate floor).
    pub fn floor_at(&self, x: f64, y: f64) -> Option<f64> {
        self.sample(self.floor.as_ref().unwrap_or(&self.heights), x, y)
    }

    /// Each square is two flat triangles; the diagonal alternates like a
    /// chessboard: from the square's (0,0) corner when column + row is
    /// even, from its (1,0) corner when odd.
    fn sample(&self, grid: &Grid, x: f64, y: f64) -> Option<f64> {
        let (w, h) = self.squares();
        let (gx, gy) = (x / self.square(), y / self.square());
        if !(gx >= 0.0 && gy >= 0.0 && gx <= w as f64 && gy <= h as f64) {
            return None;
        }
        let i = (gx as usize).min(w - 1);
        let j = (gy as usize).min(h - 1);
        let (u, v) = (gx - i as f64, gy - j as f64);
        let p = |di: usize, dj: usize| grid.get(i + di, j + dj) as f64 * self.height_scale;
        let (h00, h10, h01, h11) = (p(0, 0), p(1, 0), p(0, 1), p(1, 1));
        Some(if (i + j) % 2 == 0 {
            if u >= v {
                h00 + u * (h10 - h00) + v * (h11 - h10)
            } else {
                h00 + u * (h11 - h01) + v * (h01 - h00)
            }
        } else if u + v <= 1.0 {
            h00 + u * (h10 - h00) + v * (h01 - h00)
        } else {
            h11 + (1.0 - u) * (h01 - h11) + (1.0 - v) * (h10 - h11)
        })
    }

    // ---- editing ---------------------------------------------------------

    pub fn snapshot(&self) -> Snapshot {
        Snapshot { heights: self.heights.clone(), floor: self.floor.clone(), materials: self.materials.clone() }
    }

    /// Every cell that differs from an earlier snapshot.
    pub fn changes_since(&self, before: &Snapshot) -> Vec<CellChange> {
        let mut changes = Vec::new();
        let pairs = [
            (Layer::Heights, Some(&before.heights), Some(&self.heights)),
            (Layer::Floor, before.floor.as_ref(), self.floor.as_ref()),
            (Layer::Materials, before.materials.as_ref(), self.materials.as_ref()),
        ];
        for (layer, was, now) in pairs {
            let (Some(was), Some(now)) = (was, now) else { continue };
            for y in 0..now.height {
                for x in 0..now.width {
                    let (before, after) = (was.get(x, y), now.get(x, y));
                    if before != after {
                        changes.push(CellChange { layer, x: x as u16, y: y as u16, before, after });
                    }
                }
            }
        }
        changes
    }

    /// Applies changes (`forward`) or takes them back.
    pub fn apply(&mut self, changes: &[CellChange], forward: bool) {
        for c in changes {
            let grid = match c.layer {
                Layer::Heights => Some(&mut self.heights),
                Layer::Floor => self.floor.as_mut(),
                Layer::Materials => self.materials.as_mut(),
            };
            if let Some(grid) = grid {
                grid.set(c.x as usize, c.y as usize, if forward { c.after } else { c.before });
            }
        }
    }

    /// Gives every square whose middle is within `radius` of (x, y) the
    /// material `value`; the square under the point is always included.
    /// Returns the squares touched as (i0, j0, i1, j1), if any.
    pub fn paint(&mut self, x: f64, y: f64, radius: f64, value: u8) -> Option<(usize, usize, usize, usize)> {
        let (cols, rows) = self.squares();
        let square = self.square();
        let materials = self.materials.as_mut()?;
        let (gx, gy) = (x / square, y / square);
        if !(gx >= 0.0 && gy >= 0.0 && gx < cols as f64 && gy < rows as f64) {
            return None;
        }
        let r = radius / square;
        let lo = |v: f64| (v - r).floor().max(0.0) as usize;
        let hi = |v: f64, n: usize| ((v + r).floor() as usize).min(n - 1);
        let (i0, j0, i1, j1) = (lo(gx), lo(gy), hi(gx, cols), hi(gy, rows));
        for j in j0..=j1 {
            for i in i0..=i1 {
                let d = ((i as f64 + 0.5 - gx).powi(2) + (j as f64 + 0.5 - gy).powi(2)).sqrt();
                if d <= r || (i == gx as usize && j == gy as usize) {
                    materials.set(i, j, value);
                }
            }
        }
        Some((i0, j0, i1, j1))
    }

    pub fn begin_sculpt(&self) -> SculptStroke {
        SculptStroke { base: self.snapshot(), delta: vec![0.0; self.heights.width * self.heights.height], level: None }
    }

    /// One dab of a height brush at (x, y): `amount` is the change at the
    /// middle in height steps (for smoothing and flattening, the share of
    /// the way to go, 0-1). The effect fades to nothing at `radius`.
    ///
    /// The floor under water moves by the same steps as the surface, so
    /// dry land stays dry and water keeps its depth. Returns the grid
    /// points touched as (x0, y0, x1, y1), if any.
    pub fn sculpt(
        &mut self,
        stroke: &mut SculptStroke,
        mode: SculptMode,
        x: f64,
        y: f64,
        radius: f64,
        amount: f32,
    ) -> Option<(usize, usize, usize, usize)> {
        if mode.is_water() && self.floor.is_none() {
            // Without a bed picture this world has no water to speak of.
            return None;
        }
        let (w, h) = (self.heights.width, self.heights.height);
        let square = self.square();
        let (gx, gy) = (x / square, y / square);
        let r = (radius / square).max(0.75);
        if gx < -r || gy < -r || gx > (w - 1) as f64 + r || gy > (h - 1) as f64 + r {
            return None;
        }
        let lo = |v: f64| (v - r).ceil().max(0.0) as usize;
        let hi = |v: f64, n: usize| ((v + r).floor().max(0.0) as usize).min(n - 1);
        let (x0, y0, x1, y1) = (lo(gx), lo(gy), hi(gx, w), hi(gy, h));
        if x0 > x1 || y0 > y1 {
            return None;
        }
        // The exact (fractional) height of a point during the stroke.
        let current = |delta: &[f32], px: usize, py: usize| stroke.base.heights.get(px, py) as f32 + delta[py * w + px];
        if matches!(mode, SculptMode::Flatten | SculptMode::Level) && stroke.level.is_none() {
            let (px, py) = ((gx.round().max(0.0) as usize).min(w - 1), (gy.round().max(0.0) as usize).min(h - 1));
            stroke.level = Some(current(&stroke.delta, px, py));
        }
        let before = stroke.delta.clone();
        for py in y0..=y1 {
            for px in x0..=x1 {
                let d = ((px as f64 - gx).powi(2) + (py as f64 - gy).powi(2)).sqrt();
                if d >= r {
                    continue;
                }
                let fall = (0.5 * (1.0 + (std::f64::consts::PI * d / r).cos())) as f32;
                let here = current(&before, px, py);
                let change = match mode {
                    SculptMode::Raise | SculptMode::Fill => amount * fall,
                    SculptMode::Lower | SculptMode::Drain => -amount * fall,
                    SculptMode::Flatten | SculptMode::Level => (stroke.level.unwrap() - here) * (amount * fall).min(1.0),
                    SculptMode::Smooth => {
                        let (mut sum, mut n) = (0.0, 0.0);
                        for (dx, dy) in [(-1i32, 0i32), (1, 0), (0, -1), (0, 1)] {
                            let (nx, ny) = (px as i32 + dx, py as i32 + dy);
                            if nx >= 0 && ny >= 0 && (nx as usize) < w && (ny as usize) < h {
                                sum += current(&before, nx as usize, ny as usize);
                                n += 1.0;
                            }
                        }
                        (sum / n - here) * (amount * fall).min(1.0)
                    }
                };
                let base = stroke.base.heights.get(px, py) as f32;
                // The surface of the water never sinks below its bed.
                let least = if mode.is_water() { self.floor.as_ref().map_or(0.0, |f| f.get(px, py) as f32) } else { 0.0 };
                let target = (here + change).clamp(least.min(here), 255.0);
                stroke.delta[py * w + px] = target - base;
                let value = target.round() as u8;
                self.heights.set(px, py, value);
                if mode.is_water() {
                    continue;
                }
                if let (Some(floor), Some(base_floor)) = (self.floor.as_mut(), stroke.base.floor.as_ref()) {
                    let steps = value as i32 - base as i32;
                    floor.set(px, py, (base_floor.get(px, py) as i32 + steps).clamp(0, 255) as u8);
                }
            }
        }
        Some((x0, y0, x1, y1))
    }

    // ---- saving ----------------------------------------------------------

    /// Picture files that differ from what was loaded: (stored name, bytes).
    /// Only the pixels differ from the original files.
    pub fn changed_files(&self) -> Vec<(String, Vec<u8>)> {
        let grids = [Some(&self.heights), self.floor.as_ref(), self.materials.as_ref()];
        let mut changed = Vec::new();
        for (file, grid) in self.files.iter().zip(grids) {
            let (Some(file), Some(grid)) = (file, grid) else { continue };
            match grid.write_into_dib(&file.original) {
                Some(bytes) if bytes != file.original => changed.push((file.name.clone(), bytes)),
                _ => {}
            }
        }
        changed
    }

    /// Makes the current pictures the ones to compare against.
    pub fn mark_saved(&mut self) {
        for (name, bytes) in self.changed_files() {
            if let Some(file) = self.files.iter_mut().flatten().find(|f| f.name == name) {
                file.original = bytes;
            }
        }
    }

    /// Height in world units of one height step.
    pub fn step(&self) -> f64 {
        self.height_scale
    }

    /// Material number of the square at column `i`, row `j`.
    pub fn material_index(&self, i: usize, j: usize) -> Option<u8> {
        self.materials.as_ref().map(|m| m.get(i, j))
    }

    /// Material of the square at column `i`, row `j`.
    pub fn material_at(&self, i: usize, j: usize) -> Option<&GroundMaterial> {
        let index = self.materials.as_ref()?.get(i, j) as usize;
        self.material_table.get(index).filter(|m| !m.texture.is_empty())
    }
}

/// The material direction table: a `u32` count, then 28-byte records of
/// index, 16-byte texture name, an unused `u32` and the orientation code.
fn parse_material_table(bytes: &[u8]) -> Vec<GroundMaterial> {
    let mut table = Vec::new();
    for record in bytes.get(4..).unwrap_or_default().chunks_exact(28) {
        let name = &record[4..20];
        let len = name.iter().position(|&b| b == 0).unwrap_or(16);
        table.push(GroundMaterial {
            texture: String::from_utf8_lossy(&name[..len]).into_owned(),
            orientation: record[24] & 7,
        });
    }
    table
}

/// Where in a texture to look for the point (`u`, `v`) of a square, with
/// `u` running west to east and `v` north to south, both 0-1. The eight
/// codes are the eight ways to turn and mirror a square.
pub fn orient(code: u8, u: f32, v: f32) -> (f32, f32) {
    match code & 7 {
        0 => (u, v),
        1 => (1.0 - u, v),
        2 => (u, 1.0 - v),
        3 => (1.0 - u, 1.0 - v),
        4 => (v, 1.0 - u),
        5 => (1.0 - v, 1.0 - u),
        6 => (v, u),
        _ => (1.0 - v, u),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat_test_terrain() -> Terrain {
        // 3 x 3 points, 2 x 2 squares of 16 units; heights rise with x.
        let mut heights = Grid::new(3, 3);
        for y in 0..3 {
            for x in 0..3 {
                heights.set(x, y, (x * 10) as u8);
            }
        }
        heights.set(1, 1, 30);
        Terrain {
            files: [None, None, None],
            settings: KqDoc::parse(b""),
            settings_file: String::new(),
            ground_scale: 4,
            height_scale: 2.0,
            heights,
            floor: None,
            materials: None,
            material_table: Vec::new(),
        }
    }

    #[test]
    fn heights_at_points_edges_and_outside() {
        let t = flat_test_terrain();
        assert_eq!(t.extent(), (32.0, 32.0));
        assert_eq!(t.height_at(0.0, 0.0), Some(0.0));
        assert_eq!(t.height_at(16.0, 16.0), Some(60.0));
        assert_eq!(t.height_at(32.0, 32.0), Some(40.0));
        assert_eq!(t.height_at(-1.0, 0.0), None);
        assert_eq!(t.height_at(0.0, 33.0), None);
        // Along the diagonal of the even square (0,0): straight line 0 -> 60.
        assert_eq!(t.height_at(8.0, 8.0), Some(30.0));
        // Square (1,0) is odd: diagonal from (32,0)=40 to (16,16)=60.
        assert_eq!(t.height_at(24.0, 8.0), Some(50.0));
    }

    #[test]
    fn water_modes_move_the_surface_only() {
        let mut t = flat_test_terrain();
        assert!(t.sculpt(&mut t.begin_sculpt(), SculptMode::Fill, 16.0, 16.0, 16.0, 5.0).is_none(), "no bed, no water");
        t.floor = Some(t.heights.clone());
        let (surface, bed) = (t.heights.get(1, 1), t.floor.as_ref().unwrap().get(1, 1));
        let mut stroke = t.begin_sculpt();
        t.sculpt(&mut stroke, SculptMode::Fill, 16.0, 16.0, 16.0, 6.0);
        assert_eq!((t.heights.get(1, 1), t.floor.as_ref().unwrap().get(1, 1)), (surface + 6, bed), "the bed stays");
        // Draining stops at the bed however long it goes on.
        let mut stroke = t.begin_sculpt();
        for _ in 0..10 {
            t.sculpt(&mut stroke, SculptMode::Drain, 16.0, 16.0, 16.0, 2.0);
        }
        assert_eq!(t.heights.get(1, 1), bed);
        // Levelling floods a dip to the height where the stroke began.
        t.floor.as_mut().unwrap().set(1, 1, 5);
        t.heights.set(1, 1, 5);
        let mut stroke = t.begin_sculpt();
        t.sculpt(&mut stroke, SculptMode::Fill, 16.0, 16.0, 16.0, 10.0);
        assert_eq!(t.heights.get(1, 1), 15);
        let mut stroke = t.begin_sculpt();
        stroke.level = Some(9.0);
        t.sculpt(&mut stroke, SculptMode::Level, 16.0, 16.0, 16.0, 1.0);
        assert_eq!(t.heights.get(1, 1), 9);
        // A level below the bed leaves no water, and the bed where it was.
        let mut stroke = t.begin_sculpt();
        stroke.level = Some(2.0);
        t.sculpt(&mut stroke, SculptMode::Level, 16.0, 16.0, 16.0, 1.0);
        assert_eq!((t.heights.get(1, 1), t.floor.as_ref().unwrap().get(1, 1)), (5, 5));
    }

    #[test]
    fn sculpting_builds_up_and_can_be_taken_back() {
        let mut t = flat_test_terrain();
        t.floor = Some(t.heights.clone());
        t.floor.as_mut().unwrap().set(1, 1, 20); // 10 steps of water over the middle point
        let before = t.snapshot();
        let mut stroke = t.begin_sculpt();
        // Small dabs add up even though each is less than one step.
        for _ in 0..10 {
            t.sculpt(&mut stroke, SculptMode::Raise, 16.0, 16.0, 16.0, 0.3);
        }
        assert_eq!(t.heights.get(1, 1), 33);
        assert_eq!(t.floor.as_ref().unwrap().get(1, 1), 23, "water keeps its depth");
        assert_eq!(t.heights.get(0, 0), 0, "outside the brush nothing moves");
        let changes = t.changes_since(&before);
        assert_eq!(changes.len(), 2);
        t.apply(&changes, false);
        assert!(t.changes_since(&before).is_empty());
        t.apply(&changes, true);
        assert_eq!(t.heights.get(1, 1), 33);

        // Flatten pulls towards the height where the stroke began.
        let mut stroke = t.begin_sculpt();
        for _ in 0..40 {
            t.sculpt(&mut stroke, SculptMode::Flatten, 0.0, 16.0, 40.0, 0.5);
        }
        assert_eq!(t.heights.get(0, 1), 0);
        assert!(t.heights.get(1, 1) <= 2, "{}", t.heights.get(1, 1));
        assert!(t.sculpt(&mut stroke, SculptMode::Raise, 9000.0, 0.0, 16.0, 1.0).is_none());
    }

    #[test]
    fn painting_sets_squares_in_reach() {
        let mut t = flat_test_terrain();
        assert!(t.paint(8.0, 8.0, 0.0, 5).is_none(), "no material picture, nothing to paint");
        t.materials = Some(Grid::new(2, 2));
        assert_eq!(t.paint(8.0, 8.0, 0.0, 5), Some((0, 0, 0, 0)));
        assert_eq!((t.material_index(0, 0), t.material_index(1, 0)), (Some(5), Some(0)));
        t.paint(16.0, 16.0, 16.0, 9);
        assert!((0..2).all(|j| (0..2).all(|i| t.material_index(i, j) == Some(9))));
        assert!(t.paint(-5.0, 8.0, 100.0, 1).is_none());
    }

    #[test]
    fn orientation_codes_are_all_different() {
        let seen: std::collections::HashSet<(i32, i32)> =
            (0..8).map(|c| orient(c, 0.25, 0.0)).map(|(u, v)| ((u * 4.0) as i32, (v * 4.0) as i32)).collect();
        assert_eq!(seen.len(), 8);
    }
}
