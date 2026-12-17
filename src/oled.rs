//! The OLED output, "#oled": a monochrome OLED panel (SSD1306 or SH1106 controller) on an i2c bus, such as the 128x64 modules of a
//! Raspberry Pi or any other board with i2c. The value of "#oled" is the one of the nodem-esp32, so a command (or the cloud) that
//! configures one configures the other:
//!
//! `<protocol>:<width>:<height>:<x>:<y>[:<rotation>]`, e.g. `ssd1306:128:64:0:0`
//!
//! - `<protocol>`: the controller, `ssd1306` or `sh1106`. An empty value or another name (`off`) is no OLED.
//! - `<width>:<height>`: the panel, one of the sizes the controller is known to drive (SSD1306: 128x64, 128x32, 96x16, 72x40, 64x48,
//!   64x32; SH1106: 128x64).
//! - `<x>:<y>`: where the glass starts in the display RAM of the controller, on top of what the controller has for a panel of that
//!   size (`y` is a multiple of 8): for panels that do not sit where that assumes. What would be past the RAM is cut off.
//! - `<rotation>`: 0 (default), 90, 180 or 270 degrees clockwise. The "oled" entry of "#nodem" maps onto the rotated panel.
//!
//! What the esp32 has fixed by its wiring, the bus and the address of the panel, is the "oled_dev" entry here: `<bus>[:<address>]`,
//! the bus a number (`1` is `/dev/i2c-1`) or the path of an i2c device node, the address `0x3c` (the default, as it is on the
//! esp32) or `0x3d`. By default it is `1:0x3c`.
//!
//! The panel is a plain output like the window and the framebuffer: the image `render` makes of nodem's framebuffer (what the "oled"
//! entry of "#nodem" maps onto it, or the animated border) is made two-colored (a pixel is lit when it is light enough), packed into
//! the pages the controller wants (8 rows by 1 column per byte), and only the pages that changed since the last frame are sent.
//!
//! The i2c bus is behind the [`Bus`] trait: all the driver needs of a machine is to write bytes to an address. `i2cdev`
//! (`/dev/i2c-<n>` of Linux) is the backend there is; a board whose OS has the bus some other way (`/dev/iic*` of the BSDs,
//! a bit-banged one, ...) implements the trait and is added to [`open_bus`], and the rest is the same.

use std::time::{Duration, Instant};

use crate::config::{Colors, Mapping};
use crate::display::{Scratch, render};

pub const OLED_KEY: &str = "oled";
pub const OLED_DEV_KEY: &str = "oled_dev";
pub const OLED_DEV_DEFAULT: &str = "1:0x3c";

/// The controllers a panel can have.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Chip {
    Ssd1306,
    Sh1106,
}

impl Chip {
    fn name(self) -> &'static str {
        match self {
            Self::Ssd1306 => "ssd1306",
            Self::Sh1106 => "sh1106",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        [Self::Ssd1306, Self::Sh1106].into_iter().find(|chip| chip.name() == name)
    }

