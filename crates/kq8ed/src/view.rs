//! Drawing the map: the ground, then every object as a marker with its
//! outline box, into a plain RGBA picture the window shows.

use kq8_formats::mapimage::GroundPainter;
use kq8_formats::{Terrain, World, WorldObject};

/// What part of the world is on screen.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct View {
    /// World position at the middle of the picture.
    pub center: [f64; 2],
    /// Screen pixels per world unit.
    pub scale: f64,
    pub width: usize,
    pub height: usize,
}

pub const MIN_SCALE: f64 = 0.0005;
pub const MAX_SCALE: f64 = 1.0;

impl View {
    /// North (+Y) is up, so screen y runs against world y.
    pub fn to_screen(&self, x: f64, y: f64) -> (f32, f32) {
        (
            (self.width as f64 / 2.0 + (x - self.center[0]) * self.scale) as f32,
            (self.height as f64 / 2.0 - (y - self.center[1]) * self.scale) as f32,
        )
    }

    pub fn to_world(&self, sx: f64, sy: f64) -> [f64; 2] {
        [
            self.center[0] + (sx - self.width as f64 / 2.0) / self.scale,
            self.center[1] - (sy - self.height as f64 / 2.0) / self.scale,
        ]
    }

    /// Zooms by `factor`, keeping the world point under (sx, sy) in place.
    pub fn zoom_at(&mut self, sx: f64, sy: f64, factor: f64) {
        let before = self.to_world(sx, sy);
        self.scale = (self.scale * factor).clamp(MIN_SCALE, MAX_SCALE);
        let after = self.to_world(sx, sy);
        self.center[0] += before[0] - after[0];
        self.center[1] += before[1] - after[1];
    }

    /// Shows the box (min, max) with a little margin.
    pub fn fit(&mut self, min: [f64; 2], max: [f64; 2]) {
        self.center = [(min[0] + max[0]) / 2.0, (min[1] + max[1]) / 2.0];
        let (w, h) = ((max[0] - min[0]).max(1.0), (max[1] - min[1]).max(1.0));
        let scale = (self.width as f64 / w).min(self.height as f64 / h) * 0.9;
        self.scale = scale.clamp(MIN_SCALE, MAX_SCALE);
    }
}

/// Groups of objects that can be shown or hidden together.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Category {
    Building,
    Object,
    Monster,
    Trigger,
    Effect,
    Player,
}

impl Category {
    pub fn of(o: &WorldObject) -> Category {
        Category::of_class(&o.class)
    }

    pub fn of_class(class: &str) -> Category {
        match class.to_ascii_lowercase().as_str() {
            "kqinterior" => Category::Building,
            "kqmonster" => Category::Monster,
            "kqconner" | "kqcammover" => Category::Player,
            "kqtrap" | "kqportal" | "kqspiritrap" | "kqconvinfo" | "kqswamptile" | "kqlavatile" | "kqpushtile" => {
                Category::Trigger
            }
            "kqemitter" | "kqaudibleobject" | "kqpointlight" | "kqparticlecatcher" | "kqterrainanimator"
            | "kqmusic" | "kqhazer" | "rivercontrol" => Category::Effect,
            _ => Category::Object,
        }
    }

    pub fn color(self) -> [u8; 3] {
        match self {
            Category::Building => [236, 180, 84],
            Category::Object => [238, 238, 238],
            Category::Monster => [255, 92, 92],
            Category::Trigger => [200, 130, 255],
            Category::Effect => [110, 220, 160],
            Category::Player => [64, 220, 255],
        }
    }

    pub fn index(self) -> usize {
        self as usize
    }
}

/// Which categories are shown, by [`Category::index`].
pub type Layers = [bool; 6];

pub struct Picture {
    pub width: usize,
    pub height: usize,
    /// RGBA, top row first.
    pub rgba: Vec<u8>,
}

impl Picture {
    fn blend(&mut self, x: i32, y: i32, color: [u8; 3], alpha: f32) {
        if x < 0 || y < 0 || x >= self.width as i32 || y >= self.height as i32 || alpha <= 0.0 {
            return;
        }
        let at = (y as usize * self.width + x as usize) * 4;
        let a = alpha.min(1.0);
        for c in 0..3 {
            let old = self.rgba[at + c] as f32;
            self.rgba[at + c] = (old + (color[c] as f32 - old) * a) as u8;
        }
    }

