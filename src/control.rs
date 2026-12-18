//! The command controller: the "#..." commands of nodem-nrf9151's ZephyrControl (ffi/control.rs),
//! with the desktop's store and window behind them, and the "pkg" upload into the package file.
//!
//! Everything nodem-rs itself understands (surface commands, "page=", "xml=", "vm.*", "info",
//! "pkg", ...) is handled by nodem-rs before a line gets here.

use std::fmt::Write;

use nodem_rs::control::{Control, ControlMode, IControl, IControlLoader, LoaderRet};
use nodem_rs::media::Media;

use crate::cloud;
use crate::hw;
use crate::config::{self, Colors, Corner, FbConfig, MenuDriver, NodemConfig, OutputConfig};
use crate::oled::{OLED_DEV_DEFAULT, OLED_DEV_KEY, OLED_KEY, OledConfig, OledDevice};
use crate::iled::{ILED_DEV_DEFAULT, ILED_DEV_KEY, ILED_KEY, IledConfig};
use crate::store::{PKG_CAPACITY, Store};
use crate::{eth, wifi};

const REG_CODE_LEN: usize = 6;
const DEVICE_NAME_LEN: std::ops::RangeInclusive<usize> = 3..=64;
const PING_DEFAULT_SECS: i32 = 60;
const PING_INTERVAL_RANGE: std::ops::RangeInclusive<i32> = 1..=3600;

#[repr(u8)]
#[derive(PartialEq, Clone, Copy)]
enum Ret {
    Ok = 0,
    Error = 1,
    MalformedValue = 2,
}

/// The control interfaces as they are now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ControlState {
    /// The TCP port is open.
    pub tcp_on: bool,
    /// "<bind>:<port>": where it listens, or where it would (the port may be "random").
    pub tcp_addr: String,
    /// The local socket is open.
    pub socket_on: bool,
}

pub struct ClientControl {
    pub store: Store,
    /// Size of the package currently loaded from the store, 0 if none; set by the device.
    pub pkg_size: usize,
    /// The connection to the cloud, once there is one.
    pub cloud: Option<cloud::Status>,
    /// The command being run came over the cloud: it may not stop the client.
    pub remote: bool,
    restart: bool,
    quit: bool,
    /// "#control": what to open (true) or close (false), until the main loop has done it.
    control_tcp: Option<bool>,
    control_socket: Option<bool>,
    /// What the control interfaces are now, for the menu; kept up to date by the main loop.
    pub control_state: ControlState,
    /// Frames per second the client runs at (over the last half second or so); set by the main loop.
    pub fps: f32,
    /// Size of the framebuffer that is open (its own resolution, not the nodem buffer's); set by the main loop.
    /// Frames per second shown on the framebuffer (0 while none is open); set by the main loop.
    pub fb_fps: f32,
    /// Size of the OLED panel that is open and the frames per second sent to it (0 while none is); set by the main loop.
    pub oled_fps: f32,
    /// The LED matrix size that is open and the frames per second sent to it; set by the main loop.
    pub iled_size: Option<(u16, u16)>,
    pub iled_fps: f32,
    pub fb_size: Option<(u16, u16)>,
    /// There is a `peripherals.json`; set by the device when it boots.
    #[cfg(feature = "peripherals")]
    pub has_peripherals: bool,
    #[cfg(feature = "peripherals")]
    peripherals_requested: bool,
    debugger_requested: bool,
    /// The simulated peripherals, for what other instances tell them (`^`); set by the device when it boots.
    #[cfg(feature = "peripherals")]
    pub peripherals: Option<crate::int_periph::Shared>,
    pkg_ready: bool,
    display_changed: bool,
    loader_mode: ControlMode,
    loader_buf: Vec<u8>,
}

