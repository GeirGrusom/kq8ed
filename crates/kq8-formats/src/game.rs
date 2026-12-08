//! Finding files in a game install.
//!
//! The game ran on Windows, so every lookup ignores letter case. A world's
//! files come from several places; the game searches its patch folder
//! first, so that is where an editor can put changed files without
//! touching the original archives.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::vol::{Vol, VolError};

/// World folders under `data/`, in the order the game visits them.
pub const WORLDS: [&str; 12] = [
    "Daventry", "DeadCity", "Swamp", "Gnome", "Barren", "IceWorld", "Snowexit", "temple1", "temple2",
    "temple3", "temple4", "CastleD",
];

/// A game install: the folder holding `Mask.exe` and `data/`.
#[derive(Debug, Clone)]
pub struct GameDir {
    root: PathBuf,
}

impl GameDir {
    pub fn open(root: impl Into<PathBuf>) -> io::Result<Self> {
        let root = root.into();
        if find_ci(&root, "Mask.exe").is_none() || find_ci(&root, "data").is_none() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!("{} is not a Mask of Eternity install (no Mask.exe or data folder)", root.display()),
            ));
        }
        Ok(GameDir { root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn find(&self, relative: &str) -> Option<PathBuf> {
        find_ci(&self.root, relative)
    }

    /// Worlds present in this install, spelled as their folders are.
    pub fn worlds(&self) -> Vec<String> {
        let Some(data) = self.find("data") else { return Vec::new() };
        let mut found: Vec<String> = fs::read_dir(data)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        let rank = |n: &String| WORLDS.iter().position(|w| w.eq_ignore_ascii_case(n)).unwrap_or(usize::MAX);
        found.sort_by_key(|n| (rank(n), n.to_ascii_lowercase()));
        found
    }

    /// Where the game looks for a world's patched files:
    /// `<install>/<world>/patch`. The folder may not exist yet.
    pub fn patch_dir(&self, world: &str) -> PathBuf {
        self.find(&format!("{world}/patch"))
            .unwrap_or_else(|| self.root.join(world).join("patch"))
    }
}

/// Resolves a `/`- or `\`-separated path under `base`, ignoring case.
pub fn find_ci(base: &Path, relative: &str) -> Option<PathBuf> {
    let mut current = base.to_path_buf();
    for part in relative.split(['/', '\\']).filter(|p| !p.is_empty()) {
        let exact = current.join(part);
        if cfg!(not(windows)) && exact.exists() {
            current = exact;
            continue;
        }
        current = fs::read_dir(&current)
            .ok()?
            .flatten()
            .find(|e| e.file_name().to_str().is_some_and(|n| n.eq_ignore_ascii_case(part)))?
            .path();
    }
    Some(current)
}

/// Where one resource lives.
#[derive(Clone)]
pub enum Source {
    File(PathBuf),
    Vol { vol: Arc<Vol>, index: usize, vol_path: PathBuf },
}

/// One entry in a world's file table.
#[derive(Clone)]
pub struct Resource {
    /// Name as stored, with a folder part for files in sub-folders
    /// (`Terrain/TERRAIN.KQ`).
    pub name: String,
    /// Which search location it came from, e.g. `kq.vol` or `patch`.
    pub origin: String,
    pub source: Source,
}

/// Every file a world can see, with the game's search order applied:
/// world patch folder, the world's loose folders and archives, then the
/// shared `GAME` folders.
pub struct WorldFiles {
    pub world: String,
    by_name: HashMap<String, Resource>,
}

fn key(name: &str) -> String {
    name.replace('\\', "/").to_ascii_lowercase()
}

impl WorldFiles {
    pub fn open(game: &GameDir, world: &str) -> Result<Self, VolError> {
        let mut files = WorldFiles { world: world.to_string(), by_name: HashMap::new() };
        // Highest priority first: a name already present is never replaced.
        if let Some(dir) = game.find(&format!("{world}/patch")) {
            files.add_dir(&dir, "", "patch");
        }
        if let Some(dir) = game.find(&format!("data/{world}")) {
            let mut vols = Vec::new();
            for entry in fs::read_dir(&dir)?.flatten() {
                let path = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                if path.is_dir() {
                    files.add_dir(&path, "", &name);
                } else if name.to_ascii_lowercase().ends_with(".vol") {
                    vols.push((name, path));
                }
            }
            vols.sort();
            for (name, path) in vols {
                files.add_vol(&path, &name)?;
            }
        }
        if let Some(dir) = game.find("GAME") {
            let mut subs: Vec<PathBuf> = fs::read_dir(&dir)?.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
            // The shared patch folder wins over the other shared folders.
            subs.sort_by_key(|p| {
                let n = p.file_name().unwrap().to_string_lossy().to_ascii_lowercase();
                (n != "patch", n)
            });
            for sub in subs {
                let label = format!("GAME/{}", sub.file_name().unwrap().to_string_lossy());
                files.add_dir(&sub, "", &label);
            }
        }
        Ok(files)
    }

    fn add_dir(&mut self, dir: &Path, prefix: &str, origin: &str) {
        let Ok(read) = fs::read_dir(dir) else { return };
        for entry in read.flatten() {
            let path = entry.path();
            let name = format!("{prefix}{}", entry.file_name().to_string_lossy());
            if path.is_dir() {
                self.add_dir(&path, &format!("{name}/"), origin);
            } else {
                self.by_name.entry(key(&name)).or_insert(Resource {
                    name,
                    origin: origin.to_string(),
                    source: Source::File(path),
                });
            }
        }
    }

    fn add_vol(&mut self, path: &Path, origin: &str) -> Result<(), VolError> {
        let vol = Arc::new(Vol::open(path)?);
        for (index, entry) in vol.entries().iter().enumerate() {
            self.by_name.entry(key(&entry.name)).or_insert(Resource {
                name: entry.name.clone(),
                origin: origin.to_string(),
                source: Source::Vol { vol: vol.clone(), index, vol_path: path.to_path_buf() },
            });
        }
        Ok(())
    }

    /// Looks a file up by name, ignoring case. A name with a folder part
    /// (`terrain/terrain.kq`) is tried as written, then by its last part.
    pub fn get(&self, name: &str) -> Option<&Resource> {
        let k = key(name);
        self.by_name
            .get(&k)
            .or_else(|| k.rsplit_once('/').and_then(|(_, base)| self.by_name.get(base)))
    }

    pub fn read(&self, name: &str) -> Option<Vec<u8>> {
        self.get(name).and_then(|r| r.read().ok())
    }

    /// All files, sorted by name.
    pub fn iter(&self) -> impl Iterator<Item = &Resource> {
        let mut all: Vec<&Resource> = self.by_name.values().collect();
        all.sort_by_key(|r| key(&r.name));
        all.into_iter()
    }
}

impl Resource {
    pub fn read(&self) -> Result<Vec<u8>, VolError> {
        match &self.source {
            Source::File(path) => Ok(fs::read(path)?),
            Source::Vol { vol, index, .. } => vol.unpack(*index),
        }
    }
}
