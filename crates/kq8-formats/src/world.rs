//! A world as the game builds it at the start of play: the terrain and
//! every object its start-up scripts load.
//!
//! Only what the scripts load is in a world. `newWorld.cs` runs first and
//! names further scripts (`permwrld.cs`, ...); each `loadKQ` line loads one
//! object from a `.kq` file:
//!
//! ```text
//! loadKQ <file> [<name> [x y z [dirX dirY dirZ]]]
//! ```
//!
//! `<name>` is `same` (keep the file's section name), `@` (no name) or a
//! new name. With x y z given, they replace the file's `locX/Y/Z` and the
//! angles become the three given, or 0 0 0. A z of -1 or -2 on the line
//! means "on the ground" (floor / surface). Monsters come from the
//! `KQMonsterManager` table in `monsters.kq`, one tab-separated row each.
//!
//! Each object remembers where its place is written so that moving it
//! changes exactly that line and nothing else.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::bounds::{dig_bounds, Bounds, BoundsTable};
use crate::game::{GameDir, WorldFiles};
use crate::kqtext::{KqDoc, Section};
use crate::script::{format_number, rewrite_load_place, words, ScriptDoc};
use crate::terrain::Terrain;
use crate::vol::VolError;

/// Where an object's place is written.
#[derive(Debug, Clone, PartialEq)]
pub enum PlaceSource {
    /// `locX/Y/Z`, `dirX/Y/Z` in the object's `.kq` file.
    KqFile,
    /// Numbers on its `loadKQ` line.
    ScriptLine,
    /// A row of the monster table; `key` is e.g. `monster3`.
    MonsterRow { key: String },
    /// Worked out by the script (variables, `getLoc`, `move`). Shown, but
    /// not editable yet.
    Computed,
    /// The object has no place (terrain, inventory lists, ...).
    None,
}

#[derive(Debug, Clone)]
pub struct WorldObject {
    /// Name in the world; empty for objects loaded with `@`.
    pub name: String,
    /// `classType`, e.g. `KQInterior`. For monsters, `KQMonster`.
    pub class: String,
    /// The monster type for monsters, else empty.
    pub kind: String,
    /// The `.kq` file as written on the `loadKQ` line.
    pub kq_file: String,
    /// `shapeName`, if the object has one.
    pub shape: Option<String>,
    /// Position as written; z may be the "on the ground" marker.
    pub position: [f64; 3],
    /// `dirX`, `dirY`, `dirZ` in radians.
    pub angles: [f64; 3],
    pub source: PlaceSource,
    /// Script holding the `loadKQ` line, and the line's index (from 0).
    pub script: String,
    pub line: usize,
    pub hidden: bool,
    /// 0 = never raised onto the ground, 1 = onto the surface, -1 (the
    /// default) = onto the floor under water.
    pub keep_on_ground: i32,
    /// Box around the object in its own axes, if known.
    pub bounds: Option<Bounds>,
}

impl WorldObject {
    pub fn has_place(&self) -> bool {
        self.source != PlaceSource::None
    }

    pub fn can_move(&self) -> bool {
        matches!(self.source, PlaceSource::KqFile | PlaceSource::ScriptLine | PlaceSource::MonsterRow { .. })
    }

    /// Name for lists: the object's name, or its file for nameless ones.
    pub fn label(&self) -> &str {
        if self.name.is_empty() { &self.kq_file } else { &self.name }
    }
}

struct TextFile<D> {
    /// Name as stored in the install (case preserved).
    name: String,
    original: Vec<u8>,
    doc: D,
}

pub struct World {
    pub name: String,
    pub files: WorldFiles,
    pub terrain: Option<Terrain>,
    pub objects: Vec<WorldObject>,
    /// Things the loader could not make sense of.
    pub warnings: Vec<String>,
    scripts: BTreeMap<String, TextFile<ScriptDoc>>,
    kq_files: BTreeMap<String, TextFile<KqDoc>>,
    bounds: BoundsTable,
}

const MAX_SCRIPT_DEPTH: usize = 8;
/// Names of a monster row's columns.
const MONSTER_COLUMNS: [&str; 20] = [
    "name", "type", "team", "xtraHealth", "xtraDamage", "xtraProtect", "xtraExp", "locX", "locY", "locZ",
    "dirZ", "dependents", "movement", "invHold", "invDrop", "chaseMode", "alarmRadius", "birthDelay",
    "attackDist", "attackDelay",
];
/// Columns of a monster row, after the name.
const MONSTER_X: usize = 7;

struct Loader {
    vars: BTreeMap<String, String>,
}

impl World {
    pub fn load(game: &GameDir, world: &str) -> Result<Self, VolError> {
        let files = WorldFiles::open(game, world)?;
        let bounds = files.read("bounds.kq").map(|b| BoundsTable::parse(&KqDoc::parse(&b))).unwrap_or_default();
        let mut this = World {
            name: world.to_string(),
            files,
            terrain: None,
            objects: Vec::new(),
            warnings: Vec::new(),
            scripts: BTreeMap::new(),
            kq_files: BTreeMap::new(),
            bounds,
        };
        let mut loader = Loader { vars: BTreeMap::new() };
        loader.vars.insert("kqworld::name".into(), world.to_string());
        if !this.run_script(&mut loader, "newWorld.cs", &[], 0) {
            this.warnings.push("newWorld.cs not found: the world's objects are unknown".into());
        }
        Ok(this)
    }

