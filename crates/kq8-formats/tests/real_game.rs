//! Checks against a real install. They run only when `KQ8_GAME_DIR` names
//! one (`KQ8_GAME_DIR=... cargo test`), and write only to a temporary
//! folder, never into the install.

use std::path::PathBuf;

use kq8_formats::{GameDir, PlaceSource, World};

fn game() -> Option<GameDir> {
    let dir = std::env::var_os("KQ8_GAME_DIR")?;
    Some(GameDir::open(PathBuf::from(dir)).expect("KQ8_GAME_DIR is not a game install"))
}

fn temp_dir(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("kq8ed-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    dir
}

/// Lines that differ between two texts of equal line count.
fn changed_lines(a: &[u8], b: &[u8]) -> Vec<(String, String)> {
    let text = |v: &[u8]| -> Vec<String> { v.split(|&c| c == b'\n').map(|l| String::from_utf8_lossy(l).into_owned()).collect() };
    let (a, b) = (text(a), text(b));
    assert_eq!(a.len(), b.len(), "line count changed");
    a.into_iter().zip(b).filter(|(x, y)| x != y).collect()
}

#[test]
fn every_world_loads_cleanly() {
    let Some(game) = game() else { return };
    let worlds = game.worlds();
    assert_eq!(worlds.len(), 12);
    for name in worlds {
        let world = World::load(&game, &name).unwrap();
        assert!(world.warnings.is_empty(), "{name}: {:?}", world.warnings);
        assert!(world.terrain.is_some(), "{name} has no terrain");
        assert!(world.objects.len() > 10, "{name} has too few objects");
        // Reading and writing back every script and .kq file changes nothing.
        assert!(!world.is_changed(), "{name}: files differ right after loading");
        assert!(world.find("Connor").is_some(), "{name} has no Connor");
    }
}

#[test]
fn daventry_places_match_the_data() {
    let Some(game) = game() else { return };
    let world = World::load(&game, "Daventry").unwrap();
    let barn = &world.objects[world.find("barn").unwrap()];
    assert_eq!(barn.position, [238901.0, 220781.0, 8180.0]);
    assert_eq!(barn.source, PlaceSource::KqFile);
    assert!(barn.bounds.is_some());
    let stool = &world.objects[world.find("stool.02").unwrap()];
    assert_eq!(stool.position, [260045.0, 225746.0, 13981.0]);
    assert_eq!(stool.angles, [0.0, 0.0, -0.81]);
    assert_eq!(stool.source, PlaceSource::ScriptLine);
    // Connor starts "on the ground": the marker is replaced by the ground height.
    let connor = &world.objects[world.find("Connor").unwrap()];
    assert_eq!(connor.position[2], -1.0);
    let z = world.resolved_z(connor);
    assert!((13000.0..14500.0).contains(&z), "Connor stands at {z}");
    // Objects with their own height stand on or just above the ground.
    let terrain = world.terrain.as_ref().unwrap();
    let ground = terrain.height_at(barn.position[0], barn.position[1]).unwrap();
    assert!((barn.position[2] - ground).abs() < 200.0, "barn {} vs ground {ground}", barn.position[2]);
}

#[test]
fn moving_objects_changes_one_line_each() {
    let Some(game) = game() else { return };
    let mut world = World::load(&game, "Daventry").unwrap();
    let out = temp_dir("move");

    // One object of each kind of place.
    let barn = world.find("barn").unwrap();
    let stool = world.find("stool.02").unwrap();
    let goblin = world.find("gobcon1").unwrap();
    world.set_place(stool, [260100.0, 225700.5, 13981.0], [0.0, 0.0, 1.25]).unwrap();
    world.set_place(goblin, [279000.0, 227000.0, -1.0], [0.0, 0.0, 3.0]).unwrap();
    let barn_angles = world.objects[barn].angles;
    world.set_place(barn, [238000.0, 220781.0, 8180.0], barn_angles).unwrap();

    let before: Vec<(String, Vec<u8>)> =
        world.changed_files().iter().map(|(n, _)| (n.clone(), world.files.read(n).unwrap())).collect();
    let mut names: Vec<String> = before.iter().map(|(n, _)| n.to_ascii_lowercase()).collect();
    names.sort();
    assert_eq!(names, ["barn.kq", "monsters.kq", "permwrld.cs"]);

    let written = world.save(&out).unwrap();
    assert_eq!(written.len(), 3);
    assert!(!world.is_changed());
    for (name, original) in &before {
        let saved = std::fs::read(kq8_formats::game::find_ci(&out, name).unwrap()).unwrap();
        let diff = changed_lines(original, &saved);
        assert_eq!(diff.len(), 1, "{name}: {diff:?}");
        let (old, new) = &diff[0];
        match name.to_ascii_lowercase().as_str() {
            "barn.kq" => assert_eq!((old.trim(), new.trim()), ("locX=238901", "locX=238000")),
            "permwrld.cs" => {
                assert!(old.contains("stool.02") && new.contains("stool.02"));
                assert!(new.contains("260100\t225700.5\t13981\t0\t0\t1.25"), "{new}");
            }
            _ => {
                assert!(new.contains("gobcon1") && new.contains("279000\t227000\t-1\t3\t"), "{new}");
                // Only x, y and the heading changed (z already was -1).
                let cells = |l: &str| l.split('\t').map(str::to_string).collect::<Vec<_>>();
                let (o, n) = (cells(old), cells(new));
                assert_eq!(o.len(), n.len());
                assert_eq!(o.iter().zip(&n).filter(|(a, b)| a != b).count(), 3);
            }
        }
    }

    // Saving again over existing files keeps a backup of what was there.
    world.set_place(barn, [238500.0, 220781.0, 8180.0], barn_angles).unwrap();
    world.save(&out).unwrap();
    let backup = kq8_formats::game::find_ci(&out, ".kq8ed-backup/barn.kq").expect("no backup was made");
    let backup = std::fs::read_to_string(backup).unwrap();
    assert!(backup.contains("locX=238000"));
    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn script_placed_objects_are_read_only() {
    let Some(game) = game() else { return };
    let mut world = World::load(&game, "DeadCity").unwrap();
    let flame = world.find("flamelh.1a").unwrap();
    assert_eq!(world.objects[flame].source, PlaceSource::Computed);
    // It sits 2000 above the torch it was placed from.
    let torch = &world.objects[world.find("torchlh.1a").unwrap()];
    let expected = world.resolved_z(torch) + 2000.0;
    assert_eq!(world.objects[flame].position[2], expected);
    assert!(world.set_place(flame, [0.0; 3], [0.0; 3]).is_err());
    assert!(!world.is_changed());
}

#[test]
fn copying_and_removing_objects() {
    let Some(game) = game() else { return };
    let mut world = World::load(&game, "Daventry").unwrap();
    let count = world.objects.len();
    let original = world.files.read("permwrld.cs").unwrap();
    let lines = |b: &[u8]| b.split(|&c| c == b'\n').count();

    // A copy gets a free name and a line of its own right after the original's.
    let stool = world.find("stool.02").unwrap();
    let later = world.find("stool.10").unwrap();
    let later_line = world.objects[later].line;
    let copy = world.duplicate(stool, [260500.0, 225746.0, 13981.0]).unwrap();
    assert_eq!(copy, stool + 1);
    let name = world.objects[copy].name.clone();
    assert!(name.starts_with("stool.") && world.objects.iter().filter(|o| o.name == name).count() == 1);
    assert_eq!(world.objects[world.find("stool.10").unwrap()].line, later_line + 1);
    let changed = world.changed_files();
    assert_eq!(changed.len(), 1);
    assert_eq!(lines(&changed[0].1), lines(&original) + 1);
    let text = String::from_utf8_lossy(&changed[0].1).into_owned();
    assert!(text.contains(&format!("loadKQ\tstool.kq\t{name}\t260500\t225746\t13981\t0\t0\t-0.81")), "no line for {name}");

    // The copy can be moved, and objects further down still edit their own lines.
    world.set_place(copy, [260600.0, 225746.0, 13981.0], [0.0, 0.0, 1.0]).unwrap();
    let later = world.find("stool.10").unwrap();
    let (p, a) = (world.objects[later].position, world.objects[later].angles);
    world.set_place(later, [p[0] + 5.0, p[1], p[2]], a).unwrap();
    world.set_place(later, p, a).unwrap();

    // Taking the copy out again restores the file byte for byte.
    world.take_inserted(copy);
    assert!(!world.is_changed());
    assert_eq!(world.objects.len(), count);

    // Removing comments the line out; putting it back restores the file.
    let stool = world.find("stool.02").unwrap();
    let (object, old) = world.comment_out(stool).unwrap();
    assert!(world.find("stool.02").is_none());
    let text = String::from_utf8_lossy(&world.changed_files()[0].1).into_owned();
    assert!(text.lines().any(|l| l.starts_with("#loadKQ") && l.contains("stool.02")));
    world.uncomment(stool, object, old);
    assert!(!world.is_changed());

    // Objects other script lines refer to, and ones without a line of their own, stay.
    let mut dead = World::load(&game, "DeadCity").unwrap();
    let torch = dead.find("torchlh.1a").unwrap();
    assert!(dead.comment_out(torch).unwrap_err().contains("other script lines"));
    let goblin = world.find("gobcon1").unwrap();
    assert!(world.comment_out(goblin).is_err() && world.duplicate(goblin, [0.0; 3]).is_err());
}

#[test]
fn editing_file_values() {
    let Some(game) = game() else { return };
    let mut world = World::load(&game, "Daventry").unwrap();
    let stool = world.find("stool.02").unwrap();
    let other = world.find("stool.10").unwrap();
    assert!(world.sharing(stool) > 5);

    // A value in a shared file changes every object loaded from it.
    assert_eq!(world.set_value(stool, "hidden", Some("1")).unwrap(), None);
    assert!(world.objects[stool].hidden && world.objects[other].hidden);
    assert_eq!(world.set_value(stool, "hidden", None).unwrap(), Some("1".to_string()));
    assert!(!world.is_changed());

    // With a file of its own, only this object changes.
    let (old_file, old_line) = world.make_unique(stool).unwrap();
    assert_eq!(world.sharing(stool), 1);
    let new_file = world.objects[stool].kq_file.clone();
    assert!(new_file != old_file && new_file.len() <= 12);
    world.set_value(stool, "hidden", Some("1")).unwrap();
    assert!(world.objects[stool].hidden && !world.objects[other].hidden);
    let changed = world.changed_files();
    let names: Vec<String> = changed.iter().map(|(n, _)| n.to_ascii_lowercase()).collect();
    assert!(names.contains(&new_file.to_ascii_lowercase()) && names.contains(&"permwrld.cs".to_string()), "{names:?}");
    assert_eq!(changed.len(), 2);
    let script = String::from_utf8_lossy(&changed.iter().find(|(n, _)| n.eq_ignore_ascii_case("permwrld.cs")).unwrap().1).into_owned();
    assert!(script.contains(&format!("loadKQ\t{new_file}\tstool.02\t260045")), "line not rewritten");
    // The object still moves through its own line.
    world.set_place(stool, [260050.0, 225746.0, 13981.0], [0.0, 0.0, -0.81]).unwrap();
    world.set_place(stool, [260045.0, 225746.0, 13981.0], [0.0, 0.0, -0.81]).unwrap();
    world.undo_unique(stool, old_file, old_line);
    assert!(!world.is_changed());
    assert!(!world.objects[stool].hidden);

    // A place typed into a file moves the object placed by that file.
    let barn = world.find("barn").unwrap();
    assert_eq!(world.set_value(barn, "LOCX", Some("238000")).unwrap(), Some("238901".to_string()));
    assert_eq!(world.objects[barn].position[0], 238000.0);
    world.set_value(barn, "locX", Some("238901")).unwrap();

    // Monster cells are edited by column name.
    let goblin = world.find("gobcon1").unwrap();
    assert_eq!(world.set_value(goblin, "alarmRadius", Some("7000")).unwrap(), Some("6000".to_string()));
    assert_eq!(world.set_value(goblin, "locX", Some("279000")).unwrap(), Some("279735".to_string()));
    assert_eq!(world.objects[goblin].position[0], 279000.0);
    assert!(world.set_value(goblin, "nonsense", Some("1")).is_err());
    world.set_value(goblin, "alarmRadius", Some("6000")).unwrap();
    world.set_value(goblin, "locX", Some("279735")).unwrap();
    assert!(!world.is_changed());
}

#[test]
fn adding_objects_from_the_library() {
    let Some(game) = game() else { return };
    let mut world = World::load(&game, "Daventry").unwrap();
    let library = world.library();
    assert!(library.len() > 300, "only {} files", library.len());
    assert!(library.iter().any(|(f, c)| f.eq_ignore_ascii_case("stool.kq") && c == "KQObject"));
    assert!(!library.iter().any(|(f, _)| f.eq_ignore_ascii_case("monsters.kq") || f.eq_ignore_ascii_case("bounds.kq")));

    // A file the world never loads at the start (Daventry's goblins come from the monster table).
    let unused = library
        .iter()
        .find(|(f, _)| !world.objects.iter().any(|o| o.kq_file.eq_ignore_ascii_case(f)))
        .map(|(f, _)| f.clone())
        .unwrap();
    let count = world.objects.len();
    let index = world.add_object(&unused, 250000.4, 230000.0).unwrap();
    assert_eq!((index, world.objects.len()), (count, count + 1));
    let o = &world.objects[index];
    assert_eq!((o.position, &o.source), ([250000.0, 230000.0, -1.0], &PlaceSource::ScriptLine));
    assert!(world.resolved_z(o) > 1000.0);
    assert!(world.load_line(index).starts_with(&format!("loadKQ\t{unused}\t{}\t250000\t230000\t-1\t", o.name)));
    assert_eq!(world.changed_files().len(), 1);
    // It behaves like any other object, and taking it out restores the script.
    world.set_place(index, [250100.0, 230000.0, -1.0], [0.0, 0.0, 1.0]).unwrap();
    world.take_inserted(index);
    assert!(!world.is_changed());

    // A second instance of a file already in use gets a name nothing else has.
    let index = world.add_object("stool.kq", 250000.0, 230000.0).unwrap();
    let name = world.objects[index].name.clone();
    assert!(name.starts_with("stool") && world.objects.iter().filter(|o| o.name.eq_ignore_ascii_case(&name)).count() == 1);
    assert!(world.add_object("monsters.kq", 0.0, 0.0).is_err());
    assert!(world.add_object("nosuch.kq", 0.0, 0.0).is_err());
}

#[test]
fn terrain_edits_save_as_pixel_changes_only() {
    use kq8_formats::terrain::SculptMode;
    let Some(game) = game() else { return };
    let mut world = World::load(&game, "Daventry").unwrap();
    let out = temp_dir("terrain");
    let originals: Vec<Vec<u8>> = ["terrh.dib", "terrh2.dib", "terrm.dib"].iter().map(|f| world.files.read(f).unwrap()).collect();

    // Paint one square, then raise a hill on dry land near Connor's house.
    let (x, y) = (277744.0, 199295.0);
    let terrain = world.terrain.as_mut().unwrap();
    let before = terrain.snapshot();
    let ground = terrain.height_at(x, y).unwrap();
    let stone = terrain.material_table.iter().position(|m| m.texture.eq_ignore_ascii_case("stone1.bmp")).unwrap() as u8;
    terrain.paint(x, y, 0.0, stone).unwrap();
    let mut stroke = terrain.begin_sculpt();
    for _ in 0..20 {
        terrain.sculpt(&mut stroke, SculptMode::Raise, x, y, 3.0 * 4096.0, 0.5);
    }
    assert!(terrain.height_at(x, y).unwrap() > ground + 5.0 * 255.0);
    assert_eq!(terrain.floor_at(x, y), terrain.height_at(x, y), "dry land stays dry");
    let changes = terrain.changes_since(&before);
    assert!(changes.len() > 20);

    let mut names: Vec<String> = world.changed_files().iter().map(|(n, _)| n.to_ascii_lowercase()).collect();
    names.sort();
    assert_eq!(names, ["terrh.dib", "terrh2.dib", "terrm.dib"]);
    world.save(&out).unwrap();
    assert!(!world.is_changed());
    for (name, original) in ["terrh.dib", "terrh2.dib", "terrm.dib"].iter().zip(&originals) {
        let saved = std::fs::read(kq8_formats::game::find_ci(&out, name).unwrap()).unwrap();
        assert_eq!(saved.len(), original.len());
        // Header and palette (the first 1078 bytes) are untouched.
        assert_eq!(saved[..1078], original[..1078], "{name}");
        let differing = saved.iter().zip(original).filter(|(a, b)| a != b).count();
        assert!(differing >= 1 && differing <= changes.len(), "{name}: {differing} bytes differ");
    }

    // Taking the changes back gives the original files again.
    let terrain = world.terrain.as_mut().unwrap();
    terrain.apply(&changes, false);
    for ((name, bytes), original) in world.changed_files().iter().zip(&originals) {
        assert_eq!(bytes, original, "{name}");
    }
    let _ = std::fs::remove_dir_all(&out);
}

#[test]
fn every_building_shape_reads() {
    use kq8_formats::interior::{material_textures, Interior};
    let Some(game) = game() else { return };
    let (mut shapes, mut surfaces, mut textured) = (0, 0, 0);
    for name in ["Daventry", "DeadCity", "temple1"] {
        let world = World::load(&game, name).unwrap();
        for o in world.objects.iter().filter(|o| o.class.eq_ignore_ascii_case("KQInterior")) {
            let Some(shape) = &o.shape else { continue };
            let bytes = world.files.read(shape).unwrap_or_else(|| panic!("{shape} missing"));
            let building = Interior::parse(&bytes).unwrap_or_else(|| panic!("{shape} does not parse"));
            assert!(!building.surfaces.is_empty(), "{shape} has no surfaces");
            shapes += 1;
            surfaces += building.surfaces.len();
            // Every corner lies on its surface's plane side: the box holds all points.
            for p in &building.points {
                for k in 0..3 {
                    assert!(p[k] >= building.bounds.min[k] - 1.0 && p[k] <= building.bounds.max[k] + 1.0, "{shape}");
                }
            }
            let list = world.properties(world.find(&o.name).unwrap()).into_iter().find(|(k, _)| k.eq_ignore_ascii_case("material"));
            let names = material_textures(&world.files.read(&list.unwrap().1).unwrap()).unwrap();
            for s in &building.surfaces {
                let texture = names.get(s.material as usize).unwrap_or_else(|| panic!("{shape}: material {}", s.material));
                if !texture.is_empty() && world.files.get(texture).is_some() {
                    textured += 1;
                }
            }
        }
    }
    assert!(shapes > 40 && surfaces > 10000, "{shapes} shapes, {surfaces} surfaces");
    assert!(textured * 10 > surfaces * 9, "only {textured} of {surfaces} surfaces have a texture");
}

#[test]
fn object_models_read() {
    use kq8_formats::model::Model;
    let Some(game) = game() else { return };
    for (name, least) in [("Daventry", 300), ("Swamp", 100), ("IceWorld", 100)] {
        let world = World::load(&game, name).unwrap();
        let (mut with_model, mut triangles, mut textured) = (0, 0, 0);
        for index in 0..world.objects.len() {
            let Some((file, animation)) = world.model(index) else { continue };
            let Some(bytes) = world.files.read(&file) else { continue };
            let model = Model::parse(&bytes, animation.as_deref()).unwrap_or_else(|| panic!("{file} does not parse"));
            assert!(!model.triangles.is_empty(), "{file} shows nothing");
            with_model += 1;
            for t in &model.triangles {
                triangles += 1;
                let material = model.materials.get(t.material).unwrap_or_else(|| panic!("{file}: material {}", t.material));
                if material.flags & 0xF == 3 && world.files.get(&material.texture).is_some() {
                    textured += 1;
                }
                assert!(t.points.iter().flatten().all(|v| v.is_finite() && v.abs() < 1e6), "{file}");
            }
        }
        assert!(with_model >= least, "{name}: only {with_model} objects have a model");
        assert!(textured * 10 > triangles * 9, "{name}: {textured} of {triangles} triangles textured");
        // Every monster is drawn as itself.
        let monsters: Vec<usize> = (0..world.objects.len()).filter(|&i| world.objects[i].class == "KQMonster").collect();
        let drawn = monsters.iter().filter(|&&i| world.model(i).is_some()).count();
        assert!(drawn * 10 >= monsters.len() * 9, "{name}: {drawn} of {} monsters have a model", monsters.len());
    }
}

#[test]
fn the_games_lighting_reads() {
    use kq8_formats::interior::Interior;
    use kq8_formats::lighting::{building_light, GroundLight, Lights};
    let Some(game) = game() else { return };
    let world = World::load(&game, "Daventry").unwrap();
    let lights = Lights::load(&world.files);
    assert_eq!((lights.ambient, lights.sun, lights.aim), ([0.3; 3], [0.1; 3], [0.0, 1.0, -0.66]));
    let ground = GroundLight::load(&world.files, world.terrain.as_ref().unwrap()).unwrap();
    assert_eq!(ground.side, 513);
    // Sunlit ground is 7 of 15, far the most common value.
    let lit = ground.rgb.chunks_exact(3).filter(|c| *c == [119, 119, 119]).count();
    assert!(lit * 10 > ground.side * ground.side * 8, "{lit}");
    // Worlds without a map are fully lit.
    let temple = World::load(&game, "temple1").unwrap();
    assert!(GroundLight::load(&temple.files, temple.terrain.as_ref().unwrap()).is_none());

    // Every building has a light map for each of its surfaces, big enough to cover it.
    for name in ["Daventry", "DeadCity", "temple1"] {
        let world = World::load(&game, name).unwrap();
        let mut checked = 0;
        for o in world.objects.iter().filter(|o| o.class.eq_ignore_ascii_case("KQInterior")) {
            let Some(shape) = &o.shape else { continue };
            let building = Interior::parse(&world.files.read(shape).unwrap()).unwrap();
            let file = format!("{}.dil", shape.rsplit_once('.').map_or(shape.as_str(), |s| s.0));
            let maps = building_light(&world.files.read(&file).unwrap_or_else(|| panic!("{file} missing"))).unwrap_or_else(|| panic!("{file} does not parse"));
            assert_eq!(maps.len(), building.surface_count, "{file}");
            for (surface, map) in building.surfaces.iter().zip(building.surface_numbers.iter().map(|&n| &maps[n])) {
                let map = map.as_ref().unwrap_or_else(|| panic!("{file}: a drawn surface has no light map"));
                for k in 0..2 {
                    let size = [map.width, map.height][k];
                    let needed = ((map.offset[k] as f32 + surface.tex_size[k]) / 16.0).ceil() as usize + 1;
                    assert_eq!(size, needed, "{file}");
                }
                checked += 1;
            }
        }
        assert!(checked > 1000, "{name}: {checked}");
    }
}