impl ClientControl {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            pkg_size: 0,
            cloud: None,
            remote: false,
            restart: false,
            quit: false,
            control_tcp: None,
            control_socket: None,
            control_state: ControlState::default(),
            fps: 0.0,
            fb_size: None,
            oled_fps: 0.0,
            iled_size: None,
            iled_fps: 0.0,
            fb_fps: 0.0,
            #[cfg(feature = "peripherals")]
            has_peripherals: false,
            #[cfg(feature = "peripherals")]
            peripherals_requested: false,
            debugger_requested: false,
            #[cfg(feature = "peripherals")]
            peripherals: None,
            pkg_ready: false,
            display_changed: false,
            loader_mode: ControlMode::LineMode,
            loader_buf: Vec::new(),
        }
    }

    /// Writes the defaults of whatever has none yet, so "#cfg" / "#nvs" show what is in use.
    pub fn ensure_defaults(&mut self) {
        // the settings of outputs this build cannot drive are not kept (a conf dir may come from another machine)
        for (driver, keys) in hw::UNSUPPORTED_KEYS {
            if !hw::supported(driver) {
                for key in keys {
                    let _ = self.store.remove(key);
                }
            }
        }
        if let Some(line) = self.store.get_str(config::NODEM_KEY).map(str::to_string) {
            let kept = config::without_unsupported(&line);
            if kept != line {
                let _ = self.store.set_str(config::NODEM_KEY, &kept);
            }
        }
        let nodem_ok = self.store.get_str(config::NODEM_KEY).is_some_and(|v| !v.is_empty() && NodemConfig::parse(v).is_some());
        if !nodem_ok {
            let _ = self.store.set_str(config::NODEM_KEY, &NodemConfig::default_string());
        }
        // "output" is the old name of "sdl2", in the entry and in the "#nodem" line
        if self.store.get_str(config::SDL2_KEY).is_none() {
            if let Some(old) = self.store.get_str("output").map(str::to_string) {
                let _ = self.store.set_str(config::SDL2_KEY, &old);
            }
        }
        let _ = self.store.remove("output");
        if let Some(line) = self.store.get_str(config::NODEM_KEY).map(str::to_string) {
            if let Some(parsed) = NodemConfig::parse(&line).filter(|p| p.format() != line) {
                let _ = self.store.set_str(config::NODEM_KEY, &parsed.format());
            }
        }
        // "#sdl2" is the window: a value that is a framebuffer ("fb:<n>", "vfb:...") is none of its kinds, and is the default again
        let output_ok = self.store.get_str(config::SDL2_KEY).is_some_and(|v| OutputConfig::parse(v).is_some());
        if !output_ok {
            let _ = self.store.set_str(config::SDL2_KEY, config::OUTPUT_DEFAULT);
        }
        let menu_ok = self.store.get_str(config::MENU_KEY).is_some_and(|v| MenuDriver::parse(v).is_some());
        if !menu_ok {
            let _ = self.store.set_str(config::MENU_KEY, config::MENU_DEFAULT);
        }
        let overlay_ok = self.store.get_str(config::OVERLAY_KEY).is_some_and(|v| Corner::parse_setting(v).is_some());
        if !overlay_ok {
            let _ = self.store.set_str(config::OVERLAY_KEY, config::OVERLAY_DEFAULT);
        }
        if !self.store.get_str(config::BACKGROUND_COLOR_KEY).is_some_and(|v| config::parse_rgb(v).is_some()) {
            let _ = self.store.set_str(config::BACKGROUND_COLOR_KEY, config::BACKGROUND_COLOR_DEFAULT);
        }
        if !self.store.get_str(config::COLORS_KEY).is_some_and(|v| Colors::parse(v).is_some()) {
            let _ = self.store.set_str(config::COLORS_KEY, config::COLORS_DEFAULT);
        }
        if !self.store.get_i32("ping").is_some_and(|v| PING_INTERVAL_RANGE.contains(&v)) {
            let _ = self.store.set_i32("ping", PING_DEFAULT_SECS);
        }
    }

    pub fn nodem_config(&self) -> NodemConfig {
        self.store.get_str(config::NODEM_KEY).and_then(NodemConfig::parse).unwrap_or_default()
    }

    pub fn output_config(&self) -> OutputConfig {
        self.store
            .get_str(config::SDL2_KEY)
            .and_then(OutputConfig::parse)
            .or_else(|| OutputConfig::parse(config::OUTPUT_DEFAULT))
            .expect("the default output is valid")
    }

    /// The intelligent LEDs on an SPI bus ("iled") and the SPI device they are on ("iled_dev").
    pub fn iled_config(&self) -> Option<(IledConfig, String)> {
        if !hw::ILED {
            return None;
        }
        let config = self.store.get_str(ILED_KEY).filter(|v| !v.is_empty()).and_then(IledConfig::parse)?;
        let device = self.store.get_str(ILED_DEV_KEY).filter(|d| !d.is_empty()).unwrap_or(ILED_DEV_DEFAULT);
        Some((config, device.to_string()))
    }

    /// The OLED on an i2c bus ("oled") and where it is ("oled_dev"), if there is one: an empty value, or one that is no controller, is none.
    pub fn oled_config(&self) -> Option<(OledConfig, OledDevice)> {
        if !hw::OLED {
            return None;
        }
        let config = OledConfig::parse(self.store.get_str(OLED_KEY)?).ok().flatten()?;
        let device = OledDevice::parse(self.store.get_str(OLED_DEV_KEY).filter(|d| !d.is_empty()).unwrap_or(OLED_DEV_DEFAULT))?;
        Some((config, device))
    }

    /// The framebuffer to write to, if there is one ("fb").
    pub fn fb_config(&self) -> Option<FbConfig> {
        let fb = self.store.get_str(config::FB_KEY).and_then(FbConfig::parse)?;
        match fb {
            // no device here: a virtual framebuffer in a window stands in for it
            FbConfig::Device(_) if !hw::FB_DEVICE => hw::FB_VIRTUAL.then_some(FbConfig::Virtual(config::VirtualFb::STAND_IN)),
            // memory nobody sees is no output
            FbConfig::Virtual(_) if !hw::FB_VIRTUAL => None,
            fb => Some(fb),
        }
    }

    /// The color of the window outside of what the surface is drawn on.
    pub fn background_color(&self) -> [u8; 3] {
        self.store.get_str(config::BACKGROUND_COLOR_KEY).and_then(config::parse_rgb).unwrap_or_else(|| config::parse_rgb(config::BACKGROUND_COLOR_DEFAULT).expect("valid default"))
    }

    /// The colors of the output window.
    pub fn colors_config(&self) -> Colors {
        self.store.get_str(config::COLORS_KEY).and_then(Colors::parse).unwrap_or_default()
    }

    /// The corner the frame rate is shown in, none for off.
    pub fn overlay_config(&self) -> Option<Corner> {
        self.store.get_str(config::OVERLAY_KEY).and_then(Corner::parse_setting).flatten()
    }

    /// How the client is online, in four letters for the overlay: "onln" while it is connected
    /// to the cloud, "offl" while it is registered but not, "reg" when it is not registered
    /// (there is no cloud connection to make).
    pub fn online_status(&self) -> &'static str {
        match &self.cloud {
            None => "reg",
            Some(cloud) if cloud.lock().is_ok_and(|c| c.connection == "connected") => "onln",
            Some(_) => "offl",
        }
    }

    /// Whether the connection status overlay is on ("#status"); it is unless it was turned off.
    pub fn status_shown(&self) -> bool {
        self.store.get_i32("status") != Some(0)
    }

    /// "render": gpu unless it says cpu.
    pub fn render_config(&self) -> config::Render {
        self.store.get_str(config::RENDER_KEY).and_then(config::Render::parse).unwrap_or_default()
    }

    pub fn menu_config(&self) -> MenuDriver {
        self.store.get_str(config::MENU_KEY).and_then(MenuDriver::parse).unwrap_or_default()
    }

    /// Keeps the output as it is now (a frame was moved): the display already shows it.
    pub fn store_output(&mut self, output: &OutputConfig) {
        let _ = self.store.set_str(config::SDL2_KEY, &output.format());
    }

    /// "#reset": set until taken, and only taken after the reply has been sent.
    pub fn take_restart(&mut self) -> bool {
        std::mem::take(&mut self.restart)
    }

    /// Commands are read line by line (not the data of an upload).
    pub fn in_line_mode(&self) -> bool {
        self.loader_mode == ControlMode::LineMode
    }

    /// "#control,tcp,<0|1>": the TCP port is to be opened or closed.
    pub fn take_control_tcp(&mut self) -> Option<bool> {
        self.control_tcp.take()
    }

    /// "#control,socket,<0|1>": the local socket is to be opened or closed.
    pub fn take_control_socket(&mut self) -> Option<bool> {
        self.control_socket.take()
    }

    /// "#quit": set until taken, and only taken after the reply has been sent.
    pub fn take_quit(&mut self) -> bool {
        std::mem::take(&mut self.quit)
    }

    /// "#peripherals": the window of the simulated peripherals is to be opened.
    #[cfg(feature = "peripherals")]
    pub fn take_peripherals(&mut self) -> bool {
        std::mem::take(&mut self.peripherals_requested)
    }

    /// "#debugger": the window of the vm debugger is to be opened.
    #[cfg(all(feature = "vm", feature = "sdl2"))]
    pub fn take_debugger(&mut self) -> bool {
        std::mem::take(&mut self.debugger_requested)
    }

    /// A package was stored and is to be (re)loaded.
    pub fn take_pkg_ready(&mut self) -> bool {
        std::mem::take(&mut self.pkg_ready)
    }

    /// "#nodem", "#sdl2" or "#fb" changed.
    pub fn take_display_changed(&mut self) -> bool {
        std::mem::take(&mut self.display_changed)
    }

    /// The wifi interface of the OS: `wifi_if` of the config, else the first one it has.
    fn wifi_interface(&self) -> String {
        wifi::interface(self.store.get_str("wifi_if"))
    }

    fn set_str(&mut self, key: &str, value: &str) -> Ret {
        if self.store.set_str(key, value).is_ok() { Ret::Ok } else { Ret::Error }
    }

    fn set_i32(&mut self, key: &str, value: i32) -> Ret {
        if self.store.set_i32(key, value).is_ok() { Ret::Ok } else { Ret::Error }
    }

    /// "<pin>=<level>" of a `^` command, or "pwm<pin>=<value>,<hz>" with the value from 0 to 2^15.
    fn set_pin(&mut self, args: &str) -> u8 {
        /// The codes of the answer: "^0" is ok.
        const MALFORMED: u8 = 1;
        #[cfg(feature = "peripherals")]
        const NOT_AN_INPUT: u8 = 2;
        #[cfg(feature = "peripherals")]
        const WRONG_VALUE: u8 = 3;
        // no peripherals, no input
        #[cfg(not(feature = "peripherals"))]
        const NO_INPUT: u8 = 2;
        #[cfg(feature = "peripherals")]
        let code = |result: Result<(), crate::int_periph::Refused>| match result {
            Ok(()) => 0,
            Err(crate::int_periph::Refused::NotAnInput) => NOT_AN_INPUT,
            Err(crate::int_periph::Refused::WrongValue) => WRONG_VALUE,
        };
        if let Some(args) = args.strip_prefix("uart") {
            // the payload is kept as it is: no trimming
            let parsed = args.split_once('=').and_then(|(port, payload)| Some((port.trim().parse::<i32>().ok().filter(|p| *p >= 0)?, crate::link::unescape(payload)?)));
            let Some((_port, _bytes)) = parsed else { return MALFORMED };
            #[cfg(feature = "peripherals")]
            return match &self.peripherals {
                Some(shared) => {
                    let result = crate::int_periph::lock(shared).uart_receive(_port as _, &_bytes);
                    if result.is_ok() {
                        log::info!("^uart{_port}: {} bytes", _bytes.len());
                    }
                    code(result)
                }
                None => NOT_AN_INPUT,
            };
            #[cfg(not(feature = "peripherals"))]
            return NO_INPUT;
        }
        if let Some(args) = args.strip_prefix("pwm") {
            let parsed = args.split_once('=').and_then(|(pin, value)| {
                let (duty, hz) = value.split_once(',')?;
                let value: i64 = duty.trim().parse().ok().filter(|v| (0..=crate::link::PWM_MAX).contains(v))?;
                hz.trim().parse::<u32>().ok()?;
                Some((pin.trim().parse::<i32>().ok().filter(|p| *p >= 0)?, value as f64 / crate::link::PWM_MAX as f64))
            });
            let Some((_pin, _duty)) = parsed else { return MALFORMED };
            #[cfg(feature = "peripherals")]
            return match &self.peripherals {
                Some(shared) => {
                    let result = crate::int_periph::lock(shared).set_pwm_input(_pin as _, _duty);
                    if result.is_ok() {
                        log::info!("^pwm{_pin}={_duty}");
                    }
                    code(result)
                }
                None => NOT_AN_INPUT,
            };
            #[cfg(not(feature = "peripherals"))]
            return NO_INPUT;
        }
        let parsed = args.split_once('=').and_then(|(pin, level)| {
            let level = match level.trim() {
                "1" => true,
                "0" => false,
                _ => return None,
            };
            Some((pin.trim().parse::<i32>().ok().filter(|p| *p >= 0)?, level))
        });
        let Some((_pin, _level)) = parsed else { return MALFORMED };
        #[cfg(feature = "peripherals")]
        return match &self.peripherals {
            Some(shared) => {
                let result = crate::int_periph::lock(shared).set_level(_pin as _, _level);
                if result.is_ok() {
                    log::info!("^{_pin}={}", _level as u8);
                }
                code(result)
            }
            None => NOT_AN_INPUT,
        };
        #[cfg(not(feature = "peripherals"))]
        NO_INPUT
    }

    /// "#stat": the ping interval, the wifi, the ethernet, the cloud and the output, one line each.
    fn stat(&self, res: &mut dyn Write) {
        let ping = self.store.get_i32("ping").unwrap_or(PING_DEFAULT_SECS);
        let _ = write!(res, "dev,{ping},\r\n");

        // "wifi,<status>,<ssid>,<ip>,<mask>,<gateway>,<rssi>,": what the OS says of its wifi interface
        let _ = write!(res, "wifi,{}\r\n", wifi::status(&self.wifi_interface()).stat_fields());

        // "eth,<status>,<interface>,<ip>,<mask>,<gateway>,<speed in Mbit/s>,": the first wired interface of the OS
        let _ = write!(res, "eth,{}\r\n", eth::status(self.store.get_str("eth_if")).stat_fields());

        // "cloud,<registration>,<connection>,<server address>,<name>,"
        let registered = self.store.get_str("device_secret").is_some_and(|s| !s.is_empty());
        let connection = self.cloud.as_ref().and_then(|c| c.lock().ok().map(|c| c.connection)).unwrap_or("disconnected");
        let _ = write!(
            res,
            "cloud,{},{connection},{},{},\r\n",
            if registered { "registered" } else { "no_reg" },
            self.store.get_str("cloud_host").unwrap_or(""),
            self.store.get_str("device_name").unwrap_or(""),
        );

        // "sdl2,<on>,<width>x<height>,<fps>": whether the framebuffer is mapped to the window, its
        // size, and the frames per second it runs at (0 until measured); "fb,<on>,<framebuffer>,<width>x<height>,<fps>":
        // whether it is mapped to the framebuffer, which one (empty for none) and the resolution of the
        // open framebuffer (empty while it is not open) and the frames per second it is shown at;
        // "oled,<on>,<config>,<width>x<height>,<fps>" has the configured resolution of the OLED (empty without one)
        let nodem = self.nodem_config();
        // only the outputs this build can drive are there (see `hw`)
        if hw::SDL2 {
            let _ = write!(res, "sdl2,{},{}x{},{:.1}\r\n", nodem.sdl2.is_some() as u8, nodem.width, nodem.height, self.fps);
        }
        let size = self.fb_size.map(|(w, h)| format!("{w}x{h}")).unwrap_or_default();
        // the OLED's resolution is the configured one, as on the nodem-esp32 (empty without a config)
        let oled_size = self.oled_config().map(|(c, _)| format!("{}x{}", c.width, c.height)).unwrap_or_default();
        // the value of "#iled" has commas of its own, so it is the last field and runs to the end of the line
        let iled_size = self.iled_size.map(|(w, h)| format!("{w}x{h}")).unwrap_or_default();
        if hw::ILED {
            let _ = write!(res, "iled,{},{iled_size},{:.1},{}\r\n", self.iled_config().is_some() as u8, self.iled_fps, self.iled_config().map(|(c, _)| c.format()).unwrap_or_default());
        }
        if hw::OLED {
            let _ = write!(res, "oled,{},{},{oled_size},{:.1}\r\n", self.oled_config().is_some() as u8, self.oled_config().map(|(c, _)| c.format()).unwrap_or_default(), self.oled_fps);
        }
        // a build without framebuffer devices has the line only while it is given a virtual one
        if hw::FB_DEVICE || self.fb_config().is_some() {
            let _ = write!(res, "fb,{},{},{size},{:.1}\r\n", nodem.fb.is_some() as u8, self.fb_config().map(|fb| fb.format()).unwrap_or_default(), self.fb_fps);
        }
    }
}