    // ---- reading the scripts -------------------------------------------

    fn script_key(name: &str) -> String {
        name.replace('\\', "/").to_ascii_lowercase()
    }

    /// Runs one script. Returns false if the file does not exist.
    fn run_script(&mut self, loader: &mut Loader, name: &str, args: &[String], depth: usize) -> bool {
        let key = Self::script_key(name);
        if !self.scripts.contains_key(&key) {
            let Some(resource) = self.files.get(name) else { return false };
            let Ok(bytes) = resource.read() else { return false };
            let file = TextFile { name: resource.name.clone(), doc: ScriptDoc::parse(&bytes), original: bytes };
            self.scripts.insert(key.clone(), file);
        }
        if depth >= MAX_SCRIPT_DEPTH {
            self.warnings.push(format!("{name}: scripts nested too deeply, not run"));
            return true;
        }
        // One entry per open `if`: is this branch being run?
        let mut branches: Vec<bool> = Vec::new();
        let count = self.scripts[&key].doc.len();
        for index in 0..count {
            let line = self.scripts[&key].doc.line(index).to_string();
            let raw = words(&line);
            let Some(first) = raw.first() else { continue };
            let mut computed = false;
            let mut w: Vec<String> = vec![first.text.clone()];
            for word in &raw[1..] {
                match word.text.strip_prefix('$') {
                    Some(var) => {
                        computed = true;
                        let value = match var.parse::<usize>() {
                            Ok(n) if n >= 1 => args.get(n - 1).cloned(),
                            _ => loader.vars.get(&var.to_ascii_lowercase()).cloned(),
                        };
                        w.extend(value.unwrap_or_default().split_whitespace().map(str::to_string));
                    }
                    None => w.push(word.text.clone()),
                }
            }
            let command = w[0].to_ascii_lowercase();
            let running = branches.iter().all(|b| *b);
            match command.as_str() {
                "if" => {
                    branches.push(running && test(&w[1..]));
                    continue;
                }
                "else" => {
                    let outer = branches[..branches.len().saturating_sub(1)].iter().all(|b| *b);
                    if let Some(last) = branches.last_mut() {
                        *last = outer && !*last;
                    }
                    // `else if ...` opens a new block with its own `endif`.
                    if w.get(1).is_some_and(|x| x.eq_ignore_ascii_case("if")) {
                        let running = branches.iter().all(|b| *b);
                        branches.push(running && test(&w[2..]));
                    }
                    continue;
                }
                "endif" => {
                    branches.pop();
                    continue;
                }
                _ => {}
            }
            if !running {
                continue;
            }
            match command.as_str() {
                "set" if w.len() >= 2 => {
                    loader.vars.insert(w[1].to_ascii_lowercase(), w[2..].join(" "));
                }
                "loadkq" if w.len() >= 2 => self.load_kq(&key, index, &w, computed),
                "getloc" | "kqobject::getloc" if w.len() >= 2 => {
                    if let Some(i) = self.find(&w[1]) {
                        let o = &self.objects[i];
                        let p = [o.position[0], o.position[1], self.resolved_z(o)];
                        let only = p.map(format_number).join(" ");
                        let all = format!("{only} {}", o.angles.map(format_number).join(" "));
                        loader.vars.insert("kqobject::loconly".into(), only);
                        loader.vars.insert("kqobject::loc".into(), all);
                    }
                }
                "move" if w.len() >= 3 => self.script_move(&w),
                "kqobject::sethidden" if w.len() >= 3 => {
                    if let Some(i) = self.find(&w[1]) {
                        self.objects[i].hidden = w[2] != "0";
                    }
                }
                _ if command.ends_with(".cs") => {
                    self.run_script(loader, &w[0], &w[1..], depth + 1);
                }
                _ => {}
            }
        }
        true
    }

    /// Index of the object called `name` (case ignored).
    pub fn find(&self, name: &str) -> Option<usize> {
        self.objects.iter().position(|o| !o.name.is_empty() && o.name.eq_ignore_ascii_case(name))
    }

    fn kq_doc_loaded(&mut self, file: &str) -> Option<String> {
        let key = Self::script_key(file);
        if !self.kq_files.contains_key(&key) {
            let resource = self.files.get(file)?;
            let bytes = resource.read().ok()?;
            let entry = TextFile { name: resource.name.clone(), doc: KqDoc::parse(&bytes), original: bytes };
            self.kq_files.insert(key.clone(), entry);
        }
        Some(key)
    }

