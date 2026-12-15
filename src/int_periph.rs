//! Simulated peripherals for the VM's periph interrupt (`virtmach::interrupts::periph`), the
//! desktop counterpart of the firmware's int_periph.rs. What exists is described in `peripherals.json`
//! (in the instance's directory, else in the conf dir):
//!
//! ```json
//! { "columns": 3,
//!   "peripherals": [
//!     { "type": "led",    "pin": 4, "label": "Status", "color": "#00ff00" },
//!     { "type": "button", "pin": 5, "label": "Boot" },
//!     { "type": "switch", "pin": 6, "active_low": true }
//!   ] }
//! ```
//!
//! `type` is `led` (a digital output), `button` (a digital input that is high while pressed) or
//! `switch` (one that stays where it was put); `pin` is the pin number programs address it by;
//! `label` and `color` (leds) are for the window; `active_low` turns the level around (a button
//! pulls its pin low, a led lights when it is driven low). `columns` and `rows` size the grid
//! the window sorts them into, in the order of the list; either one gives the other, and neither is
//! needed (the grid is then about square). `position` (`[column, row]` from 0, optional) puts a
//! peripheral on a tile of its own; one without is placed right of the previous one, at the start
//! of the next row where `columns` ends.
//!
//! `pwm` is a pin a program drives with `pwm_*`: the window shows its duty cycle in percent and the
//! frequency under it (`off` until a program sets it up); `value` is the duty cycle in percent it
//! shows until then. `adc` is an analog input a program reads with `adc_*`; its voltage is put in
//! with the mouse in the window (a click or drag across its tile, or the wheel), or given as `value`,
//! the percent of the supply voltage it starts at, and `bits` is the resolution of its converter
//! (12 if not given, up to 15). The supply is 3300 mV, the internal reference 1200 mV and the
//! external one 2500 mV; an input above the reference reads full scale. These pins are of their
//! own: the `gpio_*` functions do not know them, and `pwm_*` and `adc_*` only know the pins of a
//! `pwm` and an `adc`.
//!
//! `uart` is a serial port: its `port` (or `pin`) is the number a program addresses it with in
//! `uart_*`, `tx` and `rx` are the pins it sends and receives on. Either one can be left out (or
//! `null`) for a uart that only receives or only sends; it needs one of them. Its pins are of their
//! own too, no other peripheral can have them.
//! The window shows one tile with `<port>:<baud rate>` and, under it, the number of bytes sent (`T`)
//! and received (`R`). While the instance runs, the socket `uart<port>.sock` in its directory is the
//! wire: what a program sends is written to every client connected to it, and what the clients
//! write can be read by the program. With a `connect` what is sent also goes to uart `<pin>` of the
//! other instance as `^uart<pin>=<payload>`; what arrives that way is read like the rest. The
//! payload is ASCII, with `\\`, `\n`, `\r` and `\xHH` for what is not printable.
//!
//! `i2c` is a device on an i2c bus the program is the controller of (`i2c_*`): `port` is the bus
//! number (devices of one bus share it), `address` (or `i2c_address`) the 7 bit address of the
//! device, `registers` what its registers start as (`{ "0": 2, "0x10": 255 }`, the others are 0),
//! `sda` and `scl` the pins of the bus and `baudrate` the speed in Hz it can follow: a bus that runs
//! faster does not reach it (a bus error). Its registers are also kept in the file
//! `i2c<port>-0x<address>.toml` of the instance's directory, see `i2c`; the file is watched and
//! reloaded when it is changed, the window shows the address and counts the registers that changed.
//!
//! `connect` (`"<instance>.<pin>"`, optional, on a button, switch, pwm or uart) links it to a pin of
//! another instance, by its id or `device_name`: when it changes, and at the start, that instance
//! is told with `^<pin>=<0|1>` for the level of an input, or `^pwm<pin>=<value>,<hz>` for a pwm
//! (the duty cycle as a value from 0 to 2^15, the whole period; see `link`). An instance that is told (a `^` command,
//! answered `^0`, or `^<number>` where the pin cannot be set) puts the level on the inputs of that
//! pin as if they had been pressed, or the duty cycle on its `adc` of that pin as its voltage,
//! that part of the supply.
//!
//! Only the gpio functions exist so far. A pin that no peripheral names is an error for a program,
//! as one the firmware does not allow is.

use std::sync::{Arc, Mutex, MutexGuard};

use nodem_rs::virtmach::{msg, RuntimeError, VMAtom, VirtMach, interrupts::{SoftInterrupt, periph}};
use serde::Deserialize;

pub const INDEX: usize = periph::INDEX as usize;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Led,
    Button,
    Switch,
    Pwm,
    Adc,
    Uart,
    I2c,
}

impl Kind {
    /// A digital input: what a program reads as a level.
    pub fn is_input(self) -> bool {
        matches!(self, Kind::Button | Kind::Switch)
    }
}

/// One key name, or several.
#[derive(Clone, Debug, Deserialize)]
#[serde(untagged)]
pub enum Keys {
    One(String),
    Many(Vec<String>),
}