impl IControl for ClientControl {
    fn process_line(&mut self, line: &str, _media: &Media, res: &mut dyn Write) -> (bool, std::fmt::Result) {
        // "^<pin>=<0|1>" or "^pwm<pin>=<value>,<hz>": another instance tells the level of an input.
        // "^0" is ok, "^1" is not understood, "^2" the pin is no input here (or there are no
        // peripherals), "^3" the pin is an input that does not take that kind of value
        if let Some(line) = line.strip_prefix('^') {
            let code = self.set_pin(line);
            return (true, Control::send_result("^", code, res).1);
        }
        let prefix = "#";
        let Some(line) = line.strip_prefix(prefix) else {
            return (false, Ok(()));
        };

        let (command, args) = line.split_once(',').unwrap_or((line, ""));
        let command = command.trim();
        let mut ret = Ret::Ok;

        match command {
            "reset" => self.restart = true,
            // opens the window that shows the simulated peripherals (peripherals.json)
            // opens the window of the vm debugger
            #[cfg(all(feature = "vm", feature = "sdl2"))]
            "debugger" => self.debugger_requested = true,
            #[cfg(not(all(feature = "vm", feature = "sdl2")))]
            "debugger" => ret = Ret::Error,
            #[cfg(feature = "peripherals")]
            "peripherals" if self.has_peripherals => self.peripherals_requested = true,
            #[cfg(feature = "peripherals")]
            "peripherals" => ret = Ret::Error,
            // stops the client; not from the cloud: what runs here is not for it to end
            "quit" if self.remote => ret = Ret::Error,
            "quit" => self.quit = true,
            // "#reg,<code>[,<name>]" (a missing name is made up: Nodem-xxxxxx): both are validated before either is written, so a bad name
            // can not be left behind next to an accepted code. They are what the next start with
            // --register registers with: an instance keeps the id it was registered as.
            "reg" => {
                let (code, name) = args.split_once(',').unwrap_or((args, ""));
                let (code, name) = (code.trim(), name.trim());
                // no name: the one of the config, else a made-up one that is kept there
                let name = match name {
                    "" => self.store.get_str("name").filter(|n| !n.is_empty()).map_or_else(crate::store::random_name, str::to_string),
                    name => name.to_string(),
                };
                let name = name.as_str();
                if code.len() != REG_CODE_LEN || !DEVICE_NAME_LEN.contains(&name.len()) {
                    ret = Ret::MalformedValue;
                } else if self.set_str("reg_code", code) != Ret::Ok || self.set_str("name", name) != Ret::Ok || self.set_str("device_name", name) != Ret::Ok {
                    ret = Ret::Error;
                }
            }
            // "#host,<host>": the cloud host, bare "#host" clears back to the default of the conf
            // dir. The registration was issued by the host it was made with, so this is the
            // host of the next --register, not of the running connection.
            "host" => {
                let host = args.trim();
                let stored = if host.is_empty() { self.store.remove("cloud_host") } else { self.store.set_str("cloud_host", host) };
                if stored.is_err() {
                    ret = Ret::Error;
                }
            }
            // "#ping,<seconds>": websocket keepalive interval, bare "#ping" is the default.
            "ping" => {
                let arg = args.trim();
                let secs = if arg.is_empty() { Some(PING_DEFAULT_SECS) } else { arg.parse().ok().filter(|s| PING_INTERVAL_RANGE.contains(s)) };
                match secs {
                    Some(secs) => ret = self.set_i32("ping", secs),
                    None => ret = Ret::MalformedValue,
                }
            }
            // "#status,<0|1>": whether the connection status overlay is shown.
            "status" => match args.trim() {
                "" | "1" => ret = self.set_i32("status", 1),
                "0" => ret = self.set_i32("status", 0),
                _ => ret = Ret::MalformedValue,
            },
            "nvs" => {
                let _ = res.write_str(&self.store.list());
                // the wifi is the OS's: what it has set is read back, the passphrase only for a local caller
                let (ssid, pass) = wifi::configured(&self.wifi_interface());
                let _ = write!(res, "wifi_ssid={}\r\n", ssid.unwrap_or_default());
                let _ = write!(res, "wifi_pass={}\r\n", if self.remote { String::new() } else { pass.unwrap_or_default() });
            }
            // "#wifi,<ssid>,<password>": handed to the OS, nothing is kept here. Not from the cloud: a wrong
            // network would cut the connection it came over.
            "wifi" if self.remote => ret = Ret::Error,
            "wifi" => {
                let (ssid, pass) = args.split_once(',').unwrap_or((args, ""));
                match wifi::set(&self.wifi_interface(), ssid, pass) {
                    Ok(()) => {}
                    Err(e) if e.starts_with("malformed") => ret = Ret::MalformedValue,
                    Err(e) => {
                        log::warn!("#wifi: {e}");
                        ret = Ret::Error;
                    }
                }
            }
            // "#control,tcp|socket,<0|1>": opens or closes a control interface. Not over the cloud:
            // it could close the way back, or open a port.
            "control" => {
                let (which, on) = args.split_once(',').unwrap_or((args, ""));
                let on = match on.trim() {
                    "1" => Some(true),
                    "0" => Some(false),
                    _ => None,
                };
                match (which.trim(), on) {
                    _ if self.remote => ret = Ret::Error,
                    ("tcp", Some(on)) => self.control_tcp = Some(on),
                    ("socket", Some(on)) => self.control_socket = Some(on),
                    _ => ret = Ret::MalformedValue,
                }
            }
            "stat" => self.stat(res),
            // "#sdl2,window:<screen>[:<width>:<height>[:<x>:<y>]]" or "#sdl2,screen:<screen>":
            // where the framebuffer is shown in a window, a bare "#sdl2" is the default.
            "sdl2" => {
                // size and place the value leaves out stay as they are, for when the output is a
                // window or frame again; a bare "#sdl2" starts over
                let parsed = match args.trim() {
                    "" => OutputConfig::parse(config::OUTPUT_DEFAULT),
                    value => OutputConfig::parse_over(value, &self.output_config()),
                };
                match parsed {
                    Some(parsed) => {
                        ret = self.set_str(config::SDL2_KEY, &parsed.format());
                        self.display_changed |= ret == Ret::Ok;
                    }
                    None => ret = Ret::MalformedValue,
                }
            }
            // "#fb,<n>" or "#fb,vfb:<width>x<height>:<format>": the framebuffer device /dev/fb<n> (or one in
            // memory) that the image is written to as well; a bare "#fb" or "#fb,off" is none.
            "fb" if hw::FB => match args.trim() {
                "" | "off" => {
                    ret = self.set_str(config::FB_KEY, "");
                    self.display_changed |= ret == Ret::Ok;
                }
                value => match FbConfig::parse(value).filter(|fb| hw::FB_VIRTUAL || fb.virtual_fb().is_none()) {
                    Some(fb) => {
                        ret = self.set_str(config::FB_KEY, &fb.format());
                        self.display_changed |= ret == Ret::Ok;
                    }
                    None => ret = Ret::MalformedValue,
                },
            },
            // "#overlay,top-left|top-right|bottom-left|bottom-right|off": the corner of the window
            // the frame rate is shown in; a bare "#overlay" is off.
            "overlay" => match Corner::parse_setting(args) {
                Some(corner) => {
                    ret = self.set_str(config::OVERLAY_KEY, Corner::format_setting(corner));
                    self.display_changed |= ret == Ret::Ok;
                }
                None => ret = Ret::MalformedValue,
            },
            // "#background_color,<#rrggbb>": the color of the window outside of the surface; a
            // bare "#background_color" is the default.
            "background_color" => {
                let value = if args.trim().is_empty() { config::BACKGROUND_COLOR_DEFAULT } else { args.trim() };
                match config::parse_rgb(value) {
                    Some(color) => {
                        ret = self.set_str(config::BACKGROUND_COLOR_KEY, &config::format_rgb(color));
                        self.display_changed |= ret == Ret::Ok;
                    }
                    None => ret = Ret::MalformedValue,
                }
            }
            // "#colors,<background>,<dots>", both "#rrggbb": the colors of the output window,
            // where nothing is drawn and the dotted border; a bare "#colors" is the default.
            "colors" => {
                let value = if args.trim().is_empty() { config::COLORS_DEFAULT } else { args.trim() };
                match Colors::parse(value) {
                    Some(colors) => {
                        ret = self.set_str(config::COLORS_KEY, &colors.format());
                        self.display_changed |= ret == Ret::Ok;
                    }
                    None => ret = Ret::MalformedValue,
                }
            }
            // "#menu,sdl2popup", "#menu,sdl2:<scale>" or "#menu,surface": where the context menu
            // is drawn, a bare "#menu" is the default.
            "menu" => {
                let value = if args.trim().is_empty() { config::MENU_DEFAULT } else { args.trim() };
                match MenuDriver::parse(value) {
                    Some(driver) => {
                        ret = self.set_str(config::MENU_KEY, &driver.format());
                        self.display_changed |= ret == Ret::Ok;
                    }
                    None => ret = Ret::MalformedValue,
                }
            }
            // "#oled,<protocol>:<width>:<height>:<x>:<y>[:<rotation>]": the OLED on an i2c bus, in the value of the
            // nodem-esp32 (the bus is "oled_dev"). An empty value, or a protocol that is none (`off`), is stored as
            // it is and is no OLED; a malformed value for a known protocol is refused.
            "oled" if hw::OLED => match OledConfig::parse(args.trim()) {
                Ok(oled) => {
                    ret = self.set_str(OLED_KEY, &oled.map(|o| o.format()).unwrap_or_else(|| args.trim().to_string()));
                    self.display_changed |= ret == Ret::Ok;
                }
                Err(()) => ret = Ret::MalformedValue,
            },
            // "#iled,<width>:<height>:<layout>,<protocol>,<color>,<off_color>": the chain of intelligent LEDs on the
            // SPI bus of "iled_dev", in the value of the nodem-esp32; a bare "#iled" is none
            "iled" if hw::ILED => match args.trim() {
                "" | "off" => {
                    ret = self.set_str(ILED_KEY, "");
                    self.display_changed |= ret == Ret::Ok;
                }
                value => match IledConfig::parse(value) {
                    Some(iled) => {
                        ret = self.set_str(ILED_KEY, &iled.format());
                        self.display_changed |= ret == Ret::Ok;
                    }
                    None => ret = Ret::MalformedValue,
                },
            },
            // "#nodem,<width>:<height>:<bits_per_pixel>[,<device>...]": the framebuffer's size
            // and how each driver shows it, a bare "#nodem" is the default.
            "nodem" => match NodemConfig::parse(args) {
                Some(config) => {
                    ret = self.set_str(config::NODEM_KEY, &config.format());
                    self.display_changed |= ret == Ret::Ok;
                }
                None => ret = Ret::MalformedValue,
            },
            "cfg" => {
                // "<key>=<value>" in the order the cloud expects; "menu" and "overlay" are only of this client
                for key in [config::NODEM_KEY, OLED_KEY, ILED_KEY, "hub75", config::SDL2_KEY, config::FB_KEY] {
                    if !hw::supported(key) {
                        continue;
                    }
                    let _ = write!(res, "{key}={}\r\n", self.store.get_str(key).unwrap_or(""));
                }
            }
            _ => ret = Ret::Error,
        }

        Control::send_result(prefix, ret as u8, res)
    }