    fn load_kq(&mut self, script: &str, line: usize, w: &[String], computed: bool) {
        let file = &w[1];
        let Some(key) = self.kq_doc_loaded(file) else {
            self.warnings.push(format!("{script}:{}: {file} not found", line + 1));
            return;
        };
        let doc = &self.kq_files[&key].doc;
        let Some(section) = doc.sections().next() else {
            self.warnings.push(format!("{script}:{}: {file} has no section", line + 1));
            return;
        };
        let class = section.get("classType").unwrap_or("").to_string();
        if class.eq_ignore_ascii_case("KQTerrain") {
            if self.terrain.is_none() {
                match Terrain::load(&self.files, file) {
                    Ok(t) => self.terrain = Some(t),
                    Err(e) => self.warnings.push(format!("terrain: {e}")),
                }
            }
        }
        if class.eq_ignore_ascii_case("KQMonsterManager") {
            let rows = monster_rows(section, file, script, line, &self.bounds);
            self.objects.extend(rows);
            return;
        }
        let name = match w.get(2).map(String::as_str) {
            None => section.name.clone(),
            Some(n) if n.eq_ignore_ascii_case("same") => section.name.clone(),
            Some("@") => String::new(),
            Some(n) => n.to_string(),
        };
        let numbers: Vec<f64> = w.iter().skip(3).map_while(|x| x.parse().ok()).collect();
        let from_kq = |keys: [&str; 3]| keys.map(|k| section.number(k).unwrap_or(0.0));
        let (position, angles, source) = if numbers.len() >= 3 {
            let angles = if numbers.len() >= 6 { [numbers[3], numbers[4], numbers[5]] } else { [0.0; 3] };
            let source = if computed { PlaceSource::Computed } else { PlaceSource::ScriptLine };
            ([numbers[0], numbers[1], numbers[2]], angles, source)
        } else {
            let placed = ["locX", "locY", "locZ"].iter().any(|k| section.get(k).is_some());
            let source = if placed { PlaceSource::KqFile } else { PlaceSource::None };
            (from_kq(["locX", "locY", "locZ"]), from_kq(["dirX", "dirY", "dirZ"]), source)
        };
        let (shape, hidden, keep_on_ground, bounds) = self.derived(doc, &name);
        self.objects.push(WorldObject {
            name,
            class,
            kind: String::new(),
            kq_file: file.clone(),
            shape,
            position,
            angles,
            source,
            script: script.to_string(),
            line,
            hidden,
            keep_on_ground,
            bounds,
        });
    }

    /// What an object takes from its file besides its place: model name,
    /// hidden flag, `keepOnGround` and outline box.
    fn derived(&self, doc: &KqDoc, name: &str) -> (Option<String>, bool, i32, Option<Bounds>) {
        let Some(section) = doc.sections().next() else { return (None, false, -1, None) };
        let shape = section.get("shapeName").filter(|s| !s.is_empty()).map(str::to_string);
        // Animated objects are drawn from their movements' models.
        let model = shape.clone().or_else(|| {
            doc.sections().find_map(|s| s.get("loop")).and_then(|l| l.split_whitespace().next()).map(str::to_string)
        });
        // Traps carry their own box.
        let own_box = || {
            let n = |k: &str| section.number(k).map(|v| v as f32);
            Some(Bounds {
                min: [n("BBMinX")?, n("BBMinY")?, n("BBMinZ")?],
                max: [n("BBMaxX")?, n("BBMaxY")?, n("BBMaxZ")?],
            })
        };
        let bounds = own_box().or_else(|| {
            model
                .as_deref()
                .filter(|m| m.to_ascii_lowercase().ends_with(".dig"))
                .and_then(|m| self.files.read(m))
                .and_then(|b| dig_bounds(&b))
                .or_else(|| model.as_deref().and_then(|m| self.bounds.get(m)))
                .or_else(|| self.bounds.get(name))
        });
        let hidden = section.number("hidden").is_some_and(|h| h != 0.0);
        (shape, hidden, section.number("keepOnGround").map_or(-1, |v| v as i32), bounds)
    }

    /// `move <who> <flags> x y z [rx ry rz]`: flag bit 1 adds the position
    /// to the current one, bit 2 adds the turn; otherwise they are set.
    fn script_move(&mut self, w: &[String]) {
        let Some(i) = self.find(&w[1]) else { return };
        let n: Vec<f64> = w[2..].iter().map_while(|x| x.parse().ok()).collect();
        if n.is_empty() {
            return;
        }
        let flags = n[0] as u32;
        let at = |k: usize| n.get(k).copied().unwrap_or(0.0);
        let z = self.resolved_z(&self.objects[i]);
        let o = &mut self.objects[i];
        if flags & 1 != 0 {
            o.position = [o.position[0] + at(1), o.position[1] + at(2), z + at(3)];
        } else {
            o.position = [at(1), at(2), at(3)];
        }
        if flags & 2 != 0 {
            for k in 0..3 {
                o.angles[k] += at(4 + k);
            }
        } else {
            o.angles = [at(4), at(5), at(6)];
        }
        o.source = PlaceSource::Computed;
    }

    // ---- questions -----------------------------------------------------

    /// The height the object ends up at: "on the ground" markers are
    /// replaced, and an object below the ground is raised onto it unless
    /// its file says `keepOnGround=0`.
    pub fn resolved_z(&self, o: &WorldObject) -> f64 {
        let mut z = o.position[2];
        let Some(t) = &self.terrain else { return z };
        let (x, y) = (o.position[0], o.position[1]);
        if o.source != PlaceSource::KqFile {
            if z == -1.0 {
                z = t.floor_at(x, y).unwrap_or(z);
            } else if z == -2.0 {
                z = t.height_at(x, y).unwrap_or(z);
            }
        }
        let ground = match o.keep_on_ground {
            0 => None,
            -1 => t.floor_at(x, y),
            _ => t.height_at(x, y),
        };
        ground.map_or(z, |g| z.max(g))
    }

