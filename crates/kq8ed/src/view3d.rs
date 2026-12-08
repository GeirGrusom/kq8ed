//! The 3D view: the ground, the buildings with their textures and a box
//! for every other object, drawn in perspective by a small software
//! rasteriser (no graphics card needed, the same on every platform).

use std::collections::HashMap;

use kq8_formats::interior::{material_textures, Interior};
use kq8_formats::lighting::{building_light, GroundLight, Lights, SurfaceLight};
use kq8_formats::mapimage::terrain_palette;
use kq8_formats::model::Model;
use kq8_formats::{Bounds, Palette, Terrain, Texture, World};

use crate::view::{Category, Picture, Scene};

const NEAR: f64 = 60.0;
const SKY_TOP: [u8; 3] = [70, 110, 170];
const HORIZON: [u8; 3] = [168, 188, 208];

/// How far one sees before the haze takes over.
pub const HAZE: f64 = 250_000.0;

/// A camera that flies freely.
#[derive(Debug, Clone, Copy)]
pub struct Camera {
    pub eye: [f64; 3],
    /// Compass direction the camera looks in, radians; 0 = north (+Y).
    pub yaw: f64,
    /// How far it looks down (negative: up), radians.
    pub pitch: f64,
    pub width: usize,
    pub height: usize,
}