    /// Pixel range a shape with these extremes can touch, clipped.
    fn span(&self, min: (f32, f32), max: (f32, f32)) -> Option<(i32, i32, i32, i32)> {
        let x0 = (min.0.floor() as i32).max(0);
        let y0 = (min.1.floor() as i32).max(0);
        let x1 = (max.0.ceil() as i32).min(self.width as i32 - 1);
        let y1 = (max.1.ceil() as i32).min(self.height as i32 - 1);
        (x0 <= x1 && y0 <= y1).then_some((x0, y0, x1, y1))
    }

    pub fn disc(&mut self, center: (f32, f32), radius: f32, color: [u8; 3], alpha: f32) {
        let r = radius + 1.0;
        let Some((x0, y0, x1, y1)) = self.span((center.0 - r, center.1 - r), (center.0 + r, center.1 + r)) else { return };
        for y in y0..=y1 {
            for x in x0..=x1 {
                let d = ((x as f32 + 0.5 - center.0).powi(2) + (y as f32 + 0.5 - center.1).powi(2)).sqrt();
                self.blend(x, y, color, (radius + 0.5 - d).clamp(0.0, 1.0) * alpha);
            }
        }
    }

    pub fn line(&mut self, a: (f32, f32), b: (f32, f32), width: f32, color: [u8; 3], alpha: f32) {
        let pad = width / 2.0 + 1.0;
        let min = (a.0.min(b.0) - pad, a.1.min(b.1) - pad);
        let max = (a.0.max(b.0) + pad, a.1.max(b.1) + pad);
        let Some((x0, y0, x1, y1)) = self.span(min, max) else { return };
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        let len2 = (dx * dx + dy * dy).max(1e-6);
        for y in y0..=y1 {
            for x in x0..=x1 {
                let (px, py) = (x as f32 + 0.5 - a.0, y as f32 + 0.5 - a.1);
                let t = ((px * dx + py * dy) / len2).clamp(0.0, 1.0);
                let d = ((px - t * dx).powi(2) + (py - t * dy).powi(2)).sqrt();
                self.blend(x, y, color, (width / 2.0 + 0.5 - d).clamp(0.0, 1.0) * alpha);
            }
        }
    }

    /// Fills a convex four-corner shape.
    pub fn quad(&mut self, p: &[(f32, f32); 4], color: [u8; 3], alpha: f32) {
        let min = p.iter().fold((f32::MAX, f32::MAX), |m, q| (m.0.min(q.0), m.1.min(q.1)));
        let max = p.iter().fold((f32::MIN, f32::MIN), |m, q| (m.0.max(q.0), m.1.max(q.1)));
        let Some((x0, y0, x1, y1)) = self.span(min, max) else { return };
        for y in y0..=y1 {
            for x in x0..=x1 {
                if inside_quad(p, (x as f32 + 0.5, y as f32 + 0.5)) {
                    self.blend(x, y, color, alpha);
                }
            }
        }
    }
}

fn inside_quad(p: &[(f32, f32); 4], q: (f32, f32)) -> bool {
    let mut sign = 0.0f32;
    for k in 0..4 {
        let (a, b) = (p[k], p[(k + 1) % 4]);
        let cross = (b.0 - a.0) * (q.1 - a.1) - (b.1 - a.1) * (q.0 - a.0);
        if cross != 0.0 {
            if sign != 0.0 && cross.signum() != sign {
                return false;
            }
            sign = cross.signum();
        }
    }
    true
}

/// What to draw besides the world itself.
pub struct Scene<'a> {
    pub world: &'a World,
    pub painter: Option<&'a GroundPainter>,
    pub layers: Layers,
    pub selected: Option<usize>,
    pub hover: Option<usize>,
    /// An object being dragged, shown at this position instead of its own.
    pub moving: Option<(usize, [f64; 2])>,
    /// Draw lines of equal height, this far apart in world units.
    pub contours: Option<f64>,
    /// A terrain brush to outline: world position and radius.
    pub brush: Option<([f64; 2], f64)>,
}

