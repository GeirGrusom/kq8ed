//! KQ8 Map Editor: shows a world of King's Quest: Mask of Eternity from
//! above and lets you move the objects its start-up scripts place.
//!
//! ```text
//! kq8ed [--game <install folder>] [--world <name>] [--save-dir <folder>]
//! ```
//! Changed files are written to the world's patch folder inside the
//! install (which the game reads before its archives) unless `--save-dir`
//! names another place. The original archives are never touched.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod gl3d;
mod view;
mod view3d;

use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;

use kq8_formats::mapimage::GroundPainter;
use kq8_formats::script::format_number;
use kq8_formats::terrain::{CellChange, SculptMode, SculptStroke, Snapshot};
use kq8_formats::{GameDir, PlaceSource, World, WorldObject};
use slint::{ComponentHandle, Model, ModelRc, SharedPixelBuffer, SharedString, VecModel};
use view::{Category, Layers, Scene, View};
use view3d::{Camera, Models, Shown};

slint::include_modules!();

type Place = ([f64; 3], [f64; 3]);

/// One undoable change.
enum Edit {
    /// An object's place before and after.
    Place { index: usize, before: Place, after: Place },
    /// A copy was added at `index`, with this `loadKQ` line.
    Add { index: usize, object: WorldObject, text: String },
    /// The object at `index` was removed; its line read `old_line`.
    Delete { index: usize, object: WorldObject, old_line: String },
    /// A value in the object's file, before and after (`None` = not there).
    Value { index: usize, key: String, before: Option<String>, after: Option<String> },
    /// The object got a file of its own.
    Unique { index: usize, old_file: String, old_line: String },
    /// One brush stroke on the terrain, and the objects that rode along
    /// with the ground: their places before and after.
    Terrain { cells: Vec<CellChange>, places: Vec<(usize, Place, Place)> },
}

enum Drag {
    None,
    Pan { last: (f32, f32) },
    /// Looking around with the 3D camera.
    Look { last: (f32, f32) },
    /// Button went down on an object; becomes a move once the pointer travels.
    Press { index: usize, start: (f32, f32), grab: [f64; 2] },
    Move { index: usize, grab: [f64; 2], at: [f64; 2] },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Tool {
    Objects,
    Paint,
    Sculpt,
}

/// A terrain brush stroke in progress.
struct Stroke {
    before: Snapshot,
    sculpt: Option<SculptStroke>,
    /// Objects that will follow the ground, with its height under them
    /// before the stroke.
    riders: Vec<(usize, f64)>,
}

struct App {
    /// The map is shown in perspective.
    three_d: bool,
    camera: Camera,
    /// Keys held that fly the camera: W, S, A, D, E (up), Q (down).
    fly_keys: [bool; 6],
    fly_fast: bool,
    /// Flying speed, world units a second.
    fly_speed: f64,
    /// How far away the thing under the pointer was when a pan began.
    pan_depth: f64,
    models: RefCell<Models>,
    /// What the last 3D picture showed where.
    shown: RefCell<Shown>,
    /// The graphics card draws the 3D view (set once OpenGL is there).
    gl_ready: Rc<Cell<bool>>,
    /// The 3D picture must be drawn again.
    gl_dirty: Cell<bool>,
    /// The window shows the graphics card's picture (not one of ours).
    gl_shown: Cell<bool>,
    /// Goes up with every world loaded.
    world_serial: u64,
    /// Ground squares changed since the graphics card last saw them.
    ground_changed: Cell<Option<(usize, usize, usize, usize)>>,
    tool: Tool,
    /// Brush radius in ground squares.
    brush_size: f32,
    /// Brush strength, 1-10.
    strength: f32,
    sculpt_mode: SculptMode,
    /// Objects with a height of their own keep their height above sculpted ground.
    follow_ground: bool,
    /// Ground material number the paint brush lays down.
    material: u8,
    /// Whether the material list has been filled for this world.
    materials_listed: bool,
    stroke: Option<Stroke>,
    /// World position under the pointer, if it is over the map.
    cursor: Option<[f64; 2]>,
    game: Option<GameDir>,
    world: Option<World>,
    painter: Option<GroundPainter>,
    view: View,
    /// Physical pixels per logical pixel.
    factor: f32,
    layers: Layers,
    show_labels: bool,
    /// Draw the ground (off for levels built inside buildings, where it is in the way).
    show_ground: bool,
    /// Light the 3D view as the game does (else evenly, for working in).
    game_light: bool,
    filter: String,
    /// Object indices in the order the list shows them.
    rows: Vec<usize>,
    selected: Option<usize>,
    hover: Option<usize>,
    drag: Drag,
    undo: Vec<Edit>,
    redo: Vec<Edit>,
    save_dir: Option<PathBuf>,
    close_warned: bool,
    /// Object files that can be added, as (file, class); read on first use.
    library: Option<Vec<(String, String)>>,
    /// The list shows the library instead of the world's objects.
    library_mode: bool,
    /// Library entry that the next click on the map places.
    armed: Option<usize>,
    /// The view still shows the whole world, so a resized window refits it.
    auto_fit: bool,
}

fn rgb(c: [u8; 3]) -> slint::Color {
    slint::Color::from_rgb_u8(c[0], c[1], c[2])
}

fn config_file() -> Option<PathBuf> {
    let base = if cfg!(windows) {
        std::env::var_os("APPDATA").map(PathBuf::from)
    } else {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
    };
    base.map(|b| b.join("kq8ed").join("game-folder.txt"))
}

impl App {
    fn scene(&self) -> Option<Scene<'_>> {
        Some(Scene {
            world: self.world.as_ref()?,
            painter: self.painter.as_ref().filter(|_| self.show_ground),
            layers: self.layers,
            selected: self.selected,
            hover: self.hover,
            moving: match self.drag {
                Drag::Move { index, at, .. } => Some((index, at)),
                _ => None,
            },
            contours: (self.tool == Tool::Sculpt)
                .then(|| self.world.as_ref()?.terrain.as_ref().map(|t| t.step() * 2.0))
                .flatten(),
            brush: self.cursor.filter(|_| self.tool != Tool::Objects).map(|at| (at, self.brush_radius())),
        })
    }

    /// Brush radius in world units. The height brush always reaches at
    /// least the nearest grid point.
    fn brush_radius(&self) -> f64 {
        let square = self.world.as_ref().and_then(|w| w.terrain.as_ref()).map_or(4096.0, |t| t.square());
        let squares = if self.tool == Tool::Sculpt { self.brush_size.max(0.75) } else { self.brush_size };
        squares as f64 * square
    }

    // ---- terrain ---------------------------------------------------------