    /// The panel sizes (width, height) the controller is known to drive.
    fn sizes(self) -> &'static [(u8, u8)] {
        match self {
            Self::Ssd1306 => &[(128, 64), (128, 32), (96, 16), (72, 40), (64, 48), (64, 32)],
            Self::Sh1106 => &[(128, 64)],
        }
    }

    /// The display RAM in pixels (columns, rows).
    fn ram_size(self) -> (u8, u8) {
        match self {
            Self::Ssd1306 => (128, 64),
            Self::Sh1106 => (132, 64),
        }
    }

    /// Where the glass of a panel of that size usually starts in the RAM (columns, rows).
    fn ram_offset(self, width: u8, height: u8) -> (u8, u8) {
        match self {
            Self::Ssd1306 => match (width, height) {
                (72, 40) => (28, 0),
                (64, 48) | (64, 32) => (32, 0),
                _ => (0, 0),
            },
            // a 128 column panel is in the middle of the 132 columns
            Self::Sh1106 => ((self.ram_size().0 - width) / 2, 0),
        }
    }

    /// The commands that start the controller, as one write.
    fn init_commands(self, width: u8, height: u8) -> Vec<u8> {
        let mut buf = vec![CONTROL_COMMANDS];
        match self {
            Self::Ssd1306 => {
                // the other COM pin layout for the panels wired for 64 rows, sequential for the 32 and 16 row ones
                let com_pins = if matches!((width, height), (128, 32) | (96, 16)) { 0x02 } else { 0x12 };
                buf.extend_from_slice(&[0xAE, 0xD5, 0x80, 0xA8, height - 1, 0xD3, 0x00, 0x40, 0x8D, 0x14, 0x20, 0x00, 0xDA, com_pins]);
                if (width, height) == (72, 40) {
                    // the internal current reference, at 240 uA
                    buf.extend_from_slice(&[0xAD, 0x30]);
                }
                buf.extend_from_slice(&[0xA1, 0xC8, 0xD9, 0x21, 0x81, 0x5F, 0xDB, 0x40, 0xA4, 0xA6, 0x2E, 0xAF]);
            }
            Self::Sh1106 => buf.extend_from_slice(&[
                0xAE, 0xD5, 0x80, 0xA8, height - 1, 0xD3, 0x00, 0x40, 0xAD, 0x8B, 0x32, 0xDA, 0x12, 0xA1, 0xC8, 0xD9, 0x22, 0x81, 0x80, 0xDB, 0x35, 0xA4, 0xA6, 0xAF,
            ]),
        }
        buf
    }

    /// What points the RAM at page `page` of `area` and switches to data: the bytes of the page (a column each, the top row in bit 0)
    /// follow it in the same write.
    fn segment_header(self, area: &Area, page: u8) -> Vec<u8> {
        let page = area.page + page;
        let mut buf = Vec::new();
        match self {
            // a window of one page
            Self::Ssd1306 => {
                for byte in [0x21, area.col, area.col + area.cols - 1, 0x22, page, page] {
                    buf.extend_from_slice(&[CONTROL_COMMAND, byte]);
                }
            }
            // page addressing only: the page, and the column in two nibbles
            Self::Sh1106 => {
                for byte in [0xB0 | page, area.col & 0x0F, 0x10 | (area.col >> 4)] {
                    buf.extend_from_slice(&[CONTROL_COMMAND, byte]);
                }
            }
        }
        buf.push(CONTROL_DATA);
        buf
    }
}

/// The control bytes of the controllers: commands follow, or one command and a control byte after it, or data follows (to the end).
const CONTROL_COMMANDS: u8 = 0x00;
const CONTROL_COMMAND: u8 = 0x80;
const CONTROL_DATA: u8 = 0x40;

/// A rectangle of display RAM, in columns and whole pages.
#[derive(Clone, Copy, Debug)]
struct Area {
    col: u8,
    page: u8,
    cols: u8,
    pages: u8,
}

/// The value of "#oled", see the top of this file.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct OledConfig {
    pub chip: Chip,
    pub width: u8,
    pub height: u8,
    pub x: u16,
    pub y: u16,
    pub rotation: u16,
}

