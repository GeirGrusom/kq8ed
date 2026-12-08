//! Small command-line helper for looking inside a game install.
//!
//! ```text
//! kq8 worlds
//! kq8 ls <world> [text]        files the world can see (filtered by text)
//! kq8 cat <world> <file>       print a file
//! kq8 extract <world> <file> <out>
//! ```
//! The install is taken from `--game <dir>` or the `KQ8_GAME_DIR` variable.

use std::io::Write;
use std::process::ExitCode;

use kq8_formats::{GameDir, PlaceSource, World, WorldFiles};

fn main() -> ExitCode {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut game = std::env::var("KQ8_GAME_DIR").ok();
    if let Some(i) = args.iter().position(|a| a == "--game") {
        if i + 1 < args.len() {
            game = Some(args.remove(i + 1));
            args.remove(i);
        }
    }
    match run(game, &args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("kq8: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(game: Option<String>, args: &[String]) -> Result<(), Box<dyn std::error::Error>> {
    let game = GameDir::open(game.ok_or("no game folder: pass --game <dir> or set KQ8_GAME_DIR")?)?;
    let arg = |i: usize| args.get(i).map(String::as_str);
    match (arg(0), arg(1), arg(2), arg(3)) {
        (Some("worlds"), ..) => {
            for w in game.worlds() {
                println!("{w}");
            }
        }
        (Some("ls"), Some(world), filter, _) => {
            let files = WorldFiles::open(&game, world)?;
            let filter = filter.unwrap_or("").to_ascii_lowercase();
            for r in files.iter().filter(|r| r.name.to_ascii_lowercase().contains(&filter)) {
                println!("{:<28} {}", r.name, r.origin);
            }
        }
        (Some("cat"), Some(world), Some(file), _) => {
            let files = WorldFiles::open(&game, world)?;
            let r = files.get(file).ok_or_else(|| format!("{file}: not found in {world}"))?;
            std::io::stdout().write_all(&r.read()?)?;
        }
        (Some("extract"), Some(world), Some(file), Some(out)) => {
            let files = WorldFiles::open(&game, world)?;
            let r = files.get(file).ok_or_else(|| format!("{file}: not found in {world}"))?;
            std::fs::write(out, r.read()?)?;
        }
        (Some("objects"), Some(world), filter, _) => {
            let w = World::load(&game, world)?;
            let filter = filter.unwrap_or("").to_ascii_lowercase();
            for (i, o) in w.objects.iter().enumerate() {
                if !format!("{} {} {}", o.label(), o.class, o.kq_file).to_ascii_lowercase().contains(&filter) {
                    continue;
                }
                println!(
                    "{:<20} {:<18} {:>9.0} {:>9.0} {:>8.0} (z {:>6.0}) dir {:>5.2}  {:<10} {} {}",
                    o.label(),
                    o.class,
                    o.position[0],
                    o.position[1],
                    o.position[2],
                    w.resolved_z(o),
                    o.angles[2],
                    format!("{:?}", o.source).split([' ', '{']).next().unwrap_or(""),
                    w.origin(i),
                    if o.bounds.is_some() { "box" } else { "" },
                );
            }
        }
        (Some("map"), Some(world), Some(out), scale) => {
            let w = World::load(&game, world)?;
            let terrain = w.terrain.as_ref().ok_or("world has no terrain")?;
            let scale = scale.and_then(|s| s.parse().ok()).unwrap_or(8);
            let (width, height, rgb) = kq8_formats::mapimage::render_terrain(&w, terrain, scale);
            let mut ppm = format!("P6\n{width} {height}\n255\n").into_bytes();
            ppm.extend(rgb);
            std::fs::write(out, ppm)?;
        }
        (Some("summary"), ..) => {
            for name in game.worlds() {
                let w = World::load(&game, &name)?;
                let count = |f: &dyn Fn(&kq8_formats::WorldObject) -> bool| w.objects.iter().filter(|o| f(o)).count();
                println!(
                    "{:<9} objects {:>4}  placed {:>4}  movable {:>4}  computed {:>3}  boxes {:>4}  terrain {}  warnings {}",
                    name,
                    w.objects.len(),
                    count(&|o| o.has_place()),
                    count(&|o| o.can_move()),
                    count(&|o| o.source == PlaceSource::Computed),
                    count(&|o| o.bounds.is_some()),
                    w.terrain.as_ref().map_or("none".to_string(), |t| format!("{:?} x {}", t.squares(), t.square())),
                    w.warnings.len(),
                );
                for warning in w.warnings.iter().take(4) {
                    println!("    {warning}");
                }
            }
        }
        _ => return Err("usage: kq8 worlds | summary | map <world> <out.ppm> [pixels per square] | objects <world> [text] | ls <world> [text] | cat <world> <file> | extract <world> <file> <out>".into()),
    }
    Ok(())
}