fn dot(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

impl Camera {
    /// Eye position, then the right, up and forward directions.
    pub fn frame(&self) -> ([f64; 3], [f64; 3], [f64; 3], [f64; 3]) {
        let (sy, cy) = self.yaw.sin_cos();
        let (sp, cp) = self.pitch.sin_cos();
        let forward = [sy * cp, cy * cp, -sp];
        let right = [cy, -sy, 0.0];
        let up = [sy * sp, cy * sp, cp];
        (self.eye, right, up, forward)
    }

    pub fn eye(&self) -> [f64; 3] {
        self.frame().0
    }

    /// Pixels per unit of sideways distance at depth 1.
    pub fn focal(&self) -> f64 {
        self.height as f64 / 2.0 / (25f64.to_radians()).tan()
    }

    /// Screen position and depth of a world point in front of the camera.
    pub fn project(&self, p: [f64; 3]) -> Option<(f32, f32, f32)> {
        let (eye, right, up, forward) = self.frame();
        let d = [p[0] - eye[0], p[1] - eye[1], p[2] - eye[2]];
        let z = dot(d, forward);
        if z < NEAR {
            return None;
        }
        let f = self.focal();
        Some((
            (self.width as f64 / 2.0 + dot(d, right) / z * f) as f32,
            (self.height as f64 / 2.0 - dot(d, up) / z * f) as f32,
            z as f32,
        ))
    }

    /// Where the line of sight through a screen point meets the ground.
    pub fn ground_at(&self, terrain: Option<&Terrain>, sx: f64, sy: f64) -> Option<[f64; 2]> {
        let (eye, right, up, forward) = self.frame();
        let f = self.focal();
        let (a, b) = ((sx - self.width as f64 / 2.0) / f, -(sy - self.height as f64 / 2.0) / f);
        let dir = [0, 1, 2].map(|k| forward[k] + right[k] * a + up[k] * b);
        let at = |t: f64| [0, 1, 2].map(|k| eye[k] + dir[k] * t);
        let Some(terrain) = terrain else {
            // No ground: use the level plane at height 0.
            let t = -eye[2] / dir[2];
            return (dir[2] < 0.0 && t > 0.0).then(|| [at(t)[0], at(t)[1]]);
        };
        // Off the map the ground is taken as level with the nearest edge.
        let (w, h) = terrain.extent();
        let above = |p: [f64; 3]| p[2] - terrain.height_at(p[0].clamp(0.0, w), p[1].clamp(0.0, h)).unwrap_or(0.0);
        let step = terrain.square() / 2.0;
        let mut t = 0.0;
        while t < 2_000_000.0 {
            if above(at(t + step)) <= 0.0 {
                let (mut lo, mut hi) = (t, t + step);
                for _ in 0..16 {
                    let mid = (lo + hi) / 2.0;
                    if above(at(mid)) <= 0.0 { hi = mid } else { lo = mid }
                }
                return Some([at(hi)[0], at(hi)[1]]);
            }
            t += step;
        }
        None
    }

    /// Slides the camera level, so that what is `depth` away follows a
    /// drag of (dx, dy) pixels.
    pub fn pan(&mut self, dx: f64, dy: f64, depth: f64) {
        let per_pixel = depth / self.focal();
        let (sy, cy) = self.yaw.sin_cos();
        // Dragging up moves the view forward more the flatter the camera looks.
        let forward = dy * per_pixel / self.pitch.sin().abs().max(0.25);
        self.eye[0] += -dx * per_pixel * cy + forward * sy;
        self.eye[1] += dx * per_pixel * sy + forward * cy;
    }

    /// Flies: `along` the line of sight, `sideways` to the right, and straight `up`.
    pub fn fly(&mut self, along: f64, sideways: f64, up: f64) {
        let (_, right, _, forward) = self.frame();
        for k in 0..3 {
            self.eye[k] += forward[k] * along + right[k] * sideways;
        }
        self.eye[2] += up;
    }

    /// Looks at `target` from `distance` away, keeping the direction.
    pub fn look_at(&mut self, target: [f64; 3], distance: f64) {
        let forward = self.frame().3;
        self.eye = [0, 1, 2].map(|k| target[k] - forward[k] * distance);
    }
}

/// A building ready to draw.
pub struct Building {
    pub shape: Interior,
    /// Texture number per material, if it has one.
    pub textures: Vec<Option<usize>>,
    /// The game's light map for each surface in the file, if it has them.
    pub lights: Option<Vec<Option<SurfaceLight>>>,
}

/// Shapes and textures loaded for the 3D view, kept between frames.
#[derive(Default)]
pub struct Models {
    palette: Option<Palette>,
    pub textures: Vec<Texture>,
    texture_names: HashMap<String, Option<usize>>,
    /// By lower-case "shape|material list".
    buildings: HashMap<String, Option<Building>>,
    /// By lower-case "model file|animation".
    shapes: HashMap<String, Option<Shape>>,
    /// Which shape an object file (and monster type) is drawn with.
    shape_keys: HashMap<String, Option<String>>,
    /// The game's lights for models and its light map for the ground.
    pub lights: Option<Lights>,
    pub ground_light: Option<Option<GroundLight>>,
}

/// An object's model ready to draw.
pub struct Shape {
    pub model: Model,
    /// Texture number per material, if it has one.
    pub textures: Vec<Option<usize>>,
    /// The box around the model.
    pub bounds: Bounds,
}

impl Models {
    fn key(shape: &str, list: &str) -> String {
        format!("{shape}|{list}").to_ascii_lowercase()
    }

    /// Forgets which model each object uses (after its values changed).
    pub fn objects_changed(&mut self) {
        self.shape_keys.clear();
    }

    fn texture(&mut self, world: &World, name: &str) -> Option<usize> {
        if name.is_empty() {
            return None;
        }
        *self.texture_names.entry(name.to_ascii_lowercase()).or_insert_with(|| {
            let texture = world.files.read(name).and_then(|b| Texture::load(&b).ok())?;
            self.textures.push(texture);
            Some(self.textures.len() - 1)
        })
    }

    fn object_key(world: &World, index: usize) -> String {
        let o = &world.objects[index];
        format!("{}|{}", o.kq_file, o.kind).to_ascii_lowercase()
    }

    /// Loads the shapes of every object in the world that is not loaded yet.
    pub fn prepare(&mut self, world: &World) {
        if self.palette.is_none() {
            self.palette = Some(terrain_palette(world));
            self.lights = Some(Lights::load(&world.files));
            self.ground_light = Some(world.terrain.as_ref().and_then(|t| GroundLight::load(&world.files, t)));
        }
        for index in 0..world.objects.len() {
            let object = Self::object_key(world, index);
            if self.shape_keys.contains_key(&object) {
                continue;
            }
            let found = world.model(index);
            let key = found.as_ref().map(|(file, animation)| format!("{file}|{}", animation.as_deref().unwrap_or("")).to_ascii_lowercase());
            if let (Some(key), Some((file, animation))) = (&key, found) {
                if !self.shapes.contains_key(key) {
                    let model = world.files.read(&file).and_then(|b| Model::parse(&b, animation.as_deref()));
                    let shape = model.filter(|m| !m.triangles.is_empty()).map(|model| {
                        let textures = model.materials.iter().map(|m| (m.flags & 0xF == 3).then(|| self.texture(world, &m.texture)).flatten()).collect();
                        let mut bounds = Bounds { min: [f32::MAX; 3], max: [f32::MIN; 3] };
                        for p in model.triangles.iter().flat_map(|t| t.points) {
                            for k in 0..3 {
                                bounds.min[k] = bounds.min[k].min(p[k]);
                                bounds.max[k] = bounds.max[k].max(p[k]);
                            }
                        }
                        Shape { model, textures, bounds }
                    });
                    self.shapes.insert(key.clone(), shape);
                }
            }
            self.shape_keys.insert(object, key);
        }
        for (index, o) in world.objects.iter().enumerate() {
            let (true, Some(shape)) = (o.class.eq_ignore_ascii_case("KQInterior"), &o.shape) else { continue };
            let shape_name = shape;
            let list = world
                .properties(index)
                .into_iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("material"))
                .map_or(String::new(), |p| p.1);
            let key = Self::key(shape, &list);
            if self.buildings.contains_key(&key) {
                continue;
            }
            let building = world.files.read(shape).and_then(|b| Interior::parse(&b)).map(|shape| {
                let names = world.files.read(&list).and_then(|b| material_textures(&b)).unwrap_or_default();
                let textures = names.iter().map(|name| self.texture(world, name)).collect();
                let light_file = format!("{}.dil", shape_name.rsplit_once('.').map_or(shape_name.as_str(), |n| n.0));
                let lights = world.files.read(&light_file).and_then(|b| building_light(&b)).filter(|l| l.len() == shape.surface_count);
                Building { shape, textures, lights }
            });
            self.buildings.insert(key, building);
        }
    }

    fn shape(&self, world: &World, index: usize) -> Option<&Shape> {
        self.shapes.get(self.shape_keys.get(&Self::object_key(world, index))?.as_ref()?)?.as_ref()
    }

    fn building(&self, world: &World, index: usize) -> Option<&Building> {
        self.building_entry(world, index).map(|e| e.1)
    }

    /// An object's building shape and the name it is kept under.
    pub fn building_entry(&self, world: &World, index: usize) -> Option<(String, &Building)> {
        let o = &world.objects[index];
        let shape = o.shape.as_ref().filter(|_| o.class.eq_ignore_ascii_case("KQInterior"))?;
        let list = world.properties(index).into_iter().find(|(k, _)| k.eq_ignore_ascii_case("material"))?.1;
        let key = Self::key(shape, &list);
        let building = self.buildings.get(&key)?.as_ref()?;
        Some((key, building))
    }

    /// An object's model and the name it is kept under.
    pub fn shape_entry(&self, world: &World, index: usize) -> Option<(&str, &Shape)> {
        let key = self.shape_keys.get(&Self::object_key(world, index))?.as_ref()?;
        Some((key, self.shapes.get(key)?.as_ref()?))
    }

    pub fn palette(&self) -> Palette {
        self.palette.clone().unwrap_or_else(Palette::grey)
    }

    /// The box to click an object by: its model's, else its outline box.
    fn click_box(&self, world: &World, index: usize) -> Option<Bounds> {
        self.shape(world, index).map(|s| s.bounds).or(world.objects[index].bounds)
    }
}