    /// The text of the object's `.kq` file section, for showing.
    pub fn properties(&self, index: usize) -> Vec<(String, String)> {
        let o = &self.objects[index];
        let Some(file) = self.kq_files.get(&Self::script_key(&o.kq_file)) else { return Vec::new() };
        if let PlaceSource::MonsterRow { key } = &o.source {
            return monster_properties(&file.doc, key);
        }
        file.doc
            .sections()
            .next()
            .map(|s| s.entries().map(|(k, v)| (k.to_string(), v.to_string())).collect())
            .unwrap_or_default()
    }

    /// The model file an object is drawn with, and the animation in it
    /// whose first frame to show (none: the model's first).
    pub fn model(&self, index: usize) -> Option<(String, Option<String>)> {
        let o = &self.objects[index];
        if let PlaceSource::MonsterRow { .. } = o.source {
            // The row's type (`sprigan(a.bmp,b.bmp)` is a variation of `sprigan`)
            // names a line of the type list, which names the monster's file.
            let base = o.kind.split('(').next().unwrap_or("").trim().to_ascii_lowercase();
            let listed = self.files.read("Monstats.mtl").and_then(|bytes| {
                let text: String = bytes.iter().map(|&b| b as char).collect();
                text.lines().find_map(|line| {
                    let mut cells = line.split('\t').map(str::trim);
                    let found = cells.nth(2)?.eq_ignore_ascii_case(&base);
                    found.then(|| cells.find(|c| c.to_ascii_lowercase().ends_with(".kq")).map(str::to_string)).flatten()
                })
            });
            return [listed, Some(format!("{base}.kq"))]
                .into_iter()
                .flatten()
                .find_map(|name| self.files.read(&name))
                .and_then(|bytes| self.doc_model(&KqDoc::parse(&bytes)));
        }
        self.doc_model(&self.kq_files.get(&Self::script_key(&o.kq_file))?.doc)
    }

    fn doc_model(&self, doc: &KqDoc) -> Option<(String, Option<String>)> {
        let main = doc.sections().next()?;
        if let Some(shape) = main.get("shapeName").filter(|s| s.to_ascii_lowercase().ends_with(".kqs")) {
            return Some((shape.to_string(), None));
        }
        // Animated things: the movement called "stop", else the first one.
        let other = main.get("animFile").and_then(|f| self.files.read(f)).map(|b| KqDoc::parse(&b));
        let doc = other.as_ref().unwrap_or(doc);
        let stop = doc.sections().find_map(|s| {
            let (key, _) = s.entries().find(|(k, v)| k.to_ascii_lowercase().starts_with("movement") && v.eq_ignore_ascii_case("stop"))?;
            doc.section(key)?.get("loop")
        });
        let line = stop.or_else(|| doc.sections().find_map(|s| s.get("loop")))?;
        let mut words = line.split_whitespace();
        let file = words.next()?.to_string();
        Some((file, words.next().map(str::to_string)))
    }

    /// The `loadKQ` line (or file) the object comes from, for showing.
    pub fn origin(&self, index: usize) -> String {
        let o = &self.objects[index];
        let script = self.scripts.get(&o.script).map_or(o.script.as_str(), |s| s.name.as_str());
        format!("{script}:{}", o.line + 1)
    }

    // ---- editing -------------------------------------------------------

    /// Moves and turns an object, rewriting the line its place is written
    /// on. Fails for objects whose place cannot be edited.
    pub fn set_place(&mut self, index: usize, position: [f64; 3], angles: [f64; 3]) -> Result<(), String> {
        let o = &self.objects[index];
        match &o.source {
            PlaceSource::ScriptLine => {
                let file = self.scripts.get_mut(&o.script).ok_or("script not loaded")?;
                let new = rewrite_load_place(file.doc.line(o.line), position, angles)
                    .ok_or("the loadKQ line has no position to change")?;
                file.doc.set_line(o.line, new);
            }
            PlaceSource::KqFile => {
                let file = self.kq_files.get_mut(&Self::script_key(&o.kq_file)).ok_or("file not loaded")?;
                let name = file.doc.sections().next().map(|s| s.name.clone()).ok_or("file has no section")?;
                let section = file.doc.section_mut(&name).unwrap();
                for (key, value, old) in [
                    ("locX", position[0], o.position[0]),
                    ("locY", position[1], o.position[1]),
                    ("locZ", position[2], o.position[2]),
                    ("dirX", angles[0], o.angles[0]),
                    ("dirY", angles[1], o.angles[1]),
                    ("dirZ", angles[2], o.angles[2]),
                ] {
                    // Leave untouched values exactly as they are written.
                    if value != old {
                        section.set(key, &format_number(value));
                    }
                }
            }
            PlaceSource::MonsterRow { key } => {
                let file = self.kq_files.get_mut(&Self::script_key(&o.kq_file)).ok_or("file not loaded")?;
                let name = file.doc.sections().next().map(|s| s.name.clone()).ok_or("file has no section")?;
                let section = file.doc.section_mut(&name).unwrap();
                let row = section.get(key).ok_or("monster row not found")?;
                let mut cells: Vec<String> = row.split('\t').map(str::to_string).collect();
                if cells.len() < MONSTER_X + 4 {
                    return Err("monster row is too short".into());
                }
                for (k, value) in [position[0], position[1], position[2], angles[2]].into_iter().enumerate() {
                    cells[MONSTER_X + k] = format_number(value);
                }
                let key = key.clone();
                section.set(&key, &cells.join("\t"));
            }
            PlaceSource::Computed => return Err("this object is placed by a script and cannot be moved yet".into()),
            PlaceSource::None => return Err("this object has no place in the world".into()),
        }
        let o = &mut self.objects[index];
        o.position = position;
        o.angles = if matches!(o.source, PlaceSource::MonsterRow { .. }) { [0.0, 0.0, angles[2]] } else { angles };
        Ok(())
    }

