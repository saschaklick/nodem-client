//! nodem desktop client: behaves like the nodem-esp32 / nodem-nrf9151 firmware, with an SDL2
//! window as its display and TCP / stdin as its command interface.

mod cloud;
mod config;
mod control;
mod device;
mod display;
mod menu;
#[cfg(feature = "sdl2")]
mod overlay;
mod store;
#[cfg(feature = "vm")]
mod time;
mod pidfile;
mod attach;
mod lineedit;
mod transport;

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use control::ClientControl;
use device::{Device, Start};
use display::Display;
use store::Store;

const USAGE: &str = "\
nodem-client - desktop client for the nodem UI framework

USAGE: nodem-client [OPTIONS]

An instance is a directory <conf>/<id> (configuration, received package); <id> is what the
cloud registered the client as. Which one runs:
  - --id <ID>: that one
  - --register: a new one, registered with the cloud first
  - neither: the only one there is; none registers a new one, several ask for --id

OPTIONS:
      --conf <DIR>      conf dir, holding the defaults (config, int.pkg, *.pem root certificates)
                        and the instances [default: $NODEM_CLIENT_CONF, else conf/ of the source tree]
      --id <ID>         run the instance <ID>
      --register        register a new instance, even if there are some
      --code <CODE>     registration code [default: reg_code of the conf dir's config]
      --name <NAME>     name to register as [default: device_name of the conf dir's config]
      --host <HOST>     cloud host[:port] [default: cloud_host of the conf dir's config]
      --page <N>        show page N after the intro [default: page 0, else program 0]
      --program <N>     run program N after the intro instead
      --port <PORT>     port of the TCP control interface on 127.0.0.1, instead of the \"port\" of the
                        configuration: a number (tried again every 10 s until it is free), or
                        random (a random one from 1024 up, 10 tries) [default: no port is opened]
  -s, --scale <N>       window pixels per nodem pixel [default: 5]
      --menu <DRIVER>   where the context menu (right click) is drawn, instead of the \"menu\" of the
                        instance's configuration: sdl2popup[:<scale>] (borderless windows of their own, 2 window
                        pixels per menu pixel unless given; the default), sdl2[:<scale>] (on the output window, <scale> window pixels per menu
                        pixel, 1 without) or surface (into the nodem surface)
      --list-screens    list the screens and exit
      --screen <N>      show the surface in full screen on screen N (see --list-screens), instead
                        of the \"output\" of the instance's configuration
  -a, --attach [TARGET] connect to a client that is running and send it the commands typed here
                        (until it ends): TARGET is an instance of the conf dir, a pid, or the path
                        of a device config (or its directory); none: the only instance there is
  -i, --interactive     stay attached to the console and read commands from stdin [default: detach
                        from the console and run in the background]
      --log <LEVEL>     off, error, warn, info, debug or trace [default: info]
  -h, --help            show this help

Commands (one per line, answered with \"#<code>\" - 0 is ok): the commands of nodem-rs itself
(page=, xml=, vm.*, info, pkg, ...) and #reset, #reg, #host, #ping, #status, #nvs, #stat, #output,
#hub75, #nodem and #cfg as on the nodem-nrf9151. The cloud sends them over its websocket too.
";

struct Args {
    conf: PathBuf,
    id: Option<String>,
    register: bool,
    code: Option<String>,
    name: Option<String>,
    host: Option<String>,
    start: Start,
    port: Option<transport::Port>,
    scale: u32,
    screen: Option<u32>,
    menu: Option<config::MenuDriver>,
    list_screens: bool,
    /// --attach: with the target, or without (the only instance there is).
    attach: Option<Option<String>>,
    /// Stay attached to the console and read commands from it.
    interactive: bool,
    /// This is the process that was detached (started by one that was not interactive).
    detached: bool,
    log: log::LevelFilter,
}

fn parse_args() -> Result<Option<Args>, String> {
    let mut args = Args {
        conf: store::default_conf_dir(),
        id: None,
        register: false,
        code: None,
        name: None,
        host: None,
        start: Start::Default,
        port: None,
        scale: 5,
        screen: None,
        menu: None,
        list_screens: false,
        attach: None,
        interactive: false,
        detached: false,
        log: log::LevelFilter::Info,
    };
    let mut iter = std::env::args().skip(1).peekable();
    while let Some(arg) = iter.next() {
        let mut value = |name: &str| iter.next().ok_or(format!("{name} needs a value"));
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--conf" => args.conf = value("--conf")?.into(),
            "--id" => args.id = Some(value("--id")?),
            "--register" => args.register = true,
            "--code" => args.code = Some(value("--code")?),
            "--name" => args.name = Some(value("--name")?),
            "--host" => args.host = Some(value("--host")?),
            "--page" | "--program" => {
                if args.start != Start::Default {
                    return Err("--page and --program exclude each other".into());
                }
                let n = value(&arg)?.parse().map_err(|_| format!("{arg} needs a number 0-255"))?;
                args.start = if arg == "--page" { Start::Page(n) } else { Start::Program(n) };
            }
            "--port" => args.port = Some(transport::Port::parse(&value("--port")?).ok_or("--port is a number 1-65535, or random")?),
            "-s" | "--scale" => {
                args.scale = value("--scale")?.parse().ok().filter(|s| (1..=64).contains(s)).ok_or("--scale must be 1-64")?
            }
            "--list-screens" => args.list_screens = true,
            "--screen" => args.screen = Some(value("--screen")?.parse().map_err(|_| "--screen needs a screen number")?),
            "--menu" => args.menu = Some(config::MenuDriver::parse(&value("--menu")?).ok_or("--menu is sdl2popup[:<scale>], sdl2[:<scale>] (1-16) or surface")?),
            "-a" | "--attach" => args.attach = Some(iter.next_if(|next| !next.starts_with('-'))),
            "-i" | "--interactive" => args.interactive = true,
            "--detached" => args.detached = true,
            "--log" => args.log = value("--log")?.parse().map_err(|_| "unknown log level".to_string())?,
            _ => return Err(format!("unknown option {arg}")),
        }
    }
    if args.register && args.id.is_some() {
        return Err("--register and --id exclude each other".into());
    }
    Ok(Some(args))
}

struct Logger;

impl log::Log for Logger {
    fn enabled(&self, _metadata: &log::Metadata) -> bool {
        true
    }

    fn log(&self, record: &log::Record) {
        let _ = writeln!(std::io::stderr(), "[nodem] {} {}", record.level(), record.args());
    }

    fn flush(&self) {}
}

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(Some(args)) => args,
        Ok(None) => {
            print!("{USAGE}");
            return ExitCode::SUCCESS;
        }
        Err(e) => {
            eprintln!("nodem-client: {e}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };

    if args.list_screens {
        return match display::list_screens() {
            Ok(screens) => {
                screens.iter().for_each(|s| println!("{s}"));
                ExitCode::SUCCESS
            }
            Err(e) => {
                eprintln!("nodem-client: {e}");
                ExitCode::FAILURE
            }
        };
    }

    if let Some(target) = &args.attach {
        return match attach::run(&args.conf, target.as_deref()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("nodem-client: {e}");
                ExitCode::FAILURE
            }
        };
    }

    if !args.interactive && !args.detached {
        return detach();
    }

    let _ = log::set_logger(&Logger);
    log::set_max_level(args.log);

    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("nodem-client: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Starts this program again without the console (no stdin/stdout/stderr, a session of its own,
/// so closing the terminal does not end it) and returns: the way a program goes to the
/// background. The new process takes the same arguments plus `--detached`.
fn detach() -> ExitCode {
    use std::process::{Command, Stdio};
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            eprintln!("nodem-client: cannot detach: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut command = Command::new(exe);
    command.args(std::env::args_os().skip(1)).arg("--detached").stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        unsafe extern "C" {
            fn setsid() -> i32;
        }
        // SAFETY: setsid only changes the session of the new process, before it runs the program.
        unsafe {
            command.pre_exec(|| {
                setsid();
                Ok(())
            });
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP
        command.creation_flags(0x0000_0008 | 0x0000_0200);
    }
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(e) => {
            eprintln!("nodem-client: cannot detach: {e}");
            return ExitCode::FAILURE;
        }
    };
    // an instance that cannot start (already running, no such instance, ...) ends at once, and
    // the console it could have said so on is gone: say so here
    let until = Instant::now() + Duration::from_millis(1500);
    while Instant::now() < until {
        match child.try_wait() {
            Ok(Some(status)) => {
                eprintln!("nodem-client: it ended at once ({status}); run it with -i to see why");
                return ExitCode::FAILURE;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => break,
        }
    }
    println!("nodem-client: running in the background, pid {} (-i keeps it on the console)", child.id());
    ExitCode::SUCCESS
}

/// Something unique to tell the cloud this instance by (the firmware sends its MAC address).
fn new_serial() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    hasher.write_u32(std::process::id());
    format!("DESKTOP-{:016X}", hasher.finish())
}

/// Registers a new instance with the cloud and returns its id: the directory is created, and
/// the credentials the cloud issued kept in it.
fn register(args: &Args, tls: &std::sync::Arc<rustls::ClientConfig>) -> Result<String, String> {
    let defaults = store::read_defaults(&args.conf).map_err(|e| format!("{}: {e}", args.conf.display()))?;
    let pick = |option: &Option<String>, key: &str| option.clone().or_else(|| defaults.get(key).cloned()).filter(|v| !v.is_empty());
    let host = pick(&args.host, "cloud_host").ok_or("no cloud host: give --host or set cloud_host in the conf dir")?;
    let code = pick(&args.code, "reg_code").ok_or("no registration code: give --code or set reg_code in the conf dir")?;
    let name = pick(&args.name, "device_name").unwrap_or_else(|| "nodem-client".into());
    let serial = new_serial();

    log::info!("registering at {host} as {name:?}");
    let credentials = cloud::register(&host, tls, &code, &serial, &name)?;
    if !store::valid_id(&credentials.id) {
        return Err(format!("the cloud issued an unusable id: {:?}", credentials.id));
    }

    let mut store = Store::open(&args.conf, &credentials.id).map_err(|e| e.to_string())?;
    for (key, value) in [
        ("device_id", &credentials.id),
        ("device_secret", &credentials.secret),
        ("device_name", &credentials.name),
        ("serial", &serial),
        ("cloud_host", &host),
    ] {
        store.set_str(key, value).map_err(|e| format!("{}: {e}", store.dir().display()))?;
    }
    log::info!("registered as {} ({})", credentials.name, credentials.id);
    Ok(credentials.id)
}

/// Which instance to run, registering a new one where needed.
fn choose_instance(args: &Args, tls: &Result<std::sync::Arc<rustls::ClientConfig>, String>) -> Result<String, String> {
    let ids = store::instances(&args.conf);
    if let Some(id) = &args.id {
        return if ids.contains(id) { Ok(id.clone()) } else { Err(format!("no instance {id:?} in {} (there are: {})", args.conf.display(), ids.join(", "))) };
    }
    if args.register || ids.is_empty() {
        return register(args, tls.as_ref().map_err(|e| e.clone())?);
    }
    match ids.as_slice() {
        [id] => Ok(id.clone()),
        _ => Err(format!("{} instances in {}, give one with --id (or --register for a new one):\n  {}", ids.len(), args.conf.display(), ids.join("\n  "))),
    }
}

fn run(args: Args) -> Result<(), String> {
    if !args.conf.is_dir() {
        return Err(format!("{}: conf dir does not exist", args.conf.display()));
    }
    let tls = cloud::tls_config(&args.conf);
    let id = choose_instance(&args, &tls)?;
    let store = Store::open(&args.conf, &id).map_err(|e| format!("{}/{id}: {e}", args.conf.display()))?;
    log::info!("instance {id} in {}", store.dir().display());
    // while this runs, the instance's directory says so (and is cleaned up on the way out)
    let pidfile = pidfile::PidFile::acquire(store.dir())?;
    // Ctrl+C and termination end the loop below, so that the pid file is removed
    let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    if let Err(e) = ctrlc::set_handler({
        let stop = stop.clone();
        move || stop.store(true, std::sync::atomic::Ordering::Relaxed)
    }) {
        log::warn!("Ctrl+C is not handled: {e}");
    }
    let mut control = ClientControl::new(store);
    control.ensure_defaults();

    let mut cloud = None;
    match (&tls, control.store.get_str("cloud_host"), control.store.get_str("device_id"), control.store.get_str("device_secret")) {
        (Ok(tls), Some(host), Some(id), Some(secret)) if !host.is_empty() => {
            let credentials = cloud::Credentials { id: id.to_string(), secret: secret.to_string(), name: String::new() };
            let ping = control.store.get_i32("ping").unwrap_or(60).max(1) as u64;
            let started = cloud::Cloud::start(host.to_string(), &credentials, tls.clone(), ping);
            control.cloud = Some(started.status.clone());
            cloud = Some(started);
        }
        (Err(e), ..) => log::error!("no cloud connection: {e}"),
        _ => log::warn!("no cloud connection: instance is not registered"),
    }

    let port = match args.port {
        Some(port) => Some(port),
        None => control.store.get_str("port").filter(|p| !p.trim().is_empty()).and_then(|p| {
            let port = transport::Port::parse(p);
            if port.is_none() {
                log::error!("port={p}: not a number 1-65535 or random; not listening");
            }
            port
        }),
    };
    if port.is_none() {
        log::info!("no port: the control interface is not opened (see --port)");
    }
    let mut tcp = transport::Listener::new(port);
    // what --attach connects to
    let mut local = match transport::Server::local(control.store.dir()) {
        Ok(server) => Some(server),
        Err(e) => {
            log::error!("no local control socket (--attach does not work): {e}");
            None
        }
    };
    let mut console = args.interactive.then(transport::Console::start);

    let mut output = match args.screen {
        Some(screen) => config::OutputConfig::fullscreen(config::Screen::Index(screen)),
        None => control.output_config(),
    };

    let mut device = Device::boot(&mut control, args.start);
    let mut nodem = control.nodem_config();
    let size = (nodem.width, nodem.height);
    // the window is titled with the name of the instance (its directory)
    let title = control.store.dir().file_name().map_or_else(|| "nodem".to_string(), |n| n.to_string_lossy().into_owned());
    let mut display = match Display::new(&title, args.scale, &output, size) {
        Ok(display) => display,
        // a stored output that is gone (another screen) must not keep the client from starting
        Err(e) if args.screen.is_none() => {
            log::error!("output {}: {e}, using {}", output.format(), config::OUTPUT_DEFAULT);
            output = config::OutputConfig::parse(config::OUTPUT_DEFAULT).expect("valid default");
            Display::new(&title, args.scale, &output, size)?
        }
        Err(e) => return Err(e),
    };

    display.set_info(device.info(&mut control));
    display.set_menu_driver(args.menu.unwrap_or_else(|| control.menu_config()));
    display.set_background_color(control.background_color());
    display.set_colors(control.colors_config());
    display.set_overlay(control.overlay_config());

    let mut restart = false;
    let mut quit = false;
    let mut next_frame = Instant::now();
    let mut frames = 0u32;
    let mut next_ui = Instant::now();
    loop {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            log::info!("stopping");
            return Ok(());
        }
        if let Some(addr) = tcp.poll(&mut device, &mut control) {
            log::info!("listening on tcp {addr}");
            pidfile.set_listen(&addr.to_string());
        }
        if let Some(local) = &mut local {
            local.poll(&mut device, &mut control);
        }
        if let Some(console) = &mut console {
            console.poll(&mut device, &mut control);
        }
        if let Some(cloud) = &mut cloud {
            cloud.poll(&mut device, &mut control);
            if let Ok(mut status) = cloud.status.lock() {
                status.ping_secs = control.store.get_i32("ping").unwrap_or(60).max(1) as u64;
            }
        }

        // only once the reply has been sent
        quit |= control.take_quit();
        if quit && !tcp.pending() && !local.as_ref().is_some_and(|l| l.pending()) {
            log::info!("quit");
            return Ok(());
        }
        restart |= control.take_restart();
        if restart && !tcp.pending() && !local.as_ref().is_some_and(|l| l.pending()) {
            restart = false;
            log::info!("reset");
            control.ensure_defaults();
            device = Device::boot(&mut control, args.start);
            nodem = control.nodem_config();
            display.set_info(device.info(&mut control));
            next_frame = Instant::now();
        }
        if control.take_pkg_ready() {
            device.load_pkg(&mut control);
            display.set_info(device.info(&mut control));
            next_frame = Instant::now();
        }
        if control.take_display_changed() {
            let config = control.nodem_config();
            if config.width != nodem.width || config.height != nodem.height {
                device.resize(&config);
                next_frame = Instant::now();
            }
            nodem = config;
            display.set_background_color(control.background_color());
            display.set_colors(control.colors_config());
            display.set_overlay(control.overlay_config());
            // --menu holds for the whole run
            if args.menu.is_none() {
                display.set_menu_driver(control.menu_config());
            }
            // --screen holds for the whole run
            if args.screen.is_none() {
                output = control.output_config();
                if let Err(e) = display.apply(&output) {
                    log::error!("output {}: {e}", output.format());
                }
            }
        }

        if !display.poll_events() {
            return Ok(());
        }
        display.set_status(control.status_shown());
        // something picked from the context menu is a command like any other
        match display.take_picked() {
            Some(menu::Action::Quit) => return Ok(()),
            Some(menu::Action::Command(command)) => {
                let mut reply = String::new();
                device.process_command(format!("{command}\n").as_bytes(), &mut reply, &mut control);
                log::info!("menu: {command} -> {}", reply.trim());
            }
            None => {}
        }
        // a frame that was dragged somewhere keeps its place
        if let Some(moved) = display.take_moved() {
            if args.screen.is_none() {
                control.store_output(&moved);
            }
        }

        let now = Instant::now();
        // what a command changed is shown at once, not after the wait of a program
        if device.take_activity() {
            next_frame = now;
        }
        let frame_due = now >= next_frame;
        if frame_due {
            device.run(&mut control);
            next_frame = now + Duration::from_millis(device.period_ms() as u64);
            display.count_frame();
            frames = frames.wrapping_add(1);
        }
        // the window follows the frames; it is drawn without one only for what is not up to nodem
        // (uncovered, a menu): not more often than 60 times a second
        if frame_due || (display.wants_present() && now >= next_ui) {
            let (frame, width, height) = device.frame();
            display.present(frame, width, height, nodem.output, frames / 3);
            next_ui = now + Duration::from_millis(16);
        } else {
            std::thread::sleep(next_frame.saturating_duration_since(now).min(Duration::from_millis(2)));
        }
    }
}