/// What a triangle is filled with.
#[derive(Clone, Copy)]
enum Fill<'a> {
    /// The ground: the two values carried across it are world x and y.
    Ground { level: usize },
    /// A texture: the values are texel positions, which repeat.
    /// With `keyed`, black texels are see-through.
    Texture { texture: &'a Texture, shade: f32, tint: f32, keyed: bool },
    /// One solid colour.
    Plain { color: [u8; 3] },
    /// One colour, drawn see-through over what is behind it.
    Glass { color: [u8; 3], alpha: f32 },
}

struct Triangle<'a> {
    /// Screen x, y and 1/depth per corner.
    v: [[f32; 3]; 3],
    /// The two carried values per corner, already divided by depth.
    a: [[f32; 2]; 3],
    fill: Fill<'a>,
    /// The object this belongs to, or `NOTHING`.
    id: u32,
}

const NOTHING: u32 = u32::MAX;

/// What the last 3D picture showed where, for names and clicking.
#[derive(Default)]
pub struct Shown {
    pub markers: Vec<Marker>,
    width: usize,
    ids: Vec<u32>,
}

impl Shown {
    /// For a picture drawn elsewhere: only the markers are known.
    pub fn markers_only(markers: Vec<Marker>) -> Self {
        Shown { markers, width: 0, ids: Vec::new() }
    }

    /// The object at a screen point: a marker close by, else whatever is drawn there.
    pub fn hit(&self, sx: f32, sy: f32, reach: f32) -> Option<usize> {
        let near = |m: &&Marker| (m.x - sx).powi(2) + (m.y - sy).powi(2);
        if let Some(m) = self.markers.iter().min_by(|a, b| near(a).total_cmp(&near(b))) {
            if near(&m) <= reach * reach {
                return Some(m.index);
            }
        }
        if sx < 0.0 || sy < 0.0 || sx as usize >= self.width {
            return None;
        }
        let id = *self.ids.get(sy as usize * self.width + sx as usize)?;
        (id != NOTHING).then_some(id as usize)
    }
}

/// An object's marker on screen, for names and clicking.
#[derive(Debug, Clone, Copy)]
pub struct Marker {
    pub index: usize,
    pub x: f32,
    pub y: f32,
}

/// Turns a point about Y, then X, then Z, as the game places objects.
pub fn rotate(p: [f64; 3], angles: [f64; 3]) -> [f64; 3] {
    let (sx, cx) = angles[0].sin_cos();
    let (sy, cy) = angles[1].sin_cos();
    let (sz, cz) = angles[2].sin_cos();
    let p = [p[0] * cy + p[2] * sy, p[1], -p[0] * sy + p[2] * cy];
    let p = [p[0], p[1] * cx - p[2] * sx, p[1] * sx + p[2] * cx];
    [p[0] * cz - p[1] * sz, p[0] * sz + p[1] * cz, p[2]]
}