    // ---- editing file values -------------------------------------------

    /// How many objects are loaded from the same file as this one. Editing
    /// a value in the file changes all of them.
    pub fn sharing(&self, index: usize) -> usize {
        let key = Self::script_key(&self.objects[index].kq_file);
        self.objects.iter().filter(|o| Self::script_key(&o.kq_file) == key).count()
    }

    /// Sets (`Some`) or removes (`None`) a value in the object's file, or a
    /// cell of its row for a monster. Returns the value it had before.
    pub fn set_value(&mut self, index: usize, key: &str, value: Option<&str>) -> Result<Option<String>, String> {
        if key.trim().is_empty() || key.contains(['=', '[', ']', '\n', '\r']) {
            return Err("that is not a usable value name".into());
        }
        if value.is_some_and(|v| v.contains(['\n', '\r'])) {
            return Err("a value cannot span lines".into());
        }
        let o = &self.objects[index];
        let file_key = Self::script_key(&o.kq_file);
        let file = self.kq_files.get_mut(&file_key).ok_or("file not loaded")?;
        let name = file.doc.sections().next().map(|s| s.name.clone()).ok_or("file has no section")?;
        let section = file.doc.section_mut(&name).unwrap();
        let old = if let PlaceSource::MonsterRow { key: row_key } = &o.source {
            let column = MONSTER_COLUMNS
                .iter()
                .position(|c| c.eq_ignore_ascii_case(key))
                .or_else(|| key.strip_prefix("column").and_then(|n| n.parse().ok()))
                .ok_or("unknown monster column")?;
            let value = value.ok_or("a monster column cannot be removed; use @ for the default")?;
            if value.contains('\t') || value.trim().is_empty() {
                return Err("a monster column needs a value without tabs; use @ for the default".into());
            }
            let row = section.get(row_key).ok_or("monster row not found")?;
            let mut cells: Vec<String> = row.split('\t').map(str::to_string).collect();
            if cells.len() <= column {
                cells.resize(column + 1, "@".to_string());
            }
            let old = std::mem::replace(&mut cells[column], value.trim().to_string());
            let row_key = row_key.clone();
            section.set(&row_key, &cells.join("\t"));
            Some(old.trim().to_string())
        } else {
            let old = section.get(key).map(str::to_string);
            match value {
                Some(v) => section.set(key, v.trim()),
                None => {
                    section.remove(key);
                }
            }
            old
        };
        self.refresh_objects_of(&file_key);
        Ok(old)
    }

    /// Re-reads what the objects loaded from one file take from it.
    fn refresh_objects_of(&mut self, file_key: &str) {
        let Some(file) = self.kq_files.get(file_key) else { return };
        let Some(section) = file.doc.sections().next() else { return };
        let class = section.get("classType").unwrap_or("").to_string();
        let monsters = monster_rows(section, "", "", 0, &self.bounds);
        let number = |k: &str| section.number(k).unwrap_or(0.0);
        let place = (["locX", "locY", "locZ"].map(number), ["dirX", "dirY", "dirZ"].map(number));
        for i in 0..self.objects.len() {
            if Self::script_key(&self.objects[i].kq_file) != file_key {
                continue;
            }
            if let PlaceSource::MonsterRow { key } = &self.objects[i].source {
                if let Some(row) = monsters.iter().find(|m| m.source == PlaceSource::MonsterRow { key: key.clone() }) {
                    let o = &mut self.objects[i];
                    (o.name, o.kind, o.position, o.angles, o.bounds) =
                        (row.name.clone(), row.kind.clone(), row.position, row.angles, row.bounds);
                }
                continue;
            }
            let (shape, hidden, keep_on_ground, bounds) = self.derived(&file.doc, &self.objects[i].name);
            let o = &mut self.objects[i];
            o.class = class.clone();
            (o.shape, o.hidden, o.keep_on_ground, o.bounds) = (shape, hidden, keep_on_ground, bounds);
            if o.source == PlaceSource::KqFile {
                (o.position, o.angles) = place;
            }
        }
    }

