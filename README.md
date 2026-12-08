# KQ8 Map Editor

A cross-platform map editor for *King's Quest: Mask of Eternity* (Sierra, 1998),
written in Rust with a [Slint](https://slint.dev) interface. Linux first,
Windows by cross-compilation.

It needs your own copy of the game (tested with the GOG release, version 1.3).
**This repository contains no game files**, and the editor never changes the
game's original archives.

## What works

- Opens a game install and lists its 12 worlds.
- Draws a world from above: the ground with its real textures, shaded by slope.
- Shows every object the world's start-up scripts load (buildings, objects,
  monsters, triggers, effects, Connor) with outline boxes where the game data
  has them, in toggleable layers, with a filterable list.
- Select an object to see where it is defined and every value in its file.
- Move objects by dragging, with the arrow keys, or by typing coordinates;
  turn them with Q / E or by typing angles. Undo and redo.
- Duplicate an object (a new `loadKQ` line with a free name) or delete one
  (its `loadKQ` line becomes a comment). Undo and redo cover both.
- Add an object from any of the world's object files: **Add object** lists
  them, click one, then click the map. The object is placed on the ground.
- Edit, add or remove any value in an object's `.kq` file (or any column of a
  monster's row). A file shared by several objects changes all of them, and
  the panel says how many; **Make unique** first gives the object its own copy
  of the file.
- **Paint** the ground: choose one of the world's ground textures and drag
  over the map; right-click picks the texture under the pointer.
- **Sculpt** the ground: raise, lower, smooth or flatten it with a brush.
  Contour lines show the heights. Where there is water, the bed moves with the
  surface so the water keeps its depth.
  Objects with a height of their own can ride along with the land.
- **Water**: Fill, Drain and Level brushes move the water's surface and leave
  its bed, so water gets deeper, shallower or floods lower land. The status bar
  shows the depth under the pointer.
- **3D view** (the 3D button): the ground, buildings, objects and monsters with
  their own models and textures, in perspective (a box for things without a
  model, such as trigger areas). The graphics card draws it (OpenGL 2.1 or
  later, or OpenGL ES 2 or later: what the window itself already uses). Without
  one, or with `KQ8ED_SOFTWARE_3D=1`, the editor draws it itself, more slowly.
  The camera flies freely, so levels built inside buildings can be seen from
  within; the Ground checkbox hides the ground where it is in the way.
  With "Game light" it is lit as the game lights it: the ground by the world's
  light map (hill, tree and house shadows included), buildings by their own
  light maps, models by the world's sun and ambient light. Without, everything
  is evenly lit to work in. Selecting, moving, painting and
  sculpting work there as on the map.
- Save writes only the files that changed, changing only the lines that
  changed.

Not yet: animation (models stand in the first frame of their resting pose);
lights that move or belong to objects (torches, point lights); the game's haze; the game's pre-made light and
shadow maps are not rebuilt after the ground changes. Only an object's main section can be edited, not its
sub-sections (animation lists and the like). Monsters can be moved but not
copied or deleted (they are rows of a numbered table). An object that other
script lines refer to by name cannot be deleted. Objects placed by script commands (`getLoc`, `move`) are
shown but cannot be moved yet. Saved files have not been tested in the game yet.

## Build and run

Needs Rust 1.95 or newer (`rust-toolchain.toml` pins the version used).

```sh
cargo run --release -p kq8ed -- --game "/path/to/Kings Quest 8  Mask of Eternity"
```

The folder is remembered; it can also come from `KQ8_GAME_DIR`, or be picked
with the **Game folder…** button. Options: `--world <name>` opens that world,
`--save-dir <folder>` saves there instead of into the install.

### Windows build from Linux

Needs the `x86_64-pc-windows-gnu` Rust target and MinGW-w64 (`x86_64-w64-mingw32-gcc`).

```sh
cargo build --release -p kq8ed --target x86_64-pc-windows-gnu
# -> target/x86_64-pc-windows-gnu/release/kq8ed.exe
```

## Controls

| Input | Action |
| --- | --- |
| Wheel | Zoom at the pointer |
| Drag the ground, or middle / right drag | Pan |
| Click | Select (also from the list, which centres the map on the object) |
| Drag an object | Move it; it keeps its height above the ground |
| Arrow keys | Move the selection 10 units (Shift: 100) |
| Q / E | Turn 15° left / right (Shift: 1°) |
| F | Fit the world in the window |
| [ and ] | Smaller / larger brush (Paint and Sculpt) |
| Right-click (Paint) | Pick the texture under the pointer |
| W A S D (3D view) | Fly forward, left, back, right; Shift flies faster |
| Right-drag (3D view) | Look around; meanwhile Q and E fly down and up, and the wheel sets the flying speed |
| Drag, wheel (3D view) | Slide the camera level; move it along the line of sight |
| Ctrl+D | Duplicate the selection |
| Delete | Delete the selection |
| Ctrl+Z, Ctrl+Y or Ctrl+Shift+Z | Undo, redo |
| Ctrl+S | Save |
| Esc | Deselect |

## How saving works

A world's objects come from its scripts: `newWorld.cs` runs `permwrld.cs` and
others, and each `loadKQ` line loads one object from a `.kq` text file. An
object's place is written in one of three spots, and the editor rewrites
exactly that spot:

- on the `loadKQ` line (`loadKQ stool.kq stool.02 260045 225746 13981 0 0 -0.81`),
- in the `.kq` file (`locX`, `locY`, `locZ`, `dirX`, `dirY`, `dirZ`),
- in a row of the monster table (`monsters.kq`).

The ground is three 8-bit bitmaps: heights (`terrh.dib`, one pixel per grid
point), the bed under water (`terrh2.dib`) and textures (`terrm.dib`, one pixel
per square). The editor changes pixels only; headers and palettes stay as they
were.

The game looks in `<install>/<World>/patch/` before its archives, so changed
files are written there as loose files. If a file of that name is already in
the patch folder (the official 1.3 patch put some there), it is first copied to
`patch/.kq8ed-backup/`. To go back to the original world, delete the files the
editor wrote (and restore any backups).

## Layout

```text
crates/kq8-formats/   library: archives (.vol), .kq and .cs text, bitmaps,
                      palettes, terrain, object placement, world loading/saving
  src/bin/kq8.rs      command-line helper: kq8 worlds | summary | objects |
                      map | ls | cat | extract
crates/kq8ed/         the editor (Slint UI in ui/app.slint)
```

## Tests

```sh
cargo test --workspace
KQ8_GAME_DIR="/path/to/game" cargo test --workspace   # also checks against a real install
```

The checks against a real install load all 12 worlds, confirm that reading and
writing back every file changes nothing, and that moving an object changes one
line. They write to a temporary folder only.

## Sources

File-format knowledge comes from studying the game's data files and from the
notes of the fan re-implementation [KQ8R](https://github.com/Eric-lz/KQ8R)
(`docs/behaviour/`), which in turn credits Nico Bendlin's `kqmoevol` and
`libkq8fpc` notes. KQ8R has no licence file, so no code was copied from it:
only facts about the formats were used, and all code here is written for this
project. VOL archives are unpacked with the MIT-licensed
[`explode`](https://crates.io/crates/explode) crate.

Unofficial fan project, not affiliated with or endorsed by the game's owners.