struct Builder<'a> {
    camera: &'a Camera,
    frame: ([f64; 3], [f64; 3], [f64; 3], [f64; 3]),
    focal: f64,
    solid: Vec<Triangle<'a>>,
    glass: Vec<Triangle<'a>>,
}

impl<'a> Builder<'a> {
    /// Adds a flat polygon given as world points with their two carried values.
    fn polygon(&mut self, points: &[([f64; 3], [f32; 2])], fill: Fill<'a>, id: u32) {
        let (eye, right, up, forward) = self.frame;
        // To camera space: sideways, upwards, depth.
        let mut view: Vec<([f64; 3], [f32; 2])> = points
            .iter()
            .map(|(p, a)| {
                let d = [p[0] - eye[0], p[1] - eye[1], p[2] - eye[2]];
                ([dot(d, right), dot(d, up), dot(d, forward)], *a)
            })
            .collect();
        if view.iter().all(|v| v.0[2] < NEAR) {
            return;
        }
        if view.iter().any(|v| v.0[2] < NEAR) {
            // Cut away the part behind the camera.
            let mut cut = Vec::with_capacity(view.len() + 2);
            for k in 0..view.len() {
                let (p, q) = (view[k], view[(k + 1) % view.len()]);
                if p.0[2] >= NEAR {
                    cut.push(p);
                }
                if (p.0[2] >= NEAR) != (q.0[2] >= NEAR) {
                    let t = (NEAR - p.0[2]) / (q.0[2] - p.0[2]);
                    let mix = |a: f64, b: f64| a + (b - a) * t;
                    cut.push((
                        [mix(p.0[0], q.0[0]), mix(p.0[1], q.0[1]), NEAR],
                        [p.1[0] + (q.1[0] - p.1[0]) * t as f32, p.1[1] + (q.1[1] - p.1[1]) * t as f32],
                    ));
                }
            }
            view = cut;
        }
        if view.len() < 3 {
            return;
        }
        let (w, h) = (self.camera.width as f64, self.camera.height as f64);
        let screen: Vec<([f32; 3], [f32; 2])> = view
            .iter()
            .map(|(p, a)| {
                let inv = 1.0 / p[2];
                (
                    [(w / 2.0 + p[0] * inv * self.focal) as f32, (h / 2.0 - p[1] * inv * self.focal) as f32, inv as f32],
                    [a[0] * inv as f32, a[1] * inv as f32],
                )
            })
            .collect();
        let off = |f: fn(&[f32; 3]) -> bool| screen.iter().all(|s| f(&s.0));
        if off(|s| s[0] < 0.0) || off(|s| s[1] < 0.0) || screen.iter().all(|s| s.0[0] > w as f32) || screen.iter().all(|s| s.0[1] > h as f32) {
            return;
        }
        let list = if matches!(fill, Fill::Glass { .. }) { &mut self.glass } else { &mut self.solid };
        for k in 1..screen.len() - 1 {
            list.push(Triangle {
                v: [screen[0].0, screen[k].0, screen[k + 1].0],
                a: [screen[0].1, screen[k].1, screen[k + 1].1],
                fill,
                id,
            });
        }
    }
}

