//! nodem desktop client: behaves like the nodem-esp32 / nodem-nrf9151 firmware, with an SDL2
//! window as its display and TCP / stdin as its command interface.

mod cloud;
mod config;
mod control;
mod device;
mod display;
mod fbdev;
mod hw;
#[cfg_attr(not(feature = "iled"), allow(dead_code))] // the output is only driven with the iled (or rpi) feature
mod iled;
#[cfg(target_os = "linux")]
#[allow(dead_code)] // only the iled output (and its tests) uses it
mod spidev;
#[cfg(target_os = "linux")]
#[allow(dead_code)] // the periph interrupt of the rpi feature uses the rest of it
mod i2cdev;
#[cfg_attr(not(feature = "oled"), allow(dead_code))] // the output is only driven with the oled (or rpi) feature
mod oled;
mod menu;
#[cfg(feature = "sdl2")]
mod overlay;
mod store;
mod wifi;
mod eth;
#[cfg(feature = "vm")]
mod time;
#[cfg(feature = "vm")]
mod debug;
#[cfg(all(feature = "vm", feature = "sdl2"))]
mod debug_view;
mod pidfile;
mod attach;
mod lineedit;
#[cfg(feature = "peripherals")]
#[cfg_attr(not(feature = "sdl2"), allow(dead_code))] // the window is what shows the rest
mod int_periph;
#[cfg(all(feature = "rpi", target_os = "linux"))]
mod rpi;
#[cfg(all(feature = "peripherals", feature = "sdl2"))]
mod peripherals_view;
#[cfg(feature = "peripherals")]
mod link;
#[cfg(feature = "peripherals")]
mod uart;
#[cfg(feature = "peripherals")]
mod i2c;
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

USAGE: nodem-client [OPTIONS] [ID...]

An instance is a directory <conf>/<id> (configuration, received package); <id> is what the
cloud registered the client as. Which one runs:
  - <ID>, the last argument, after the options: that one
  - several IDs: all of them, each in the background (-i cannot stay attached to more than one)
  - --register: a new one, registered with the cloud first
  - none of these: the only one there is; none registers a new one, several ask for an ID

