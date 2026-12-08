//! A top-down picture of a world's ground: every square shows its ground
//! texture, turned as the game turns it, shaded by the slope so hills and
//! valleys read at a glance.

use std::collections::HashMap;

use crate::image::{Palette, Texture};
use crate::terrain::{orient, Terrain};
use crate::world::World;

/// Shade samples per square side.
const SHADE_STEPS: usize = 4;
const NO_TEXTURE: u16 = u16::MAX;

/// The palette the world's scripts choose for the ground
/// (`set KQWorld::terrainPalette <file>` in `world.cs`).
pub fn terrain_palette(world: &World) -> Palette {
    let from_script = world.files.read("world.cs").and_then(|bytes| {
        let text: String = bytes.iter().map(|&b| b as char).collect();
        text.lines().find_map(|line| {
            let mut w = line.split_whitespace();
            let hit = w.next()?.eq_ignore_ascii_case("set") && w.next()?.eq_ignore_ascii_case("KQWorld::terrainPalette");
            if hit { w.next().map(str::to_string) } else { None }
        })
    });
    [from_script, Some(format!("{}.ppl", world.name))]
        .into_iter()
        .flatten()
        .find_map(|name| Palette::from_ppl(&world.files.read(&name)?).ok())
        .unwrap_or_else(Palette::grey)
}

/// Everything needed to colour any point of the ground quickly.
pub struct GroundPainter {
    cols: usize,
    rows: usize,
    square: f64,
    palette: Palette,
    textures: Vec<Texture>,
    /// Texture number by lower-case file name.
    names: HashMap<String, u16>,
    /// Per square: texture number (or `NO_TEXTURE`) and orientation code.
    cells: Vec<(u16, u8)>,
    /// Per square: colour used when it has no texture.
    tints: Vec<[u8; 3]>,
    /// Slope shading on a grid of `SHADE_STEPS` samples per square.
    shade: Vec<f32>,
    shade_width: usize,
}

impl GroundPainter {
    pub fn new(world: &World, terrain: &Terrain) -> Self {
        let (cols, rows) = terrain.squares();
        let shade_width = cols * SHADE_STEPS + 1;
        let mut painter = GroundPainter {
            cols,
            rows,
            square: terrain.square(),
            palette: terrain_palette(world),
            textures: Vec::new(),
            names: HashMap::new(),
            cells: vec![(NO_TEXTURE, 0); cols * rows],
            tints: vec![[0; 3]; cols * rows],
            shade: vec![1.0; shade_width * (rows * SHADE_STEPS + 1)],
            shade_width,
        };
        painter.refresh(world, terrain, (0, 0, cols - 1, rows - 1));
        painter
    }

    /// Number of the texture called `name`, loading it on first use.
    fn texture(&mut self, world: &World, name: &str) -> u16 {
        let key = name.to_ascii_lowercase();
        if let Some(index) = self.names.get(&key) {
            return *index;
        }
        let index = match world.files.read(name).and_then(|b| Texture::from_pbmp(&b).ok()) {
            Some(t) => {
                self.textures.push(t);
                (self.textures.len() - 1) as u16
            }
            None => NO_TEXTURE,
        };
        self.names.insert(key, index);
        index
    }

    /// Takes in changes to the terrain in the squares (i0, j0)..=(i1, j1).
    pub fn refresh(&mut self, world: &World, terrain: &Terrain, squares: (usize, usize, usize, usize)) {
        let (i0, j0, i1, j1) = squares;
        let (i1, j1) = (i1.min(self.cols - 1), j1.min(self.rows - 1));
        let square = self.square;
        let top = (255.0 * terrain.height_scale).max(1.0);
        for j in j0..=j1 {
            for i in i0..=i1 {
                let cell = match terrain.material_at(i, j) {
                    Some(m) => (self.texture(world, &m.texture), m.orientation),
                    None => (NO_TEXTURE, 0),
                };
                self.cells[j * self.cols + i] = cell;
                // No texture: tint by height, low green to high grey.
                let h = terrain.height_at((i as f64 + 0.5) * square, (j as f64 + 0.5) * square).unwrap_or(0.0);
                let t = (h / top).clamp(0.0, 1.0);
                self.tints[j * self.cols + i] = [(70.0 + 120.0 * t) as u8, (110.0 + 70.0 * t) as u8, (60.0 + 110.0 * t) as u8];
            }
        }

        // Light from the north-west, fairly high; flat ground gets shade 1.
        // A changed height also changes the slope one square around it.
        let light = [-0.5392f64, 0.5392, 0.6470];
        let (max_x, max_y) = terrain.extent();
        let height = |x: f64, y: f64| terrain.height_at(x.clamp(0.0, max_x), y.clamp(0.0, max_y)).unwrap_or(0.0);
        let step = square / SHADE_STEPS as f64;
        let range = |from: usize, to: usize, n: usize| (from.saturating_sub(1) * SHADE_STEPS, ((to + 2) * SHADE_STEPS).min(n * SHADE_STEPS));
        let ((si0, si1), (sj0, sj1)) = (range(i0, i1, self.cols), range(j0, j1, self.rows));
        for sj in sj0..=sj1 {
            for si in si0..=si1 {
                let (x, y) = (si as f64 * step, sj as f64 * step);
                let dx = (height(x + step, y) - height(x - step, y)) / (2.0 * step);
                let dy = (height(x, y + step) - height(x, y - step)) / (2.0 * step);
                let dot = (-dx * light[0] - dy * light[1] + light[2]) / (dx * dx + dy * dy + 1.0).sqrt();
                self.shade[sj * self.shade_width + si] = (0.45 + 0.85 * dot).clamp(0.35, 1.45) as f32;
            }
        }
    }