/// Draws the triangles into rows `first..first + rows` of the picture.
fn fill_rows(
    triangles: &[Triangle],
    scene: &Scene,
    palette: &Palette,
    width: usize,
    first: usize,
    color: &mut [u8],
    depth: &mut [f32],
    ids: &mut [u32],
    haze: f32,
) {
    let rows = depth.len() / width;
    for t in triangles {
        let [a, b, c] = t.v;
        let area = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
        if area.abs() < 1e-6 {
            continue;
        }
        let y0 = (a[1].min(b[1]).min(c[1]).floor().max(first as f32)) as usize;
        let y1 = (a[1].max(b[1]).max(c[1]).ceil().min((first + rows) as f32 - 1.0)).max(0.0) as usize;
        let x0 = a[0].min(b[0]).min(c[0]).floor().max(0.0) as usize;
        let x1 = (a[0].max(b[0]).max(c[0]).ceil().min(width as f32 - 1.0)).max(0.0) as usize;
        if y0 > y1 || x0 > x1 || y0 >= first + rows {
            continue;
        }
        let glass = matches!(t.fill, Fill::Glass { .. });
        for y in y0..=y1 {
            let py = y as f32 + 0.5;
            let row = (y - first) * width;
            for x in x0..=x1 {
                let px = x as f32 + 0.5;
                // Shares of the three corners at this pixel.
                let w0 = ((b[0] - px) * (c[1] - py) - (b[1] - py) * (c[0] - px)) / area;
                let w1 = ((c[0] - px) * (a[1] - py) - (c[1] - py) * (a[0] - px)) / area;
                let w2 = 1.0 - w0 - w1;
                if w0 < 0.0 || w1 < 0.0 || w2 < 0.0 {
                    continue;
                }
                let inv = w0 * a[2] + w1 * b[2] + w2 * c[2];
                let at = row + x;
                if inv <= depth[at] {
                    continue;
                }
                let u = (w0 * t.a[0][0] + w1 * t.a[1][0] + w2 * t.a[2][0]) / inv;
                let v = (w0 * t.a[0][1] + w1 * t.a[1][1] + w2 * t.a[2][1]) / inv;
                let px_color = &mut color[at * 4..at * 4 + 3];
                let mut rgb = match t.fill {
                    Fill::Ground { level } => {
                        let Some(mut rgb) = scene.painter.and_then(|p| p.color_at(u as f64, v as f64, level)) else { continue };
                        if let Some((at, radius)) = scene.brush {
                            // The brush shows as a ring on the ground itself.
                            let d = ((u as f64 - at[0]).powi(2) + (v as f64 - at[1]).powi(2)).sqrt();
                            let thick = 0.0012 / inv as f64;
                            if (d - radius).abs() < thick {
                                rgb = [255, 255, 255];
                            }
                        }
                        rgb
                    }
                    Fill::Plain { color } => color,
                    Fill::Texture { texture, shade, tint, keyed } => {
                        let (w, h, pixels) = texture.level(0);
                        let tx = (u.rem_euclid(w as f32) as usize).min(w - 1);
                        let ty = (v.rem_euclid(h as f32) as usize).min(h - 1);
                        let c = palette.colors[pixels[ty * w + tx] as usize];
                        if keyed && c == [0, 0, 0] {
                            continue;
                        }
                        [0, 1, 2].map(|k| {
                            let lit = c[k] as f32 * shade;
                            (lit + ([255.0, 200.0, 90.0][k] - lit) * tint).min(255.0) as u8
                        })
                    }
                    Fill::Glass { color, alpha } => {
                        [0, 1, 2].map(|k| (px_color[k] as f32 + (color[k] as f32 - px_color[k] as f32) * alpha) as u8)
                    }
                };
                if !glass {
                    depth[at] = inv;
                    // Far things fade into the sky.
                    let fog = 1.0 - (-1.0 / (inv * haze)).exp();
                    rgb = [0, 1, 2].map(|k| (rgb[k] as f32 + (HORIZON[k] as f32 - rgb[k] as f32) * fog) as u8);
                }
                px_color.copy_from_slice(&rgb);
                ids[at] = t.id;
            }
        }
    }
}