    /// Gives the object a file of its own: a copy of the shared file under
    /// a new name, loaded by the object's `loadKQ` line. Returns the old
    /// file name and the old line, for [`Self::undo_unique`].
    pub fn make_unique(&mut self, index: usize) -> Result<(String, String), String> {
        if !self.can_copy(index) {
            return Err("only objects with a loadKQ line of their own can get their own file".into());
        }
        let o = &self.objects[index];
        let old_key = Self::script_key(&o.kq_file);
        let source = self.kq_files.get(&old_key).ok_or("file not loaded")?;
        // A short DOS-style name nothing else uses.
        let stem: String = o.kq_file.rsplit(['/', '\\']).next().unwrap_or("").split('.').next().unwrap_or("").chars().take(6).collect();
        let new_name = (1..100)
            .map(|n| format!("{stem}{n:02}.kq"))
            .find(|n| self.files.get(n).is_none() && !self.kq_files.contains_key(&Self::script_key(n)))
            .ok_or("no free file name")?;
        let doc = source.doc.clone();
        let script = self.scripts.get_mut(&o.script).ok_or("script not loaded")?;
        let old_line = script.doc.line(o.line).to_string();
        let w = words(&old_line);
        if w.len() < 2 || !w[0].text.eq_ignore_ascii_case("loadKQ") {
            return Err("the object's loadKQ line could not be found".into());
        }
        let mut line = old_line.clone();
        line.replace_range(w[1].span.clone(), &new_name);
        // Without a name on the line the object is called after the file's section, which the copy keeps.
        script.doc.set_line(o.line, line);
        self.kq_files.insert(Self::script_key(&new_name), TextFile { name: new_name.clone(), original: Vec::new(), doc });
        let old_file = std::mem::replace(&mut self.objects[index].kq_file, new_name);
        Ok((old_file, old_line))
    }

    /// Undoes [`Self::make_unique`].
    pub fn undo_unique(&mut self, index: usize, old_file: String, old_line: String) {
        let o = &mut self.objects[index];
        let key = Self::script_key(&o.kq_file);
        o.kq_file = old_file;
        if let Some(script) = self.scripts.get_mut(&o.script) {
            script.doc.set_line(o.line, old_line);
        }
        self.kq_files.remove(&key);
        let key = Self::script_key(&self.objects[index].kq_file);
        self.refresh_objects_of(&key);
    }

    // ---- adding and removing -------------------------------------------

    /// Objects with a `loadKQ` line of their own can be copied and removed.
    pub fn can_copy(&self, index: usize) -> bool {
        matches!(self.objects[index].source, PlaceSource::KqFile | PlaceSource::ScriptLine)
    }

    /// Other script lines that name this object (`move`, `getLoc`, ...),
    /// as `script:line`. Removing the object would leave them dangling.
    pub fn references(&self, index: usize) -> Vec<String> {
        let o = &self.objects[index];
        if o.name.is_empty() {
            return Vec::new();
        }
        let mut found = Vec::new();
        for (key, file) in &self.scripts {
            for i in 0..file.doc.len() {
                if *key == o.script && i == o.line {
                    continue;
                }
                let w = words(file.doc.line(i));
                let is_load = w.first().is_some_and(|c| c.text.eq_ignore_ascii_case("loadKQ"));
                if !is_load && w.iter().skip(1).any(|x| x.text.eq_ignore_ascii_case(&o.name)) {
                    found.push(format!("{}:{}", file.name, i + 1));
                }
            }
        }
        found
    }

    fn shift_lines(&mut self, script: &str, from: usize, by: isize) {
        for o in self.objects.iter_mut().filter(|o| o.script == script && o.line >= from) {
            o.line = (o.line as isize + by) as usize;
        }
    }

    /// A name no object has yet, made from `name` by numbering it.
    fn free_name(&self, name: &str) -> String {
        let base = match name.rsplit_once('.') {
            Some((b, n)) if !b.is_empty() && n.bytes().all(|c| c.is_ascii_digit()) => b,
            _ => name,
        };
        (2..)
            .map(|n| format!("{base}.{n:02}"))
            .find(|candidate| self.find(candidate).is_none())
            .unwrap()
    }

    /// Every object file the world can see, as (file name, class), for
    /// choosing something to add. Files that describe no placeable object
    /// (terrain, tables, lists) are left out.
    pub fn library(&self) -> Vec<(String, String)> {
        const NOT_OBJECTS: [&str; 9] = [
            "kqterrain", "kqmonstermanager", "kqworldinventory", "kqboundingboxmanager", "kqworld", "kqmap",
            "kqmusic", "kqconner", "kqcammover",
        ];
        let mut found = Vec::new();
        for resource in self.files.iter() {
            if !resource.name.to_ascii_lowercase().ends_with(".kq") || resource.name.contains('/') {
                continue;
            }
            let Ok(bytes) = resource.read() else { continue };
            let doc = KqDoc::parse(&bytes);
            let Some(class) = doc.sections().next().and_then(|s| s.get("classType")) else { continue };
            if !NOT_OBJECTS.contains(&class.to_ascii_lowercase().as_str()) {
                found.push((resource.name.clone(), class.to_string()));
            }
        }
        found
    }