impl OledConfig {
    /// `Ok(None)`: no OLED (an empty value, or one that is not a controller); `Err`: a known controller with a malformed value.
    pub fn parse(s: &str) -> Result<Option<Self>, ()> {
        let mut fields = s.trim().split(':').map(str::trim);
        let Some(chip) = fields.next().and_then(Chip::from_name) else { return Ok(None) };
        fn number<'a>(fields: &mut impl Iterator<Item = &'a str>) -> Result<u16, ()> {
            fields.next().ok_or(())?.parse().map_err(|_| ())
        }
        let width = u8::try_from(number(&mut fields)?).map_err(|_| ())?;
        let height = u8::try_from(number(&mut fields)?).map_err(|_| ())?;
        let (x, y) = (number(&mut fields)?, number(&mut fields)?);
        let rotation = match fields.next() {
            Some(r) => r.parse().map_err(|_| ())?,
            None => 0,
        };
        if fields.next().is_some() {
            return Err(());
        }
        let (ram_cols, ram_rows) = chip.ram_size();
        if !chip.sizes().contains(&(width, height)) || x >= ram_cols as u16 || y >= ram_rows as u16 || y % 8 != 0 || ![0, 90, 180, 270].contains(&rotation) {
            return Err(());
        }
        Ok(Some(Self { chip, width, height, x, y, rotation }))
    }

    /// The rotation is only there when there is one.
    pub fn format(&self) -> String {
        let mut s = format!("{}:{}:{}:{}:{}", self.chip.name(), self.width, self.height, self.x, self.y);
        if self.rotation != 0 {
            s += &format!(":{}", self.rotation);
        }
        s
    }

    /// The size of the panel as the picture sees it: turned by the rotation.
    pub fn rotated_size(&self) -> (u16, u16) {
        let (w, h) = (self.width as u16, self.height as u16);
        if self.rotation % 180 == 90 { (h, w) } else { (w, h) }
    }

    /// The part of the display RAM the panel is in: the offset of the controller for this size and the one of the config, cut off at the
    /// edge of the RAM.
    fn area(&self) -> Area {
        let (ram_cols, ram_rows) = self.chip.ram_size();
        let (off_x, off_y) = self.chip.ram_offset(self.width, self.height);
        let col = off_x.saturating_add(self.x as u8);
        let row = off_y.saturating_add(self.y as u8);
        Area { col, page: row / 8, cols: self.width.min(ram_cols.saturating_sub(col)), pages: self.height.min(ram_rows.saturating_sub(row)) / 8 }
    }

    /// The place in the (rotated) picture of the panel pixel (px, py).
    fn source(&self, px: usize, py: usize) -> (usize, usize) {
        let (w, h) = (self.width as usize, self.height as usize);
        match self.rotation {
            90 => (py, w - 1 - px),
            180 => (w - 1 - px, h - 1 - py),
            270 => (h - 1 - py, px),
            _ => (px, py),
        }
    }
}

/// Where the panel is: "oled_dev", `<bus>[:<address>]`.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct OledDevice {
    pub bus: OledBus,
    pub address: u8,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum OledBus {
    Number(u32),
    Path(String),
}

impl OledDevice {
    pub fn parse(s: &str) -> Option<Self> {
        let mut parts = s.trim().split(':');
        let bus = parts.next()?.trim();
        let bus = if bus.starts_with('/') { OledBus::Path(bus.to_string()) } else { OledBus::Number(bus.parse().ok()?) };
        let address = match parts.next().map(str::trim) {
            None => 0x3C,
            Some(a) => match a.strip_prefix("0x") {
                Some(hex) => u8::from_str_radix(hex, 16).ok()?,
                None => a.parse().ok()?,
            },
        };
        (parts.next().is_none() && (0x08..=0x77).contains(&address)).then_some(Self { bus, address })
    }

    pub fn format(&self) -> String {
        let bus = match &self.bus {
            OledBus::Number(n) => n.to_string(),
            OledBus::Path(p) => p.clone(),
        };
        format!("{bus}:{:#04x}", self.address)
    }
}

/// An i2c bus the display is on: the controller of it, as far as the display is concerned.
pub trait Bus {
    /// Writes `bytes` to the device at the 7 bit `address`, as one transfer.
    fn write(&mut self, address: u8, bytes: &[u8]) -> Result<(), String>;
}

/// The i2c-dev nodes of Linux.
#[cfg(target_os = "linux")]
impl Bus for crate::i2cdev::Bus {
    fn write(&mut self, address: u8, bytes: &[u8]) -> Result<(), String> {
        self.transfer(address as u16, bytes, 0).map(|_| ()).map_err(|errno| format!("i2c write to 0x{address:02x}: {}", std::io::Error::from_raw_os_error(errno)))
    }
}