impl Scene<'_> {
    /// Where an object stands in 3D; a dragged object rides on the ground.
    pub fn place3(&self, index: usize) -> [f64; 3] {
        let o = &self.world.objects[index];
        let z = self.world.resolved_z(o);
        match (self.moving, &self.world.terrain) {
            (Some((i, p)), Some(t)) if i == index => {
                let lift = z - t.height_at(o.position[0], o.position[1]).unwrap_or(z);
                [p[0], p[1], t.height_at(p[0], p[1]).unwrap_or(z - lift) + lift]
            }
            (Some((i, p)), None) if i == index => [p[0], p[1], z],
            _ => [o.position[0], o.position[1], z],
        }
    }

    /// Where the objects' markers go on screen, for a picture that was
    /// drawn elsewhere: all that the ground does not hide.
    pub fn markers3d(&self, camera: &Camera) -> Vec<Marker> {
        let eye = camera.eye();
        let mut markers = Vec::new();
        for index in (0..self.world.objects.len()).filter(|&i| self.shown(i)) {
            let origin = self.place3(index);
            let Some((x, y, _)) = camera.project(origin) else { continue };
            if x < 0.0 || y < 0.0 || x >= camera.width as f32 || y >= camera.height as f32 {
                continue;
            }
            let active = self.selected == Some(index) || self.hover == Some(index);
            let hidden = self.world.terrain.as_ref().is_some_and(|terrain| {
                // Walk from just above the object towards the eye.
                (1..32).any(|k| {
                    let t = k as f64 / 32.0;
                    let p = [0, 1, 2].map(|a| origin[a] + (eye[a] - origin[a]) * t);
                    terrain.height_at(p[0], p[1]).is_some_and(|h| p[2] + 150.0 < h)
                })
            });
            if !hidden || active {
                markers.push(Marker { index, x, y });
            }
        }
        markers
    }

    /// The object at a screen point: a marker close by, else the nearest
    /// object whose box the line of sight passes through.
    pub fn pick3d(&self, camera: &Camera, models: &Models, markers: &[Marker], sx: f32, sy: f32, reach: f32) -> Option<usize> {
        let near = |m: &&Marker| (m.x - sx).powi(2) + (m.y - sy).powi(2);
        if let Some(m) = markers.iter().min_by(|a, b| near(a).total_cmp(&near(b))) {
            if near(&m) <= reach * reach {
                return Some(m.index);
            }
        }
        let (eye, right, up, forward) = camera.frame();
        let f = camera.focal();
        let (a, b) = ((sx as f64 - camera.width as f64 / 2.0) / f, -(sy as f64 - camera.height as f64 / 2.0) / f);
        let dir = [0, 1, 2].map(|k| forward[k] + right[k] * a + up[k] * b);
        // Nothing behind the ground can be clicked.
        let terrain = self.world.terrain.as_ref();
        let limit = camera.ground_at(terrain, sx as f64, sy as f64).map_or(f64::MAX, |p| {
            let z = terrain.and_then(|t| t.height_at(p[0], p[1])).unwrap_or(0.0);
            dot([p[0] - eye[0], p[1] - eye[1], z - eye[2]], forward) * 1.02
        });
        let mut best: Option<(bool, f64, usize)> = None;
        for index in (0..self.world.objects.len()).filter(|&i| self.shown(i)) {
            let Some(bounds) = models.click_box(self.world, index) else { continue };
            let o = &self.world.objects[index];
            let origin = self.place3(index);
            // The line of sight in the object's own space.
            let axes = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]].map(|axis| rotate(axis, o.angles));
            let from = [0, 1, 2].map(|k| eye[k] - origin[k]);
            let (start, along) = (axes.map(|axis| dot(from, axis)), axes.map(|axis| dot(dir, axis)));
            let (mut enter, mut leave) = (f64::MIN, f64::MAX);
            for k in 0..3 {
                let (lo, hi) = (bounds.min[k] as f64 - 20.0, bounds.max[k] as f64 + 20.0);
                if along[k].abs() < 1e-12 {
                    if start[k] < lo || start[k] > hi {
                        enter = f64::MAX;
                    }
                    continue;
                }
                let (t0, t1) = ((lo - start[k]) / along[k], (hi - start[k]) / along[k]);
                enter = enter.max(t0.min(t1));
                leave = leave.min(t0.max(t1));
            }
            // Boxes the eye is inside (wide trigger areas, mostly) do not count.
            if enter > leave || enter <= 0.0 || enter > limit {
                continue;
            }
            // Small things win over the big boxes they stand in.
            let large = models.shape(self.world, index).is_none() && !o.class.eq_ignore_ascii_case("KQInterior")
                && (0..2).any(|k| bounds.max[k] - bounds.min[k] > 3000.0);
            if best.is_none_or(|b| (large, enter) < (b.0, b.1)) {
                best = Some((large, enter, index));
            }
        }
        best.map(|b| b.2)
    }

    /// Draws the world in perspective. Also returns where each visible
    /// object's marker ended up on screen.
    pub fn render3d(&self, camera: &Camera, models: &Models) -> (Picture, Shown) {
        let (width, height) = (camera.width.max(1), camera.height.max(1));
        let mut picture = Picture { width, height, rgba: vec![255; width * height * 4] };
        for (y, row) in picture.rgba.chunks_exact_mut(width * 4).enumerate() {
            let t = (y as f32 / (height as f32 * 0.6)).min(1.0);
            let c = [0, 1, 2].map(|k| (SKY_TOP[k] as f32 + (HORIZON[k] as f32 - SKY_TOP[k] as f32) * t) as u8);
            row.chunks_exact_mut(4).for_each(|px| px[..3].copy_from_slice(&c));
        }
        let mut depth = vec![0f32; width * height];
        let mut ids = vec![NOTHING; width * height];
        let mut builder = Builder { camera, frame: camera.frame(), focal: camera.focal(), solid: Vec::new(), glass: Vec::new() };
        let eye = camera.eye();
        // How far one can see before the haze takes over.
        let haze = HAZE as f32;

        // The ground: two triangles per square, split like a chessboard.
        if let (Some(terrain), Some(painter)) = (&self.world.terrain, self.painter) {
            let (cols, rows) = terrain.squares();
            let square = terrain.square();
            let corner = |i: usize, j: usize| {
                let (x, y) = (i as f64 * square, j as f64 * square);
                ([x, y, terrain.height_at(x, y).unwrap_or(0.0)], [x as f32, y as f32])
            };
            for j in 0..rows {
                for i in 0..cols {
                    let middle = [(i as f64 + 0.5) * square - eye[0], (j as f64 + 0.5) * square - eye[1]];
                    let away = (middle[0] * middle[0] + middle[1] * middle[1]).sqrt();
                    if away > haze as f64 * 3.0 {
                        continue;
                    }
                    // Texture detail to match the square's size on screen.
                    let level = painter.level_for(square * builder.focal / away.max(square));
                    let fill = Fill::Ground { level };
                    let (p00, p10, p01, p11) = (corner(i, j), corner(i + 1, j), corner(i, j + 1), corner(i + 1, j + 1));
                    if (i + j) % 2 == 0 {
                        builder.polygon(&[p00, p10, p11], fill, NOTHING);
                        builder.polygon(&[p00, p11, p01], fill, NOTHING);
                    } else {
                        builder.polygon(&[p00, p10, p01], fill, NOTHING);
                        builder.polygon(&[p10, p11, p01], fill, NOTHING);
                    }
                }
            }
        }

        // Objects: buildings as they are, everything else as a box.
        let light = [-0.45f64, 0.45, 0.77];
        let mut places = Vec::new();
        for index in (0..self.world.objects.len()).filter(|&i| self.shown(i)) {
            let o = &self.world.objects[index];
            let origin = self.place3(index);
            places.push((index, origin));
            let active = self.selected == Some(index) || self.hover == Some(index);
            let to_world = |p: [f32; 3]| {
                let r = rotate([p[0] as f64, p[1] as f64, p[2] as f64], o.angles);
                [origin[0] + r[0], origin[1] + r[1], origin[2] + r[2]]
            };
            if let Some(building) = models.building(self.world, index) {
                for surface in &building.shape.surfaces {
                    let Some(texture) = building.textures.get(surface.material as usize).copied().flatten() else { continue };
                    let n = rotate([surface.normal[0] as f64, surface.normal[1] as f64, surface.normal[2] as f64], o.angles);
                    let first = to_world(building.shape.points[surface.corners[0].0 as usize]);
                    // Only the side facing the camera is drawn.
                    if dot(n, [eye[0] - first[0], eye[1] - first[1], eye[2] - first[2]]) <= 0.0 {
                        continue;
                    }
                    let points: Vec<([f64; 3], [f32; 2])> = surface
                        .corners
                        .iter()
                        .map(|(point, uv)| {
                            let texel = [
                                surface.tex_offset[0] + uv[0] * surface.tex_size[0],
                                surface.tex_offset[1] + uv[1] * surface.tex_size[1],
                            ];
                            (to_world(building.shape.points[*point as usize]), texel)
                        })
                        .collect();
                    let shade = (0.55 + 0.55 * dot(n, light).max(0.0)) as f32;
                    let fill = Fill::Texture { texture: &models.textures[texture], shade, tint: if active { 0.3 } else { 0.0 }, keyed: false };
                    builder.polygon(&points, fill, index as u32);
                }
            } else if let Some(shape) = models.shape(self.world, index) {
                for t in &shape.model.triangles {
                    let Some(material) = shape.model.materials.get(t.material) else { continue };
                    let p = t.points.map(to_world);
                    // Corners run clockwise seen from the front; only that side is drawn.
                    let (a, b) = ([0, 1, 2].map(|k| p[2][k] - p[0][k]), [0, 1, 2].map(|k| p[1][k] - p[0][k]));
                    let n = [a[1] * b[2] - a[2] * b[1], a[2] * b[0] - a[0] * b[2], a[0] * b[1] - a[1] * b[0]];
                    let length = dot(n, n).sqrt();
                    if length == 0.0 || dot(n, [eye[0] - p[0][0], eye[1] - p[0][1], eye[2] - p[0][2]]) <= 0.0 {
                        continue;
                    }
                    let shade = (0.6 + 0.5 * (dot(n, light) / length).max(0.0)) as f32;
                    let tint = if active { 0.3 } else { 0.0 };
                    let (fill, size) = match (material.flags & 0xF, shape.textures.get(t.material).copied().flatten()) {
                        (3, Some(texture)) => {
                            let texture = &models.textures[texture];
                            let keyed = material.flags & 0x1000 != 0;
                            (Fill::Texture { texture, shade: if keyed { 1.0 } else { shade }, tint, keyed }, [texture.width as f32, texture.height as f32])
                        }
                        (2, _) => (Fill::Plain { color: [0, 1, 2].map(|k| (material.rgb[k] as f32 * shade).min(255.0) as u8) }, [1.0, 1.0]),
                        _ => continue,
                    };
                    let corners = [0, 1, 2].map(|k| (p[k], [t.coords[k][0] * size[0], t.coords[k][1] * size[1]]));
                    builder.polygon(&corners, fill, index as u32);
                }
            } else if let Some(b) = o.bounds {
                let color = Category::of(o).color();
                // Big boxes (trigger areas mostly) must not hide what stands in them.
                let large = (0..2).any(|k| b.max[k] - b.min[k] > 3000.0);
                let corner = |k: usize| {
                    let pick = |axis: usize| if k >> axis & 1 == 0 { b.min[axis] } else { b.max[axis] };
                    (to_world([pick(0), pick(1), pick(2)]), [0.0, 0.0])
                };
                const FACES: [([usize; 4], f32); 6] = [
                    ([4, 5, 7, 6], 1.0),
                    ([0, 1, 5, 4], 0.8),
                    ([2, 3, 7, 6], 0.8),
                    ([0, 2, 6, 4], 0.65),
                    ([1, 3, 7, 5], 0.65),
                    ([0, 1, 3, 2], 0.5),
                ];
                for (face, shade) in FACES {
                    let fill = Fill::Glass { color: color.map(|c| (c as f32 * shade) as u8), alpha: if active { 0.6 } else if large { 0.1 } else { 0.4 } };
                    builder.polygon(&face.map(corner), fill, index as u32);
                }
            }
        }

        // Fill the picture, one band of rows per thread.
        let palette = models.palette.clone().unwrap_or_else(Palette::grey);
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(16);
        let band = height.div_ceil(threads).max(1);
        for triangles in [&builder.solid, &builder.glass] {
            std::thread::scope(|scope| {
                let bands = picture.rgba.chunks_mut(band * width * 4).zip(depth.chunks_mut(band * width)).zip(ids.chunks_mut(band * width));
                for (k, ((color, depth), ids)) in bands.enumerate() {
                    let palette = &palette;
                    scope.spawn(move || fill_rows(triangles, self, palette, width, k * band, color, depth, ids, haze));
                }
            });
        }

        // Markers on top, unless something solid is in front of them.
        let mut markers = Vec::new();
        for (index, origin) in places {
            let Some((sx, sy, z)) = camera.project(origin) else { continue };
            if sx < 0.0 || sy < 0.0 || sx >= width as f32 || sy >= height as f32 {
                continue;
            }
            let o = &self.world.objects[index];
            let selected = self.selected == Some(index);
            let active = selected || self.hover == Some(index);
            // Hidden behind something else (an object's own model does not hide its marker).
            let at = sy as usize * width + sx as usize;
            let behind = depth[at] > 1.0 / (z * 0.97) && ids[at] != index as u32;
            if behind && !active {
                continue;
            }
            let color = Category::of(o).color();
            let radius = if selected { 5.5 } else if active { 5.0 } else { 3.5 };
            picture.disc((sx, sy), radius + 1.5, [0, 0, 0], 0.85);
            picture.disc((sx, sy), radius, if o.hidden { [120, 120, 120] } else { color }, 1.0);
            if selected {
                picture.disc((sx, sy), 2.0, [0, 0, 0], 1.0);
            }
            markers.push(Marker { index, x: sx, y: sy });
        }
        (picture, Shown { markers, width, ids })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TARGET: [f64; 3] = [1000.0, 2000.0, 0.0];

    fn camera() -> Camera {
        let mut c = Camera { eye: [0.0; 3], yaw: 0.0, pitch: 0.8, width: 800, height: 600 };
        c.look_at(TARGET, 5000.0);
        c
    }

    #[test]
    fn target_is_in_the_middle_and_ground_points_come_back() {
        let c = camera();
        let (x, y, z) = c.project(TARGET).unwrap();
        assert!((x - 400.0).abs() < 0.01 && (y - 300.0).abs() < 0.01 && (z - 5000.0).abs() < 0.1);
        // Looking north: a point further north is higher on screen, east is to the right.
        assert!(c.project([1000.0, 2500.0, 0.0]).unwrap().1 < 300.0);
        assert!(c.project([1500.0, 2000.0, 0.0]).unwrap().0 > 400.0);
        let (sx, sy, _) = c.project([1300.0, 2600.0, 0.0]).unwrap();
        let back = c.ground_at(None, sx as f64, sy as f64).unwrap();
        assert!((back[0] - 1300.0).abs() < 1.0 && (back[1] - 2600.0).abs() < 1.0, "{back:?}");
        // Looking at the sky hits nothing.
        assert!(c.ground_at(None, 400.0, -4000.0).is_none());
    }

    #[test]
    fn panning_and_flying_move_the_eye() {
        let mut c = camera();
        c.yaw = std::f64::consts::FRAC_PI_2; // looking east
        let before = c.eye;
        c.pan(0.0, 10.0, 5000.0);
        assert!(c.eye[0] > before[0] && (c.eye[1] - before[1]).abs() < 1e-6 && c.eye[2] == before[2]);
        // Forward goes where the camera looks (east and down), right is south, up is up.
        let before = c.eye;
        c.fly(100.0, 0.0, 0.0);
        assert!(c.eye[0] > before[0] && c.eye[2] < before[2] && (c.eye[1] - before[1]).abs() < 1e-6);
        let d = [0, 1, 2].map(|k| c.eye[k] - before[k]);
        assert!((dot(d, d).sqrt() - 100.0).abs() < 1e-6);
        let before = c.eye;
        c.fly(0.0, 50.0, 7.0);
        assert!((c.eye[1] - before[1] + 50.0).abs() < 1e-6 && (c.eye[2] - before[2] - 7.0).abs() < 1e-9);
    }

    #[test]
    fn objects_turn_about_z_last() {
        let p = rotate([1.0, 0.0, 0.0], [0.0, 0.0, std::f64::consts::FRAC_PI_2]);
        assert!(p[0].abs() < 1e-9 && (p[1] - 1.0).abs() < 1e-9);
        let p = rotate([0.0, 0.0, 1.0], [0.0, std::f64::consts::FRAC_PI_2, 0.0]);
        assert!((p[0] - 1.0).abs() < 1e-9 && p[2].abs() < 1e-9);
    }
}