    /// Adds an object from a `.kq` file at (x, y), standing on the ground:
    /// a new `loadKQ` line after the last object the scripts load. Returns
    /// the new object's index.
    pub fn add_object(&mut self, file: &str, x: f64, y: f64) -> Result<usize, String> {
        let key = self.kq_doc_loaded(file).ok_or_else(|| format!("{file} not found"))?;
        let doc = &self.kq_files[&key].doc;
        let section = doc.sections().next().ok_or("the file has no section")?;
        let class = section.get("classType").unwrap_or("");
        if class.is_empty() || ["kqterrain", "kqmonstermanager"].contains(&class.to_ascii_lowercase().as_str()) {
            return Err(format!("{file} does not describe an object that can be placed"));
        }
        let name = if self.find(&section.name).is_some() { self.free_name(&section.name) } else { section.name.clone() };
        // Keep the file's own turn: a place on the line would otherwise reset it.
        let angles = ["dirX", "dirY", "dirZ"].map(|k| section.number(k).unwrap_or(0.0));
        let numbers: Vec<String> = [x.round(), y.round(), -1.0].iter().chain(&angles).map(|v| format_number(*v)).collect();
        let text = format!("loadKQ\t{file}\t{name}\t{}", numbers.join("\t"));
        let after = self.objects.iter().rev().find(|o| !matches!(o.source, PlaceSource::MonsterRow { .. }));
        let (script, line) = match after {
            Some(o) => (o.script.clone(), o.line + 1),
            None => {
                let script = Self::script_key("newWorld.cs");
                let end = self.scripts.get(&script).ok_or("newWorld.cs is not loaded")?.doc.len();
                (script, end)
            }
        };
        self.shift_lines(&script, line, 1);
        self.scripts.get_mut(&script).ok_or("script not loaded")?.doc.insert_line(line, text.clone());
        let before = self.objects.len();
        let w: Vec<String> = words(&text).into_iter().map(|w| w.text).collect();
        self.load_kq(&script, line, &w, false);
        if self.objects.len() != before + 1 {
            self.scripts.get_mut(&script).unwrap().doc.remove_line(line);
            self.shift_lines(&script, line + 1, -1);
            return Err(format!("{file} could not be loaded"));
        }
        Ok(before)
    }

    /// The `loadKQ` line of an object that has one of its own.
    pub fn load_line(&self, index: usize) -> String {
        let o = &self.objects[index];
        self.scripts.get(&o.script).map(|f| f.doc.line(o.line).to_string()).unwrap_or_default()
    }

    /// Adds a copy of an object at `position`: a new `loadKQ` line right
    /// after the original's. Returns the copy's index.
    pub fn duplicate(&mut self, index: usize, position: [f64; 3]) -> Result<usize, String> {
        if !self.can_copy(index) {
            return Err("only objects with a loadKQ line of their own can be copied".into());
        }
        let o = &self.objects[index];
        let file = self.scripts.get(&o.script).ok_or("script not loaded")?;
        let source_line = file.doc.line(o.line);
        let indent: String = source_line.chars().take_while(|c| c.is_whitespace()).collect();
        let mut copy = o.clone();
        copy.name = if o.name.is_empty() { String::new() } else { self.free_name(&o.name) };
        copy.position = position;
        copy.source = PlaceSource::ScriptLine;
        copy.line = o.line + 1;
        let name = if copy.name.is_empty() { "@" } else { copy.name.as_str() };
        let numbers: Vec<String> = position.iter().chain(&copy.angles).map(|v| format_number(*v)).collect();
        let text = format!("{indent}loadKQ\t{}\t{name}\t{}", copy.kq_file, numbers.join("\t"));
        self.insert_object(index + 1, copy, text);
        Ok(index + 1)
    }

    /// Puts an object into the list at `index` and its `loadKQ` line into
    /// its script at the object's line.
    pub fn insert_object(&mut self, index: usize, object: WorldObject, text: String) {
        self.shift_lines(&object.script.clone(), object.line, 1);
        if let Some(file) = self.scripts.get_mut(&object.script) {
            file.doc.insert_line(object.line, text);
        }
        self.objects.insert(index.min(self.objects.len()), object);
    }

    /// Undoes [`Self::insert_object`]: takes the object and its line out.
    pub fn take_inserted(&mut self, index: usize) -> (WorldObject, String) {
        let object = self.objects.remove(index);
        let text = self.scripts.get_mut(&object.script).map(|f| f.doc.remove_line(object.line)).unwrap_or_default();
        self.shift_lines(&object.script.clone(), object.line, -1);
        (object, text)
    }

    /// Removes an object from the world by turning its `loadKQ` line into
    /// a comment. Returns the object and the line as it was.
    pub fn comment_out(&mut self, index: usize) -> Result<(WorldObject, String), String> {
        if !self.can_copy(index) {
            return Err("only objects with a loadKQ line of their own can be removed".into());
        }
        let used = self.references(index);
        if !used.is_empty() {
            return Err(format!("other script lines use this object ({}); it cannot be removed", used.join(", ")));
        }
        let o = &self.objects[index];
        let file = self.scripts.get_mut(&o.script).ok_or("script not loaded")?;
        let old = file.doc.line(o.line).to_string();
        file.doc.set_line(o.line, format!("#{old}"));
        Ok((self.objects.remove(index), old))
    }