OPTIONS:
      --conf <DIR>      conf dir, holding the defaults (config, int.pkg, *.pem root certificates)
                        and the instances [default: $NODEM_CLIENT_CONF, else conf/ of the source tree]
      --register        register a new instance, even if there are some
      --code <CODE>     registration code [default: reg_code of the conf dir's config]
      --name <NAME>     name to register as [default: name of the conf dir's config, else a random Nodem-xxxxxx]
      --host <HOST>     cloud host[:port] [default: cloud_host of the conf dir's config]
      --page <N>        show page N after the intro [default: page 0, else program 0]
      --program <N>     run program N after the intro instead
      --port <PORT>     port of the TCP control interface, instead of the \"port\" of the
                        configuration: a number (tried again every 10 s until it is free), or
                        random (a random one from 1024 up, 10 tries) [default: no port is opened]
      --bind <ADDRESS>  IP address the port listens on, instead of the \"bind\" of the configuration:
                        0.0.0.0 for all interfaces (the interface has no login!) [default: 127.0.0.1]
      --render <MODE>   how windows are drawn, instead of the \"render\" of the configuration: gpu (on a
                        renderer: the GPU scales when there is one, SDL's software renderer when not)
                        or cpu (on the surface of the window) [default: gpu]
      --no-socket       do not open the local control socket (--attach needs it), instead of
                        \"socket=0\" in the configuration [default: it is open]
  -s, --scale <N>       window pixels per nodem pixel [default: 5]
      --menu <DRIVER>   where the context menu (right click) is drawn, instead of the \"menu\" of the
                        instance's configuration: sdl2popup[:<scale>] (borderless windows of their own, 2 window
                        pixels per menu pixel unless given; the default), sdl2[:<scale>] (on the output window, <scale> window pixels per menu
                        pixel, 1 without) or surface (into the nodem surface)
  -p, --peripherals     open the window of the simulated peripherals (peripherals.json) at start
      --list-screens    list the screens and exit
      --screen <N>      show the surface in full screen on screen N (see --list-screens), instead
                        of the \"output\" of the instance's configuration
  -a, --attach [TARGET] connect to a client that is running and send it the commands typed here
                        (until it ends): TARGET is an instance of the conf dir, a pid, or the path
                        of a device config (or its directory); none: the only instance there is
  -c, --command <CMD>   send the command to every client that is running (or to the IDs given), print
                        the answers and end, without attaching; can be given more than once
  -i, --interactive     stay attached to the console and read commands from stdin [default: detach
                        from the console and run in the background]
      --log <LEVEL>     off, error, warn, info, debug or trace [default: info]
  -h, --help            show this help

Commands (one per line, answered with \"#<code>\" - 0 is ok): the commands of nodem-rs itself
(page=, xml=, vm.*, info, pkg, ...) and #reset, #reg, #host, #wifi, #ping, #status, #nvs, #stat, #sdl2,
#nodem and #cfg as on the nodem-nrf9151, and #fb, #oled and #iled in a build that has those outputs (the rpi feature). The cloud sends
them over its websocket too.
";

struct Args {
    conf: PathBuf,
    /// The instances to run, the arguments after the options.
    ids: Vec<String>,
    /// The arguments before the ids, to start the instances with one by one.
    options: Vec<String>,
    register: bool,
    code: Option<String>,
    name: Option<String>,
    host: Option<String>,
    start: Start,
    port: Option<transport::Port>,
    bind: Option<std::net::IpAddr>,
    no_socket: bool,
    render: Option<config::Render>,
    scale: u32,
    screen: Option<u32>,
    menu: Option<config::MenuDriver>,
    list_screens: bool,
    /// --attach: with the target, or without (the only instance there is).
    attach: Option<Option<String>>,
    /// --command: sent to the running instances, without attaching.
    commands: Vec<String>,
    /// Open the window of the simulated peripherals at start.
    peripherals: bool,
    /// Stay attached to the console and read commands from it.
    interactive: bool,
    /// This is the process that was detached (started by one that was not interactive).
    detached: bool,
    log: log::LevelFilter,
}

fn parse_args() -> Result<Option<Args>, String> {
    let mut args = Args {
        conf: store::default_conf_dir(),
        ids: Vec::new(),
        options: Vec::new(),
        register: false,
        code: None,
        name: None,
        host: None,
        start: Start::Default,
        port: None,
        bind: None,
        no_socket: false,
        render: None,
        scale: 5,
        screen: None,
        menu: None,
        list_screens: false,
        attach: None,
        commands: Vec::new(),
        peripherals: false,
        interactive: false,
        detached: false,
        log: log::LevelFilter::Info,
    };
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let mut iter = raw.iter().cloned().peekable();
    while let Some(arg) = iter.next() {
        if !arg.starts_with('-') || arg == "-" {
            // the ids close the arguments
            let rest: Vec<String> = std::iter::once(arg).chain(iter).collect();
            if let Some(option) = rest.iter().find(|a| a.starts_with('-') && *a != "-") {
                return Err(format!("{option}: the options come before the id"));
            }
            args.ids = rest;
            break;
        }
        let mut value = |name: &str| iter.next().ok_or(format!("{name} needs a value"));
        match arg.as_str() {
            "-h" | "--help" => return Ok(None),
            "--conf" => args.conf = value("--conf")?.into(),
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
            "--bind" => args.bind = Some(transport::parse_bind(&value("--bind")?).ok_or("--bind is an IP address, such as 127.0.0.1 or 0.0.0.0")?),
            "--port" => args.port = Some(transport::Port::parse(&value("--port")?).ok_or("--port is a number 1-65535, or random")?),
            "-s" | "--scale" => {
                args.scale = value("--scale")?.parse().ok().filter(|s| (1..=64).contains(s)).ok_or("--scale must be 1-64")?
            }
            "-p" | "--peripherals" => args.peripherals = true,
            "--list-screens" => args.list_screens = true,
            "--screen" => args.screen = Some(value("--screen")?.parse().map_err(|_| "--screen needs a screen number")?),
            "--menu" => args.menu = Some(config::MenuDriver::parse(&value("--menu")?).ok_or("--menu is sdl2popup[:<scale>], sdl2[:<scale>] (1-16) or surface")?),
            "-a" | "--attach" => args.attach = Some(iter.next_if(|next| !next.starts_with('-'))),
            "-c" | "--command" => args.commands.push(value("--command")?),
            "-i" | "--interactive" => args.interactive = true,
            "--render" => args.render = Some(config::Render::parse(&value("--render")?).ok_or("--render is gpu or cpu")?),
            "--no-socket" => args.no_socket = true,
            "--detached" => args.detached = true,
            "--log" => args.log = value("--log")?.parse().map_err(|_| "unknown log level".to_string())?,
            _ => return Err(format!("unknown option {arg}")),
        }
    }
    args.options = raw[..raw.len() - args.ids.len()].to_vec();
    if args.register && !args.ids.is_empty() {
        return Err("--register and an id exclude each other".into());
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
    let mut args = match parse_args() {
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

    // names with wildcards stand for all the instances they match
    if args.attach.is_none() {
        let mut ids: Vec<String> = Vec::new();
        for name in std::mem::take(&mut args.ids) {
            match store::expand(&args.conf, &name) {
                Ok(found) => found.into_iter().filter(|id| !ids.contains(id)).collect::<Vec<_>>().into_iter().for_each(|id| ids.push(id)),
                Err(e) => {
                    eprintln!("nodem-client: {e}");
                    return ExitCode::FAILURE;
                }
            }
        }
        args.ids = ids;
    }

    if !args.commands.is_empty() {
        return match attach::command(&args.conf, &args.ids, &args.commands) {
            Ok(true) => ExitCode::SUCCESS,
            Ok(false) => ExitCode::FAILURE,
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

    // in the background there is no console to say why nothing started: say it here
    if !args.interactive && !args.detached {
        if let Err(e) = preflight(&args) {
            eprintln!("nodem-client: {e}");
            return ExitCode::FAILURE;
        }
    }

    if args.ids.len() > 1 {
        if args.interactive {
            eprintln!("nodem-client: warning: -i ignored, nothing is attached because there is more than one id");
        }
        let options: Vec<String> = args.options.iter().filter(|o| !matches!(o.as_str(), "-i" | "--interactive")).cloned().collect();
        return detach(&options, &args.ids);
    }
    if !args.interactive && !args.detached {
        return detach(&args.options, &args.ids);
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

/// What is known before an instance is started in the background: that there is one to start.
fn preflight(args: &Args) -> Result<(), String> {
    let ids = store::instances(&args.conf);
    for id in &args.ids {
        if !ids.contains(id) && !(store::valid_id(id) && args.conf.join(id).is_dir()) {
            let there = if ids.is_empty() { "there are none".to_string() } else { format!("there are: {}", ids.join(", ")) };
            return Err(format!("no instance {id:?} in {} ({there}); nothing was started", args.conf.display()));
        }
    }
    if args.ids.is_empty() && !args.register {
        match ids.len() {
            0 => eprintln!("nodem-client: warning: no instance in {}, registering a new one", args.conf.display()),
            1 => {}
            _ => return Err(format!("{} instances in {}, nothing was started; give one or more as the last argument (or --register for a new one):\n  {}", ids.len(), args.conf.display(), ids.join("\n  "))),
        }
    }
    Ok(())
}

/// Starts this program again without the console (no stdin/stdout/stderr, a session of its own,
/// so closing the terminal does not end it) and returns: the way a program goes to the
/// background. The new process takes the same arguments plus `--detached`.
fn detach(options: &[String], ids: &[String]) -> ExitCode {
    use std::process::{Command, Stdio};
    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            eprintln!("nodem-client: cannot detach: {e}");
            return ExitCode::FAILURE;
        }
    };
    // no id: one instance, the one the client picks
    let ids: Vec<Option<&String>> = if ids.is_empty() { vec![None] } else { ids.iter().map(Some).collect() };
    // all are started first: waiting for one to be up before the next is started would delay it
    let mut children = Vec::new();
    let mut ok = true;
    for id in ids {
        let mut command = Command::new(&exe);
        command.args(options).arg("--detached").args(id).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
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
        match command.spawn() {
            Ok(child) => children.push((id.cloned(), child)),
            Err(e) => {
                eprintln!("nodem-client: cannot detach: {e}");
                ok = false;
            }
        }
    }
    // an instance that cannot start (already running, no such instance, ...) ends at once, and
    // the console it could have said so on is gone: say so here
    let until = Instant::now() + Duration::from_millis(1500);
    let mut waiting = children;
    while !waiting.is_empty() && Instant::now() < until {
        let mut still = Vec::new();
        for (id, mut child) in waiting {
            match child.try_wait() {
                Ok(Some(status)) => {
                    eprintln!("nodem-client: {}it ended at once ({status}); run it with -i to see why", id.map_or(String::new(), |id| format!("{id}: ")));
                    ok = false;
                }
                Ok(None) => still.push((id, child)),
                Err(_) => {}
            }
        }
        waiting = still;
        if !waiting.is_empty() {
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    for (id, child) in waiting {
        println!("nodem-client: {}running in the background, pid {} (-i keeps it on the console)", id.map_or(String::new(), |id| format!("{id}: ")), child.id());
    }
    if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

/// Something unique to tell the cloud this instance by (the firmware sends its MAC address).
fn new_serial() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    hasher.write_u32(std::process::id());
    format!("DESKTOP-{:016X}", hasher.finish())
}

/// A random device id (a version 4 uuid), for an instance that has none.
fn random_device_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut bytes = [0u8; 16];
    for half in bytes.chunks_mut(8) {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
        hasher.write_u32(std::process::id());
        half.copy_from_slice(&hasher.finish().to_le_bytes());
    }
    bytes[6] = bytes[6] & 0x0f | 0x40;
    bytes[8] = bytes[8] & 0x3f | 0x80;
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

/// Registers the instance of `store` with the cloud, as the name of its directory, with the
/// registration code of the conf dir's config (or --code); the credentials are kept in it.
fn register_existing(args: &Args, tls: &Result<std::sync::Arc<rustls::ClientConfig>, String>, store: &mut Store, dir_name: &str) -> Result<(), String> {
    // the name is the config's, else the directory's, and is kept in the config from now on
    if store.get_str("name").is_none_or(str::is_empty) {
        store.set_str("name", dir_name).map_err(|e| e.to_string())?;
    }
    let pick = |option: &Option<String>, key: &str| option.clone().or_else(|| store.get_str(key).map(str::to_string)).filter(|v| !v.is_empty());
    let code = pick(&args.code, "reg_code").ok_or("no registration code (reg_code in the conf dir's config, or --code)")?;
    let host = pick(&args.host, "cloud_host").ok_or("no cloud host (cloud_host in the config, or --host)")?;
    let tls = tls.as_ref().map_err(|e| e.clone())?;
    let serial = store.get_str("serial").filter(|s| !s.is_empty()).map_or_else(new_serial, str::to_string);
    log::info!("instance {dir_name} is not registered yet: registering at {host} as {dir_name:?}");
    let name = store.name();
    let credentials = cloud::register(&host, tls, &code, &serial, &name)?;
    for (key, value) in [("device_id", &credentials.id), ("device_secret", &credentials.secret), ("device_name", &credentials.name), ("serial", &serial), ("cloud_host", &host)] {
        store.set_str(key, value).map_err(|e| e.to_string())?;
    }
    log::info!("registered as {} ({})", credentials.name, credentials.id);
    Ok(())
}

/// An instance without a device secret is registered with the cloud if there is a registration
/// code. One that stays without a device id gets a random one and the name of its directory, and
/// the user is warned. An instance without a name gets the directory's too.
fn prepare_unregistered(args: &Args, tls: &Result<std::sync::Arc<rustls::ClientConfig>, String>, store: &mut Store, dir_name: &str) {
    if store.get_str("device_secret").is_none_or(str::is_empty) {
        let has = |option: &Option<String>, key: &str| option.as_deref().or_else(|| store.get_str(key)).is_some_and(|v| !v.is_empty());
        // without a code and a host there is nothing to register with: #host and #reg can still set them
        if has(&args.code, "reg_code") && has(&args.host, "cloud_host") {
            if let Err(e) = register_existing(args, tls, store, dir_name) {
                log::warn!("instance {dir_name} is not registered and cannot be: {e}");
            }
        }
    }
    let unnamed = store.get_str("device_name").is_none_or(str::is_empty);
    if store.get_str("device_id").is_none_or(str::is_empty) {
        let device_id = random_device_id();
        log::info!("instance {dir_name} is not registered yet: using the random device id {device_id} and the name {:?} (--register registers a new one with the cloud)", store.name());
        let _ = store.set_str("device_id", &device_id);
        let name = store.name();
        let _ = store.set_str("device_name", &name);
    } else if unnamed {
        let name = store.name();
        let _ = store.set_str("device_name", &name);
    }
    if store.get_str("device_secret").is_none_or(str::is_empty) {
        log::info!("instance {dir_name} is not registered: it does not connect to the cloud (#host and #reg set it up)");
    }
}

/// Registers a new instance with the cloud and returns its id: the directory is created, and
/// the credentials the cloud issued kept in it.
fn register(args: &Args, tls: &std::sync::Arc<rustls::ClientConfig>) -> Result<String, String> {
    let defaults = store::read_defaults(&args.conf).map_err(|e| format!("{}: {e}", args.conf.display()))?;
    let pick = |option: &Option<String>, key: &str| option.clone().or_else(|| defaults.get(key).cloned()).filter(|v| !v.is_empty());
    let host = pick(&args.host, "cloud_host").ok_or("no cloud host: give --host or set cloud_host in the conf dir")?;
    let code = pick(&args.code, "reg_code").ok_or("no registration code: give --code or set reg_code in the conf dir")?;
    let name = pick(&args.name, "name").or_else(|| pick(&None, "device_name")).unwrap_or_else(store::random_name);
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
        ("name", &name),
        ("serial", &serial),
        ("cloud_host", &host),
    ] {
        store.set_str(key, value).map_err(|e| format!("{}: {e}", store.dir().display()))?;
    }
    log::info!("registered as {} ({})", credentials.name, credentials.id);
    Ok(credentials.id)
}

/// A new instance that is not registered: a random device id (its directory), and a name of the user's
/// choice (--name, else made up) kept in its config.
fn create_local(args: &Args) -> Result<String, String> {
    let id = random_device_id();
    let mut store = Store::open(&args.conf, &id).map_err(|e| format!("{}/{id}: {e}", args.conf.display()))?;
    let name = args.name.clone().filter(|n| !n.is_empty()).unwrap_or_else(store::random_name);
    for (key, value) in [("device_id", &id), ("name", &name), ("device_name", &name)] {
        store.set_str(key, value).map_err(|e| format!("{}: {e}", store.dir().display()))?;
    }
    log::info!("new instance {id} named {name:?}, not registered");
    Ok(id)
}

/// Which instance to run, registering a new one where needed.
fn choose_instance(args: &Args, tls: &Result<std::sync::Arc<rustls::ClientConfig>, String>) -> Result<String, String> {
    let ids = store::instances(&args.conf);
    if let Some(id) = args.ids.first() {
        // a directory the user made is enough; without credentials it just runs unregistered
        return if ids.contains(id) || (store::valid_id(id) && args.conf.join(id).is_dir()) { Ok(id.clone()) } else { Err(format!("no instance {id:?} in {} (there are: {})", args.conf.display(), ids.join(", "))) };
    }
    if args.register {
        return register(args, tls.as_ref().map_err(|e| e.clone())?);
    }
    if ids.is_empty() {
        // a first start registers if there is a code and a host to do it with; it does not need to: without,
        // or when that fails, a local instance runs unregistered (#host and #reg set it up later)
        if let Ok(tls) = tls {
            match register(args, tls) {
                Ok(id) => return Ok(id),
                Err(e) => log::info!("not registering: {e}"),
            }
        }
        return create_local(args);
    }
    match ids.as_slice() {
        [id] => Ok(id.clone()),
        _ => Err(format!("{} instances in {}, give one as the last argument (or --register for a new one):\n  {}", ids.len(), args.conf.display(), ids.join("\n  "))),
    }
}

/// How often a missing screen is looked for again.
const SCREEN_RETRY: Duration = Duration::from_secs(5);

/// Opens the screen the output asks for and hands it everything the client keeps for it. `Err`: there is
/// none (yet): like an OLED that is not connected to the firmware, the client then runs without and tries
/// again later.
fn open_display(title: &str, args: &Args, output: &mut config::OutputConfig, size: (u16, u16), device: &mut Device, control: &mut ClientControl) -> Result<Display, String> {
    let mut display = match Display::new(title, args.scale, output, size, args.render.unwrap_or_else(|| control.render_config())) {
        Ok(display) => display,
        // a stored output that is gone (another screen) must not keep the client from starting
        Err(e) if args.screen.is_none() && output.format() != config::OUTPUT_DEFAULT => {
            let default = config::OutputConfig::parse(config::OUTPUT_DEFAULT).expect("valid default");
            let display = Display::new(title, args.scale, &default, size, args.render.unwrap_or_else(|| control.render_config())).map_err(|_| e.clone())?;
            log::error!("output {}: {e}, using {}", output.format(), config::OUTPUT_DEFAULT);
            *output = default;
            display
        }
        Err(e) => return Err(e),
    };

    display.set_info(device.info(control));
    #[cfg(feature = "peripherals")]
    {
        display.set_peripherals(device.peripherals());
        display.set_peripherals_place(control.store.get_str(config::PERIPHERALS_POSITION_KEY).and_then(config::parse_place));
        if args.peripherals {
            display.open_peripherals();
        }
    }
    #[cfg(not(feature = "peripherals"))]
    if args.peripherals {
        log::warn!("--peripherals: this build has no peripherals feature");
    }
    display.set_menu_driver(args.menu.unwrap_or_else(|| control.menu_config()));
    display.set_background_color(control.background_color());
    display.set_colors(control.colors_config());
    display.set_overlay(control.overlay_config());
    Ok(display)
}

/// Opens the LEDs the "iled" entry names.
fn open_iled(config: &(iled::IledConfig, String)) -> Result<iled::IledOutput, String> {
    iled::IledOutput::open(&config.0, &config.1)
}

/// Opens the OLED the "oled" entry names.
fn open_oled(config: &(oled::OledConfig, oled::OledDevice)) -> Result<oled::OledOutput, String> {
    oled::OledOutput::open(&config.0, &config.1)
}

/// Opens the framebuffer the "fb" entry names, with the colors the client keeps for it.
fn open_fb(output: &config::FbConfig, control: &ClientControl) -> Result<fbdev::FbOutput, String> {
    let mut fb = fbdev::FbOutput::open(output)?;
    fb.set_background_color(control.background_color());
    fb.set_colors(control.colors_config());
    Ok(fb)
}

fn run(args: Args) -> Result<(), String> {
    if !args.conf.is_dir() {
        return Err(format!("{}: conf dir does not exist", args.conf.display()));
    }
    let tls = cloud::tls_config(&args.conf);
    let id = choose_instance(&args, &tls)?;
    let store = Store::open(&args.conf, &id).map_err(|e| format!("{}/{id}: {e}", args.conf.display()))?;
    log::info!("instance {id} in {}", store.dir().display());
    let mut store = store;
    prepare_unregistered(&args, &tls, &mut store, &id);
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
        (Err(e), _, _, Some(secret)) if !secret.is_empty() => log::error!("no cloud connection: {e}"),
        _ => log::info!("no cloud connection: instance is not registered"),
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
    let bind = args.bind.unwrap_or_else(|| {
        control.store.get_str("bind").filter(|b| !b.trim().is_empty()).and_then(|b| {
            let bind = transport::parse_bind(b);
            if bind.is_none() {
                log::error!("bind={b}: not an IP address; using {}", transport::BIND_DEFAULT);
            }
            bind
        }).unwrap_or_else(|| transport::parse_bind(transport::BIND_DEFAULT).expect("valid default"))
    });
    // what the menu's check box opens when no port was configured
    let tcp_port = port.unwrap_or(transport::Port::Random);
    let mut tcp = port.map(|port| transport::Listener::new(Some(port), bind));
    // what --attach connects to
    let socket_off = args.no_socket || control.store.get_str("socket").is_some_and(|s| matches!(s.trim().to_ascii_lowercase().as_str(), "0" | "off" | "false" | "no"));
    let mut local = if socket_off {
        log::info!("no local control socket (--attach does not work): turned off");
        None
    } else {
        match transport::Server::local(control.store.dir()) {
            Ok(server) => Some(server),
            Err(e) => {
                log::error!("no local control socket (--attach does not work): {e}");
                None
            }
        }
    };
    let mut shown_state = control::ControlState::default();
    let mut console = args.interactive.then(transport::Console::start);

    // the framebuffer is the "fb" entry, and is there besides the window (or when the output is off)
    let mut fb_config = control.fb_config();
    let mut oled_config = control.oled_config();
    let mut iled_config = control.iled_config();
    let mut output = match args.screen {
        Some(screen) => config::OutputConfig::fullscreen(config::Screen::Index(screen)),
        None => control.output_config(),
    };

    let mut device = Device::boot(&mut control, args.start);
    let mut nodem = control.nodem_config();
    // the window is titled with the name of the instance (its directory)
    let title = Some(control.store.name()).filter(|n| !n.is_empty()).unwrap_or_else(|| "nodem".to_string());
    // no screen is not an error: the client runs (control interface, cloud, programs) and looks again
    // every SCREEN_RETRY, using the resolution the screen reports once there is one
    let mut display: Option<Display> = None;
    // the framebuffer of the "fb" entry: it works with or without the window
    let mut fb: Option<fbdev::FbOutput> = None;
    // the OLED of the "oled" entry, on an i2c bus (the oled and rpi features)
    let mut oled: Option<oled::OledOutput> = None;
    let mut oled_missing_logged = false;
    // the LEDs of the "iled" entry, on an SPI bus (the iled and rpi features)
    let mut iled: Option<iled::IledOutput> = None;
    let mut iled_missing_logged = false;
    let mut next_screen_try = Instant::now();
    let mut screen_missing_logged = false;
    let mut fb_missing_logged = false;

    let mut restart = false;
    let mut quit = false;
    let mut next_frame = Instant::now();
    let mut frames = 0u32;
    // the frame rate for "#stat": frames since `fps_since`
    let mut fps_frames = 0u32;
    let mut fb_fps_frames = 0u32;
    let mut oled_fps_frames = 0u32;
    let mut iled_fps_frames = 0u32;
    let mut fps_since = Instant::now();
    let mut next_ui = Instant::now();
    loop {
        if stop.load(std::sync::atomic::Ordering::Relaxed) {
            log::info!("stopping");
            return Ok(());
        }
        let want_display = !output.is_off() && display.is_none();
        let want_fb = fb_config.is_some() && fb.is_none();
        let want_oled = oled_config.is_some() && oled.is_none();
        let want_iled = iled_config.is_some() && iled.is_none();
        if (want_display || want_fb || want_oled || want_iled) && Instant::now() >= next_screen_try {
            let mut failed = false;
            if want_display {
                // the events of SDL are one window's: the output's window takes them from a framebuffer window
                if fb.as_ref().is_some_and(|f| f.is_virtual()) {
                    fb = None;
                }
                match open_display(&title, &args, &mut output, (nodem.width, nodem.height), &mut device, &mut control) {
                    Ok(opened) => {
                        display = Some(opened);
                        screen_missing_logged = false;
                        log::info!("screen available: output {}", output.format());
                        next_frame = Instant::now();
                    }
                    Err(e) => {
                        failed = true;
                        if !screen_missing_logged {
                            log::warn!("no screen ({e}); running without, looking again every {} s", SCREEN_RETRY.as_secs());
                            screen_missing_logged = true;
                        } else {
                            log::debug!("still no screen: {e}");
                        }
                    }
                }
            }
            if let (true, Some(config)) = (want_fb, &fb_config) {
                match open_fb(config, &control) {
                    Ok(opened) => {
                        fb = Some(opened);
                        fb_missing_logged = false;
                        log::info!("framebuffer available: fb {}", config.format());
                        next_frame = Instant::now();
                    }
                    Err(e) => {
                        failed = true;
                        if !fb_missing_logged {
                            log::warn!("no framebuffer ({e}); running without, looking again every {} s", SCREEN_RETRY.as_secs());
                            fb_missing_logged = true;
                        } else {
                            log::debug!("still no framebuffer: {e}");
                        }
                    }
                }
            }
            if let (true, Some(config)) = (want_oled, &oled_config) {
                match open_oled(config) {
                    Ok(opened) => {
                        oled = Some(opened);
                        oled_missing_logged = false;
                        log::info!("oled available: {}", config.0.format());
                        next_frame = Instant::now();
                    }
                    Err(e) => {
                        failed = true;
                        if !oled_missing_logged {
                            log::warn!("no oled ({e}); running without, looking again every {} s", SCREEN_RETRY.as_secs());
                            oled_missing_logged = true;
                        } else {
                            log::debug!("still no oled: {e}");
                        }
                    }
                }
            }
            if let (true, Some(config)) = (want_iled, &iled_config) {
                match open_iled(config) {
                    Ok(opened) => {
                        iled = Some(opened);
                        iled_missing_logged = false;
                        log::info!("iled available: {}", config.0.format());
                        next_frame = Instant::now();
                    }
                    Err(e) => {
                        failed = true;
                        if !iled_missing_logged {
                            log::warn!("no iled ({e}); running without, looking again every {} s", SCREEN_RETRY.as_secs());
                            iled_missing_logged = true;
                        } else {
                            log::debug!("still no iled: {e}");
                        }
                    }
                }
            }
            if failed {
                next_screen_try = Instant::now() + SCREEN_RETRY;
            }
        }
        if let Some(addr) = tcp.as_mut().and_then(|t| t.poll(&mut device, &mut control)) {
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
        let tcp_pending = tcp.as_ref().is_some_and(|t| t.pending());
        if quit && !tcp_pending && !local.as_ref().is_some_and(|l| l.pending()) {
            log::info!("quit");
            return Ok(());
        }
        // "#control": once the reply of whoever asked has been sent
        if !tcp_pending && !local.as_ref().is_some_and(|l| l.pending()) {
            if let Some(on) = control.take_control_tcp() {
                if on {
                    if tcp.is_none() {
                        log::info!("control: tcp port opened");
                        tcp = Some(transport::Listener::new(Some(tcp_port), bind));
                    }
                } else if tcp.take().is_some() {
                    log::info!("control: tcp port closed");
                    pidfile.clear_listen();
                }
            }
            if let Some(on) = control.take_control_socket() {
                if on && local.is_none() {
                    match transport::Server::local(control.store.dir()) {
                        Ok(server) => {
                            log::info!("control: local socket opened");
                            local = Some(server);
                        }
                        Err(e) => log::error!("control: local socket: {e}"),
                    }
                } else if !on && local.take().is_some() {
                    log::info!("control: local socket closed");
                    #[cfg(unix)]
                    let _ = std::fs::remove_file(control.store.dir().join("control.sock"));
                }
            }
        }
        // the menu tells what is open
        let state = control::ControlState {
            tcp_on: tcp.is_some(),
            tcp_addr: match tcp.as_ref().and_then(|t| t.addr()) {
                Some(addr) => addr.to_string(),
                None => match tcp_port {
                    transport::Port::Fixed(port) => format!("{bind}:{port}"),
                    transport::Port::Random => format!("{bind}:random"),
                },
            },
            socket_on: local.is_some(),
        };
        if state != shown_state {
            control.control_state = state.clone();
            shown_state = state;
            if let Some(display) = display.as_mut() {
                display.set_info(device.info(&mut control));
            }
        }
        restart |= control.take_restart();
        if restart && !tcp_pending && !local.as_ref().is_some_and(|l| l.pending()) {
            restart = false;
            log::info!("reset");
            control.ensure_defaults();
            device = Device::boot(&mut control, args.start);
            nodem = control.nodem_config();
            if let Some(display) = display.as_mut() {
                display.set_info(device.info(&mut control));
                #[cfg(feature = "peripherals")]
                display.set_peripherals(device.peripherals());
            }
            next_frame = Instant::now();
        }
        if control.take_pkg_ready() {
            device.load_pkg(&mut control);
            if let Some(display) = display.as_mut() {
                display.set_info(device.info(&mut control));
            }
            next_frame = Instant::now();
        }
        if control.take_display_changed() {
            let config = control.nodem_config();
            if config.width != nodem.width || config.height != nodem.height {
                device.resize(&config);
                next_frame = Instant::now();
            }
            nodem = config;
            if let Some(display) = display.as_mut() {
                display.set_background_color(control.background_color());
                display.set_colors(control.colors_config());
                display.set_overlay(control.overlay_config());
                // --menu holds for the whole run
                if args.menu.is_none() {
                    display.set_menu_driver(control.menu_config());
                }
            }
            if let Some(fb) = fb.as_mut() {
                fb.set_background_color(control.background_color());
                fb.set_colors(control.colors_config());
            }
            // --screen holds for the whole run
            if args.screen.is_none() {
                output = control.output_config();
                if output.is_off() {
                    display = None;
                } else if let Some(display) = display.as_mut() {
                    if let Err(e) = display.apply(&output) {
                        log::error!("output {}: {e}", output.format());
                    }
                } else {
                    // a window again after none: opened now
                    next_screen_try = Instant::now();
                    screen_missing_logged = false;
                }
            }
            // another framebuffer, or none: what is open is closed (the console is given back), and the new one opened
            let wanted = control.fb_config();
            if wanted != fb_config {
                fb_config = wanted;
                fb = None;
                next_screen_try = Instant::now();
                fb_missing_logged = false;
            }
            // another OLED, or none: the old one is switched off, the new one opened
            let wanted = control.oled_config();
            if wanted != oled_config {
                oled_config = wanted;
                oled = None;
                next_screen_try = Instant::now();
                oled_missing_logged = false;
            }
            // other LEDs, or none: the old ones are switched off, the new ones opened
            let wanted = control.iled_config();
            if wanted != iled_config {
                iled_config = wanted;
                iled = None;
                next_screen_try = Instant::now();
                iled_missing_logged = false;
            }
        }

        if let Some(display) = display.as_mut() {
            if !display.poll_events() {
                return Ok(());
            }
        }
        // the window of a framebuffer in memory is closed like any other
        if fb.as_mut().is_some_and(|f| !f.poll()) {
            return Ok(());
        }
        // the debugger of the vm: its window is opened by "#debugger" and shows the vm as it is now
        #[cfg(all(feature = "vm", feature = "sdl2"))]
        {
            let open = control.take_debugger();
            if let Some(display) = display.as_mut() {
                if open {
                    display.open_debugger();
                }
                display.update_debugger(|| device.debug_dump());
            }
        }
        #[cfg(feature = "peripherals")]
        {
            let open = control.take_peripherals();
            if let Some(display) = display.as_mut() {
                if open {
                    display.open_peripherals();
                }
                display.update_peripherals();
                // the window of the peripherals that was moved keeps its place
                if let Some(place) = display.take_peripherals_moved() {
                    let _ = control.store.set_str(config::PERIPHERALS_POSITION_KEY, &config::format_place(place));
                }
            }
        }
        if let Some(display) = display.as_mut() {
            display.set_status(control.status_shown());
            display.set_online(control.online_status());
        }
        // something picked from the context menu is a command like any other
        match display.as_mut().and_then(|d| d.take_picked()) {
            Some(menu::Action::Quit) => return Ok(()),
            Some(menu::Action::Command(command)) => {
                let mut reply = String::new();
                device.process_command(format!("{command}\n").as_bytes(), &mut reply, &mut control);
                log::info!("menu: {command} -> {}", reply.trim());
            }
            None => {}
        }
        // a frame that was dragged somewhere keeps its place
        if let Some(moved) = display.as_mut().and_then(|d| d.take_moved()) {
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
            if let Some(display) = display.as_mut() {
                display.count_frame();
            }
            frames = frames.wrapping_add(1);
            fps_frames += 1;
            let since = fps_since.elapsed();
            if since >= Duration::from_millis(500) {
                control.fps = fps_frames as f32 / since.as_secs_f32();
                control.fb_fps = fb_fps_frames as f32 / since.as_secs_f32();
                fps_frames = 0;
                fb_fps_frames = 0;
                control.oled_fps = oled_fps_frames as f32 / since.as_secs_f32();
                oled_fps_frames = 0;
                control.iled_fps = iled_fps_frames as f32 / since.as_secs_f32();
                iled_fps_frames = 0;
                fps_since = Instant::now();
            }
        }
        control.iled_size = iled.as_ref().map(|o| o.size());
        control.fb_size = fb.as_ref().map(|f| (f.format.width, f.format.height));
        if let Some(fb) = fb.as_mut().filter(|_| frame_due) {
            let (frame, width, height) = device.frame();
            fb.present(frame, width, height, nodem.fb, frames / 3);
            fb_fps_frames += 1;
        }
        if let Some(output) = oled.as_mut().filter(|_| frame_due) {
            let (frame, width, height) = device.frame();
            match output.present(frame, width, height, nodem.oled, frames / 3) {
                Ok(sent) => oled_fps_frames += sent as u32,
                Err(e) => {
                    // the panel does not answer: it is looked for again after a while
                    log::warn!("oled: {e}; opening it again in {} s", SCREEN_RETRY.as_secs());
                    oled = None;
                    next_screen_try = Instant::now() + SCREEN_RETRY;
                }
            }
        }
        if let Some(output) = iled.as_mut().filter(|_| frame_due) {
            let (frame, width, height) = device.frame();
            match output.present(frame, width, height, nodem.iled, frames / 3) {
                Ok(sent) => iled_fps_frames += sent as u32,
                Err(e) => {
                    log::warn!("iled: {e}; opening it again in {} s", SCREEN_RETRY.as_secs());
                    iled = None;
                    next_screen_try = Instant::now() + SCREEN_RETRY;
                }
            }
        }
        // the window follows the frames; it is drawn without one only for what is not up to nodem
        // (uncovered, a menu): not more often than 60 times a second
        if let Some(display) = display.as_mut().filter(|d| frame_due || (d.wants_present() && now >= next_ui)) {
            let (frame, width, height) = device.frame();
            display.present(frame, width, height, nodem.sdl2, frames / 3);
            next_ui = now + Duration::from_millis(16);
        } else {
            std::thread::sleep(next_frame.saturating_duration_since(now).min(Duration::from_millis(2)));
        }
    }
}