/// The bus a configuration names.
pub fn open_bus(bus: &OledBus) -> Result<Box<dyn Bus>, String> {
    #[cfg(target_os = "linux")]
    {
        let opened = match bus {
            OledBus::Number(n) => crate::i2cdev::Bus::open(*n as i32).map_err(|e| format!("/dev/i2c-{n}: {e}")),
            OledBus::Path(path) => crate::i2cdev::Bus::open_path(path).map_err(|e| format!("{path}: {e}")),
        };
        opened.map(|bus| Box::new(bus) as Box<dyn Bus>).map_err(|e| format!("{e} (is i2c on, and i2c-dev in the kernel?)"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = bus;
        Err("there is no i2c bus backend for this platform (implement oled::Bus for it)".into())
    }
}

/// A frame is sent at most this often: a full one is about 1 KB, which takes an i2c bus of 400 kHz some 25 ms.
const MIN_INTERVAL: Duration = Duration::from_millis(30);
/// The luminance (0..=255) from which on a pixel is lit.
const THRESHOLD: u32 = 128;
/// Two colors, whatever colors the client keeps for the window: the border has to be lit.
const COLORS: Colors = Colors { background: [0, 0, 0], dots: [255, 255, 255] };

pub struct OledOutput {
    bus: Box<dyn Bus>,
    target: (OledConfig, OledDevice),
    area: Area,
    scratch: Scratch,
    /// The RGB24 image of the frame, in the rotated size of the panel.
    image: Vec<u8>,
    /// The pages of the area as the controller wants them: `area.cols` bytes of 8 rows each, page after page.
    pages: Vec<u8>,
    /// What the panel has; empty when that is not known.
    shown: Vec<u8>,
    last_sent: Option<Instant>,
}

impl OledOutput {
    /// Opens the bus and starts the display.
    pub fn open(config: &OledConfig, device: &OledDevice) -> Result<Self, String> {
        Self::with_bus(config, device, open_bus(&device.bus)?)
    }

    /// Starts the display on a bus.
    pub fn with_bus(config: &OledConfig, device: &OledDevice, bus: Box<dyn Bus>) -> Result<Self, String> {
        let mut out = Self { bus, target: (*config, device.clone()), area: config.area(), scratch: Scratch::default(), image: Vec::new(), pages: Vec::new(), shown: Vec::new(), last_sent: None };
        let init = config.chip.init_commands(config.width, config.height);
        out.bus.write(device.address, &init)?;
        log::info!("oled output: {} on i2c {}", config.format(), device.format());
        Ok(out)
    }

    /// The panel size.
    pub fn size(&self) -> (u16, u16) {
        (self.target.0.width as u16, self.target.0.height as u16)
    }

    /// Whether this is what the config asks for.
    #[allow(dead_code)]
    pub fn is_for(&self, config: &OledConfig, device: &OledDevice) -> bool {
        self.target.0 == *config && self.target.1 == *device
    }

    /// Shows the frame; `mapping` is the "oled" entry of "#nodem", `phase` animates the border of an output with none.
    /// Whether anything was sent to the panel; an error is a panel that does not answer (the output is then opened again).
    pub fn present(&mut self, fb: &[u8], fb_w: u16, fb_h: u16, mapping: Option<Mapping>, phase: u32) -> Result<bool, String> {
        if self.last_sent.is_some_and(|at| at.elapsed() < MIN_INTERVAL) {
            return Ok(false);
        }
        let config = self.target.0;
        let (rw, _) = config.rotated_size();
        render(fb, fb_w, fb_h, mapping, config.rotated_size(), phase, &COLORS, COLORS.background, &mut self.scratch, &mut self.image);
        // the pages of the area: a column is 8 rows of the panel
        let area = self.area;
        self.pages.clear();
        for page in 0..area.pages as usize {
            for col in 0..area.cols as usize {
                let mut byte = 0u8;
                for bit in 0..8 {
                    let (sx, sy) = config.source(col, page * 8 + bit);
                    let at = (sy * rw as usize + sx) * 3;
                    let [r, g, b] = [self.image[at] as u32, self.image[at + 1] as u32, self.image[at + 2] as u32];
                    if (r * 299 + g * 587 + b * 114) / 1000 >= THRESHOLD {
                        byte |= 1 << bit;
                    }
                }
                self.pages.push(byte);
            }
        }
        let page_len = area.cols as usize;
        let known = self.shown.len() == self.pages.len();
        let mut sent = false;
        for page in 0..area.pages as usize {
            let data = &self.pages[page * page_len..][..page_len];
            if known && self.shown[page * page_len..][..page_len] == *data {
                continue;
            }
            // the page and column to write at, then the page itself: one transfer
            let mut out = config.chip.segment_header(&area, page as u8);
            out.extend_from_slice(data);
            if let Err(e) = self.bus.write(self.target.1.address, &out) {
                self.shown.clear();
                return Err(e);
            }
            sent = true;
        }
        self.shown.clear();
        self.shown.extend_from_slice(&self.pages);
        if sent {
            self.last_sent = Some(Instant::now());
        }
        Ok(sent)
    }
}

impl Drop for OledOutput {
    /// A panel that is left lit keeps the last image and ages: it is switched off.
    fn drop(&mut self) {
        let _ = self.bus.write(self.target.1.address, &[CONTROL_COMMANDS, 0xAE]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::framebuffer_size;
    use nodem_rs::surface::Surface;
    use nodem_rs::{Color, Point};
    use std::cell::RefCell;
    use std::rc::Rc;

    type Log = Rc<RefCell<Vec<(u8, Vec<u8>)>>>;

    /// A bus that keeps what is written to it.
    struct Recorder(Log);

    impl Bus for Recorder {
        fn write(&mut self, address: u8, bytes: &[u8]) -> Result<(), String> {
            self.0.borrow_mut().push((address, bytes.to_vec()));
            Ok(())
        }
    }

    struct Broken;

    impl Bus for Broken {
        fn write(&mut self, _: u8, _: &[u8]) -> Result<(), String> {
            Err("no answer".into())
        }
    }

    fn open(config: &str) -> (OledOutput, Log) {
        let log = Log::default();
        let config = OledConfig::parse(config).unwrap().unwrap();
        (OledOutput::with_bus(&config, &OledDevice::parse("1").unwrap(), Box::new(Recorder(log.clone()))).unwrap(), log)
    }

    /// A frame with white pixels where asked, and a dim one at (4, 2).
    fn frame(w: u16, h: u16, white: &[(i16, i16)]) -> Vec<u8> {
        let mut fb = vec![0u8; framebuffer_size(w, h)];
        let surface = Surface::new(std::ptr::slice_from_raw_parts_mut(fb.as_mut_ptr(), fb.len()), w, h);
        for (x, y) in white {
            surface.draw_pixel(Point { x: *x, y: *y }, Color::from_rgb(255, 255, 255));
        }
        surface.draw_pixel(Point { x: 4, y: 2 }, Color::from_rgb(60, 60, 60));
        fb
    }

    const WHOLE: Option<Mapping> = Some(Mapping { x: 0, y: 0, scale_x: 1, scale_y: 1 });

    #[test]
    fn the_value_of_the_firmware_is_understood() {
        let c = OledConfig::parse("ssd1306:128:64:0:0").unwrap().unwrap();
        assert_eq!((c.chip, c.width, c.height, c.x, c.y, c.rotation), (Chip::Ssd1306, 128, 64, 0, 0, 0));
        assert_eq!(c.format(), "ssd1306:128:64:0:0", "no rotation is not written");
        let c = OledConfig::parse("sh1106:128:64:2:8:90").unwrap().unwrap();
        assert_eq!((c.chip, c.x, c.y, c.rotation), (Chip::Sh1106, 2, 8, 90));
        assert_eq!(OledConfig::parse(&c.format()), Ok(Some(c)));
        assert_eq!(c.rotated_size(), (64, 128));
        // nothing, or something that is no controller, is no OLED
        for none in ["", "off", "st7789:128:64:0:0", "1:0x3c"] {
            assert_eq!(OledConfig::parse(none), Ok(None), "{none:?}");
        }
        // a controller with a wrong value is malformed
        for bad in ["ssd1306", "ssd1306:128:64", "ssd1306:128:64:0", "ssd1306:100:64:0:0", "sh1106:128:32:0:0", "ssd1306:128:64:0:4", "ssd1306:128:64:128:0", "ssd1306:128:64:0:64", "ssd1306:128:64:0:0:45", "ssd1306:128:64:0:0:90:1", "ssd1306:x:64:0:0"] {
            assert_eq!(OledConfig::parse(bad), Err(()), "{bad:?}");
        }
        for size in ["128:32", "96:16", "72:40", "64:48", "64:32"] {
            assert!(OledConfig::parse(&format!("ssd1306:{size}:0:0")).unwrap().is_some(), "{size}");
        }
    }

    #[test]
    fn the_device_is_a_bus_and_an_address() {
        let d = OledDevice::parse("1").unwrap();
        assert_eq!((d.bus.clone(), d.address), (OledBus::Number(1), 0x3C));
        assert_eq!(d.format(), "1:0x3c");
        assert_eq!(OledDevice::parse("/dev/i2c-3:0x3d").unwrap().bus, OledBus::Path("/dev/i2c-3".into()));
        assert_eq!(OledDevice::parse("1:61").unwrap().address, 61);
        for bad in ["", "x", "1:0x80", "1:0x3c:1"] {
            assert!(OledDevice::parse(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn the_controller_is_started_with_the_rows_of_the_panel() {
        let (_oled, log) = open("ssd1306:128:32:0:0");
        let log = log.borrow();
        assert_eq!(log.len(), 1, "one write");
        let (address, init) = &log[0];
        assert_eq!(*address, 0x3C);
        assert_eq!(init[0], CONTROL_COMMANDS);
        assert_eq!(init[1], 0xAE);
        let has = |seq: &[u8]| init.windows(seq.len()).any(|w| w == seq);
        assert!(has(&[0xA8, 31]), "32 rows");
        assert!(has(&[0xDA, 0x02]), "the COM pins of a 32 row panel");
        assert!(has(&[0x8D, 0x14]), "the charge pump of an SSD1306");
        assert_eq!(*init.last().unwrap(), 0xAF);
        let (_oled, log) = open("sh1106:128:64:0:0");
        assert!(log.borrow()[0].1.windows(2).any(|w| w == [0xAD, 0x8B]), "the DC-DC of an SH1106");
        let (_oled, log) = open("ssd1306:72:40:0:0");
        assert!(log.borrow()[0].1.windows(2).any(|w| w == [0xAD, 0x30]), "the current reference of a 72x40");
    }

    #[test]
    fn a_page_is_one_transfer_and_only_what_changed_is_sent() {
        let (mut oled, log) = open("ssd1306:64:32:0:0");
        let started = log.borrow().len();
        assert_eq!(oled.present(&frame(64, 32, &[(3, 2)]), 64, 32, WHOLE, 0), Ok(true));
        {
            let log = log.borrow();
            // the 4 pages of a 32 row panel (a 64x32 one starts at column 32 of the RAM)
            assert_eq!(log.len() - started, 4);
            let first = &log[started].1;
            assert_eq!(&first[..13], [0x80, 0x21, 0x80, 32, 0x80, 95, 0x80, 0x22, 0x80, 0, 0x80, 0, CONTROL_DATA]);
            assert_eq!(first.len(), 13 + 64);
            // (3, 2) is lit, the dim (4, 2) is not
            assert_eq!(first[13 + 3], 1 << 2);
            assert_eq!(first[13 + 4], 0);
            assert_eq!(log[started + 3].1[9], 3, "the last page");
        }
        // the same frame later sends nothing
        std::thread::sleep(MIN_INTERVAL + Duration::from_millis(5));
        let count = log.borrow().len();
        assert_eq!(oled.present(&frame(64, 32, &[(3, 2)]), 64, 32, WHOLE, 0), Ok(false));
        assert_eq!(log.borrow().len(), count);
        // a pixel more in the first page sends that page only
        std::thread::sleep(MIN_INTERVAL + Duration::from_millis(5));
        assert_eq!(oled.present(&frame(64, 32, &[(3, 2), (9, 5)]), 64, 32, WHOLE, 0), Ok(true));
        assert_eq!(log.borrow().len(), count + 1);
        assert_eq!(log.borrow()[count].1[9], 0);
    }

    #[test]
    fn frames_come_at_most_so_often() {
        let (mut oled, log) = open("ssd1306:128:64:0:0");
        assert_eq!(oled.present(&frame(128, 64, &[(3, 2)]), 128, 64, WHOLE, 0), Ok(true));
        let count = log.borrow().len();
        assert_eq!(oled.present(&frame(128, 64, &[(5, 5)]), 128, 64, WHOLE, 0), Ok(false), "too soon");
        assert_eq!(log.borrow().len(), count);
    }

    #[test]
    fn an_sh1106_panel_is_in_the_middle_of_its_ram_and_the_offset_comes_on_top() {
        let (mut oled, log) = open("sh1106:128:64:0:0");
        let started = log.borrow().len();
        oled.present(&frame(128, 64, &[(0, 0)]), 128, 64, WHOLE, 0).unwrap();
        // column 2: low nibble 2, high nibble 0
        assert_eq!(&log.borrow()[started].1[..7], [CONTROL_COMMAND, 0xB0, CONTROL_COMMAND, 0x02, CONTROL_COMMAND, 0x10, CONTROL_DATA]);
        // x 4 on top: column 6 and two columns less, as the RAM ends at 132
        let (mut oled, log) = open("sh1106:128:64:4:0");
        let started = log.borrow().len();
        oled.present(&frame(128, 64, &[(0, 0)]), 128, 64, WHOLE, 0).unwrap();
        let first = log.borrow()[started].1.clone();
        assert_eq!(first[3], 0x06);
        assert_eq!(first.len(), 7 + 126);
        // y 8: the first page is the second one of the RAM, and the last one is cut off
        let (mut oled, log) = open("sh1106:128:64:0:8");
        let started = log.borrow().len();
        oled.present(&frame(128, 64, &[]), 128, 64, WHOLE, 0).unwrap();
        assert_eq!(log.borrow()[started].1[1], 0xB1);
        assert_eq!(log.borrow().len() - started, 7);
    }

    #[test]
    fn the_picture_is_turned_by_the_rotation() {
        let c = OledConfig::parse("ssd1306:128:64:0:0:90").unwrap().unwrap();
        assert_eq!(c.rotated_size(), (64, 128));
        // the picture is 64 x 128: the top left of the panel is its bottom left
        assert_eq!(c.source(0, 0), (0, 127));
        assert_eq!(c.source(127, 63), (63, 0));
        let c = OledConfig::parse("ssd1306:128:64:0:0:180").unwrap().unwrap();
        assert_eq!(c.source(0, 0), (127, 63));
        let c = OledConfig::parse("ssd1306:128:64:0:0:270").unwrap().unwrap();
        assert_eq!(c.source(0, 0), (63, 0));
        // a frame the size of the rotated panel is shown: the top right pixel of the picture is panel pixel (0, 0) at 270
        let (mut oled, log) = open("ssd1306:128:64:0:0:270");
        let started = log.borrow().len();
        oled.present(&frame(64, 128, &[(63, 0)]), 64, 128, WHOLE, 0).unwrap();
        assert_eq!(log.borrow()[started].1[13] & 1, 1);
    }

    #[test]
    fn an_output_without_a_mapping_shows_a_lit_border() {
        let (mut oled, log) = open("ssd1306:64:32:0:0");
        let started = log.borrow().len();
        oled.present(&frame(64, 32, &[]), 64, 32, None, 0).unwrap();
        let page = log.borrow()[started].1.clone();
        // phase 0: the first two pixels along the top edge are lit (and the dim grey of the frame is not drawn at all)
        assert_eq!(page[13] & 1, 1);
        assert_eq!(page[13 + 1] & 1, 1);
        assert_eq!(page[13 + 2] & 1, 0);
        // the middle of the panel is dark
        assert_eq!(page[13 + 8] & 0b0111_1110, 0, "inside the border");
    }

    #[test]
    fn a_panel_that_does_not_answer_is_an_error() {
        let config = OledConfig::parse("ssd1306:128:64:0:0").unwrap().unwrap();
        assert!(OledOutput::with_bus(&config, &OledDevice::parse("1").unwrap(), Box::new(Broken)).is_err());
    }

    #[test]
    fn it_is_switched_off_when_it_is_closed() {
        let (oled, log) = open("ssd1306:128:64:0:0");
        drop(oled);
        assert_eq!(log.borrow().last().unwrap().1, [CONTROL_COMMANDS, 0xAE]);
    }
}