impl Scene<'_> {
    pub fn shown(&self, index: usize) -> bool {
        let o = &self.world.objects[index];
        o.has_place() && self.layers[Category::of(o).index()]
    }

    /// Where the object is drawn (world x, y).
    pub fn place(&self, index: usize) -> [f64; 2] {
        match self.moving {
            Some((i, p)) if i == index => p,
            _ => {
                let p = self.world.objects[index].position;
                [p[0], p[1]]
            }
        }
    }

    /// Screen corners of the object's box, turned by its heading.
    fn corners(&self, view: &View, index: usize) -> Option<[(f32, f32); 4]> {
        let o = &self.world.objects[index];
        let b = o.bounds?;
        let [x, y] = self.place(index);
        let (sin, cos) = o.angles[2].sin_cos();
        let corner = |lx: f32, ly: f32| {
            let (lx, ly) = (lx as f64, ly as f64);
            view.to_screen(x + lx * cos - ly * sin, y + lx * sin + ly * cos)
        };
        Some([
            corner(b.min[0], b.min[1]),
            corner(b.max[0], b.min[1]),
            corner(b.max[0], b.max[1]),
            corner(b.min[0], b.max[1]),
        ])
    }

    /// The object under a screen point: the nearest marker within reach,
    /// else the smallest box containing the point.
    pub fn hit(&self, view: &View, sx: f32, sy: f32) -> Option<usize> {
        let mut best: Option<(usize, f32)> = None;
        for index in (0..self.world.objects.len()).filter(|&i| self.shown(i)) {
            let [x, y] = self.place(index);
            let (px, py) = view.to_screen(x, y);
            let d = ((px - sx).powi(2) + (py - sy).powi(2)).sqrt();
            if d <= 9.0 && best.is_none_or(|(_, bd)| d < bd) {
                best = Some((index, d));
            }
        }
        if best.is_some() {
            return best.map(|b| b.0);
        }
        for index in (0..self.world.objects.len()).filter(|&i| self.shown(i)) {
            let Some(c) = self.corners(view, index) else { continue };
            if inside_quad(&c, (sx, sy)) {
                let area = ((c[1].0 - c[0].0).powi(2) + (c[1].1 - c[0].1).powi(2)).sqrt()
                    * ((c[3].0 - c[0].0).powi(2) + (c[3].1 - c[0].1).powi(2)).sqrt();
                if best.is_none_or(|(_, a)| area < a) {
                    best = Some((index, area));
                }
            }
        }
        best.map(|b| b.0)
    }

    pub fn render(&self, view: &View) -> Picture {
        let (width, height) = (view.width.max(1), view.height.max(1));
        let mut picture = Picture { width, height, rgba: vec![255; width * height * 4] };
        self.ground(view, &mut picture);

        let on_screen = |p: (f32, f32), reach: f32| {
            p.0 > -reach && p.1 > -reach && p.0 < width as f32 + reach && p.1 < height as f32 + reach
        };
        let order = (0..self.world.objects.len()).filter(|&i| self.shown(i));
        // Boxes first so markers stay readable on top of them.
        for index in order.clone() {
            let Some(c) = self.corners(view, index) else { continue };
            if !c.iter().any(|p| on_screen(*p, 0.0)) && !inside_quad(&c, (width as f32 / 2.0, height as f32 / 2.0)) {
                // Rough test: a box with no corner on screen and not covering the middle is skipped.
                let far = c.iter().all(|p| p.0 < 0.0) || c.iter().all(|p| p.1 < 0.0)
                    || c.iter().all(|p| p.0 > width as f32) || c.iter().all(|p| p.1 > height as f32);
                if far {
                    continue;
                }
            }
            let o = &self.world.objects[index];
            let color = Category::of(o).color();
            let size = ((c[2].0 - c[0].0).powi(2) + (c[2].1 - c[0].1).powi(2)).sqrt();
            if size < 3.0 {
                continue;
            }
            let active = self.selected == Some(index) || self.hover == Some(index);
            picture.quad(&c, color, if active { 0.30 } else { 0.14 });
            for k in 0..4 {
                picture.line(c[k], c[(k + 1) % 4], if active { 2.0 } else { 1.0 }, color, if active { 1.0 } else { 0.75 });
            }
        }
        for index in order {
            let [x, y] = self.place(index);
            let p = view.to_screen(x, y);
            if !on_screen(p, 12.0) {
                continue;
            }
            let o = &self.world.objects[index];
            let color = Category::of(o).color();
            let selected = self.selected == Some(index);
            let radius = if selected { 5.5 } else if self.hover == Some(index) { 5.0 } else { 3.5 };
            // A tick shows the heading (the object's own +Y axis).
            let (sin, cos) = o.angles[2].sin_cos();
            let tip = (p.0 - sin as f32 * (radius + 6.0), p.1 - cos as f32 * (radius + 6.0));
            picture.line(p, tip, 3.5, [0, 0, 0], 0.8);
            picture.line(p, tip, 1.5, color, 1.0);
            picture.disc(p, radius + 1.5, [0, 0, 0], 0.85);
            picture.disc(p, radius, if o.hidden { [120, 120, 120] } else { color }, 1.0);
            if selected {
                picture.disc(p, 2.0, [0, 0, 0], 1.0);
            }
        }
        if let Some((at, radius)) = self.brush {
            let c = view.to_screen(at[0], at[1]);
            let r = ((radius * view.scale) as f32).max(3.0);
            let point = |k: usize| {
                let a = k as f32 / 64.0 * std::f32::consts::TAU;
                (c.0 + r * a.cos(), c.1 + r * a.sin())
            };
            for k in 0..64 {
                picture.line(point(k), point(k + 1), 3.0, [0, 0, 0], 0.6);
            }
            for k in 0..64 {
                picture.line(point(k), point(k + 1), 1.4, [255, 255, 255], 1.0);
            }
        }
        picture
    }

    fn ground(&self, view: &View, picture: &mut Picture) {
        const BACKGROUND: [u8; 3] = [24, 26, 31];
        let Some(painter) = self.painter else {
            for px in picture.rgba.chunks_exact_mut(4) {
                px[..3].copy_from_slice(&BACKGROUND);
            }
            return;
        };
        let level = painter.level_for(painter.square() * view.scale);
        let contours: Option<(&Terrain, f64)> = self.world.terrain.as_ref().zip(self.contours);
        let pixel = 1.0 / view.scale;
        let width = picture.width;
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(16);
        let rows_per = picture.height.div_ceil(threads).max(1);
        std::thread::scope(|scope| {
            for (chunk, rows) in picture.rgba.chunks_mut(rows_per * width * 4).enumerate() {
                scope.spawn(move || {
                    for (r, row) in rows.chunks_exact_mut(width * 4).enumerate() {
                        let sy = (chunk * rows_per + r) as f64 + 0.5;
                        for (sx, px) in row.chunks_exact_mut(4).enumerate() {
                            let [x, y] = view.to_world(sx as f64 + 0.5, sy);
                            let mut color = painter.color_at(x, y, level).unwrap_or(BACKGROUND);
                            if let Some((terrain, interval)) = contours {
                                // A line runs where the height band changes to the right or below.
                                let band = |x: f64, y: f64| terrain.height_at(x, y).map(|h| (h / interval).floor());
                                if let Some(here) = band(x, y) {
                                    let other = [band(x + pixel, y), band(x, y - pixel)];
                                    if other.iter().flatten().any(|b| *b != here) {
                                        color = color.map(|c| (c as f32 * 0.45 + 140.0) as u8);
                                    }
                                }
                            }
                            px[..3].copy_from_slice(&color);
                        }
                    }
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screen_and_world_agree() {
        let mut v = View { center: [1000.0, 2000.0], scale: 0.5, width: 800, height: 600 };
        assert_eq!(v.to_screen(1000.0, 2000.0), (400.0, 300.0));
        // North is up.
        assert!(v.to_screen(1000.0, 2100.0).1 < 300.0);
        let w = v.to_world(100.0, 50.0);
        let s = v.to_screen(w[0], w[1]);
        assert!((s.0 - 100.0).abs() < 1e-3 && (s.1 - 50.0).abs() < 1e-3);
        // Zooming keeps the point under the cursor.
        v.zoom_at(100.0, 50.0, 2.0);
        let after = v.to_world(100.0, 50.0);
        assert!((after[0] - w[0]).abs() < 1e-6 && (after[1] - w[1]).abs() < 1e-6);
    }

    #[test]
    fn quad_test_works_for_either_winding() {
        let q = [(0.0, 0.0), (10.0, 0.0), (10.0, 10.0), (0.0, 10.0)];
        let mut r = q;
        r.reverse();
        for quad in [q, r] {
            assert!(inside_quad(&quad, (5.0, 5.0)));
            assert!(!inside_quad(&quad, (15.0, 5.0)));
        }
    }
}