    /// A small picture of ground material number `index`, turned as the
    /// game lays it: `size` x `size` RGBA bytes. `None` if the material has
    /// no texture.
    pub fn swatch(&mut self, world: &World, terrain: &Terrain, index: usize, size: usize) -> Option<Vec<u8>> {
        let material = terrain.material_table.get(index).filter(|m| !m.texture.is_empty())?;
        let number = self.texture(world, &material.texture);
        let texture = self.textures.get(number as usize)?;
        let (w, h, pixels) = texture.level_for(size);
        let mut rgba = Vec::with_capacity(size * size * 4);
        for py in 0..size {
            for px in 0..size {
                let (u, v) = orient(material.orientation, (px as f32 + 0.5) / size as f32, (py as f32 + 0.5) / size as f32);
                let (tx, ty) = (((u * w as f32) as usize).min(w - 1), ((v * h as f32) as usize).min(h - 1));
                rgba.extend_from_slice(&self.palette.colors[pixels[ty * w + tx] as usize]);
                rgba.push(255);
            }
        }
        Some(rgba)
    }

    /// Width of one ground square in world units.
    pub fn square(&self) -> f64 {
        self.square
    }

    /// World size along X and Y.
    pub fn extent(&self) -> (f64, f64) {
        (self.cols as f64 * self.square, self.rows as f64 * self.square)
    }

    /// Which texture copy suits a view with `pixels_per_square` pixels
    /// across one square: pass the result to [`Self::color_at`].
    pub fn level_for(&self, pixels_per_square: f64) -> usize {
        // Textures are 128 pixels wide; each copy halves that.
        (128.0 / pixels_per_square.max(1.0)).log2().floor().clamp(0.0, 7.0) as usize
    }

    /// The slope shading: a grid of `SHADE_STEPS` samples to a square
    /// (plus one), rows from the south, as (width, samples). 1 is flat ground.
    pub fn shading(&self) -> (usize, &[f32]) {
        (self.shade_width, &self.shade)
    }

    /// Colour of the ground at a world position, `None` off the map.
    #[inline]
    pub fn color_at(&self, x: f64, y: f64, level: usize) -> Option<[u8; 3]> {
        let base = self.texture_at(x, y, level)?;
        let (gx, gy) = (x / self.square, y / self.square);
        // Blend the four nearest shade samples.
        let (sx, sy) = (gx * SHADE_STEPS as f64, gy * SHADE_STEPS as f64);
        let (si, sj) = (sx as usize, sy as usize);
        let (fx, fy) = ((sx - si as f64) as f32, (sy - sj as f64) as f32);
        let at = sj * self.shade_width + si;
        let top = self.shade[at] * (1.0 - fx) + self.shade[at + 1] * fx;
        let bottom = self.shade[at + self.shade_width] * (1.0 - fx) + self.shade[at + self.shade_width + 1] * fx;
        let shade = top * (1.0 - fy) + bottom * fy;
        Some(base.map(|c| (c as f32 * shade).min(255.0) as u8))
    }

    /// Colour of the ground's texture alone, without any shading.
    #[inline]
    pub fn texture_at(&self, x: f64, y: f64, level: usize) -> Option<[u8; 3]> {
        let (gx, gy) = (x / self.square, y / self.square);
        if !(gx >= 0.0 && gy >= 0.0 && gx < self.cols as f64 && gy < self.rows as f64) {
            return None;
        }
        let (i, j) = (gx as usize, gy as usize);
        let (u, v) = ((gx - i as f64) as f32, 1.0 - (gy - j as f64) as f32);
        let cell = self.cells[j * self.cols + i];
        let base = match self.textures.get(cell.0 as usize) {
            Some(texture) => {
                let (w, h, pixels) = texture.level(level);
                let (tu, tv) = orient(cell.1, u, v);
                let tx = ((tu * w as f32) as usize).min(w - 1);
                let ty = ((tv * h as f32) as usize).min(h - 1);
                self.palette.colors[pixels[ty * w + tx] as usize]
            }
            None => self.tints[j * self.cols + i],
        };
        Some(base)
    }
}

/// The whole ground as one picture, north up, `scale` pixels per square:
/// (width, height, RGB bytes).
pub fn render_terrain(world: &World, terrain: &Terrain, scale: usize) -> (usize, usize, Vec<u8>) {
    let painter = GroundPainter::new(world, terrain);
    let (cols, rows) = terrain.squares();
    let (width, height) = (cols * scale, rows * scale);
    let level = painter.level_for(scale as f64);
    let step = terrain.square() / scale as f64;
    let mut rgb = Vec::with_capacity(width * height * 3);
    for py in 0..height {
        for px in 0..width {
            let (x, y) = ((px as f64 + 0.5) * step, (height as f64 - py as f64 - 0.5) * step);
            rgb.extend_from_slice(&painter.color_at(x, y, level).unwrap_or([0; 3]));
        }
    }
    (width, height, rgb)
}