    /// Undoes [`Self::comment_out`].
    pub fn uncomment(&mut self, index: usize, object: WorldObject, old_line: String) {
        if let Some(file) = self.scripts.get_mut(&object.script) {
            file.doc.set_line(object.line, old_line);
        }
        self.objects.insert(index.min(self.objects.len()), object);
    }

    /// Files that differ from what was loaded, by stored name.
    pub fn changed_files(&self) -> Vec<(String, Vec<u8>)> {
        let scripts = self.scripts.values().map(|f| (&f.name, f.doc.to_bytes(), &f.original));
        let kq = self.kq_files.values().map(|f| (&f.name, f.doc.to_bytes(), &f.original));
        let mut changed: Vec<(String, Vec<u8>)> =
            scripts.chain(kq).filter(|(_, now, was)| now != *was).map(|(n, now, _)| (n.clone(), now)).collect();
        changed.extend(self.terrain.iter().flat_map(|t| t.changed_files()));
        changed
    }

    pub fn is_changed(&self) -> bool {
        !self.changed_files().is_empty()
    }

    /// Writes every changed file into `dir` (normally the world's patch
    /// folder, which the game searches before its archives). A file that
    /// is already there is first copied to `dir/.kq8ed-backup/` once.
    /// Returns the paths written.
    pub fn save(&mut self, dir: &Path) -> io::Result<Vec<PathBuf>> {
        let changed = self.changed_files();
        if changed.is_empty() {
            return Ok(Vec::new());
        }
        fs::create_dir_all(dir)?;
        let mut written = Vec::new();
        for (name, bytes) in &changed {
            let base = name.rsplit('/').next().unwrap_or(name);
            let path = crate::game::find_ci(dir, base).unwrap_or_else(|| dir.join(base));
            if path.exists() {
                let backup_dir = dir.join(".kq8ed-backup");
                let backup = backup_dir.join(path.file_name().unwrap());
                if !backup.exists() {
                    fs::create_dir_all(&backup_dir)?;
                    fs::copy(&path, &backup)?;
                }
            }
            fs::write(&path, bytes)?;
            written.push(path);
        }
        for f in self.scripts.values_mut() {
            f.original = f.doc.to_bytes();
        }
        for f in self.kq_files.values_mut() {
            f.original = f.doc.to_bytes();
        }
        if let Some(terrain) = &mut self.terrain {
            terrain.mark_saved();
        }
        Ok(written)
    }
}

/// `test <a> == <b>` or `test <a> != <b>`; anything else is false.
fn test(w: &[String]) -> bool {
    let w = if w.first().is_some_and(|x| x.eq_ignore_ascii_case("test")) { &w[1..] } else { w };
    match w {
        [a, op, b] => {
            let same = match (a.parse::<f64>(), b.parse::<f64>()) {
                (Ok(x), Ok(y)) => x == y,
                _ => a.eq_ignore_ascii_case(b),
            };
            (op == "==" && same) || (op == "!=" && !same)
        }
        _ => false,
    }
}

/// Rows of the monster table: `monsterN=<tab>name<tab>type<tab>team` then
/// four stat columns, `locX locY locZ dirZ`, and behaviour columns.
fn monster_rows(section: &Section, file: &str, script: &str, line: usize, bounds: &BoundsTable) -> Vec<WorldObject> {
    let mut rows = Vec::new();
    for (key, value) in section.entries() {
        let is_row = key.len() > 7
            && key[..7].eq_ignore_ascii_case("monster")
            && key[7..].bytes().all(|b| b.is_ascii_digit());
        if !is_row {
            continue;
        }
        let cells: Vec<&str> = value.split('\t').map(str::trim).collect();
        if cells.len() < MONSTER_X + 4 {
            continue;
        }
        let number = |k: usize| cells[MONSTER_X + k].parse::<f64>().unwrap_or(0.0);
        let kind = cells[1].trim_matches('"').to_string();
        let base = kind.split('(').next().unwrap_or("").to_string();
        rows.push(WorldObject {
            name: cells[0].to_string(),
            class: "KQMonster".into(),
            bounds: bounds.get(cells[0]).or_else(|| bounds.get(&base)),
            kind,
            kq_file: file.to_string(),
            shape: None,
            position: [number(0), number(1), number(2)],
            angles: [0.0, 0.0, number(3)],
            source: PlaceSource::MonsterRow { key: key.to_string() },
            script: script.to_string(),
            line,
            hidden: false,
            keep_on_ground: -1,
        });
    }
    rows
}

/// A monster row as name/value pairs, using the table's header comment
/// for the names where there is one.
fn monster_properties(doc: &KqDoc, key: &str) -> Vec<(String, String)> {
    let Some(row) = doc.sections().next().and_then(|s| s.get(key)) else { return Vec::new() };
    row.split('\t')
        .enumerate()
        .filter(|(_, v)| !v.trim().is_empty())
        .map(|(i, v)| (MONSTER_COLUMNS.get(i).map_or_else(|| format!("column{i}"), |c| c.to_string()), v.trim().to_string()))
        .collect()
}
