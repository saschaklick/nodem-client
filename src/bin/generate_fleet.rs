//! `generate_fleet`: creates many instances of one pattern in the conf dir, to run side by side.
//!
//! Each gets a directory `<conf>/<name>-<index>` with a config of its own: its name, a random
//! serial (it registers itself with the cloud when it is first run), the nodem size, and an
//! `output` that is a frame on the screen, placed so that the instances lie next to each other
//! in rows of `--columns`, left to right and top to bottom. With `--peripherals` each also gets a
//! copy of that `peripherals.json`.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

const USAGE: &str = "\
generate_fleet - creates a fleet of nodem-client instances in the conf dir

USAGE: generate_fleet -w <WIDTH> -h <HEIGHT> -n <NAME> -c <COUNT> [OPTIONS]

  -w, --width <N>       width of the nodem surface of each device in pixels
  -h, --height <N>      height of the nodem surface of each device in pixels
  -n, --name <NAME>     the instances are called <NAME>-0, <NAME>-1, ... <NAME>-<COUNT-1>
  -c, --count <N>       how many instances
  -s, --screen <N>      screen the frames are placed on [default: 0]
      --scale <N>       window pixels per nodem pixel [default: 2]
      --columns <N>     frames next to each other before a new row starts [default: as many as
                        fit the width of the screen]
  -p, --peripherals <FILE>
                        a peripherals.json that is copied into every instance
      --conf <DIR>      conf dir [default: $NODEM_CLIENT_CONF, else conf/ of the source tree]
      --help            this text

Nothing that exists is changed: if a directory of the fleet is there already, nothing is made.
";

struct Args {
    width: u32,
    height: u32,
    name: String,
    count: u32,
    screen: u32,
    scale: u32,
    columns: Option<u32>,
    peripherals: Option<PathBuf>,
    conf: PathBuf,
}

fn parse_args() -> Result<Option<Args>, String> {
    let (mut width, mut height, mut name, mut count) = (None, None, None, None);
    let (mut screen, mut scale, mut columns, mut peripherals) = (0, 2, None, None);
    let mut conf = match std::env::var_os("NODEM_CLIENT_CONF") {
        Some(dir) => PathBuf::from(dir),
        None => Path::new(env!("CARGO_MANIFEST_DIR")).join("conf"),
    };
    let mut iter = std::env::args().skip(1);
    while let Some(arg) = iter.next() {
        let mut value = |what: &str| iter.next().ok_or(format!("{what} needs a value"));
        let number = |what: &str, text: String, min: u32, max: u32| -> Result<u32, String> {
            text.parse().ok().filter(|n| (min..=max).contains(n)).ok_or(format!("{what} needs a number {min}-{max}"))
        };
        match arg.as_str() {
            "--help" => return Ok(None),
            "-w" | "--width" => width = Some(number("--width", value("--width")?, 1, 8192)?),
            "-h" | "--height" => height = Some(number("--height", value("--height")?, 1, 8192)?),
            "-n" | "--name" => name = Some(value("--name")?),
            "-c" | "--count" => count = Some(number("--count", value("--count")?, 1, 10_000)?),
            "-s" | "--screen" => screen = number("--screen", value("--screen")?, 0, 255)?,
            "--scale" => scale = number("--scale", value("--scale")?, 1, 16)?,
            "--columns" => columns = Some(number("--columns", value("--columns")?, 1, 10_000)?),
            "-p" | "--peripherals" => peripherals = Some(PathBuf::from(value("--peripherals")?)),
            "--conf" => conf = value("--conf")?.into(),
            _ => return Err(format!("unknown argument {arg}")),
        }
    }
    let name = name.ok_or("--name is required")?;
    let valid = |s: &str| !s.is_empty() && s.len() <= 48 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !valid(&name) {
        return Err(format!("--name {name:?}: letters, digits, - and _ only (it is a directory name)"));
    }
    Ok(Some(Args {
        width: width.ok_or("--width is required")?,
        height: height.ok_or("--height is required")?,
        name,
        count: count.ok_or("--count is required")?,
        screen,
        scale,
        columns,
        peripherals,
        conf,
    }))
}

/// The size of the screen in pixels, to see how many frames fit in a row.
#[cfg(feature = "sdl2")]
fn screen_size(screen: u32) -> Result<(u32, u32), String> {
    let video = sdl2::init()?.video()?;
    let count = video.num_video_displays()?;
    if screen as i32 >= count {
        return Err(format!("no screen {screen}: there are {count}"));
    }
    let bounds = video.display_bounds(screen as i32)?;
    Ok((bounds.width(), bounds.height()))
}

#[cfg(not(feature = "sdl2"))]
fn screen_size(_screen: u32) -> Result<(u32, u32), String> {
    Err("this build cannot ask for the screen size".into())
}

/// Something unique to tell the cloud an instance by (the firmware sends its MAC address).
fn new_serial(index: u32) -> String {
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    hasher.write_u32(std::process::id());
    hasher.write_u32(index);
    format!("DESKTOP-{:016X}", hasher.finish())
}

fn run(args: Args) -> Result<(), String> {
    if !args.conf.is_dir() {
        return Err(format!("{}: conf dir does not exist", args.conf.display()));
    }
    // read once, before anything is made: a bad file leaves nothing behind
    let peripherals = args.peripherals.as_ref().map(|path| std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))).transpose()?;
    let (frame_w, frame_h) = (args.width * args.scale, args.height * args.scale);
    let screen = screen_size(args.screen);
    let columns = match (args.columns, &screen) {
        (Some(columns), _) => columns,
        (None, Ok((screen_w, _))) => (screen_w / frame_w).max(1),
        (None, Err(e)) => return Err(format!("cannot work out the columns: {e}; give --columns")),
    };
    if let Ok((screen_w, screen_h)) = screen {
        let rows = args.count.div_ceil(columns);
        if columns * frame_w > screen_w || rows * frame_h > screen_h {
            eprintln!("generate_fleet: warning: {columns} x {rows} frames of {frame_w}x{frame_h} do not fit the screen ({screen_w}x{screen_h})");
        }
    }

    let dirs: Vec<(u32, PathBuf)> = (0..args.count).map(|i| (i, args.conf.join(format!("{}-{i}", args.name)))).collect();
    if let Some((_, dir)) = dirs.iter().find(|(_, dir)| dir.exists()) {
        return Err(format!("{} exists already; nothing was made", dir.display()));
    }
    for (index, dir) in &dirs {
        let (x, y) = ((index % columns * frame_w) as i64, (index / columns * frame_h) as i64);
        let config = format!(
            "device_name={name}-{index}\nnodem={w}:{h}:24,output:0:0:{scale}:{scale}\noutput=frame:{screen}:{frame_w}:{frame_h}:{x}:{y}\nserial={serial}\n",
            name = args.name,
            w = args.width,
            h = args.height,
            scale = args.scale,
            screen = args.screen,
            serial = new_serial(*index),
        );
        std::fs::create_dir(dir)
            .and_then(|_| std::fs::write(dir.join("config"), config))
            .and_then(|_| peripherals.as_ref().map_or(Ok(()), |text| std::fs::write(dir.join("peripherals.json"), text)))
            .map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    println!("generate_fleet: {} instances {}-0 .. {}-{} in {} ({columns} per row, {frame_w}x{frame_h} each{})", args.count, args.name, args.name, args.count - 1, args.conf.display(), if peripherals.is_some() { ", with peripherals.json" } else { "" });
    Ok(())
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(Some(args)) => args,
        Ok(None) => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("generate_fleet: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("generate_fleet: {e}");
            ExitCode::FAILURE
        }
    }
}