    /// Fills the list of ground materials for the paint tool.
    fn list_materials(&mut self, ui: &AppWindow) {
        let (Some(world), Some(painter)) = (&self.world, &mut self.painter) else { return };
        let Some(terrain) = &world.terrain else { return };
        const SIZE: usize = 40;
        let mut rows = Vec::new();
        for index in 0..terrain.material_table.len().min(256) {
            let Some(rgba) = painter.swatch(world, terrain, index, SIZE) else { continue };
            let buffer = SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&rgba, SIZE as u32, SIZE as u32);
            let name = &terrain.material_table[index].texture;
            rows.push(MaterialRow {
                index: index as i32,
                name: name.rsplit_once('.').map_or(name.as_str(), |n| n.0).into(),
                swatch: slint::Image::from_rgba8(buffer),
            });
        }
        ui.set_materials(ModelRc::new(VecModel::from(rows)));
        ui.set_material(self.material as i32);
        self.materials_listed = true;
    }

    fn set_tool(&mut self, ui: &AppWindow, tool: Tool) {
        self.end_stroke(ui);
        self.tool = tool;
        self.drag = Drag::None;
        self.hover = None;
        self.arm(ui, None);
        if tool != Tool::Objects {
            self.select(ui, None, false);
            if self.world.as_ref().is_some_and(|w| w.terrain.is_none()) {
                ui.set_status("This world has no terrain to edit.".into());
            }
        }
        if tool == Tool::Paint && !self.materials_listed {
            self.list_materials(ui);
        }
        self.redraw(ui);
    }

    /// One touch of the brush at the pointer.
    fn dab(&mut self, ui: &AppWindow) {
        let radius = self.brush_radius();
        let (Some(at), Some(world), Some(stroke)) = (self.cursor, &mut self.world, &mut self.stroke) else { return };
        let Some(terrain) = &mut world.terrain else { return };
        let touched = match (self.tool, &mut stroke.sculpt) {
            (Tool::Paint, _) => terrain.paint(at[0], at[1], radius, self.material),
            (Tool::Sculpt, Some(sculpt)) => {
                let amount = match self.sculpt_mode {
                    SculptMode::Raise | SculptMode::Lower | SculptMode::Fill | SculptMode::Drain => self.strength * 0.06,
                    SculptMode::Smooth | SculptMode::Flatten | SculptMode::Level => self.strength * 0.04,
                };
                // Grid points; the squares around them are one further out on the low side.
                terrain
                    .sculpt(sculpt, self.sculpt_mode, at[0], at[1], radius, amount)
                    .map(|(x0, y0, x1, y1)| (x0.saturating_sub(1), y0.saturating_sub(1), x1, y1))
            }
            _ => None,
        };
        if let (Some(squares), Some(painter), Some(terrain)) = (touched, &mut self.painter, &world.terrain) {
            painter.refresh(world, terrain, squares);
            Self::note_ground(&self.ground_changed, squares);
            self.redraw(ui);
        }
    }

    fn begin_stroke(&mut self, ui: &AppWindow) {
        let Some(world) = &self.world else { return };
        let Some(terrain) = &world.terrain else { return };
        if self.tool == Tool::Sculpt && self.sculpt_mode.is_water() && terrain.floor.is_none() {
            ui.set_status("This world has no picture of the ground under water, so its water cannot be changed.".into());
            return;
        }
        // Things with a height of their own ride along when the land moves
        // (ones that stand on the ground do so anyway).
        let rides = self.tool == Tool::Sculpt && self.follow_ground && !self.sculpt_mode.is_water();
        let riders = world
            .objects
            .iter()
            .enumerate()
            .filter(|(_, o)| rides && o.can_move() && (o.source == PlaceSource::KqFile || (o.position[2] != -1.0 && o.position[2] != -2.0)))
            .filter_map(|(index, o)| Some((index, terrain.height_at(o.position[0], o.position[1])?)))
            .collect();
        self.stroke = Some(Stroke {
            before: terrain.snapshot(),
            sculpt: (self.tool == Tool::Sculpt).then(|| terrain.begin_sculpt()),
            riders,
        });
        self.dab(ui);
    }

    /// Ends the stroke and records it for undo.
    fn end_stroke(&mut self, ui: &AppWindow) {
        let Some(stroke) = self.stroke.take() else { return };
        let Some(world) = &mut self.world else { return };
        let Some(terrain) = &world.terrain else { return };
        let cells = terrain.changes_since(&stroke.before);
        if cells.is_empty() {
            self.refresh_state(ui);
            return;
        }
        let moved: Vec<(usize, f64)> = stroke
            .riders
            .iter()
            .filter_map(|&(index, was)| {
                let o = &world.objects[index];
                let by = (terrain.height_at(o.position[0], o.position[1])? - was).round();
                (by != 0.0).then_some((index, by))
            })
            .collect();
        let mut places = Vec::new();
        for (index, by) in moved {
            let o = &world.objects[index];
            let before = (o.position, o.angles);
            let after = ([before.0[0], before.0[1], before.0[2] + by], before.1);
            if world.set_place(index, after.0, after.1).is_ok() {
                places.push((index, before, after));
            }
        }
        if !places.is_empty() {
            let one = places.len() == 1;
            ui.set_status(format!("{} object{} moved with the ground.", places.len(), if one { "" } else { "s" }).into());
        }
        self.undo.push(Edit::Terrain { cells, places });
        self.redo.clear();
        self.after_change(ui);
    }

    /// Makes the material under the pointer the one to paint with.
    fn pick_material(&mut self, ui: &AppWindow) {
        let (Some(at), Some(terrain)) = (self.cursor, self.world.as_ref().and_then(|w| w.terrain.as_ref())) else { return };
        let (i, j) = ((at[0] / terrain.square()) as usize, (at[1] / terrain.square()) as usize);
        let (cols, rows) = terrain.squares();
        if at[0] < 0.0 || at[1] < 0.0 || i >= cols || j >= rows {
            return;
        }
        if let Some(index) = terrain.material_index(i, j) {
            self.material = index;
            ui.set_material(index as i32);
            let name = terrain.material_at(i, j).map_or("(no texture)", |m| m.texture.as_str());
            ui.set_status(format!("Painting with material {index}, {name}.").into());
        }
    }

    fn save_dir(&self) -> Option<PathBuf> {
        let world = self.world.as_ref()?;
        self.save_dir.clone().or_else(|| self.game.as_ref().map(|g| g.patch_dir(&world.name)))
    }

    // ---- opening ---------------------------------------------------------

    fn open_game(&mut self, ui: &AppWindow, dir: PathBuf, world: Option<&str>) {
        match GameDir::open(&dir) {
            Ok(game) => {
                let worlds = game.worlds();
                let names: Vec<SharedString> = worlds.iter().map(SharedString::from).collect();
                ui.set_worlds(ModelRc::new(VecModel::from(names)));
                ui.set_has_game(true);
                if let Some(file) = config_file() {
                    let _ = std::fs::create_dir_all(file.parent().unwrap());
                    let _ = std::fs::write(file, dir.to_string_lossy().as_bytes());
                }
                self.game = Some(game);
                self.world = None;
                let first = world
                    .and_then(|w| worlds.iter().position(|n| n.eq_ignore_ascii_case(w)))
                    .unwrap_or(0);
                if !worlds.is_empty() {
                    self.load_world(ui, first);
                }
            }
            Err(e) => ui.set_status(format!("{e}").into()),
        }
    }

    fn load_world(&mut self, ui: &AppWindow, index: usize) {
        let Some(game) = &self.game else { return };
        let Some(name) = game.worlds().get(index).cloned() else { return };
        match World::load(game, &name) {
            Ok(world) => {
                self.painter = world.terrain.as_ref().map(|t| GroundPainter::new(&world, t));
                self.world = Some(world);
                self.selected = None;
                self.hover = None;
                self.drag = Drag::None;
                self.models = RefCell::default();
                self.world_serial += 1;
                self.ground_changed.set(None);
                self.undo.clear();
                self.redo.clear();
                self.library = None;
                self.stroke = None;
                self.materials_listed = false;
                self.material = 0;
                ui.set_materials(ModelRc::new(VecModel::from(Vec::<MaterialRow>::new())));
                self.library_mode = false;
                self.armed = None;
                ui.set_library_mode(false);
                ui.set_armed(-1);
                ui.set_world_index(index as i32);
                ui.set_world_name(name.as_str().into());
                if self.tool == Tool::Paint {
                    self.list_materials(ui);
                }
                self.fit();
                self.refresh_list(ui);
                self.refresh_selection(ui);
                self.refresh_state(ui);
                self.redraw(ui);
                let world = self.world.as_ref().unwrap();
                let placed = world.objects.iter().filter(|o| o.has_place()).count();
                let mut status = format!("{name}: {} objects, {placed} on the map.", world.objects.len());
                if let Some(dir) = self.save_dir() {
                    status.push_str(&format!(" Saving writes to {}", dir.display()));
                }
                if !world.warnings.is_empty() {
                    status.push_str(&format!(" ({} warnings, first: {})", world.warnings.len(), world.warnings[0]));
                }
                ui.set_status(status.into());
            }
            Err(e) => ui.set_status(format!("Cannot load {name}: {e}").into()),
        }
    }

    /// Shows everything that is placed (or the whole ground if nothing is).
    fn fit(&mut self) {
        let Some(world) = &self.world else { return };
        let placed: Vec<[f64; 3]> = world.objects.iter().filter(|o| o.has_place()).map(|o| o.position).collect();
        let extent = world.terrain.as_ref().map(|t| t.extent());
        let inside = |p: &&[f64; 3]| extent.is_none_or(|(w, h)| p[0] >= 0.0 && p[1] >= 0.0 && p[0] <= w && p[1] <= h);
        let points: Vec<&[f64; 3]> = placed.iter().filter(inside).collect();
        if points.len() >= 2 {
            // Ignore the few strays (things parked far off the playable area).
            let spread = |axis: usize| {
                let mut v: Vec<f64> = points.iter().map(|p| p[axis]).collect();
                v.sort_by(f64::total_cmp);
                let cut = v.len() * 3 / 100;
                (v[cut], v[v.len() - 1 - cut])
            };
            let ((x0, x1), (y0, y1)) = (spread(0), spread(1));
            let pad = ((x1 - x0).max(y1 - y0) * 0.08).max(2000.0);
            self.view.fit([x0 - pad, y0 - pad], [x1 + pad, y1 + pad]);
        } else if let Some((w, h)) = extent {
            self.view.fit([0.0, 0.0], [w, h]);
        }
        self.auto_fit = true;
    }

    // ---- 3D view --------------------------------------------------------

    /// The camera, sized to the map area.
    fn camera(&self) -> Camera {
        Camera { width: self.view.width, height: self.view.height, ..self.camera }
    }

    fn ground_height(&self, x: f64, y: f64) -> f64 {
        let Some(terrain) = self.world.as_ref().and_then(|w| w.terrain.as_ref()) else { return 0.0 };
        let (w, h) = terrain.extent();
        terrain.height_at(x.clamp(0.0, w), y.clamp(0.0, h)).unwrap_or(0.0)
    }

    /// Switches between the map and the 3D view, keeping the same spot in the middle.
    fn set_three_d(&mut self, ui: &AppWindow, on: bool) {
        if on == self.three_d {
            return;
        }
        self.end_stroke(ui);
        self.drag = Drag::None;
        self.hover = None;
        self.cursor = None;
        if on {
            let [x, y] = self.view.center;
            // Far enough to see about what the map showed.
            let across = self.view.height as f64 / self.view.scale;
            let distance = (across / 2.0 / 25f64.to_radians().tan()).clamp(2_000.0, 400_000.0);
            self.camera.pitch = 0.7;
            self.camera.look_at([x, y, self.ground_height(x, y)], distance);
        } else {
            // What the camera looked at, or where it was.
            let (w, h) = (self.view.width as f32 / 2.0, self.view.height as f32 / 2.0);
            let near = |p: &[f64; 2]| (p[0] - self.camera.eye[0]).hypot(p[1] - self.camera.eye[1]) < 400_000.0;
            self.view.center = self.world_at(w, h).filter(near).unwrap_or([self.camera.eye[0], self.camera.eye[1]]);
            self.fly_keys = [false; 6];
            ui.set_dots(ModelRc::new(VecModel::from(Vec::<MapDot>::new())));
            self.auto_fit = false;
        }
        self.three_d = on;
        ui.set_three_d(on);
        if on {
            ui.set_status("3D view: W A S D fly (Shift: faster), right-drag looks around (then Q and E go down and up, the wheel sets the speed), drag slides, wheel moves.".into());
        }
        self.redraw(ui);
    }

    /// The point of the world (on the ground, in 3D) under a screen point.
    fn world_at(&self, sx: f32, sy: f32) -> Option<[f64; 2]> {
        if !self.three_d {
            return Some(self.view.to_world(sx as f64, sy as f64));
        }
        let terrain = self.world.as_ref().and_then(|w| w.terrain.as_ref());
        self.camera().ground_at(terrain, sx as f64, sy as f64)
    }

    fn hit_at(&self, scene: &Scene, sx: f32, sy: f32) -> Option<usize> {
        if self.three_d && self.gl_ready.get() {
            scene.pick3d(&self.camera(), &self.models.borrow(), &self.shown.borrow().markers, sx, sy, 9.0 * self.factor)
        } else if self.three_d {
            self.shown.borrow().hit(sx, sy, 9.0 * self.factor)
        } else {
            scene.hit(&self.view, sx, sy)
        }
    }

    /// Moves the view by a drag of this many pixels.
    fn pan_by(&mut self, dx: f32, dy: f32) {
        if self.three_d {
            self.camera.height = self.view.height;
            self.camera.pan(dx as f64, dy as f64, self.pan_depth);
        } else {
            self.auto_fit = false;
            self.view.center[0] -= dx as f64 / self.view.scale;
            self.view.center[1] += dy as f64 / self.view.scale;
        }
    }

    /// Remembers that these ground squares must be sent to the graphics card again.
    fn note_ground(changed: &Cell<Option<(usize, usize, usize, usize)>>, r: (usize, usize, usize, usize)) {
        changed.set(Some(changed.get().map_or(r, |o| (o.0.min(r.0), o.1.min(r.1), o.2.max(r.2), o.3.max(r.3)))));
    }

    fn redraw3d(&self, ui: &AppWindow, scene: &Scene) {
        let started = std::time::Instant::now();
        self.models.borrow_mut().prepare(scene.world);
        let shown = if self.gl_ready.get() {
            // The graphics card draws the picture when the window is next drawn.
            self.gl_dirty.set(true);
            ui.window().request_redraw();
            let markers = scene.markers3d(&self.camera());
            let dots: Vec<MapDot> = markers
                .iter()
                .map(|m| {
                    let o = &scene.world.objects[m.index];
                    let active = self.selected == Some(m.index) || self.hover == Some(m.index);
                    MapDot {
                        x: m.x / self.factor,
                        y: m.y / self.factor,
                        size: if active { 12.0 } else { 8.0 },
                        color: if o.hidden { slint::Color::from_rgb_u8(120, 120, 120) } else { rgb(Category::of(o).color()) },
                    }
                })
                .collect();
            ui.set_dots(ModelRc::new(VecModel::from(dots)));
            Shown::markers_only(markers)
        } else {
            let (picture, shown) = scene.render3d(&self.camera(), &self.models.borrow());
            if std::env::var_os("KQ8ED_TIMING").is_some() {
                eprintln!("drew 3D {} x {} in {:.1} ms", picture.width, picture.height, started.elapsed().as_secs_f64() * 1000.0);
            }
            let buffer = SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&picture.rgba, picture.width as u32, picture.height as u32);
            self.gl_shown.set(false);
        ui.set_map_image(slint::Image::from_rgba8(buffer));
            shown
        };
        let mut labels = Vec::new();
        for m in &shown.markers {
            let o = &scene.world.objects[m.index];
            let active = self.selected == Some(m.index) || self.hover == Some(m.index);
            labels.push((active, MapLabel {
                x: (m.x / self.factor) + 9.0,
                y: (m.y / self.factor) - 7.0,
                text: o.label().into(),
                color: if active { slint::Color::from_rgb_u8(255, 255, 255) } else { rgb(Category::of(o).color()) },
            }));
        }
        if !self.show_labels || labels.len() > 140 {
            labels.retain(|l| l.0);
        }
        ui.set_labels(ModelRc::new(VecModel::from(labels.into_iter().map(|l| l.1).collect::<Vec<_>>())));
        *self.shown.borrow_mut() = shown;
        if self.gl_ready.get() && std::env::var_os("KQ8ED_TIMING").is_some() {
            eprintln!("prepared 3D in {:.1} ms", started.elapsed().as_secs_f64() * 1000.0);
        }
    }

    // ---- showing ---------------------------------------------------------

    fn redraw(&self, ui: &AppWindow) {
        let Some(scene) = self.scene() else { return };
        if self.view.width < 2 || self.view.height < 2 {
            return;
        }
        if self.three_d {
            self.redraw3d(ui, &scene);
            return;
        }
        let started = std::time::Instant::now();
        let picture = scene.render(&self.view);
        if std::env::var_os("KQ8ED_TIMING").is_some() {
            eprintln!("drew {} x {} in {:.1} ms", picture.width, picture.height, started.elapsed().as_secs_f64() * 1000.0);
        }
        let buffer = SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(
            &picture.rgba,
            picture.width as u32,
            picture.height as u32,
        );
        self.gl_shown.set(false);
        ui.set_map_image(slint::Image::from_rgba8(buffer));

        // Names: all of them when few are in view, else only the active ones.
        let mut labels = Vec::new();
        let world = scene.world;
        let (w, h) = (self.view.width as f32, self.view.height as f32);
        for index in (0..world.objects.len()).filter(|&i| scene.shown(i)) {
            let [x, y] = scene.place(index);
            let (sx, sy) = self.view.to_screen(x, y);
            if sx < 0.0 || sy < 0.0 || sx > w || sy > h {
                continue;
            }
            let o = &world.objects[index];
            let active = self.selected == Some(index) || self.hover == Some(index);
            labels.push((active, MapLabel {
                x: (sx / self.factor) + 9.0,
                y: (sy / self.factor) - 7.0,
                text: o.label().into(),
                color: if active { slint::Color::from_rgb_u8(255, 255, 255) } else { rgb(Category::of(o).color()) },
            }));
        }
        if !self.show_labels || labels.len() > 140 {
            labels.retain(|l| l.0);
        }
        let labels: Vec<MapLabel> = labels.into_iter().map(|l| l.1).collect();
        ui.set_labels(ModelRc::new(VecModel::from(labels)));
    }

    fn refresh_list(&mut self, ui: &AppWindow) {
        let Some(world) = &self.world else { return };
        let needle = self.filter.trim().to_ascii_lowercase();
        self.rows.clear();
        let mut rows = Vec::new();
        if self.library_mode {
            let library = self.library.get_or_insert_with(|| world.library());
            for (index, (file, class)) in library.iter().enumerate() {
                if !needle.is_empty() && !format!("{file} {class}").to_ascii_lowercase().contains(&needle) {
                    continue;
                }
                rows.push(ObjectRow {
                    index: index as i32,
                    name: file.as_str().into(),
                    detail: class.trim_start_matches("KQ").into(),
                    color: rgb(Category::of_class(class).color()),
                    placed: true,
                });
            }
            ui.set_list_summary(format!("{} OF {} OBJECT FILES", rows.len(), library.len()).into());
            ui.set_objects(ModelRc::new(VecModel::from(rows)));
            return;
        }
        for (index, o) in world.objects.iter().enumerate() {
            let category = Category::of(o);
            if o.has_place() && !self.layers[category.index()] {
                continue;
            }
            let detail = if o.kind.is_empty() { o.class.trim_start_matches("KQ").to_string() } else { o.kind.clone() };
            if !needle.is_empty()
                && !format!("{} {} {} {}", o.label(), o.class, o.kind, o.kq_file).to_ascii_lowercase().contains(&needle)
            {
                continue;
            }
            self.rows.push(index);
            rows.push(ObjectRow {
                index: index as i32,
                name: o.label().into(),
                detail: detail.into(),
                color: rgb(category.color()),
                placed: o.has_place(),
            });
        }
        ui.set_list_summary(format!("{} OF {} OBJECTS", rows.len(), world.objects.len()).into());
        ui.set_objects(ModelRc::new(VecModel::from(rows)));
    }

    fn refresh_selection(&self, ui: &AppWindow) {
        ui.set_selected(self.selected.map_or(-1, |i| i as i32));
        let (Some(world), Some(index)) = (&self.world, self.selected) else {
            ui.set_sel_props(ModelRc::new(VecModel::from(Vec::<Property>::new())));
            return;
        };
        let o = &world.objects[index];
        ui.set_sel_name(o.label().into());
        let class = if o.kind.is_empty() { o.class.clone() } else { format!("{} · {}", o.class, o.kind) };
        ui.set_sel_class(class.into());
        let how = match &o.source {
            PlaceSource::KqFile => "place written in the file",
            PlaceSource::ScriptLine => "place written on the loadKQ line",
            PlaceSource::MonsterRow { .. } => "a row of the monster table",
            PlaceSource::Computed => "place worked out by the script",
            PlaceSource::None => "no place in the world",
        };
        ui.set_sel_origin(format!("{} · loaded by {} · {how}", o.kq_file, world.origin(index)).into());
        ui.set_sel_movable(o.can_move());
        ui.set_sel_copyable(world.can_copy(index));
        let sharing = world.sharing(index);
        let monster = matches!(o.source, PlaceSource::MonsterRow { .. });
        ui.set_sel_can_unique(world.can_copy(index) && sharing > 1);
        ui.set_sel_can_add_value(!monster);
        ui.set_sel_shared_note(
            if monster {
                "One row of the monster table. Use @ for a column's default.".to_string()
            } else if sharing > 1 {
                format!("{} is shared by {sharing} objects: a change here changes all of them.", o.kq_file)
            } else {
                "Clear a value to remove it.".to_string()
            }
            .into(),
        );
        let (p, a) = match self.drag {
            Drag::Move { index: i, at, .. } if i == index => ([at[0], at[1], o.position[2]], o.angles),
            _ => (o.position, o.angles),
        };
        ui.set_sel_x(format_number(p[0]).into());
        ui.set_sel_y(format_number(p[1]).into());
        ui.set_sel_z(format_number(p[2]).into());
        ui.set_sel_dir_x(format_number(a[0]).into());
        ui.set_sel_dir_y(format_number(a[1]).into());
        ui.set_sel_dir_z(format_number(a[2]).into());
        let mut notes = Vec::new();
        if o.has_place() {
            let z = world.resolved_z(o);
            if (z - o.position[2]).abs() > 0.5 {
                notes.push(format!("Stands on the ground at height {}.", format_number(z.round())));
            }
            notes.push(format!("Heading {}°.", format_number((a[2].to_degrees() * 10.0).round() / 10.0)));
        }
        match o.source {
            PlaceSource::Computed => notes.push("Placed by script commands; it cannot be moved here yet.".into()),
            PlaceSource::None => notes.push("This object has no position.".into()),
            _ => {}
        }
        if o.hidden {
            notes.push("Hidden when the world starts.".into());
        }
        ui.set_sel_note(notes.join(" ").into());
        let props: Vec<Property> = world
            .properties(index)
            .into_iter()
            .map(|(key, value)| Property { key: key.into(), value: value.into() })
            .collect();
        ui.set_sel_props(ModelRc::new(VecModel::from(props)));
    }

    fn refresh_state(&self, ui: &AppWindow) {
        ui.set_dirty(self.world.as_ref().is_some_and(|w| w.is_changed()));
        ui.set_can_undo(!self.undo.is_empty());
        ui.set_can_redo(!self.redo.is_empty());
    }

    fn select(&mut self, ui: &AppWindow, index: Option<usize>, reveal: bool) {
        self.selected = index;
        self.refresh_selection(ui);
        if let (true, Some(row)) = (reveal, index.and_then(|i| self.rows.iter().position(|r| *r == i))) {
            // After the list has taken in any new rows.
            let weak = ui.as_weak();
            slint::Timer::single_shot(std::time::Duration::from_millis(30), move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_reveal_row(-1);
                    ui.set_reveal_row(row as i32);
                }
            });
        }
    }

    // ---- editing ---------------------------------------------------------

    /// Applies a place to the world; on failure tells the user why.
    fn apply(&mut self, ui: &AppWindow, index: usize, place: Place) -> bool {
        let Some(world) = &mut self.world else { return false };
        match world.set_place(index, place.0, place.1) {
            Ok(()) => true,
            Err(e) => {
                ui.set_status(e.into());
                false
            }
        }
    }

    fn edit(&mut self, ui: &AppWindow, index: usize, after: Place) {
        let Some(world) = &self.world else { return };
        let o = &world.objects[index];
        let before = (o.position, o.angles);
        if before != after && self.apply(ui, index, after) {
            self.undo.push(Edit::Place { index, before, after });
            self.redo.clear();
        }
        self.after_change(ui);
    }

    fn after_change(&mut self, ui: &AppWindow) {
        self.models.borrow_mut().objects_changed();
        self.refresh_selection(ui);
        self.refresh_state(ui);
        self.redraw(ui);
    }

    fn step_history(&mut self, ui: &AppWindow, back: bool) {
        let Some(edit) = (if back { self.undo.pop() } else { self.redo.pop() }) else { return };
        let Some(world) = &mut self.world else { return };
        self.hover = None;
        self.drag = Drag::None;
        // Adding and removing are each other's reverse.
        let (edit, selected) = match (edit, back) {
            (Edit::Place { index, before, after }, _) => {
                let target = if back { before } else { after };
                if let Err(e) = world.set_place(index, target.0, target.1) {
                    ui.set_status(e.into());
                }
                (Edit::Place { index, before, after }, Some(index))
            }
            (Edit::Value { index, key, before, after }, _) => {
                let target = if back { &before } else { &after };
                if let Err(e) = world.set_value(index, &key, target.as_deref()) {
                    ui.set_status(e.into());
                }
                (Edit::Value { index, key, before, after }, Some(index))
            }
            (Edit::Unique { index, old_file, old_line }, true) => {
                world.undo_unique(index, old_file.clone(), old_line.clone());
                (Edit::Unique { index, old_file, old_line }, Some(index))
            }
            (Edit::Unique { index, old_file, old_line }, false) => match world.make_unique(index) {
                Ok((old_file, old_line)) => (Edit::Unique { index, old_file, old_line }, Some(index)),
                Err(e) => {
                    ui.set_status(e.into());
                    (Edit::Unique { index, old_file, old_line }, Some(index))
                }
            },
            (Edit::Terrain { cells, places }, _) => {
                if let Some(terrain) = &mut world.terrain {
                    terrain.apply(&cells, !back);
                }
                for (index, before, after) in &places {
                    let target = if back { before } else { after };
                    if let Err(e) = world.set_place(*index, target.0, target.1) {
                        ui.set_status(e.into());
                    }
                }
                if let (Some(painter), Some(terrain)) = (&mut self.painter, &world.terrain) {
                    let (cols, rows) = terrain.squares();
                    painter.refresh(world, terrain, (0, 0, cols - 1, rows - 1));
                    Self::note_ground(&self.ground_changed, (0, 0, cols - 1, rows - 1));
                }
                (Edit::Terrain { cells, places }, None)
            }
            (Edit::Add { index, .. }, true) => {
                let (object, text) = world.take_inserted(index);
                (Edit::Add { index, object, text }, None)
            }
            (Edit::Add { index, object, text }, false) => {
                world.insert_object(index, object.clone(), text.clone());
                (Edit::Add { index, object, text }, Some(index))
            }
            (Edit::Delete { index, object, old_line }, true) => {
                world.uncomment(index, object.clone(), old_line.clone());
                (Edit::Delete { index, object, old_line }, Some(index))
            }
            (Edit::Delete { index, object, old_line }, false) => match world.comment_out(index) {
                Ok((object, old_line)) => (Edit::Delete { index, object, old_line }, None),
                Err(e) => {
                    ui.set_status(e.into());
                    (Edit::Delete { index, object, old_line }, None)
                }
            },
        };
        self.selected = selected;
        if back { self.redo.push(edit) } else { self.undo.push(edit) }
        self.refresh_list(ui);
        self.after_change(ui);
    }

    /// Adds a copy of the selected object a little to the side and selects it.
    fn duplicate(&mut self, ui: &AppWindow) {
        let (Some(index), Some(world)) = (self.selected, &self.world) else { return };
        let p = world.objects[index].position;
        // About 24 pixels away, so the copy is easy to grab.
        let offset = (24.0 * self.factor as f64 / self.view.scale).round().max(1.0);
        let place = self.moved_place(index, p[0] + offset, p[1] - offset).map_or(p, |pl| pl.0);
        let world = self.world.as_mut().unwrap();
        match world.duplicate(index, place) {
            Ok(copy) => {
                let object = world.objects[copy].clone();
                ui.set_status(format!("Added {} (a copy of {}).", object.label(), world.objects[index].label()).into());
                self.undo.push(Edit::Add { index: copy, object, text: String::new() });
                self.redo.clear();
                self.hover = None;
                self.refresh_list(ui);
                self.select(ui, Some(copy), true);
            }
            Err(e) => ui.set_status(e.into()),
        }
        self.refresh_state(ui);
        self.redraw(ui);
    }

    /// Changes one value of the selected object's file; empty text removes it.
    fn set_value(&mut self, ui: &AppWindow, key: &str, text: &str) {
        let (Some(index), Some(world)) = (self.selected, &mut self.world) else { return };
        let monster = matches!(world.objects[index].source, PlaceSource::MonsterRow { .. });
        let after = (!text.trim().is_empty() || monster).then(|| text.trim().to_string());
        let sharing = world.sharing(index);
        match world.set_value(index, key.trim(), after.as_deref()) {
            Ok(before) if before == after => {}
            Ok(before) => {
                let what = match &after {
                    Some(v) => format!("{} = {v}", key.trim()),
                    None => format!("{} removed", key.trim()),
                };
                let scope = if sharing > 1 && !monster { format!(" for {sharing} objects") } else { String::new() };
                ui.set_status(format!("{what}{scope}.").into());
                self.undo.push(Edit::Value { index, key: key.trim().to_string(), before, after });
                self.redo.clear();
            }
            Err(e) => ui.set_status(e.into()),
        }
        self.refresh_list(ui);
        self.after_change(ui);
    }

    /// Gives the selected object its own copy of its file.
    fn make_unique(&mut self, ui: &AppWindow) {
        let (Some(index), Some(world)) = (self.selected, &mut self.world) else { return };
        match world.make_unique(index) {
            Ok((old_file, old_line)) => {
                let o = &world.objects[index];
                ui.set_status(format!("{} now has its own file, {} (a copy of {old_file}).", o.label(), o.kq_file).into());
                self.undo.push(Edit::Unique { index, old_file, old_line });
                self.redo.clear();
            }
            Err(e) => ui.set_status(e.into()),
        }
        self.after_change(ui);
    }

    /// Chooses the library entry the next map click places (`None`: none).
    fn arm(&mut self, ui: &AppWindow, entry: Option<usize>) {
        self.armed = entry;
        ui.set_armed(entry.map_or(-1, |i| i as i32));
        if let Some((file, _)) = entry.and_then(|i| self.library.as_ref()?.get(i)) {
            ui.set_status(format!("Click on the map to place {file}. Esc cancels.").into());
        }
    }

    /// Adds the armed library entry at a world position and selects it.
    fn place_armed(&mut self, ui: &AppWindow, at: [f64; 2]) {
        let Some(file) = self.armed.and_then(|i| self.library.as_ref()?.get(i)).map(|e| e.0.clone()) else { return };
        let Some(world) = &mut self.world else { return };
        match world.add_object(&file, at[0], at[1]) {
            Ok(index) => {
                let object = world.objects[index].clone();
                ui.set_status(format!("Added {} from {file}.", object.label()).into());
                // Make sure the new object is visible.
                self.layers[Category::of(&object).index()] = true;
                ui.set_layers(ModelRc::new(VecModel::from(self.layers.to_vec())));
                let text = world.load_line(index);
                self.undo.push(Edit::Add { index, object, text });
                self.redo.clear();
                self.arm(ui, None);
                self.library_mode = false;
                ui.set_library_mode(false);
                self.refresh_list(ui);
                self.select(ui, Some(index), true);
            }
            Err(e) => ui.set_status(e.into()),
        }
        self.after_change(ui);
    }

    /// Removes the selected object from the world.
    fn delete(&mut self, ui: &AppWindow) {
        let (Some(index), Some(world)) = (self.selected, &mut self.world) else { return };
        match world.comment_out(index) {
            Ok((object, old_line)) => {
                ui.set_status(format!("Removed {} (its loadKQ line is now a comment).", object.label()).into());
                self.undo.push(Edit::Delete { index, object, old_line });
                self.redo.clear();
                self.selected = None;
                self.hover = None;
                self.drag = Drag::None;
                self.refresh_list(ui);
            }
            Err(e) => ui.set_status(e.into()),
        }
        self.after_change(ui);
    }

    /// A new position for an object moved to (x, y): an object with its own
    /// height keeps its height above the ground.
    fn moved_place(&self, index: usize, x: f64, y: f64) -> Option<Place> {
        let world = self.world.as_ref()?;
        let o = &world.objects[index];
        let mut z = o.position[2];
        let marker = o.source != PlaceSource::KqFile && (z == -1.0 || z == -2.0);
        if let (false, Some(t)) = (marker, &world.terrain) {
            if let (Some(old), Some(new)) = (t.height_at(o.position[0], o.position[1]), t.height_at(x, y)) {
                z = (z + new - old).round();
            }
        }
        Some(([x.round(), y.round(), z], o.angles))
    }

    fn save(&mut self, ui: &AppWindow) {
        let Some(dir) = self.save_dir() else { return };
        let Some(world) = &mut self.world else { return };
        match world.save(&dir) {
            Ok(written) if written.is_empty() => ui.set_status("Nothing to save.".into()),
            Ok(written) => {
                let names: Vec<String> =
                    written.iter().filter_map(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned()).collect();
                ui.set_status(format!("Saved {} to {}", names.join(", "), dir.display()).into());
            }
            Err(e) => ui.set_status(format!("Cannot save to {}: {e}", dir.display()).into()),
        }
        self.refresh_state(ui);
    }

    // ---- input -----------------------------------------------------------

    fn pointer(&mut self, ui: &AppWindow, kind: i32, button: i32, x: f32, y: f32) {
        let (sx, sy) = (x * self.factor, y * self.factor);
        if self.three_d {
            // The right button turns the camera, whatever the tool.
            if kind == 0 && button == 1 {
                if self.tool == Tool::Paint {
                    self.cursor = self.world_at(sx, sy);
                    self.pick_material(ui);
                }
                self.drag = Drag::Look { last: (sx, sy) };
                return;
            }
            if let (2, &Drag::Look { last }) = (kind, &self.drag) {
                self.camera.yaw += (sx - last.0) as f64 * 0.004;
                self.camera.pitch = (self.camera.pitch + (sy - last.1) as f64 * 0.004).clamp(-1.5, 1.5);
                self.drag = Drag::Look { last: (sx, sy) };
                self.redraw(ui);
                return;
            }
            if kind == 0 {
                // A pan keeps what was under the pointer under it.
                let eye = self.camera.eye;
                let depth = self.world_at(sx, sy).map(|p| {
                    let z = self.ground_height(p[0], p[1]);
                    ((p[0] - eye[0]).powi(2) + (p[1] - eye[1]).powi(2) + (z - eye[2]).powi(2)).sqrt()
                });
                self.pan_depth = depth.unwrap_or(10_000.0).clamp(500.0, 200_000.0);
            }
        }
        if self.tool != Tool::Objects {
            self.terrain_pointer(ui, kind, button, sx, sy);
            return;
        }
        let Some(scene) = self.scene() else { return };
        let at = self.world_at(sx, sy);
        match kind {
            0 if button == 0 && self.armed.is_some() => {
                if let Some(at) = at {
                    self.place_armed(ui, at);
                }
            }
            0 => {
                let hit = if button == 0 { self.hit_at(&scene, sx, sy) } else { None };
                match hit {
                    Some(index) => {
                        let p = scene.place(index);
                        // In 3D the grip is the object's own spot: the pointer may be on a wall high above it.
                        let at = at.filter(|_| !self.three_d).unwrap_or(p);
                        self.drag = Drag::Press { index, start: (sx, sy), grab: [at[0] - p[0], at[1] - p[1]] };
                        self.select(ui, Some(index), true);
                    }
                    None => {
                        self.drag = Drag::Pan { last: (sx, sy) };
                        if button == 0 {
                            self.select(ui, None, false);
                        }
                    }
                }
                self.redraw(ui);
            }
            2 => {
                match self.drag {
                    Drag::Pan { last } => {
                        self.pan_by(sx - last.0, sy - last.1);
                        self.drag = Drag::Pan { last: (sx, sy) };
                        self.redraw(ui);
                    }
                    Drag::Press { index, start, grab } => {
                        let travelled = ((sx - start.0).powi(2) + (sy - start.1).powi(2)).sqrt() > 4.0 * self.factor;
                        let movable = self.world.as_ref().is_some_and(|w| w.objects[index].can_move());
                        if let (true, true, Some(at)) = (travelled, movable, at) {
                            self.drag = Drag::Move { index, grab, at: [at[0] - grab[0], at[1] - grab[1]] };
                            self.refresh_selection(ui);
                            self.redraw(ui);
                        }
                    }
                    Drag::Move { index, grab, .. } => {
                        if let Some(at) = at {
                            self.drag = Drag::Move { index, grab, at: [(at[0] - grab[0]).round(), (at[1] - grab[1]).round()] };
                            self.refresh_selection(ui);
                            self.redraw(ui);
                        }
                    }
                    Drag::Look { .. } => {}
                    Drag::None => {
                        let hover = self.hit_at(&scene, sx, sy);
                        if hover != self.hover {
                            self.hover = hover;
                            self.redraw(ui);
                        }
                    }
                }
                if let Some(at) = at {
                    self.show_cursor(ui, at);
                }
            }
            _ => {
                let drag = std::mem::replace(&mut self.drag, Drag::None);
                if let Drag::Move { index, at, .. } = drag {
                    if kind == 1 {
                        if let Some(place) = self.moved_place(index, at[0], at[1]) {
                            self.edit(ui, index, place);
                            return;
                        }
                    }
                    self.after_change(ui);
                }
            }
        }
    }

    /// Pointer handling for the terrain tools.
    fn terrain_pointer(&mut self, ui: &AppWindow, kind: i32, button: i32, sx: f32, sy: f32) {
        let at = self.world_at(sx, sy);
        match kind {
            0 if button == 0 => {
                self.cursor = at;
                self.begin_stroke(ui);
            }
            0 if button == 1 && self.tool == Tool::Paint => {
                self.cursor = at;
                self.pick_material(ui);
            }
            0 => self.drag = Drag::Pan { last: (sx, sy) },
            2 => {
                if let Drag::Pan { last } = self.drag {
                    self.pan_by(sx - last.0, sy - last.1);
                    self.drag = Drag::Pan { last: (sx, sy) };
                }
                self.cursor = self.world_at(sx, sy);
                // Paint follows the pointer; heights change with time (see the timer).
                if self.stroke.is_some() && self.tool == Tool::Paint {
                    self.dab(ui);
                }
                self.redraw(ui);
                if let Some(at) = self.cursor {
                    self.show_cursor(ui, at);
                }
            }
            _ => {
                self.drag = Drag::None;
                self.end_stroke(ui);
                if kind == 3 {
                    self.cursor = None;
                    self.redraw(ui);
                }
            }
        }
    }

    fn show_cursor(&self, ui: &AppWindow, at: [f64; 2]) {
        let terrain = self.world.as_ref().and_then(|w| w.terrain.as_ref());
        let material = terrain
            .filter(|t| self.tool == Tool::Paint && t.height_at(at[0], at[1]).is_some())
            .and_then(|t| {
                let (cols, rows) = t.squares();
                let (i, j) = (((at[0] / t.square()) as usize).min(cols - 1), ((at[1] / t.square()) as usize).min(rows - 1));
                Some(format!("   {} ({})", t.material_at(i, j)?.texture, t.material_index(i, j)?))
            })
            .unwrap_or_default();
        let ground = terrain
            .and_then(|t| t.height_at(at[0], at[1]))
            .map_or(String::new(), |h| {
                // Water lies between the surface and the bed under it.
                let depth = terrain.and_then(|t| t.floor_at(at[0], at[1])).map_or(0.0, |bed| h - bed);
                let water = if depth >= 1.0 { format!("   water {depth:.0} deep") } else { String::new() };
                format!("   ground {h:.0}{water}{material}")
            });
        let scale = if self.three_d {
            String::new()
        } else {
            format!("   ·   1 px = {:.0} units", 1.0 / self.view.scale * self.factor as f64)
        };
        ui.set_cursor_text(format!("x {:.0}   y {:.0}{ground}{scale}", at[0], at[1]).into());
    }

    fn key(&mut self, ui: &AppWindow, name: &str, control: bool, shift: bool) -> bool {
        let lower = name.to_ascii_lowercase();
        if control {
            match lower.as_str() {
                "z" if shift => self.step_history(ui, false),
                "z" => self.step_history(ui, true),
                "y" => self.step_history(ui, false),
                "s" => self.save(ui),
                "d" => self.duplicate(ui),
                _ => return false,
            }
            return true;
        }
        if self.three_d {
            // Flying: W, A, S, D; Q and E (down, up) while looking around.
            self.fly_fast = shift;
            let looking = matches!(self.drag, Drag::Look { .. });
            let key = match lower.as_str() {
                "w" => Some(0),
                "s" => Some(1),
                "a" => Some(2),
                "d" => Some(3),
                "e" if looking => Some(4),
                "q" if looking => Some(5),
                _ => None,
            };
            if let Some(key) = key {
                self.fly_keys[key] = true;
                return true;
            }
        }
        if lower == "escape" && self.armed.is_some() {
            self.arm(ui, None);
            ui.set_status("".into());
            return true;
        }
        if self.tool != Tool::Objects {
            // Brush size from the keyboard, as in paint programs.
            let size = match lower.as_str() {
                "[" => Some((self.brush_size - 0.5).max(0.0)),
                "]" => Some((self.brush_size + 0.5).min(12.0)),
                _ => None,
            };
            if let Some(size) = size {
                self.brush_size = size;
                ui.set_brush_size(size);
                self.redraw(ui);
            }
            return size.is_some();
        }
        if lower == "escape" {
            self.drag = Drag::None;
            self.select(ui, None, false);
            self.redraw(ui);
            return true;
        }
        if lower == "f" {
            self.fit();
            if self.three_d {
                self.three_d = false;
                self.set_three_d(ui, true);
            }
            self.redraw(ui);
            return true;
        }
        let Some(index) = self.selected else { return false };
        if lower == "delete" {
            self.delete(ui);
            return true;
        }
        let Some(o) = self.world.as_ref().map(|w| &w.objects[index]) else { return false };
        if !o.can_move() {
            return false;
        }
        let step = if shift { 100.0 } else { 10.0 };
        let turn = if shift { 1f64.to_radians() } else { 15f64.to_radians() };
        let (p, a) = (o.position, o.angles);
        let round = |v: f64| (v * 10000.0).round() / 10000.0;
        let place = match lower.as_str() {
            "left" => self.moved_place(index, p[0] - step, p[1]),
            "right" => self.moved_place(index, p[0] + step, p[1]),
            "up" => self.moved_place(index, p[0], p[1] + step),
            "down" => self.moved_place(index, p[0], p[1] - step),
            "q" => Some((p, [a[0], a[1], round(a[2] + turn)])),
            "e" => Some((p, [a[0], a[1], round(a[2] - turn)])),
            _ => None,
        };
        match place {
            Some(place) => {
                self.edit(ui, index, place);
                true
            }
            None => false,
        }
    }

    fn place_accepted(&mut self, ui: &AppWindow) {
        let Some(index) = self.selected else { return };
        let texts = [ui.get_sel_x(), ui.get_sel_y(), ui.get_sel_z(), ui.get_sel_dir_x(), ui.get_sel_dir_y(), ui.get_sel_dir_z()];
        let mut n = [0.0f64; 6];
        for (value, text) in n.iter_mut().zip(&texts) {
            match text.trim().replace(',', ".").parse::<f64>() {
                Ok(v) if v.is_finite() => *value = v,
                _ => {
                    ui.set_status(format!("“{text}” is not a number.").into());
                    self.refresh_selection(ui);
                    return;
                }
            }
        }
        self.edit(ui, index, ([n[0], n[1], n[2]], [n[3], n[4], n[5]]));
    }
}