    fn get_loader(&mut self) -> Option<&mut dyn IControlLoader> {
        Some(self)
    }
}

/// "pkg" uploads go to the package file. "ota" is not supported: there is no firmware to update.
impl IControlLoader for ClientControl {
    fn process_loader_start(&mut self, mode: ControlMode, len: usize) -> usize {
        self.loader_mode = mode;
        self.loader_buf.clear();
        match mode {
            ControlMode::PKGMode if len <= PKG_CAPACITY => {
                self.loader_buf.reserve_exact(len);
                PKG_CAPACITY
            }
            ControlMode::PKGMode => {
                log::error!("package of {len}b does not fit {PKG_CAPACITY}b");
                0
            }
            _ => {
                log::error!("upload mode not supported");
                0
            }
        }
    }

    fn process_loader_data(&mut self, buf: &[u8], _pos: usize) {
        if self.loader_mode == ControlMode::PKGMode {
            self.loader_buf.extend_from_slice(buf);
        }
    }

    fn process_loader_end(&mut self) -> LoaderRet {
        let mode = std::mem::replace(&mut self.loader_mode, ControlMode::LineMode);
        if mode != ControlMode::PKGMode {
            return LoaderRet::UnsupportedMode;
        }
        let data = std::mem::take(&mut self.loader_buf);
        log::info!("pkg loader end: {}b", data.len());
        match self.store.write_pkg(&data) {
            Ok(()) => {
                self.pkg_ready = true;
                LoaderRet::Ok
            }
            Err(e) => {
                log::error!("package could not be stored: {e}");
                LoaderRet::PKGFailed
            }
        }
    }
}