impl Keys {
    pub fn names(&self) -> Vec<&str> {
        match self {
            Keys::One(name) => vec![name],
            Keys::Many(names) => names.iter().map(String::as_str).collect(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Peripheral {
    #[serde(rename = "type")]
    pub kind: Kind,
    /// The pin a program addresses it by; of a `uart` (written `port` too) its port number.
    #[serde(alias = "port")]
    pub pin: VMAtom,
    /// The pin a `uart` sends on, none for one that only receives.
    #[serde(default)]
    pub tx: Option<VMAtom>,
    /// The pin a `uart` receives on, none for one that only sends.
    #[serde(default)]
    pub rx: Option<VMAtom>,
    /// The pins of the bus an `i2c` device is on.
    #[serde(default)]
    pub sda: Option<VMAtom>,
    #[serde(default)]
    pub scl: Option<VMAtom>,
    /// 7 bit address of an `i2c` device.
    #[serde(default, alias = "i2c_address")]
    pub address: Option<i64>,
    /// The bus speed in Hz an `i2c` device keeps up with.
    #[serde(default)]
    pub baudrate: Option<u32>,
    /// The registers an `i2c` device starts with, `{"<register>": <byte>}`.
    #[serde(default)]
    pub registers: Option<std::collections::BTreeMap<String, i64>>,
    #[serde(default)]
    pub label: Option<String>,
    /// `#rrggbb`, of a led.
    #[serde(default)]
    pub color: Option<String>,
    #[serde(default)]
    pub active_low: bool,
    /// SDL key name (`Space`, `A`, `F1`, `Left Shift`, ...), or a list of them, that press a
    /// button while one of them is held down.
    #[serde(default)]
    pub key: Option<Keys>,
    /// `[column, row]` of its tile, counted from 0. Without one it is placed right of the
    /// previous one (below the grid's width, at the start of the next row).
    #[serde(default)]
    pub position: Option<[usize; 2]>,
    /// `<instance>.<pin>`: an input that tells a pin of another instance its level.
    #[serde(default)]
    pub connect: Option<String>,
    /// Percent an `adc` starts at (of the supply voltage), or a `pwm` (its duty cycle, until a
    /// program sets it up).
    #[serde(default)]
    pub value: Option<f64>,
    /// Resolution of an `adc` in bits.
    #[serde(default)]
    pub bits: Option<u8>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    #[serde(default)]
    columns: Option<usize>,
    #[serde(default)]
    rows: Option<usize>,
    peripherals: Vec<Peripheral>,
}

/// Columns and rows a position can name: the window grows with them.
const MAX_CELL: usize = 32;

/// How a program set a pin up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Input,
    Output,
    OpenDrain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pull {
    None,
    Up,
    Down,
}

#[derive(Clone, Copy, Debug)]
pub struct Pin {
    pub mode: Mode,
    pub pull: Pull,
    /// What the program last wrote.
    pub level: bool,
    /// The level the outside puts on it: what a pressed button or a switch makes of it.
    pub driven: Option<bool>,
}

impl Default for Pin {
    fn default() -> Self {
        Self { mode: Mode::Input, pull: Pull::None, level: false, driven: None }
    }
}

/// Why another instance could not set a pin (`^` commands).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    /// There is no input on the pin.
    NotAnInput,
    /// The pin is an input, but not one that takes that kind of value.
    WrongValue,
}

/// A simulated uart: what a program set up, what went out, and its wire.
pub struct Uart {
    /// Baud rate, 0 until `uart_setup`.
    pub baud: u32,
    /// Whether it sends (has a tx pin), and whether it receives.
    pub tx: bool,
    pub rx: bool,
    /// Bytes sent by the program.
    pub sent: u64,
    pub inbox: crate::uart::SharedInbox,
    wire: Option<crate::uart::Wire>,
}

/// The frequency a pwm pin is set to, and the duty cycle it was given.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pwm {
    /// 0 until `pwm_setup`, and after `pwm_stop`.
    pub frequency: u32,
    /// 0 to 1 of the period.
    pub duty: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct Adc {
    /// What the converter can do.
    pub bits: u8,
    /// What `adc_setup` made of it: none until then.
    pub used: Option<u8>,
    /// Of the supply voltage, 0 to 1.
    pub value: f64,
}

/// The voltages the reference of the converters can be, in millivolts: the supply, the internal
/// one and the external one.
const REFERENCES: [i64; 3] = [3300, 1200, 2500];
/// Resolution of an `adc` that does not say.
const DEFAULT_BITS: u8 = 12;
/// What `uart_write_available` says: the wire takes bytes as fast as they come.
const UART_ROOM: VMAtom = 1024;

/// What the programs and the window share.
pub struct State {
    pub peripherals: Vec<Peripheral>,
    /// For each peripheral: the (column, row) of its tile, and the size of the grid they fill.
    pub cells: Vec<(usize, usize)>,
    pub grid: (usize, usize),
    /// For each periph: pressed or on.
    pub active: Vec<bool>,
    /// For each peripheral: the SDL keycodes that press it, and the ones of them that are held.
    key_codes: Vec<Vec<i32>>,
    key_held: Vec<Vec<i32>>,
    pins: std::collections::BTreeMap<VMAtom, Pin>,
    pwm: std::collections::BTreeMap<VMAtom, Pwm>,
    adc: std::collections::BTreeMap<VMAtom, Adc>,
    adc_reference: usize,
    uart: std::collections::BTreeMap<VMAtom, Uart>,
    /// The i2c buses by number: the speed in kHz a program set up, 0 until then.
    i2c_bus: std::collections::BTreeMap<VMAtom, u32>,
    /// The i2c devices, by the index of their peripheral.
    i2c: std::collections::BTreeMap<usize, crate::i2c::Device>,
    /// Counts what changed, for the window to draw again.
    pub version: u64,
    /// Where the levels of connected inputs are sent to.
    links: Option<std::sync::mpsc::Sender<crate::link::Message>>,
}

pub type Shared = Arc<Mutex<State>>;

pub fn lock(shared: &Shared) -> MutexGuard<'_, State> {
    shared.lock().unwrap_or_else(|e| e.into_inner())
}

/// How often the files of the i2c devices are looked at.
const REGISTER_POLL: std::time::Duration = std::time::Duration::from_millis(250);

/// Watches the register files of the i2c devices for as long as the state lives.
fn watch_registers(shared: &Shared) {
    if lock(shared).i2c.is_empty() {
        return;
    }
    let weak = Arc::downgrade(shared);
    std::thread::spawn(move || {
        while let Some(shared) = weak.upgrade() {
            lock(&shared).poll_registers();
            drop(shared);
            std::thread::sleep(REGISTER_POLL);
        }
    });
}

impl State {
    pub fn parse(text: &str) -> Result<Self, String> {
        let file: File = serde_json::from_str(text).map_err(|e| e.to_string())?;
        if file.peripherals.is_empty() {
            return Err("no peripherals".into());
        }
        for (i, p) in file.peripherals.iter().enumerate() {
            if p.pin < 0 {
                return Err(format!("peripheral {i}: pin {} is not a pin number", p.pin));
            }
            if let Some(keys) = &p.key {
                if p.kind != Kind::Button {
                    return Err(format!("peripheral {i}: only a button has a key"));
                }
                for key in keys.names() {
                    if key_code(key).is_none() && cfg!(feature = "sdl2") {
                        return Err(format!("peripheral {i}: {key:?} is not an SDL key name"));
                    }
                }
            }
            if p.value.is_some() && !matches!(p.kind, Kind::Adc | Kind::Pwm) {
                return Err(format!("peripheral {i}: only a pwm or an adc has a value"));
            }
            if p.bits.is_some() && p.kind != Kind::Adc {
                return Err(format!("peripheral {i}: only an adc has bits"));
            }
            if p.value.is_some_and(|v| !(0.0..=100.0).contains(&v)) {
                return Err(format!("peripheral {i}: value is a percent, 0 to 100"));
            }
            if p.bits.is_some_and(|b| b == 0 || b as u32 >= VMAtom::BITS) {
                return Err(format!("peripheral {i}: bits is 1 to {}", VMAtom::BITS - 1));
            }
            if p.kind != Kind::Uart && (p.tx.is_some() || p.rx.is_some()) {
                return Err(format!("peripheral {i}: only a uart has tx and rx"));
            }
            if p.kind == Kind::Uart {
                if p.tx.is_none() && p.rx.is_none() {
                    return Err(format!("peripheral {i}: a uart needs a tx or an rx pin"));
                }
                if p.tx.is_some() && p.tx == p.rx {
                    return Err(format!("peripheral {i}: tx and rx are the same pin"));
                }
                for pin in [p.tx, p.rx].into_iter().flatten() {
                    if pin < 0 {
                        return Err(format!("peripheral {i}: pin {pin} is not a pin number"));
                    }
                }
            }
            if p.kind != Kind::I2c && (p.sda.is_some() || p.scl.is_some() || p.address.is_some() || p.baudrate.is_some() || p.registers.is_some()) {
                return Err(format!("peripheral {i}: only an i2c has sda, scl, address, baudrate and registers"));
            }
            if p.kind == Kind::I2c {
                match p.address {
                    Some(a) if (0..128).contains(&a) => {}
                    Some(a) => return Err(format!("peripheral {i}: address {a} is not a 7 bit address")),
                    None => return Err(format!("peripheral {i}: an i2c needs an address")),
                }
                if p.baudrate == Some(0) {
                    return Err(format!("peripheral {i}: baudrate is at least 1"));
                }
                if p.sda.is_some() && p.sda == p.scl {
                    return Err(format!("peripheral {i}: sda and scl are the same pin"));
                }
                if p.sda.is_some_and(|p| p < 0) || p.scl.is_some_and(|p| p < 0) {
                    return Err(format!("peripheral {i}: sda and scl are pin numbers"));
                }
                if let Some(registers) = &p.registers {
                    crate::i2c::registers_of(registers.iter().map(|(k, v)| (k.as_str(), *v))).map_err(|e| format!("peripheral {i}: {e}"))?;
                }
                for (o, other) in file.peripherals[..i].iter().enumerate() {
                    if other.kind != Kind::I2c || other.pin != p.pin {
                        continue;
                    }
                    if other.address == p.address {
                        return Err(format!("peripheral {i}: bus {} has a device at 0x{:02x} already (peripheral {o})", p.pin, p.address.unwrap_or(0)));
                    }
                    // the pins are the bus's: devices of it that name them agree
                    if (other.sda.is_some() && p.sda.is_some() && other.sda != p.sda) || (other.scl.is_some() && p.scl.is_some() && other.scl != p.scl) {
                        return Err(format!("peripheral {i}: bus {} has other pins in peripheral {o}", p.pin));
                    }
                }
            }
            if matches!(p.kind, Kind::Uart | Kind::I2c) {
                // a pin is in one place: the pins of a uart or a bus belong to nothing else
                let pins = |q: &Peripheral| -> Vec<VMAtom> {
                    match q.kind {
                        Kind::Uart => [q.tx, q.rx].into_iter().flatten().collect(),
                        Kind::I2c => [q.sda, q.scl].into_iter().flatten().collect(),
                        _ => vec![q.pin],
                    }
                };
                for pin in pins(p) {
                    let taken = file.peripherals.iter().enumerate().any(|(o, other)| o != i && pins(other).contains(&pin) && !(p.kind == Kind::I2c && other.kind == Kind::I2c && p.pin == other.pin));
                    if taken {
                        return Err(format!("peripheral {i}: pin {pin} is used by another peripheral"));
                    }
                }
            }
            if p.kind == Kind::Uart && file.peripherals[..i].iter().any(|o| o.kind == Kind::Uart && o.pin == p.pin) {
                return Err(format!("peripheral {i}: uart {} is there twice", p.pin));
            }
            if let Some(connect) = &p.connect {
                if !(p.kind.is_input() || matches!(p.kind, Kind::Pwm | Kind::Uart)) {
                    return Err(format!("peripheral {i}: only a button, a switch, a pwm or a uart can connect"));
                }
                crate::link::parse(connect).map_err(|e| format!("peripheral {i}: connect {e}"))?;
            }
            if let Some(color) = &p.color {
                if crate::config::parse_rgb(color).is_none() {
                    return Err(format!("peripheral {i}: color {color:?} is not #rrggbb"));
                }
            }
        }
        let count = file.peripherals.len();
        if file.columns == Some(0) || file.rows == Some(0) {
            return Err("columns and rows are at least 1".into());
        }
        // neither needs to be given: one of them gives the other, none makes the grid about square
        let columns = match (file.columns, file.rows) {
            (Some(columns), Some(rows)) if columns * rows < count => {
                return Err(format!("{columns} columns of {rows} rows hold only {} of the {count} peripherals", columns * rows));
            }
            (Some(columns), _) => columns,
            (None, Some(rows)) => count.div_ceil(rows),
            (None, None) => (count as f64).sqrt().ceil() as usize,
        }
        .clamp(1, count);
        let mut cells: Vec<(usize, usize)> = Vec::with_capacity(count);
        for (i, p) in file.peripherals.iter().enumerate() {
            let cell = match (p.position, cells.last()) {
                (Some([column, row]), _) if column >= MAX_CELL || row >= MAX_CELL => {
                    return Err(format!("peripheral {i}: position [{column}, {row}] is out of the grid (up to {})", MAX_CELL - 1));
                }
                (Some([column, row]), _) => (column, row),
                // right of the previous one, or the next row where the grid ends
                (None, Some(&(column, row))) if column + 1 < columns => (column + 1, row),
                (None, Some(&(_, row))) => (0, row + 1),
                (None, None) => (0, 0),
            };
            if let Some(other) = cells.iter().position(|c| *c == cell) {
                return Err(format!("peripheral {i}: its place [{}, {}] is taken by peripheral {other}", cell.0, cell.1));
            }
            cells.push(cell);
        }
        let grid = (cells.iter().map(|c| c.0).max().unwrap_or(0) + 1, cells.iter().map(|c| c.1).max().unwrap_or(0) + 1);
        let key_codes = file.peripherals.iter().map(|p| p.key.as_ref().map_or_else(Vec::new, |keys| keys.names().into_iter().filter_map(key_code).collect())).collect();
        let mut state = Self { active: vec![false; count], key_codes, key_held: vec![Vec::new(); count], peripherals: file.peripherals, cells, grid, pins: Default::default(), pwm: Default::default(), adc: Default::default(), adc_reference: 0, uart: Default::default(), i2c_bus: Default::default(), i2c: Default::default(), version: 1, links: None };
        let pins: Vec<(Kind, VMAtom, Option<f64>, Option<u8>, bool, bool)> = state.peripherals.iter().map(|p| (p.kind, p.pin, p.value, p.bits, p.tx.is_some(), p.rx.is_some())).collect();
        for (kind, pin, value, bits, tx, rx) in pins {
            match kind {
                Kind::Pwm => {
                    // the duty cycle it shows (and tells what is connected) until a program sets it up
                    state.pwm.entry(pin).or_insert(Pwm { frequency: 0, duty: value.unwrap_or(0.0) / 100.0 });
                }
                Kind::Adc => {
                    state.adc.entry(pin).or_insert(Adc { bits: bits.unwrap_or(DEFAULT_BITS), used: None, value: value.unwrap_or(0.0) / 100.0 });
                }
                Kind::I2c => {}
                Kind::Uart => {
                    state.uart.entry(pin).or_insert(Uart { baud: 0, tx, rx, sent: 0, inbox: Default::default(), wire: None });
                }
                _ => {
                    state.pins.entry(pin).or_default();
                }
            }
        }
        for i in 0..count {
            let p = &state.peripherals[i];
            if p.kind == Kind::I2c {
                let registers = p.registers.as_ref().map_or(Ok(Default::default()), |r| crate::i2c::registers_of(r.iter().map(|(k, v)| (k.as_str(), *v)))).map_err(|e| format!("peripheral {i}: {e}"))?;
                let device = crate::i2c::Device::new(p.address.unwrap_or(0) as u8, &registers);
                let pin = p.pin;
                state.i2c_bus.entry(pin).or_insert(0);
                state.i2c.insert(i, device);
            }
        }
        for i in 0..count {
            state.sync_input(i);
        }
        Ok(state)
    }

    /// What `peripherals.json` of the store describes; `Ok(None)` if there is none.
    pub fn load(store: &crate::store::Store) -> Result<Option<Shared>, String> {
        let Some(path) = store.find_file("peripherals.json") else { return Ok(None) };
        let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut state = Self::parse(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        state.start_links(store.conf_dir());
        state.open_wires(store.dir());
        state.open_registers(store.dir());
        let shared = Arc::new(Mutex::new(state));
        watch_registers(&shared);
        Ok(Some(shared))
    }

    /// A button is pressed or let go, a switch put on or off.
    pub fn set_active(&mut self, index: usize, active: bool) {
        if self.peripherals.get(index).is_some_and(|p| p.kind.is_input()) && self.active[index] != active {
            self.active[index] = active;
            self.sync_input(index);
            self.version += 1;
        }
    }

    /// A key went down or up: the buttons it is the key of are pressed or let go. True if there
    /// was one.
    pub fn key(&mut self, code: i32, down: bool) -> bool {
        let mut found = false;
        for i in 0..self.peripherals.len() {
            if self.key_codes[i].contains(&code) {
                found = true;
                // pressed while any of its keys is held
                self.key_held[i].retain(|held| *held != code);
                if down {
                    self.key_held[i].push(code);
                }
                let pressed = !self.key_held[i].is_empty();
                self.set_active(i, pressed);
            }
        }
        found
    }

    /// The window lost the keyboard: buttons held by a key are let go.
    pub fn release_keys(&mut self) {
        for i in 0..self.peripherals.len() {
            if !std::mem::take(&mut self.key_held[i]).is_empty() {
                self.set_active(i, false);
            }
        }
    }

    /// The files of the i2c devices: read, or made.
    fn open_registers(&mut self, dir: &std::path::Path) {
        for (index, device) in self.i2c.iter_mut() {
            device.attach(dir, self.peripherals[*index].pin as i32);
        }
    }

    /// Looks at the files of the devices: true if registers changed.
    fn poll_registers(&mut self) {
        let mut changed = false;
        for device in self.i2c.values_mut() {
            changed |= device.poll();
        }
        if changed {
            self.version += 1;
        }
    }

    /// Makes the sockets of the uarts.
    fn open_wires(&mut self, dir: &std::path::Path) {
        for (port, uart) in self.uart.iter_mut() {
            match crate::uart::Wire::open(dir, *port as i32, uart.inbox.clone(), uart.rx) {
                Ok(wire) => uart.wire = Some(wire),
                Err(e) => log::error!("uart{port}.sock: {e}"),
            }
        }
    }

    /// Starts telling other instances the levels of the connected inputs, those now first.
    fn start_links(&mut self, conf: &std::path::Path) {
        if self.peripherals.iter().any(|p| p.connect.is_some()) {
            self.links = Some(crate::link::start(conf.to_path_buf()));
            for index in 0..self.peripherals.len() {
                self.notify(index);
            }
        }
    }

    /// Tells the instance a peripheral is connected to what it has now: the level of an input, or
    /// the duty cycle and frequency of a pwm.
    fn notify(&self, index: usize) {
        let peripheral = &self.peripherals[index];
        let Some((target, pin)) = peripheral.connect.as_deref().and_then(|c| crate::link::parse(c).ok()) else { return };
        let value = match peripheral.kind {
            Kind::Pwm => {
                let pwm = self.pwm.get(&peripheral.pin).copied().unwrap_or_default();
                crate::link::Value::Pwm { duty: pwm.duty, hz: pwm.frequency }
            }
            kind if kind.is_input() => crate::link::Value::Level(self.pins.get(&peripheral.pin).and_then(|p| p.driven).unwrap_or(false)),
            _ => return,
        };
        if let Some(links) = &self.links {
            let _ = links.send(crate::link::Message { target, pin, value });
        }
    }

    /// The pwm of a pin changed: what is connected to it is told.
    fn notify_pwm(&self, pin: VMAtom) {
        for index in 0..self.peripherals.len() {
            if self.peripherals[index].kind == Kind::Pwm && self.peripherals[index].pin == pin {
                self.notify(index);
            }
        }
    }

    /// Why a `^` command could not be applied.
    fn refusal(&self, pin: VMAtom) -> Refused {
        // an input that does not take this kind of value, or no input at all
        if self.peripherals.iter().any(|p| p.pin == pin && (p.kind.is_input() || p.kind == Kind::Adc)) { Refused::WrongValue } else { Refused::NotAnInput }
    }

    /// "^pwm<pin>=<value>,<hz>" from another instance (`duty` is the value as a part of 2^15, 0 to 1):
    /// the adc of the pin takes the duty cycle as the part of the supply voltage it is at. The
    /// frequency does not matter to it. Refused where the pin is no input, or an input that is
    /// not an adc.
    pub fn set_pwm_input(&mut self, pin: VMAtom, duty: f64) -> Result<(), Refused> {
        if !self.adc.contains_key(&pin) {
            return Err(self.refusal(pin));
        }
        let adc = self.adc.get_mut(&pin).ok_or(Refused::NotAnInput)?;
        let duty = duty.clamp(0.0, 1.0);
        if adc.value != duty {
            adc.value = duty;
            self.version += 1;
        }
        Ok(())
    }

    /// "^<pin>=<level>" from another instance: the level is put on the inputs of the pin, as if
    /// they were pressed or let go. Refused where the pin is no input, or an input that is not
    /// digital (an adc).
    pub fn set_level(&mut self, pin: VMAtom, high: bool) -> Result<(), Refused> {
        let inputs: Vec<usize> = (0..self.peripherals.len()).filter(|i| self.peripherals[*i].pin == pin && self.peripherals[*i].kind.is_input()).collect();
        if inputs.is_empty() {
            return Err(self.refusal(pin));
        }
        for index in inputs {
            let hot = !self.peripherals[index].active_low;
            self.set_active(index, high == hot);
        }
        Ok(())
    }

    /// The level an input periph puts on its pin.
    fn sync_input(&mut self, index: usize) {
        let peripheral = &self.peripherals[index];
        if !peripheral.kind.is_input() {
            return;
        }
        let pin = peripheral.pin;
        // switches and buttons that share a pin: any that is active wins
        let active = self.peripherals.iter().zip(&self.active).any(|(p, a)| p.pin == pin && p.kind.is_input() && *a);
        let (idle, hot) = self.peripherals.iter().find(|p| p.pin == pin && p.kind.is_input()).map_or((false, true), |p| (p.active_low, !p.active_low));
        if let Some(p) = self.pins.get_mut(&pin) {
            p.driven = Some(if active { hot } else { idle });
        }
        for connected in 0..self.peripherals.len() {
            if self.peripherals[connected].pin == pin {
                self.notify(connected);
            }
        }
    }

    /// Whether a led is lit: its pin is driven, to the level that lights it.
    pub fn lit(&self, index: usize) -> bool {
        let peripheral = &self.peripherals[index];
        peripheral.kind == Kind::Led
            && self.pins.get(&peripheral.pin).is_some_and(|p| {
                match p.mode {
                    Mode::Input => false,
                    // open drain only pulls down: a led wired to the supply lights, one to
                    // ground never does
                    Mode::OpenDrain => !p.level && peripheral.active_low,
                    Mode::Output => p.level ^ peripheral.active_low,
                }
            })
    }

    fn pin_mut(&mut self, pin: VMAtom) -> Result<&mut Pin, ()> {
        self.pins.get_mut(&pin).ok_or(())
    }

    pub fn setup(&mut self, pin: VMAtom, mode: VMAtom) -> Result<(), ()> {
        let mode = match mode {
            0 => Mode::Input,
            1 => Mode::Output,
            2 => Mode::OpenDrain,
            _ => return Err(()),
        };
        self.pin_mut(pin)?.mode = mode;
        self.version += 1;
        Ok(())
    }

    pub fn set_pull(&mut self, pin: VMAtom, pull: VMAtom) -> Result<(), ()> {
        let pull = match pull {
            0 => Pull::None,
            1 => Pull::Up,
            2 => Pull::Down,
            _ => return Err(()),
        };
        self.pin_mut(pin)?.pull = pull;
        Ok(())
    }

    pub fn write(&mut self, pin: VMAtom, high: bool) -> Result<(), ()> {
        self.pin_mut(pin)?.level = high;
        self.version += 1;
        Ok(())
    }

    pub fn toggle(&mut self, pin: VMAtom) -> Result<(), ()> {
        let level = self.pin_mut(pin)?.level;
        self.write(pin, !level)
    }

    /// The level on a pin.
    pub fn read(&self, pin: VMAtom) -> Result<bool, ()> {
        let p = self.pins.get(&pin).ok_or(())?;
        let outside = || match (p.driven, p.pull) {
            (Some(level), _) => level,
            (None, Pull::Up) => true,
            (None, _) => false,
        };
        Ok(match p.mode {
            Mode::Input => outside(),
            Mode::Output => p.level,
            // low wins on an open drain pin, high lets go: the outside decides (a pull down
            // is the only thing that keeps it from being high)
            Mode::OpenDrain => p.level && p.driven.unwrap_or(p.pull != Pull::Down),
        })
    }

    /// "^uart<port>=<payload>" from another instance: the bytes arrive at the uart. Refused where
    /// there is no such uart.
    pub fn uart_receive(&mut self, port: VMAtom, bytes: &[u8]) -> Result<(), Refused> {
        let uart = self.uart.get(&port).ok_or(Refused::NotAnInput)?;
        // a uart that has no rx pin takes nothing
        if !uart.rx {
            return Err(Refused::WrongValue);
        }
        crate::uart::lock(&uart.inbox).push(bytes);
        self.version += 1;
        Ok(())
    }

    fn uart_ready(&mut self, port: VMAtom) -> Result<&mut Uart, ()> {
        self.uart.get_mut(&port).filter(|u| u.baud > 0).ok_or(())
    }

    fn uart_rx(&mut self, port: VMAtom) -> Result<&mut Uart, ()> {
        self.uart_ready(port).and_then(|u| if u.rx { Ok(u) } else { Err(()) })
    }

    fn uart_tx(&mut self, port: VMAtom) -> Result<&mut Uart, ()> {
        self.uart_ready(port).and_then(|u| if u.tx { Ok(u) } else { Err(()) })
    }

    /// `uart_setup`: the baud rate is given divided by 10; the config is bits 0-1 data bits,
    /// bits 2-3 parity (0 to 2), bit 4 two stop bits.
    pub fn uart_setup(&mut self, port: VMAtom, baud: VMAtom, config: VMAtom) -> Result<(), ()> {
        if baud <= 0 || !(0..0x20).contains(&config) || (config >> 2) & 3 == 3 {
            return Err(());
        }
        self.uart.get_mut(&port).ok_or(())?.baud = baud as u32 * 10;
        self.version += 1;
        Ok(())
    }

    /// `uart_available`
    pub fn uart_available(&mut self, port: VMAtom) -> Result<VMAtom, ()> {
        let uart = self.uart_rx(port)?;
        let waiting = crate::uart::lock(&uart.inbox).queue.len();
        Ok(waiting.min(VMAtom::MAX as usize) as VMAtom)
    }

    /// Takes up to `max` received bytes.
    pub fn uart_take(&mut self, port: VMAtom, max: usize) -> Result<Vec<u8>, ()> {
        let uart = self.uart_rx(port)?;
        let mut inbox = crate::uart::lock(&uart.inbox);
        let count = max.min(inbox.queue.len());
        let bytes: Vec<u8> = inbox.queue.drain(..count).collect();
        drop(inbox);
        self.version += 1;
        Ok(bytes)
    }

    /// Sends bytes out of the uart: to the clients of its socket, and to what it is connected to.
    pub fn uart_send(&mut self, port: VMAtom, bytes: &[u8]) -> Result<(), ()> {
        if bytes.is_empty() {
            return self.uart_tx(port).map(|_| ());
        }
        let uart = self.uart_tx(port)?;
        uart.sent += bytes.len() as u64;
        if let Some(wire) = &uart.wire {
            wire.send(bytes);
        }
        self.version += 1;
        for p in self.peripherals.iter().filter(|p| p.kind == Kind::Uart && p.pin == port) {
            let Some((target, pin)) = p.connect.as_deref().and_then(|c| crate::link::parse(c).ok()) else { continue };
            if let Some(links) = &self.links {
                let _ = links.send(crate::link::Message { target, pin, value: crate::link::Value::Uart(bytes.to_vec()) });
            }
        }
        Ok(())
    }

    /// What the window shows of a uart: port, baud rate, bytes sent and received.
    pub fn uart_of(&self, index: usize) -> Option<(VMAtom, u32, Option<u64>, Option<u64>)> {
        let p = &self.peripherals[index];
        let uart = self.uart.get(&p.pin).filter(|_| p.kind == Kind::Uart)?;
        Some((p.pin, uart.baud, uart.tx.then_some(uart.sent), uart.rx.then(|| crate::uart::lock(&uart.inbox).received)))
    }

    /// What changed in the state, and what arrived over the wires, for the window to draw again.
    pub fn changes(&self) -> u64 {
        self.version + self.uart.values().map(|u| crate::uart::lock(&u.inbox).received).sum::<u64>()
    }

    /// `i2c_setup`: the bus runs at `speed` kHz from now on.
    pub fn i2c_setup(&mut self, port: VMAtom, speed: VMAtom) -> Result<(), ()> {
        if speed <= 0 {
            return Err(());
        }
        *self.i2c_bus.get_mut(&port).ok_or(())? = speed as u32;
        self.version += 1;
        Ok(())
    }

    /// One transfer to the device at `address`: `write` is sent, then `read` bytes are read after a
    /// repeated start. `Err` is a call a program should not make (a bus that was not set up, an
    /// address that is not 7 bit); the `Ok` is what the bus did: the bytes read, or the status of
    /// the transfer, -1 if nothing acknowledged the address and -3 if the device cannot follow the
    /// speed of the bus.
    pub fn i2c_transfer(&mut self, port: VMAtom, address: VMAtom, write: &[u8], read: usize) -> Result<Result<Vec<u8>, VMAtom>, ()> {
        let speed = *self.i2c_bus.get(&port).filter(|s| **s > 0).ok_or(())?;
        if !(0..128).contains(&address) {
            return Err(());
        }
        let Some((index, device)) = self.i2c.iter_mut().find(|(i, d)| self.peripherals[**i].pin == port && d.address as VMAtom == address) else { return Ok(Err(-1)) };
        if self.peripherals[*index].baudrate.is_some_and(|max| speed as u64 * 1000 > max as u64) {
            return Ok(Err(-3));
        }
        let before = device.changes;
        device.write(write);
        let bytes = device.read(read);
        if device.changes != before {
            self.version += 1;
        }
        Ok(Ok(bytes))
    }

    /// What the window shows of an i2c device: the address and the register changes.
    pub fn i2c_of(&self, index: usize) -> Option<(u8, u64)> {
        self.i2c.get(&index).map(|d| (d.address, d.changes))
    }

    /// `pwm_setup`: the pin outputs at `frequency` Hz with no duty; the frequency it runs at,
    /// 0 if it cannot be reached (the pin stays as it was).
    pub fn pwm_setup(&mut self, pin: VMAtom, frequency: VMAtom) -> Result<VMAtom, ()> {
        let pwm = self.pwm.get_mut(&pin).ok_or(())?;
        if frequency <= 0 {
            return Ok(0);
        }
        *pwm = Pwm { frequency: frequency as u32, duty: 0.0 };
        self.version += 1;
        self.notify_pwm(pin);
        Ok(frequency)
    }

    /// `pwm_duty`: value / max of the period.
    pub fn pwm_duty(&mut self, pin: VMAtom, value: VMAtom, max: VMAtom) -> Result<(), ()> {
        let pwm = self.pwm.get_mut(&pin).filter(|p| p.frequency > 0).ok_or(())?;
        if value < 0 || max <= 0 {
            return Err(());
        }
        pwm.duty = value.min(max) as f64 / max as f64;
        self.version += 1;
        self.notify_pwm(pin);
        Ok(())
    }

    /// `pwm_pulse`: the high time in microseconds.
    pub fn pwm_pulse(&mut self, pin: VMAtom, microseconds: VMAtom) -> Result<(), ()> {
        let pwm = self.pwm.get_mut(&pin).filter(|p| p.frequency > 0).ok_or(())?;
        if microseconds < 0 {
            return Err(());
        }
        pwm.duty = (microseconds as f64 * pwm.frequency as f64 / 1e6).min(1.0);
        self.version += 1;
        self.notify_pwm(pin);
        Ok(())
    }

    /// `pwm_stop`: low, and no frequency.
    pub fn pwm_stop(&mut self, pin: VMAtom) -> Result<(), ()> {
        *self.pwm.get_mut(&pin).ok_or(())? = Pwm::default();
        self.version += 1;
        self.notify_pwm(pin);
        Ok(())
    }

    /// The pwm of a peripheral, for the window.
    pub fn pwm_of(&self, index: usize) -> Option<Pwm> {
        let p = &self.peripherals[index];
        (p.kind == Kind::Pwm).then(|| self.pwm.get(&p.pin).copied()).flatten()
    }

    /// `adc_setup`: the resolution the pin is read at, `bits` or the most it can for 0 (or
    /// more than that).
    pub fn adc_setup(&mut self, pin: VMAtom, bits: VMAtom) -> Result<VMAtom, ()> {
        let adc = self.adc.get_mut(&pin).ok_or(())?;
        if bits < 0 {
            return Err(());
        }
        let used = if bits == 0 { adc.bits } else { (bits.min(adc.bits as VMAtom)) as u8 };
        adc.used = Some(used);
        Ok(used as VMAtom)
    }

    pub fn adc_reference(&mut self, reference: VMAtom) -> Result<(), ()> {
        if !(0..REFERENCES.len() as i64).contains(&(reference as i64)) {
            return Err(());
        }
        self.adc_reference = reference as usize;
        Ok(())
    }

    /// The voltage on the pin in millivolts, and the part of the reference it is, 0 to 1.
    fn adc_voltage(&self, pin: VMAtom) -> Result<(f64, f64, u8), ()> {
        let adc = self.adc.get(&pin).ok_or(())?;
        let used = adc.used.ok_or(())?;
        let millivolts = adc.value * REFERENCES[0] as f64;
        let reference = REFERENCES[self.adc_reference] as f64;
        Ok((millivolts.min(reference), (millivolts / reference).min(1.0), used))
    }

    /// `adc_read`: 0 to 2^bits - 1.
    pub fn adc_read(&self, pin: VMAtom) -> Result<VMAtom, ()> {
        let (_, part, bits) = self.adc_voltage(pin)?;
        Ok((part * ((1u64 << bits) - 1) as f64).round() as VMAtom)
    }

    /// `adc_read_mv`
    pub fn adc_read_mv(&self, pin: VMAtom) -> Result<VMAtom, ()> {
        let (millivolts, ..) = self.adc_voltage(pin)?;
        Ok((millivolts.round() as i64).min(VMAtom::MAX as i64) as VMAtom)
    }

    /// `adc_read_scaled`: 0 to `max`.
    pub fn adc_read_scaled(&self, pin: VMAtom, max: VMAtom) -> Result<VMAtom, ()> {
        let (_, part, _) = self.adc_voltage(pin)?;
        if max <= 0 {
            return Err(());
        }
        Ok((part * max as f64).round() as VMAtom)
    }

    /// The voltage of an adc as a part of the supply, 0 to 1, for the window.
    pub fn adc_of(&self, index: usize) -> Option<f64> {
        let p = &self.peripherals[index];
        (p.kind == Kind::Adc).then(|| self.adc.get(&p.pin).map(|a| a.value)).flatten()
    }

    /// The voltage of an adc is put in (the mouse in the window), 0 to 1 of the supply.
    pub fn set_adc(&mut self, index: usize, value: f64) {
        let p = &self.peripherals[index];
        if p.kind == Kind::Adc {
            if let Some(adc) = self.adc.get_mut(&p.pin) {
                let value = value.clamp(0.0, 1.0);
                if adc.value != value {
                    adc.value = value;
                    self.version += 1;
                }
            }
        }
    }

    /// The pins of a port (`VMAtom::BITS` pins each) that exist, as bits.
    fn port_pins(&self, port: VMAtom) -> Option<(VMAtom, u32)> {
        if port < 0 {
            return None;
        }
        let first = (port as i32).checked_mul(VMAtom::BITS as i32)?;
        let bits = (0..VMAtom::BITS).filter(|bit| self.pins.contains_key(&((first + *bit as i32) as VMAtom))).fold(0u32, |acc, bit| acc | 1 << bit);
        (bits != 0 && first <= VMAtom::MAX as i32).then_some((first as VMAtom, bits))
    }

    pub fn write_mask(&mut self, port: VMAtom, mask: VMAtom, values: VMAtom) -> Result<(), ()> {
        let (first, pins) = self.port_pins(port).ok_or(())?;
        let bits = unsigned(mask) & pins;
        for bit in (0..VMAtom::BITS).filter(|bit| bits & (1 << bit) != 0) {
            self.write(first + bit as VMAtom, unsigned(values) & (1 << bit) != 0)?;
        }
        Ok(())
    }

    pub fn read_mask(&self, port: VMAtom, mask: VMAtom) -> Result<VMAtom, ()> {
        let (first, pins) = self.port_pins(port).ok_or(())?;
        let bits = unsigned(mask) & pins;
        let mut read = 0u32;
        for bit in (0..VMAtom::BITS).filter(|bit| bits & (1 << bit) != 0) {
            if self.read(first + bit as VMAtom)? {
                read |= 1 << bit;
            }
        }
        Ok(read as VMAtom)
    }
}

/// The SDL keycode of a key name.
#[cfg(feature = "sdl2")]
fn key_code(name: &str) -> Option<i32> {
    sdl2::keyboard::Keycode::from_name(name.trim()).map(|key| -> i32 { key.into() })
}

/// Without a window no key is ever pressed.
#[cfg(not(feature = "sdl2"))]
fn key_code(_name: &str) -> Option<i32> {
    None
}

/// The bits of an atom, without sign extension.
pub(crate) fn unsigned(atom: VMAtom) -> u32 {
    atom as u32 & ((1u64 << VMAtom::BITS) - 1) as u32
}

/// What the periph interrupt needs of the peripherals behind it: the simulated ones (`State`), or the real
/// hardware of the machine (`rpi`). Every function is the one of the same name of the interrupt, and an
/// `Err` is a call the program should not make: it ends it with an error.
pub trait Hw {
    fn setup(&mut self, pin: VMAtom, mode: VMAtom) -> Result<(), ()>;
    fn set_pull(&mut self, pin: VMAtom, pull: VMAtom) -> Result<(), ()>;
    fn write(&mut self, pin: VMAtom, high: bool) -> Result<(), ()>;
    fn toggle(&mut self, pin: VMAtom) -> Result<(), ()>;
    fn read(&mut self, pin: VMAtom) -> Result<bool, ()>;
    fn write_mask(&mut self, port: VMAtom, mask: VMAtom, values: VMAtom) -> Result<(), ()>;
    fn read_mask(&mut self, port: VMAtom, mask: VMAtom) -> Result<VMAtom, ()>;
    fn pwm_setup(&mut self, pin: VMAtom, frequency: VMAtom) -> Result<VMAtom, ()>;
    fn pwm_duty(&mut self, pin: VMAtom, value: VMAtom, max: VMAtom) -> Result<(), ()>;
    fn pwm_pulse(&mut self, pin: VMAtom, microseconds: VMAtom) -> Result<(), ()>;
    fn pwm_stop(&mut self, pin: VMAtom) -> Result<(), ()>;
    fn adc_setup(&mut self, pin: VMAtom, bits: VMAtom) -> Result<VMAtom, ()>;
    fn adc_reference(&mut self, reference: VMAtom) -> Result<(), ()>;
    fn adc_read(&mut self, pin: VMAtom) -> Result<VMAtom, ()>;
    fn adc_read_mv(&mut self, pin: VMAtom) -> Result<VMAtom, ()>;
    fn adc_read_scaled(&mut self, pin: VMAtom, max: VMAtom) -> Result<VMAtom, ()>;
    fn uart_setup(&mut self, port: VMAtom, baud: VMAtom, config: VMAtom) -> Result<(), ()>;
    fn uart_available(&mut self, port: VMAtom) -> Result<VMAtom, ()>;
    fn uart_take(&mut self, port: VMAtom, max: usize) -> Result<Vec<u8>, ()>;
    fn uart_send(&mut self, port: VMAtom, bytes: &[u8]) -> Result<(), ()>;
    /// How many bytes `uart_write_available` says fit.
    fn uart_room(&mut self, port: VMAtom) -> Result<VMAtom, ()>;
    fn i2c_setup(&mut self, port: VMAtom, speed: VMAtom) -> Result<(), ()>;
    /// The bytes read, or the negative status of the transfer.
    fn i2c_transfer(&mut self, port: VMAtom, address: VMAtom, write: &[u8], read: usize) -> Result<Result<Vec<u8>, VMAtom>, ()>;
}

impl Hw for State {
    fn setup(&mut self, pin: VMAtom, mode: VMAtom) -> Result<(), ()> { State::setup(self, pin, mode) }
    fn set_pull(&mut self, pin: VMAtom, pull: VMAtom) -> Result<(), ()> { State::set_pull(self, pin, pull) }
    fn write(&mut self, pin: VMAtom, high: bool) -> Result<(), ()> { State::write(self, pin, high) }
    fn toggle(&mut self, pin: VMAtom) -> Result<(), ()> { State::toggle(self, pin) }
    fn read(&mut self, pin: VMAtom) -> Result<bool, ()> { State::read(self, pin) }
    fn write_mask(&mut self, port: VMAtom, mask: VMAtom, values: VMAtom) -> Result<(), ()> { State::write_mask(self, port, mask, values) }
    fn read_mask(&mut self, port: VMAtom, mask: VMAtom) -> Result<VMAtom, ()> { State::read_mask(self, port, mask) }
    fn pwm_setup(&mut self, pin: VMAtom, frequency: VMAtom) -> Result<VMAtom, ()> { State::pwm_setup(self, pin, frequency) }
    fn pwm_duty(&mut self, pin: VMAtom, value: VMAtom, max: VMAtom) -> Result<(), ()> { State::pwm_duty(self, pin, value, max) }
    fn pwm_pulse(&mut self, pin: VMAtom, microseconds: VMAtom) -> Result<(), ()> { State::pwm_pulse(self, pin, microseconds) }
    fn pwm_stop(&mut self, pin: VMAtom) -> Result<(), ()> { State::pwm_stop(self, pin) }
    fn adc_setup(&mut self, pin: VMAtom, bits: VMAtom) -> Result<VMAtom, ()> { State::adc_setup(self, pin, bits) }
    fn adc_reference(&mut self, reference: VMAtom) -> Result<(), ()> { State::adc_reference(self, reference) }
    fn adc_read(&mut self, pin: VMAtom) -> Result<VMAtom, ()> { State::adc_read(self, pin) }
    fn adc_read_mv(&mut self, pin: VMAtom) -> Result<VMAtom, ()> { State::adc_read_mv(self, pin) }
    fn adc_read_scaled(&mut self, pin: VMAtom, max: VMAtom) -> Result<VMAtom, ()> { State::adc_read_scaled(self, pin, max) }
    fn uart_setup(&mut self, port: VMAtom, baud: VMAtom, config: VMAtom) -> Result<(), ()> { State::uart_setup(self, port, baud, config) }
    fn uart_available(&mut self, port: VMAtom) -> Result<VMAtom, ()> { State::uart_available(self, port) }
    fn uart_take(&mut self, port: VMAtom, max: usize) -> Result<Vec<u8>, ()> { State::uart_take(self, port, max) }
    fn uart_send(&mut self, port: VMAtom, bytes: &[u8]) -> Result<(), ()> { State::uart_send(self, port, bytes) }
    fn uart_room(&mut self, port: VMAtom) -> Result<VMAtom, ()> { self.uart_tx(port).map(|_| UART_ROOM) }
    fn i2c_setup(&mut self, port: VMAtom, speed: VMAtom) -> Result<(), ()> { State::i2c_setup(self, port, speed) }
    fn i2c_transfer(&mut self, port: VMAtom, address: VMAtom, write: &[u8], read: usize) -> Result<Result<Vec<u8>, VMAtom>, ()> { State::i2c_transfer(self, port, address, write, read) }
}

/// What a `PeripheralInt` works on.
enum Source {
    Simulated(Shared),
    Hardware(Box<dyn Hw>),
}

/// Takes the peripherals of `$self` as `$state`: locked for the simulated ones, as they are for the hardware.
macro_rules! hw {
    ($self:ident, $state:ident) => {
        let mut guard;
        let $state: &mut dyn Hw = match &mut $self.source {
            Source::Simulated(shared) => {
                guard = lock(shared);
                &mut *guard
            }
            Source::Hardware(hw) => hw.as_mut(),
        };
    };
}

/// The VM's periph interrupt, backed by the simulated peripherals or by real hardware.
pub struct PeripheralInt {
    source: Source,
}

impl PeripheralInt {
    pub fn new(shared: Shared) -> Self {
        Self { source: Source::Simulated(shared) }
    }

    /// The interrupt of real peripherals.
    #[cfg(feature = "rpi")]
    pub fn hardware(hw: Box<dyn Hw>) -> Self {
        Self { source: Source::Hardware(hw) }
    }

    fn pwm(&mut self, vm: &mut VirtMach, op: VMAtom) {
        hw!(self, state);
        let result = match op {
            0 => {
                let (pin, frequency) = (vm.stack_pop(), vm.stack_pop());
                let actual = state.pwm_setup(pin, frequency);
                vm.stack_push(actual.unwrap_or(0));
                actual.map(|_| ())
            }
            1 => {
                let (pin, value, max) = (vm.stack_pop(), vm.stack_pop(), vm.stack_pop());
                state.pwm_duty(pin, value, max)
            }
            2 => {
                let (pin, microseconds) = (vm.stack_pop(), vm.stack_pop());
                state.pwm_pulse(pin, microseconds)
            }
            3 => state.pwm_stop(vm.stack_pop()),
            _ => {
                vm.error = RuntimeError::UnimplementedInterruptFunc(periph::NAME, op + periph::PWM);
                return;
            }
        };
        if result.is_err() {
            vm.error = RuntimeError::InterruptError(periph::NAME, op + periph::PWM, msg::PWM_PIN);
        }
    }

    fn i2c(&mut self, vm: &mut VirtMach, op: VMAtom) {
        hw!(self, state);
        // the result of a transfer as the program sees it: the count of bytes, or a negative status
        let count = |result: Result<Result<Vec<u8>, VMAtom>, ()>, n: usize| result.map(|r| r.map_or_else(|status| status, |_| n as VMAtom));
        let result: Result<(), ()> = (|| {
            match op {
                0 => {
                    let (port, speed) = (vm.stack_pop(), vm.stack_pop());
                    state.i2c_setup(port, speed)
                }
                1 => {
                    let (port, device) = (vm.stack_pop(), vm.stack_pop());
                    let status = count(state.i2c_transfer(port, device, &[], 0), 0);
                    vm.stack_push(status.unwrap_or(0));
                    status.map(|_| ())
                }
                2 => {
                    let (port, device, byte) = (vm.stack_pop(), vm.stack_pop(), vm.stack_pop());
                    let sent = count(state.i2c_transfer(port, device, &[byte as u8], 0), 1);
                    vm.stack_push(sent.unwrap_or(0));
                    sent.map(|_| ())
                }
                3 => {
                    let (port, device) = (vm.stack_pop(), vm.stack_pop());
                    let read = state.i2c_transfer(port, device, &[], 1);
                    vm.stack_push(read.as_ref().ok().map_or(0, |r| r.as_ref().map_or_else(|status| *status, |b| b[0] as VMAtom)));
                    read.map(|_| ())
                }
                4 => {
                    let (port, device, register, byte) = (vm.stack_pop(), vm.stack_pop(), vm.stack_pop(), vm.stack_pop());
                    let sent = count(state.i2c_transfer(port, device, &[register as u8, byte as u8], 0), 2);
                    vm.stack_push(sent.unwrap_or(0));
                    sent.map(|_| ())
                }
                5 => {
                    let (port, device, register) = (vm.stack_pop(), vm.stack_pop(), vm.stack_pop());
                    let read = state.i2c_transfer(port, device, &[register as u8], 1);
                    vm.stack_push(read.as_ref().ok().map_or(0, |r| r.as_ref().map_or_else(|status| *status, |b| b[0] as VMAtom)));
                    read.map(|_| ())
                }
                10 => {
                    let (port, device, address, length) = (vm.stack_pop(), vm.stack_pop(), vm.stack_pop(), vm.stack_pop());
                    if address < 0 || length < 0 || address as usize + length as usize > vm.memory.len() {
                        return Err(());
                    }
                    let bytes: Vec<u8> = vm.memory[address as usize..(address + length) as usize].iter().map(|c| *c as u8).collect();
                    let sent = count(state.i2c_transfer(port, device, &bytes, 0), bytes.len());
                    vm.stack_push(sent.unwrap_or(0));
                    sent.map(|_| ())
                }
                11 => {
                    let (port, device, address, length) = (vm.stack_pop(), vm.stack_pop(), vm.stack_pop(), vm.stack_pop());
                    if address < 0 || length < 0 || address as usize + length as usize > vm.memory.len() {
                        return Err(());
                    }
                    let read = state.i2c_transfer(port, device, &[], length as usize);
                    let pushed = match &read {
                        Ok(Ok(bytes)) => {
                            for (i, b) in bytes.iter().enumerate() {
                                vm.memory[address as usize + i] = *b as VMAtom;
                            }
                            bytes.len() as VMAtom
                        }
                        Ok(Err(status)) => *status,
                        Err(()) => 0,
                    };
                    vm.stack_push(pushed);
                    read.map(|_| ())
                }
                12 => {
                    let (port, device, source, start, length) = (vm.stack_pop(), vm.stack_pop(), vm.stack_pop() as u8, vm.stack_pop(), vm.stack_pop());
                    let bin = vm.get_bin(source).to_vec();
                    if start < 0 || length < 0 || start as usize + length as usize > bin.len() {
                        return Err(());
                    }
                    let bytes = &bin[start as usize..(start + length) as usize];
                    let sent = count(state.i2c_transfer(port, device, bytes, 0), bytes.len());
                    vm.stack_push(sent.unwrap_or(0));
                    sent.map(|_| ())
                }
                13 => {
                    let (port, device, dest, length) = (vm.stack_pop(), vm.stack_pop(), vm.stack_pop() as u8, vm.stack_pop());
                    if length < 0 {
                        return Err(());
                    }
                    let read = state.i2c_transfer(port, device, &[], length as usize);
                    let pushed = match &read {
                        Ok(Ok(bytes)) => {
                            vm.set_bin(dest, bytes);
                            bytes.len() as VMAtom
                        }
                        Ok(Err(status)) => *status,
                        Err(()) => 0,
                    };
                    vm.stack_push(pushed);
                    read.map(|_| ())
                }
                14 => {
                    let (port, device, source, source_length, dest, dest_length) = (vm.stack_pop(), vm.stack_pop(), vm.stack_pop(), vm.stack_pop(), vm.stack_pop(), vm.stack_pop());
                    let memory = vm.memory.len() as i64;
                    if source < 0 || source_length < 0 || dest < 0 || dest_length < 0 || source as i64 + source_length as i64 > memory || dest as i64 + dest_length as i64 > memory {
                        return Err(());
                    }
                    let bytes: Vec<u8> = vm.memory[source as usize..(source + source_length) as usize].iter().map(|c| *c as u8).collect();
                    let read = state.i2c_transfer(port, device, &bytes, dest_length as usize);
                    let pushed = match &read {
                        Ok(Ok(bytes)) => {
                            for (i, b) in bytes.iter().enumerate() {
                                vm.memory[dest as usize + i] = *b as VMAtom;
                            }
                            bytes.len() as VMAtom
                        }
                        Ok(Err(status)) => *status,
                        Err(()) => 0,
                    };
                    vm.stack_push(pushed);
                    read.map(|_| ())
                }
                _ => {
                    vm.error = RuntimeError::UnimplementedInterruptFunc(periph::NAME, op + periph::I2C);
                    Ok(())
                }
            }
        })();
        if result.is_err() {
            vm.error = RuntimeError::InterruptError(periph::NAME, op + periph::I2C, msg::I2C_NOT_READY);
        }
    }

    fn uart(&mut self, vm: &mut VirtMach, op: VMAtom) {
        hw!(self, state);
        let result: Result<(), ()> = (|| {
            match op {
                0 => {
                    let (port, baud, config) = (vm.stack_pop(), vm.stack_pop(), vm.stack_pop());
                    state.uart_setup(port, baud, config)
                }
                1 => {
                    let available = state.uart_available(vm.stack_pop());
                    vm.stack_push(available.unwrap_or(0));
                    available.map(|_| ())
                }
                2 => {
                    let byte = state.uart_take(vm.stack_pop(), 1);
                    vm.stack_push(byte.as_ref().ok().and_then(|b| b.first()).map_or(-1, |b| *b as VMAtom));
                    byte.map(|_| ())
                }
                3 => {
                    let (port, byte) = (vm.stack_pop(), vm.stack_pop());
                    state.uart_send(port, &[byte as u8])
                }
                4 => {
                    let port = vm.stack_pop();
                    let room = state.uart_room(port);
                    vm.stack_push(room.unwrap_or(0));
                    room.map(|_| ())
                }
                10 => {
                    let (port, dest, max) = (vm.stack_pop(), vm.stack_pop() as u8, vm.stack_pop());
                    let bytes = state.uart_take(port, max.max(0) as usize);
                    vm.stack_push(bytes.as_ref().map_or(0, |b| b.len() as VMAtom));
                    if let Ok(bytes) = &bytes {
                        vm.set_bin(dest, bytes);
                    }
                    bytes.map(|_| ())
                }
                11 => {
                    let (port, address, max) = (vm.stack_pop(), vm.stack_pop(), vm.stack_pop());
                    let room = (vm.memory.len() as i64 - address as i64).max(0) as usize;
                    if address < 0 || max < 0 || room < max as usize {
                        return Err(());
                    }
                    let bytes = state.uart_take(port, max as usize);
                    vm.stack_push(bytes.as_ref().map_or(0, |b| b.len() as VMAtom));
                    for (i, b) in bytes.iter().flatten().enumerate() {
                        vm.memory[address as usize + i] = *b as VMAtom;
                    }
                    bytes.map(|_| ())
                }
                12 => {
                    let (port, source, start, length) = (vm.stack_pop(), vm.stack_pop() as u8, vm.stack_pop(), vm.stack_pop());
                    let bytes = vm.get_bin(source).to_vec();
                    if start < 0 || length < 0 || start as usize + length as usize > bytes.len() {
                        return Err(());
                    }
                    let part = &bytes[start as usize..start as usize + length as usize];
                    let sent = state.uart_send(port, part);
                    vm.stack_push(if sent.is_ok() { length } else { 0 });
                    sent
                }
                13 => {
                    let (port, address, length) = (vm.stack_pop(), vm.stack_pop(), vm.stack_pop());
                    if address < 0 || length < 0 || address as usize + length as usize > vm.memory.len() {
                        return Err(());
                    }
                    let bytes: Vec<u8> = vm.memory[address as usize..(address + length) as usize].iter().map(|c| *c as u8).collect();
                    let sent = state.uart_send(port, &bytes);
                    vm.stack_push(if sent.is_ok() { length } else { 0 });
                    sent
                }
                _ => {
                    vm.error = RuntimeError::UnimplementedInterruptFunc(periph::NAME, op + periph::UART);
                    Ok(())
                }
            }
        })();
        if result.is_err() {
            vm.error = RuntimeError::InterruptError(periph::NAME, op + periph::UART, msg::PORT_RANGE);
        }
    }

    fn adc(&mut self, vm: &mut VirtMach, op: VMAtom) {
        hw!(self, state);
        let push = |vm: &mut VirtMach, value: Result<VMAtom, ()>| {
            vm.stack_push(value.unwrap_or(0));
            value.map(|_| ())
        };
        let result = match op {
            0 => {
                let (pin, bits) = (vm.stack_pop(), vm.stack_pop());
                push(vm, state.adc_setup(pin, bits))
            }
            1 => state.adc_reference(vm.stack_pop()),
            2 => {
                let pin = vm.stack_pop();
                push(vm, state.adc_read(pin))
            }
            3 => {
                let pin = vm.stack_pop();
                push(vm, state.adc_read_mv(pin))
            }
            4 => {
                let (pin, max) = (vm.stack_pop(), vm.stack_pop());
                push(vm, state.adc_read_scaled(pin, max))
            }
            _ => {
                vm.error = RuntimeError::UnimplementedInterruptFunc(periph::NAME, op + periph::ADC);
                return;
            }
        };
        if result.is_err() {
            vm.error = RuntimeError::InterruptError(periph::NAME, op + periph::ADC, msg::PIN_RANGE);
        }
    }

    fn gpio(&mut self, vm: &mut VirtMach, op: VMAtom) {
        hw!(self, state);
        let result = match op {
            0 | 1 => {
                let (pin, value) = (vm.stack_pop(), vm.stack_pop());
                if op == 0 { state.setup(pin, value) } else { state.set_pull(pin, value) }
            }
            2 => {
                let (pin, value) = (vm.stack_pop(), vm.stack_pop());
                state.write(pin, value != 0)
            }
            3 => state.write(vm.stack_pop(), true),
            4 => state.write(vm.stack_pop(), false),
            5 => state.toggle(vm.stack_pop()),
            6 => {
                let value = state.read(vm.stack_pop());
                vm.stack_push(value.unwrap_or(false) as VMAtom);
                value.map(|_| ())
            }
            10 => {
                let (port, mask, values) = (vm.stack_pop(), vm.stack_pop(), vm.stack_pop());
                state.write_mask(port, mask, values)
            }
            11 => {
                let (port, mask) = (vm.stack_pop(), vm.stack_pop());
                let value = state.read_mask(port, mask);
                vm.stack_push(value.unwrap_or(0));
                value.map(|_| ())
            }
            _ => {
                vm.error = RuntimeError::UnimplementedInterruptFunc(periph::NAME, op + periph::GPIO);
                return;
            }
        };
        if result.is_err() {
            vm.error = RuntimeError::InterruptError(periph::NAME, op + periph::GPIO, msg::PIN_PORT_RANGE);
        }
    }
}

impl SoftInterrupt for PeripheralInt {
    fn name(&self) -> &str {
        periph::NAME
    }

    fn call(&mut self, vm: &mut VirtMach) {
        let op = vm.stack_pop();
        match op {
            periph::GPIO..periph::PWM => self.gpio(vm, op - periph::GPIO),
            periph::PWM..periph::ADC => self.pwm(vm, op - periph::PWM),
            periph::ADC..periph::UART => self.adc(vm, op - periph::ADC),
            periph::UART..periph::I2C => self.uart(vm, op - periph::UART),
            periph::I2C.. => self.i2c(vm, op - periph::I2C),
            _ => vm.error = RuntimeError::UnimplementedInterruptFunc(periph::NAME, op),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const JSON: &str = r##"{ "columns": 2, "peripherals": [
        { "type": "led", "pin": 4, "label": "Status", "color": "#00ff00" },
        { "type": "button", "pin": 5 },
        { "type": "switch", "pin": 6, "active_low": true },
        { "type": "led", "pin": 20, "active_low": true }
    ] }"##;

    fn state() -> State {
        State::parse(JSON).unwrap()
    }

    #[test]
    fn the_config_is_read() {
        let s = state();
        assert_eq!((s.peripherals.len(), s.grid.0), (4, 2));
        assert_eq!(s.peripherals[0].kind, Kind::Led);
        assert_eq!(s.peripherals[0].label.as_deref(), Some("Status"));
        assert!(s.peripherals[2].active_low);
        // about square without "columns"
        let s = State::parse(r#"{"peripherals":[{"type":"led","pin":1},{"type":"led","pin":2},{"type":"led","pin":3},{"type":"led","pin":4},{"type":"led","pin":5}]}"#).unwrap();
        assert_eq!(s.grid.0, 3);
        // rows give the columns, and the other way round
        let five = |extra: &str| State::parse(&format!(r#"{{{extra}"peripherals":[{{"type":"led","pin":1}},{{"type":"led","pin":2}},{{"type":"led","pin":3}},{{"type":"led","pin":4}},{{"type":"led","pin":5}}]}}"#));
        assert_eq!(five(r#""rows":2,"#).unwrap().grid.0, 3);
        assert_eq!(five(r#""rows":1,"#).unwrap().grid.0, 5);
        assert_eq!(five(r#""columns":4,"#).unwrap().grid.0, 4);
        assert_eq!(five(r#""columns":2,"rows":3,"#).unwrap().grid.0, 2);
        // both have to hold them all, and neither is 0
        assert!(five(r#""columns":2,"rows":2,"#).is_err());
        assert!(five(r#""columns":0,"#).is_err() && five(r#""rows":0,"#).is_err());
    }

    #[test]
    fn peripherals_are_placed_right_of_the_previous_one_unless_they_have_a_position() {
        let led = |extra: &str| format!(r#"{{"type":"led","pin":{extra}}}"#);
        let parse = |columns: &str, items: &[String]| State::parse(&format!(r#"{{{columns}"peripherals":[{}]}}"#, items.join(","))).unwrap();
        // no positions: in order, wrapping at the columns
        let s = parse(r#""columns":2,"#, &[led("1"), led("2"), led("3")]);
        assert_eq!(s.cells, [(0, 0), (1, 0), (0, 1)]);
        assert_eq!(s.grid, (2, 2));
        // one with a position; the next goes right of it, and wraps from there
        let s = parse(r#""columns":3,"#, &[led("1"), led(r#"2,"position":[1,2]"#), led("3"), led("4"), led("5")]);
        assert_eq!(s.cells, [(0, 0), (1, 2), (2, 2), (0, 3), (1, 3)]);
        assert_eq!(s.grid, (3, 4));
        // a position far to the right makes the grid wider; there is no gap to fill
        let s = parse("", &[led(r#"1,"position":[4,0]"#), led("2")]);
        assert_eq!(s.cells[0], (4, 0));
        assert_eq!(s.grid.0, 5);
        // places are not shared, and the grid has a limit
        assert!(State::parse(&format!(r#"{{"peripherals":[{},{}]}}"#, led(r#"1,"position":[0,0]"#), led(r#"2,"position":[0,0]"#))).is_err());
        assert!(State::parse(&format!(r#"{{"peripherals":[{}]}}"#, led(r#"1,"position":[0,32]"#))).is_err());
        assert!(State::parse(&format!(r#"{{"peripherals":[{}]}}"#, led(r#"1,"position":[-1,0]"#))).is_err());
        // placed by the list: the second lands on the first's place
        assert!(State::parse(&format!(r#"{{"columns":2,"peripherals":[{},{},{}]}}"#, led("1"), led("2"), led(r#"3,"position":[1,0]"#))).is_err());
    }

    #[test]
    fn a_bad_config_says_what_is_wrong() {
        for bad in [
            "",
            "{}",
            r#"{"peripherals":[]}"#,
            r#"{"peripherals":[{"type":"motor","pin":1}]}"#,
            r#"{"peripherals":[{"type":"led"}]}"#,
            r#"{"peripherals":[{"type":"led","pin":-1}]}"#,
            r#"{"peripherals":[{"type":"led","pin":1,"colour":"red"}]}"#,
            r#"{"peripherals":[{"type":"led","pin":1,"color":"red"}]}"#,
        ] {
            assert!(State::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn a_led_follows_its_output_pin() {
        let mut s = state();
        assert!(!s.lit(0), "a pin that is no output does not light it");
        s.setup(4, 1).unwrap();
        assert!(!s.lit(0));
        s.write(4, true).unwrap();
        assert!(s.lit(0));
        s.toggle(4).unwrap();
        assert!(!s.lit(0));
        // active low: lit while low
        s.setup(20, 1).unwrap();
        assert!(s.lit(3));
        s.write(20, true).unwrap();
        assert!(!s.lit(3));
        // an output reads back what it was set to
        assert_eq!(s.read(4), Ok(false));
        s.write(4, true).unwrap();
        assert_eq!(s.read(4), Ok(true));
    }

    #[test]
    fn a_button_is_high_while_pressed_and_a_switch_low_when_on() {
        let mut s = state();
        assert_eq!(s.read(5), Ok(false));
        let before = s.version;
        s.set_active(1, true);
        assert_eq!(s.read(5), Ok(true));
        assert!(s.version > before, "the window is told");
        s.set_active(1, false);
        assert_eq!(s.read(5), Ok(false));
        // active low: high while off, low while on
        assert_eq!(s.read(6), Ok(true));
        s.set_active(2, true);
        assert_eq!(s.read(6), Ok(false));
        // a led is not an input
        s.set_active(0, true);
        assert!(!s.active[0]);
    }

    #[cfg(feature = "sdl2")]
    #[test]
    fn a_key_presses_a_button() {
        let s = |json: &str| State::parse(json);
        let mut st = s(r#"{"peripherals":[{"type":"button","pin":5,"key":"Space"},{"type":"button","pin":6,"key":"F1","active_low":true},{"type":"led","pin":7}]}"#).unwrap();
        let space = key_code("Space").unwrap();
        assert!(!st.key(key_code("A").unwrap(), true), "another key");
        assert!(st.key(space, true));
        assert_eq!(st.read(5), Ok(true));
        assert!(st.key(space, false));
        assert_eq!(st.read(5), Ok(false));
        // held by the key, let go when the keyboard is lost
        st.key(key_code("F1").unwrap(), true);
        assert_eq!(st.read(6), Ok(false), "active low: pulled low");
        st.release_keys();
        assert_eq!(st.read(6), Ok(true));
        // names are SDL's, and only buttons have a key
        assert!(key_code("Left Shift").is_some() && key_code(" a ").is_some());
        assert!(s(r#"{"peripherals":[{"type":"button","pin":5,"key":"NoSuchKey"}]}"#).is_err());
        // several keys: any of them presses it, and it stays down until the last is let go
        let mut st = s(r#"{"peripherals":[{"type":"button","pin":5,"key":["Space","Return"]}]}"#).unwrap();
        let (space, enter) = (key_code("Space").unwrap(), key_code("Return").unwrap());
        st.key(space, true);
        st.key(enter, true);
        st.key(space, false);
        assert_eq!(st.read(5), Ok(true), "the other key is still held");
        st.key(enter, false);
        assert_eq!(st.read(5), Ok(false));
        st.key(enter, true);
        st.release_keys();
        assert_eq!(st.read(5), Ok(false));
        assert!(s(r#"{"peripherals":[{"type":"button","pin":5,"key":["Space","NoSuchKey"]}]}"#).is_err());
        assert!(s(r#"{"peripherals":[{"type":"button","pin":5,"key":[]}]}"#).is_ok(), "no keys is no key");
        assert!(s(r#"{"peripherals":[{"type":"switch","pin":5,"key":"A"}]}"#).is_err());
        assert!(s(r#"{"peripherals":[{"type":"led","pin":5,"key":"A"}]}"#).is_err());
    }

    #[test]
    fn unknown_pins_and_modes_are_errors() {
        let mut s = state();
        assert!(s.read(7).is_err() && s.write(7, true).is_err() && s.setup(7, 0).is_err());
        assert!(s.setup(4, 3).is_err() && s.set_pull(4, 3).is_err());
    }

    #[test]
    fn open_drain_only_pulls_down() {
        let mut s = State::parse(r#"{"peripherals":[{"type":"led","pin":3,"active_low":true},{"type":"led","pin":4}]}"#).unwrap();
        s.setup(3, 2).unwrap();
        s.write(3, true).unwrap();
        assert!(!s.lit(0), "high lets go");
        assert_eq!(s.read(3), Ok(true));
        s.write(3, false).unwrap();
        assert!(s.lit(0));
        assert_eq!(s.read(3), Ok(false));
        s.setup(4, 2).unwrap();
        s.write(4, false).unwrap();
        assert!(!s.lit(1), "a led to ground does not light");
    }

    #[test]
    fn a_pull_up_makes_an_idle_input_high() {
        let mut s = State::parse(r#"{"peripherals":[{"type":"led","pin":3}]}"#).unwrap();
        assert_eq!(s.read(3), Ok(false));
        s.set_pull(3, 1).unwrap();
        assert_eq!(s.read(3), Ok(true));
        s.set_pull(3, 2).unwrap();
        assert_eq!(s.read(3), Ok(false));
    }

    #[test]
    fn ports_hold_the_pins_by_bit() {
        let mut s = state();
        s.setup(4, 1).unwrap();
        // with 16 bit atoms port 0 has the pins 0-15: 4, 5 and 6 exist
        s.write_mask(0, 0b0111_0000, 0b0001_0000).unwrap();
        assert_eq!(s.read(4), Ok(true));
        // pins that do not exist are skipped; what is read is the level on the pins: the output
        // as written, the button not pressed (low), the switch (active low) off (high)
        s.write_mask(0, -1, -1).unwrap();
        assert_eq!(s.read_mask(0, -1), Ok(0b0101_0000));
        s.set_active(1, true);
        assert_eq!(s.read_mask(0, 0b0010_0000), Ok(0b0010_0000));
        // port 1 holds pin 20; port 5 nothing
        assert!(s.read_mask(1, -1).is_ok());
        assert!(s.read_mask(5, -1).is_err() && s.write_mask(-1, 1, 1).is_err());
    }

    #[test]
    fn an_input_takes_the_level_another_instance_tells() {
        let mut s = state();
        // pin 5 is a button, pin 6 a switch that is active low, pin 4 a led, 9 is nothing
        assert!(s.set_level(5, true).is_ok());
        assert_eq!(s.read(5), Ok(true));
        assert!(s.set_level(5, false).is_ok());
        assert_eq!(s.read(5), Ok(false));
        // active low: the level on the pin is the level that was told
        assert!(s.set_level(6, false).is_ok());
        assert_eq!(s.read(6), Ok(false));
        assert!(s.set_level(6, true).is_ok());
        assert_eq!(s.read(6), Ok(true));
        assert_eq!(s.set_level(4, true), Err(Refused::NotAnInput), "a led is no input");
        assert_eq!(s.set_level(9, true), Err(Refused::NotAnInput), "no such pin");
    }

    #[test]
    fn connected_inputs_tell_their_level() {
        let json = r#"{"peripherals":[{"type":"button","pin":5,"connect":"512-1.4"},{"type":"switch","pin":6}]}"#;
        let mut s = State::parse(json).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        s.links = Some(tx);
        s.notify(0);
        let m = rx.try_recv().unwrap();
        assert_eq!((m.target.as_str(), m.pin, m.value), ("512-1", 4, crate::link::Value::Level(false)));
        s.set_active(0, true);
        let m = rx.try_recv().unwrap();
        assert_eq!((m.target.as_str(), m.pin, m.value), ("512-1", 4, crate::link::Value::Level(true)));
        // an input without a connection says nothing
        s.set_active(1, true);
        assert!(rx.try_recv().is_err());
        // only inputs connect, and what they name has to be an instance and a pin
        assert!(State::parse(r#"{"peripherals":[{"type":"led","pin":5,"connect":"a.1"}]}"#).is_err());
        assert!(State::parse(r#"{"peripherals":[{"type":"adc","pin":5,"connect":"a.1"}]}"#).is_err());
        assert!(State::parse(r#"{"peripherals":[{"type":"button","pin":5,"connect":"a"}]}"#).is_err());
    }

    const ANALOG: &str = r#"{"peripherals":[
        { "type": "pwm", "pin": 3 },
        { "type": "adc", "pin": 2, "value": 50 },
        { "type": "adc", "pin": 8, "bits": 10 },
        { "type": "led", "pin": 4 }
    ]}"#;

    #[test]
    fn pwm_pins_are_set_up_and_given_a_duty() {
        let mut s = State::parse(ANALOG).unwrap();
        // nothing before the setup, and no such pin
        assert!(s.pwm_duty(3, 1, 2).is_err() && s.pwm_setup(9, 100).is_err() && s.pwm_setup(4, 100).is_err());
        assert_eq!(s.pwm_setup(3, 0), Ok(0), "a frequency that cannot be reached");
        assert_eq!(s.pwm_setup(3, 1000), Ok(1000));
        assert_eq!(s.pwm_of(0), Some(Pwm { frequency: 1000, duty: 0.0 }));
        assert!(s.pwm_duty(3, 191, 255).is_ok());
        assert!((s.pwm_of(0).unwrap().duty - 0.749).abs() < 0.001);
        assert!(s.pwm_duty(3, 5, 2).is_ok());
        assert_eq!(s.pwm_of(0).unwrap().duty, 1.0, "clamped to max");
        assert!(s.pwm_duty(3, -1, 2).is_err() && s.pwm_duty(3, 1, 0).is_err());
        // 1500 microseconds of a 1000 Hz period (1000 microseconds) is the whole period
        assert!(s.pwm_pulse(3, 500).is_ok());
        assert_eq!(s.pwm_of(0).unwrap().duty, 0.5);
        assert!(s.pwm_pulse(3, 1500).is_ok());
        assert_eq!(s.pwm_of(0).unwrap().duty, 1.0);
        assert!(s.pwm_pulse(3, -1).is_err());
        assert!(s.pwm_stop(3).is_ok());
        assert_eq!(s.pwm_of(0), Some(Pwm::default()));
        assert!(s.pwm_duty(3, 1, 2).is_err(), "stopped");
        // the gpio functions do not know a pwm pin
        assert!(s.write(3, true).is_err());
    }

    #[test]
    fn adc_pins_are_read_against_the_reference() {
        let mut s = State::parse(ANALOG).unwrap();
        assert!(s.adc_read(2).is_err() && s.adc_setup(9, 0).is_err() && s.adc_setup(3, 0).is_err(), "set up first, and only adc pins");
        assert_eq!(s.adc_setup(2, 0), Ok(12));
        assert_eq!(s.adc_setup(2, 8), Ok(8));
        assert_eq!(s.adc_setup(2, 14), Ok(12), "no more than the converter can");
        assert_eq!(s.adc_setup(8, 0), Ok(10));
        assert_eq!(s.adc_setup(2, 8), Ok(8));
        // half of the supply
        assert_eq!(s.adc_read(2), Ok(128));
        assert_eq!(s.adc_read_mv(2), Ok(1650));
        assert_eq!(s.adc_read_scaled(2, 100), Ok(50));
        assert!(s.adc_read_scaled(2, 0).is_err());
        // a reference that is below the voltage: full scale, and no more than the reference
        assert!(s.adc_reference(1).is_ok());
        assert_eq!((s.adc_read(2), s.adc_read_mv(2), s.adc_read_scaled(2, 100)), (Ok(255), Ok(1200), Ok(100)));
        assert!(s.adc_reference(3).is_err() && s.adc_reference(-1).is_err());
        assert!(s.adc_reference(0).is_ok());
        // the window puts a new voltage in
        s.set_adc(1, 0.25);
        assert_eq!(s.adc_of(1), Some(0.25));
        assert_eq!(s.adc_read_scaled(2, 100), Ok(25));
        s.set_adc(1, 7.0);
        assert_eq!(s.adc_of(1), Some(1.0));
        assert_eq!(s.adc_of(0), None);
        // values and bits belong to an adc, and have limits
        assert!(State::parse(r#"{"peripherals":[{"type":"button","pin":1,"value":5}]}"#).is_err());
        assert!(State::parse(r#"{"peripherals":[{"type":"adc","pin":1,"value":101}]}"#).is_err());
        assert!(State::parse(r#"{"peripherals":[{"type":"adc","pin":1,"bits":0}]}"#).is_err());
        assert!(State::parse(r#"{"peripherals":[{"type":"adc","pin":1,"bits":16}]}"#).is_err());
    }

    #[test]
    fn a_connected_pwm_tells_its_duty_and_an_adc_takes_it() {
        use crate::link::Value;
        let mut s = State::parse(r#"{"peripherals":[{"type":"pwm","pin":3,"connect":"512-1.2"},{"type":"adc","pin":2}]}"#).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        s.links = Some(tx);
        let next = |rx: &std::sync::mpsc::Receiver<crate::link::Message>| rx.try_recv().map(|m| (m.target, m.pin, m.value));
        s.notify(0);
        assert_eq!(next(&rx), Ok(("512-1".to_string(), 2, Value::Pwm { duty: 0.0, hz: 0 })));
        s.pwm_setup(3, 1000).unwrap();
        assert_eq!(next(&rx), Ok(("512-1".to_string(), 2, Value::Pwm { duty: 0.0, hz: 1000 })));
        s.pwm_duty(3, 1, 4).unwrap();
        assert_eq!(next(&rx), Ok(("512-1".to_string(), 2, Value::Pwm { duty: 0.25, hz: 1000 })));
        s.pwm_pulse(3, 500).unwrap();
        assert_eq!(next(&rx), Ok(("512-1".to_string(), 2, Value::Pwm { duty: 0.5, hz: 1000 })));
        s.pwm_stop(3).unwrap();
        assert_eq!(next(&rx), Ok(("512-1".to_string(), 2, Value::Pwm { duty: 0.0, hz: 0 })));
        // what is told is the voltage of an adc, and nothing else takes it
        assert!(s.set_pwm_input(2, 0.75).is_ok());
        assert_eq!(s.adc_of(1), Some(0.75));
        assert!(s.set_pwm_input(2, 9.0).is_ok());
        assert_eq!(s.adc_of(1), Some(1.0));
        assert_eq!(s.set_pwm_input(3, 0.5), Err(Refused::NotAnInput), "a pwm is no input");
        assert_eq!(s.set_pwm_input(7, 0.5), Err(Refused::NotAnInput));
        // an input that is not an adc, and an adc that is not digital
        let mut s = State::parse(r#"{"peripherals":[{"type":"button","pin":5},{"type":"adc","pin":2}]}"#).unwrap();
        assert_eq!(s.set_pwm_input(5, 0.5), Err(Refused::WrongValue));
        assert_eq!(s.set_level(2, true), Err(Refused::WrongValue));
        assert!(s.set_level(5, true).is_ok() && s.set_pwm_input(2, 0.5).is_ok());
    }

    #[test]
    fn a_pwm_can_start_with_a_duty_cycle() {
        let mut s = State::parse(r#"{"peripherals":[{"type":"pwm","pin":9,"value":50}]}"#).unwrap();
        assert_eq!(s.pwm_of(0), Some(Pwm { frequency: 0, duty: 0.5 }));
        // a program that sets it up starts from 0, as the interrupt says
        assert_eq!(s.pwm_setup(9, 100), Ok(100));
        assert_eq!(s.pwm_of(0), Some(Pwm { frequency: 100, duty: 0.0 }));
        assert!(State::parse(r#"{"peripherals":[{"type":"led","pin":9,"value":50}]}"#).is_err());
        assert!(State::parse(r#"{"peripherals":[{"type":"pwm","pin":9,"bits":8}]}"#).is_err());
    }

    #[test]
    fn a_uart_receives_and_sends_bytes() {
        let mut s = State::parse(r#"{"peripherals":[{"type":"uart","pin":1,"tx":10,"rx":11,"connect":"a.0"},{"type":"adc","pin":2}]}"#).unwrap();
        assert!(s.uart_available(1).is_err() && s.uart_send(1, b"x").is_err(), "set up first");
        assert!(s.uart_setup(1, 0, 0).is_err() && s.uart_setup(1, 11520, 12).is_err() && s.uart_setup(1, 11520, 32).is_err() && s.uart_setup(2, 11520, 0).is_err());
        assert!(s.uart_setup(1, 11520, 0).is_ok());
        assert_eq!(s.uart_of(0), Some((1, 115200, Some(0), Some(0))));
        assert_eq!(s.uart_receive(1, b"abc"), Ok(()));
        assert_eq!(s.uart_receive(0, b"abc"), Err(Refused::NotAnInput));
        assert_eq!(s.uart_available(1), Ok(3));
        assert_eq!(s.uart_take(1, 2), Ok(b"ab".to_vec()));
        assert_eq!(s.uart_take(1, 9), Ok(b"c".to_vec()));
        assert_eq!(s.uart_take(1, 9), Ok(vec![]));
        assert!(s.uart_send(1, b"hello").is_ok());
        assert_eq!(s.uart_of(0), Some((1, 115200, Some(5), Some(3))));
        // one that only sends, and one that only receives
        let mut s = State::parse(r#"{"peripherals":[{"type":"uart","port":0,"tx":4,"connect":"a.0"},{"type":"uart","port":1,"rx":5,"tx":null}]}"#).unwrap();
        s.uart_setup(0, 960, 0).unwrap();
        s.uart_setup(1, 960, 0).unwrap();
        assert_eq!(s.uart_receive(0, b"x"), Err(Refused::WrongValue));
        assert!(s.uart_available(0).is_err() && s.uart_take(0, 1).is_err() && s.uart_send(0, b"x").is_ok());
        assert_eq!(s.uart_receive(1, b"x"), Ok(()));
        assert!(s.uart_send(1, b"x").is_err() && s.uart_tx(1).is_err() && s.uart_available(1) == Ok(1));
        assert_eq!(s.uart_of(0), Some((0, 9600, Some(1), None)));
        assert_eq!(s.uart_of(1), Some((1, 9600, None, Some(1))));
        // it has one of them, and they are pins of its own
        for bad in [r#"{"type":"uart","port":0}"#, r#"{"type":"uart","port":0,"tx":3,"rx":3}"#, r#"{"type":"uart","port":0,"tx":-1}"#, r#"{"type":"led","pin":1,"tx":2}"#, r#"{"type":"uart","port":0,"tx":4},{"type":"led","pin":4}"#, r#"{"type":"uart","port":0,"tx":4},{"type":"uart","port":1,"rx":4}"#] {
            assert!(State::parse(&format!(r#"{{"peripherals":[{bad}]}}"#)).is_err(), "{bad}");
        }
        assert!(State::parse(r#"{"peripherals":[{"type":"uart","pin":1,"tx":3},{"type":"uart","pin":1,"tx":4}]}"#).is_err());
        assert!(State::parse(r#"{"peripherals":[{"type":"uart","pin":1,"tx":3,"value":5}]}"#).is_err());
    }

    #[test]
    fn i2c_devices_answer_on_their_bus() {
        let mut s = State::parse(r#"{"peripherals":[
            { "type": "i2c", "port": 0, "address": 72, "sda": 4, "scl": 5, "registers": { "0": 2, "0x10": 7 } },
            { "type": "i2c", "port": 0, "i2c_address": 80, "baudrate": 100000 },
            { "type": "i2c", "port": 1, "address": 72 },
            { "type": "led", "pin": 9 }
        ]}"#).unwrap();
        assert!(s.i2c_transfer(0, 72, &[], 0).is_err(), "set up first");
        assert!(s.i2c_setup(2, 100).is_err() && s.i2c_setup(0, 0).is_err());
        s.i2c_setup(0, 400).unwrap();
        assert_eq!(s.i2c_transfer(0, 72, &[], 0), Ok(Ok(vec![])), "probe");
        assert_eq!(s.i2c_transfer(0, 73, &[], 0), Ok(Err(-1)));
        assert!(s.i2c_transfer(0, 200, &[], 0).is_err());
        assert_eq!(s.i2c_transfer(0, 72, &[0], 2), Ok(Ok(vec![2, 0])));
        assert_eq!(s.i2c_transfer(0, 72, &[0x10, 9, 8], 0), Ok(Ok(vec![])));
        assert_eq!(s.i2c_transfer(0, 72, &[0x10], 2), Ok(Ok(vec![9, 8])));
        assert_eq!(s.i2c_of(0), Some((72, 2)));
        // the other bus has its own device of that address, and the slow one does not follow 400 kHz
        assert_eq!(s.i2c_transfer(1, 72, &[0], 1), Err(()), "bus 1 is not set up");
        assert_eq!(s.i2c_transfer(0, 80, &[], 0), Ok(Err(-3)));
        s.i2c_setup(0, 100).unwrap();
        assert_eq!(s.i2c_transfer(0, 80, &[], 0), Ok(Ok(vec![])));
        for bad in [
            r#"{"type":"i2c","port":0}"#,
            r#"{"type":"i2c","port":0,"address":128}"#,
            r#"{"type":"i2c","port":0,"address":1,"registers":{"256":1}}"#,
            r#"{"type":"i2c","port":0,"address":1,"registers":{"1":256}}"#,
            r#"{"type":"i2c","port":0,"address":1,"sda":2,"scl":2}"#,
            r#"{"type":"i2c","port":0,"address":1},{"type":"i2c","port":0,"address":1}"#,
            r#"{"type":"i2c","port":0,"address":1,"sda":2},{"type":"i2c","port":0,"address":2,"sda":3}"#,
            r#"{"type":"i2c","port":0,"address":1,"sda":2},{"type":"led","pin":2}"#,
            r#"{"type":"i2c","port":0,"address":1,"sda":2},{"type":"uart","port":0,"tx":2}"#,
            r#"{"type":"led","pin":1,"address":2}"#,
        ] {
            assert!(State::parse(&format!(r#"{{"peripherals":[{bad}]}}"#)).is_err(), "{bad}");
        }
    }
}