fn option(args: &[String], name: &str) -> Option<String> {
    args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned()
}

fn main() -> Result<(), slint::PlatformError> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("kq8ed [--game <install folder>] [--world <name>] [--save-dir <folder>]");
        return Ok(());
    }
    let ui = AppWindow::new()?;
    let app = Rc::new(RefCell::new(App {
        three_d: false,
        camera: Camera { eye: [0.0, 0.0, 30000.0], yaw: 0.0, pitch: 0.7, width: 1, height: 1 },
        fly_keys: [false; 6],
        fly_fast: false,
        fly_speed: 8000.0,
        pan_depth: 10000.0,
        models: RefCell::default(),
        shown: RefCell::default(),
        gl_ready: Rc::new(Cell::new(false)),
        gl_dirty: Cell::new(false),
        gl_shown: Cell::new(false),
        world_serial: 0,
        ground_changed: Cell::new(None),
        tool: Tool::Objects,
        brush_size: 1.0,
        strength: 4.0,
        sculpt_mode: SculptMode::Raise,
        follow_ground: true,
        material: 0,
        materials_listed: false,
        stroke: None,
        cursor: None,
        game: None,
        world: None,
        painter: None,
        view: View { center: [0.0, 0.0], scale: 0.01, width: 1, height: 1 },
        factor: 1.0,
        layers: [true; 6],
        show_labels: true,
        show_ground: true,
        game_light: true,
        filter: String::new(),
        rows: Vec::new(),
        selected: None,
        hover: None,
        drag: Drag::None,
        undo: Vec::new(),
        redo: Vec::new(),
        save_dir: option(&args, "--save-dir").map(PathBuf::from),
        close_warned: false,
        library: None,
        library_mode: false,
        armed: None,
        auto_fit: true,
    }));

    // Each handler borrows the app for the length of one event.
    macro_rules! handler {
        (|$app:ident, $ui:ident $(, $arg:ident)*| $body:expr) => {{
            let app = app.clone();
            let weak = ui.as_weak();
            move |$($arg),*| {
                let $ui = weak.unwrap();
                let mut guard = app.borrow_mut();
                let $app = &mut *guard;
                $body
            }
        }};
    }

    // The 3D view on the graphics card: drawn into a texture just before
    // the window draws itself. Without OpenGL the editor draws it itself.
    {
        let app = app.clone();
        let weak = ui.as_weak();
        let ready = app.borrow().gl_ready.clone();
        let mut renderer: Option<gl3d::Gl3d> = None;
        let timing = std::env::var_os("KQ8ED_TIMING").is_some();
        let software = std::env::var_os("KQ8ED_SOFTWARE_3D").is_some();
        let result = ui.window().set_rendering_notifier(move |state, api| match (state, api) {
            (slint::RenderingState::RenderingSetup, slint::GraphicsAPI::NativeOpenGL { get_proc_address }) if !software => {
                let gl = unsafe { glow::Context::from_loader_function_cstr(|name| get_proc_address(name)) };
                match gl3d::Gl3d::new(gl) {
                    Ok(r) => {
                        renderer = Some(r);
                        ready.set(true);
                    }
                    Err(e) => eprintln!("kq8ed: 3D view without the graphics card: {e}"),
                }
            }
            (slint::RenderingState::BeforeRendering, _) => {
                let (Some(r), Some(ui), Ok(app)) = (renderer.as_mut(), weak.upgrade(), app.try_borrow()) else { return };
                if !app.three_d || !app.gl_dirty.replace(false) {
                    return;
                }
                let Some(scene) = app.scene() else { return };
                let started = std::time::Instant::now();
                let before = r.picture();
                let frame = gl3d::Frame {
                    scene: &scene,
                    camera: app.camera(),
                    models: &app.models.borrow(),
                    world_serial: app.world_serial,
                    game_light: app.game_light,
                    // Kept for later while the ground is not shown.
                    ground_changed: scene.painter.and_then(|_| app.ground_changed.take()),
                };
                if let Err(e) = r.render(&frame) {
                    eprintln!("kq8ed: 3D view: {e}");
                    return;
                }
                if timing {
                    eprintln!("drew 3D on the graphics card in {:.1} ms", started.elapsed().as_secs_f64() * 1000.0);
                }
                let Some((texture, width, height)) = r.picture() else { return };
                if before != r.picture() || !app.gl_shown.replace(true) {
                    let image = unsafe { slint::BorrowedOpenGLTextureBuilder::new_gl_2d_rgba_texture(texture, (width, height).into()) }
                        .origin(slint::BorrowedOpenGLTextureOrigin::BottomLeft)
                        .build();
                    ui.set_map_image(image);
                }
            }
            (slint::RenderingState::RenderingTeardown, _) => {
                renderer = None;
                ready.set(false);
            }
            _ => {}
        });
        if let Err(e) = result {
            eprintln!("kq8ed: 3D view without the graphics card: {e}");
        }
    }

    ui.on_canvas_resized(handler!(|app, ui, width, height| {
        app.factor = ui.window().scale_factor();
        app.view.width = (width * app.factor).round().max(1.0) as usize;
        app.view.height = (height * app.factor).round().max(1.0) as usize;
        if app.auto_fit {
            app.fit();
        }
        app.redraw(&ui);
    }));
    ui.on_pointer(handler!(|app, ui, kind, button, x, y| app.pointer(&ui, kind, button, x, y)));
    ui.on_scrolled(handler!(|app, ui, x, y, delta| {
        let factor = (delta as f64 / 240.0).exp().clamp(0.5, 2.0);
        if app.three_d {
            if matches!(app.drag, Drag::Look { .. }) {
                // While looking around the wheel sets the flying speed.
                app.fly_speed = (app.fly_speed * factor).clamp(500.0, 200_000.0);
                ui.set_status(format!("Flying speed {:.0} units a second.", app.fly_speed).into());
            } else {
                app.camera.fly(app.fly_speed * 0.25 * factor.ln() / 0.5, 0.0, 0.0);
                app.redraw(&ui);
            }
            return;
        }
        app.auto_fit = false;
        app.view.zoom_at((x * app.factor) as f64, (y * app.factor) as f64, factor);
        app.redraw(&ui);
    }));
    ui.on_key(handler!(|app, ui, name, control, shift| app.key(&ui, &name, control, shift)));
    ui.on_library_toggled(handler!(|app, ui| {
        app.library_mode = ui.get_library_mode();
        app.arm(&ui, None);
        app.refresh_list(&ui);
        ui.set_reveal_row(-1);
        ui.set_reveal_row(0);
    }));
    ui.on_row_clicked(handler!(|app, ui, index| {
        let index = index as usize;
        if app.library_mode {
            let entry = (app.armed != Some(index)).then_some(index);
            app.arm(&ui, entry);
            ui.invoke_focus_map();
            return;
        }
        app.select(&ui, Some(index), false);
        if let Some(o) = app.world.as_ref().map(|w| &w.objects[index]).filter(|o| o.has_place()) {
            app.auto_fit = false;
            app.view.center = [o.position[0], o.position[1]];
        }
        app.redraw(&ui);
    }));
    ui.on_filter_edited(handler!(|app, ui, text| {
        app.filter = text.to_string();
        app.refresh_list(&ui);
    }));
    ui.on_view_options_changed(handler!(|app, ui| {
        let layers = ui.get_layers();
        for (i, layer) in app.layers.iter_mut().enumerate() {
            *layer = layers.row_data(i).unwrap_or(true);
        }
        app.show_labels = ui.get_show_labels();
        app.show_ground = ui.get_show_ground();
        app.game_light = ui.get_game_light();
        if app.selected.is_some_and(|i| app.scene().is_some_and(|s| !s.shown(i))) {
            app.select(&ui, None, false);
        }
        app.refresh_list(&ui);
        app.redraw(&ui);
    }));
    ui.on_place_accepted(handler!(|app, ui| app.place_accepted(&ui)));
    ui.on_view_mode_changed(handler!(|app, ui| {
        let on = ui.get_three_d();
        app.set_three_d(&ui, on);
    }));
    ui.on_tool_changed(handler!(|app, ui| {
        let tool = match ui.get_tool() {
            1 => Tool::Paint,
            2 => Tool::Sculpt,
            _ => Tool::Objects,
        };
        app.set_tool(&ui, tool);
    }));
    ui.on_brush_changed(handler!(|app, ui| {
        app.brush_size = ui.get_brush_size();
        app.strength = ui.get_brush_strength();
        app.sculpt_mode = match ui.get_sculpt_mode() {
            1 => SculptMode::Lower,
            2 => SculptMode::Smooth,
            3 => SculptMode::Flatten,
            4 => SculptMode::Fill,
            5 => SculptMode::Drain,
            6 => SculptMode::Level,
            _ => SculptMode::Raise,
        };
        app.material = ui.get_material().clamp(0, 255) as u8;
        app.follow_ground = ui.get_follow_ground();
    }));
    ui.on_key_up(handler!(|app, _ui, name| {
        match name.to_ascii_lowercase().as_str() {
            "w" => app.fly_keys[0] = false,
            "s" => app.fly_keys[1] = false,
            "a" => app.fly_keys[2] = false,
            "d" => app.fly_keys[3] = false,
            "e" => app.fly_keys[4] = false,
            "q" => app.fly_keys[5] = false,
            "" => app.fly_keys = [false; 6],
            _ => {}
        }
    }));
    // While keys are held, the 3D camera flies at a steady speed.
    let fly_timer = slint::Timer::default();
    let mut last_step = std::time::Instant::now();
    fly_timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(16), {
        let app = app.clone();
        let weak = ui.as_weak();
        move || {
            let seconds = last_step.elapsed().as_secs_f64().min(0.1);
            last_step = std::time::Instant::now();
            let (Some(ui), Ok(mut app)) = (weak.upgrade(), app.try_borrow_mut()) else { return };
            let k = app.fly_keys.map(|held| if held { 1.0 } else { 0.0 });
            if !app.three_d || k == [0.0; 6] {
                return;
            }
            let step = app.fly_speed * if app.fly_fast { 4.0 } else { 1.0 } * seconds;
            app.camera.fly((k[0] - k[1]) * step, (k[3] - k[2]) * step, (k[4] - k[5]) * step);
            app.redraw(&ui);
        }
    });
    // While the button is held, the height brush works at a steady rate.
    let brush_timer = slint::Timer::default();
    brush_timer.start(
        slint::TimerMode::Repeated,
        std::time::Duration::from_millis(33),
        handler!(|app, ui| {
            if app.stroke.is_some() && app.tool == Tool::Sculpt {
                app.dab(&ui);
            }
        }),
    );
    ui.on_save(handler!(|app, ui| app.save(&ui)));
    ui.on_duplicate(handler!(|app, ui| app.duplicate(&ui)));
    ui.on_value_accepted(handler!(|app, ui, key, text| app.set_value(&ui, &key, &text)));
    ui.on_make_unique(handler!(|app, ui| app.make_unique(&ui)));
    ui.on_delete(handler!(|app, ui| app.delete(&ui)));
    ui.on_undo(handler!(|app, ui| app.step_history(&ui, true)));
    ui.on_redo(handler!(|app, ui| app.step_history(&ui, false)));
    ui.on_fit_view(handler!(|app, ui| {
        app.fit();
        app.redraw(&ui);
    }));
    ui.on_world_chosen(handler!(|app, ui, index| {
        let current = app.game.as_ref().zip(app.world.as_ref()).and_then(|(g, w)| g.worlds().iter().position(|n| *n == w.name));
        if current == Some(index as usize) {
            return;
        }
        if app.world.as_ref().is_some_and(|w| w.is_changed()) {
            ui.set_world_index(current.map_or(-1, |i| i as i32));
            ui.set_status("Unsaved changes: save them (Ctrl+S) or undo them before opening another world.".into());
            return;
        }
        app.load_world(&ui, index as usize);
    }));
    ui.on_choose_game(handler!(|app, ui| {
        if app.world.as_ref().is_some_and(|w| w.is_changed()) {
            ui.set_status("Unsaved changes: save them (Ctrl+S) or undo them before opening another game folder.".into());
            return;
        }
        let picked = rfd::FileDialog::new().set_title("King's Quest: Mask of Eternity folder").pick_folder();
        if let Some(dir) = picked {
            app.open_game(&ui, dir, None);
        }
    }));
    ui.window().on_close_requested(handler!(|app, ui| {
        if app.world.as_ref().is_some_and(|w| w.is_changed()) && !app.close_warned {
            app.close_warned = true;
            ui.set_status("Unsaved changes. Save with Ctrl+S, or close the window again to discard them.".into());
            return slint::CloseRequestResponse::KeepWindowShown;
        }
        slint::CloseRequestResponse::HideWindow
    }));

    // Where is the game? Command line, environment, last time, or next to us.
    let candidates = [
        option(&args, "--game").map(PathBuf::from),
        std::env::var_os("KQ8_GAME_DIR").map(PathBuf::from),
        config_file().and_then(|f| std::fs::read_to_string(f).ok()).map(|s| PathBuf::from(s.trim())),
        std::env::current_exe().ok().and_then(|p| p.parent().map(PathBuf::from)),
    ];
    if let Some(dir) = candidates.into_iter().flatten().find(|d| GameDir::open(d).is_ok()) {
        app.borrow_mut().open_game(&ui, dir, option(&args, "--world").as_deref());
    } else {
        ui.set_status("No game folder yet.".into());
    }

    // Development aid: `--spin` keeps turning the 3D camera, to time the drawing.
    let spin_timer = slint::Timer::default();
    if args.iter().any(|a| a == "--spin") {
        spin_timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(16),
            handler!(|app, ui| {
                if app.three_d {
                    app.camera.yaw += 0.02;
                    app.camera.fly(60.0, 0.0, 0.0);
                    app.redraw(&ui);
                }
            }),
        );
    }

    // Development aid: `--snapshot <file.ppm>` saves a picture of the window and
    // quits; `--select <object>` first selects an object and zooms in on it.
    if let Some(file) = option(&args, "--snapshot") {
        let weak = ui.as_weak();
        let app = app.clone();
        let select = option(&args, "--select");
        let duplicate = args.iter().any(|a| a == "--duplicate");
        let unique = args.iter().any(|a| a == "--unique");
        let add = option(&args, "--add");
        let tool = option(&args, "--tool");
        let three_d = args.iter().any(|a| a == "--3d");
        let no_ground = args.iter().any(|a| a == "--no-ground");
        let no_light = args.iter().any(|a| a == "--no-light");
        let orbit = option(&args, "--orbit");
        let self_app = app.clone();
        let place = args.iter().any(|a| a == "--place");
        slint::Timer::single_shot(std::time::Duration::from_millis(1500), move || {
            let ui = weak.unwrap();
            #[allow(unused_assignments)]
            let mut return_early = false;
            if let Some(name) = &select {
                let mut app = app.borrow_mut();
                if let Some(index) = app.world.as_ref().and_then(|w| w.find(name)) {
                    let p = app.world.as_ref().unwrap().objects[index].position;
                    app.auto_fit = false;
                    app.view.center = [p[0], p[1]];
                    app.view.scale = 0.06;
                    app.select(&ui, Some(index), true);
                    app.redraw(&ui);
                    if no_light {
                        app.game_light = false;
                        ui.set_game_light(false);
                    }
                    if no_ground {
                        app.show_ground = false;
                        ui.set_show_ground(false);
                    }
                    if three_d {
                        app.set_three_d(&ui, true);
                        if let Some(text) = &orbit {
                            // yaw and pitch in degrees, then the distance to the selection.
                            let n: Vec<f64> = text.split(',').filter_map(|v| v.parse().ok()).collect();
                            if let [yaw, pitch, distance] = n[..] {
                                app.camera.yaw = yaw.to_radians();
                                app.camera.pitch = pitch.to_radians();
                                let z = app.world.as_ref().map_or(0.0, |w| w.resolved_z(&w.objects[index]));
                                app.camera.look_at([p[0], p[1], z + 600.0], distance);
                            }
                            app.redraw(&ui);
                        }
                    }
                    if duplicate {
                        app.duplicate(&ui);
                    }
                    if let Some(file) = &add {
                        // As the user would: open the library, pick the file, click the map.
                        app.library_mode = true;
                        ui.set_library_mode(true);
                        app.refresh_list(&ui);
                        let entry = app.library.as_ref().and_then(|l| l.iter().position(|e| e.0.eq_ignore_ascii_case(file)));
                        app.arm(&ui, entry);
                        if !place {
                            return_early = true;
                        } else {
                            let (w, h) = (app.view.width as f32 / app.factor, app.view.height as f32 / app.factor);
                            app.pointer(&ui, 0, 0, w / 2.0 + 60.0, h / 2.0 + 40.0);
                            app.pointer(&ui, 1, 0, w / 2.0 + 60.0, h / 2.0 + 40.0);
                        }
                    }
                    let _ = return_early;
                    if unique {
                        app.make_unique(&ui);
                        app.set_value(&ui, "hidden", "1");
                    }
                    if let Some(tool) = &tool {
                        // As the user would: pick the tool, then drag across the middle of the map.
                        let paint = tool == "paint";
                        ui.set_tool(if paint { 1 } else { 2 });
                        drop(app);
                        ui.invoke_tool_changed();
                        let mut app = self_app.borrow_mut();
                        app.brush_size = 2.0;
                        ui.set_brush_size(2.0);
                        if tool == "water" {
                            app.sculpt_mode = SculptMode::Fill;
                            ui.set_sculpt_mode(4);
                        }
                        if paint {
                            app.material = app.world.as_ref().and_then(|w| w.terrain.as_ref()).and_then(|t| {
                                t.material_table.iter().position(|m| m.texture.to_ascii_lowercase().starts_with("water"))
                            }).unwrap_or(1) as u8;
                            ui.set_material(app.material as i32);
                        }
                        let (w, h) = (app.view.width as f32 / app.factor, app.view.height as f32 / app.factor);
                        app.pointer(&ui, 0, 0, w * 0.3, h * 0.6);
                        for k in 0..30 {
                            app.pointer(&ui, 2, 0, w * (0.3 + 0.01 * k as f32), h * 0.6);
                            if !paint {
                                app.dab(&ui);
                            }
                        }
                        app.pointer(&ui, 1, 0, w * 0.6, h * 0.6);
                        app.pointer(&ui, 2, 0, w * 0.45, h * 0.5);
                    }
                }
            }
            // Give style animations time to finish before taking the picture.
            let file = file.clone();
            slint::Timer::single_shot(std::time::Duration::from_millis(600), move || {
                match ui.window().take_snapshot() {
                    Ok(shot) => {
                        let mut ppm = format!("P6\n{} {}\n255\n", shot.width(), shot.height()).into_bytes();
                        ppm.extend(shot.as_bytes().chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]));
                        if let Err(e) = std::fs::write(&file, ppm) {
                            eprintln!("snapshot: {e}");
                        }
                    }
                    Err(e) => eprintln!("snapshot: {e}"),
                }
                let _ = slint::quit_event_loop();
            });
        });
    }

    ui.run()
}
