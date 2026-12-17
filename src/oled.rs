//! The OLED output "oled=<bus>:<address>[:<width>x<height>[:<controller>]]": a monochrome OLED panel (SSD1306 or SH1106
//! controller) on an i2c bus, such as the 128x64 modules of a Raspberry Pi or any other board with i2c.
//!
//! The panel is a plain output like the window and the framebuffer: the image `render` makes of nodem's framebuffer
//! (what the "oled" entry of "#nodem" maps onto it, or the animated border) is made two-colored (a pixel is lit when it
//! is light enough), packed into the pages the controller wants (8 rows by 1 column per byte), and only the pages that
//! changed since the last frame are sent.
//!
//! The i2c bus is behind the [`Bus`] trait: all the driver needs of a machine is to write bytes to an address. `i2cdev`
//! (`/dev/i2c-<n>` of Linux) is the backend there is; a board whose OS has the bus some other way (`/dev/iic*` of the BSDs,
//! a bit-banged one, ...) implements the trait and is added to [`open_bus`], and the rest is the same.

use std::time::{Duration, Instant};

use crate::config::{Colors, Mapping, OledBus, OledConfig, OledController};
use crate::display::{Scratch, render};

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
/// The control bytes of the controllers: a command follows (and another control byte after it), or data follows (to the end).
const CONTROL_COMMAND: u8 = 0x80;
const CONTROL_DATA: u8 = 0x40;
/// Two colors, whatever colors the client keeps for the window: the border has to be lit.
const COLORS: Colors = Colors { background: [0, 0, 0], dots: [255, 255, 255] };

pub struct OledOutput {
    bus: Box<dyn Bus>,
    target: OledConfig,
    /// The column the first column of the panel is: the RAM of an SH1106 is 132 wide, with the panel in the middle of it.
    column_offset: u8,
    scratch: Scratch,
    /// The RGB24 image of the frame.
    image: Vec<u8>,
    /// The pages of the panel as the controller wants them: `width` bytes of 8 rows each, page after page.
    pages: Vec<u8>,
    /// What the panel has; empty when that is not known.
    shown: Vec<u8>,
    last_sent: Option<Instant>,
}

impl OledOutput {
    /// Opens the bus and starts the display.
    pub fn open(config: &OledConfig) -> Result<Self, String> {
        Self::with_bus(config, open_bus(&config.bus)?)
    }

    /// Starts the display on a bus.
    pub fn with_bus(config: &OledConfig, bus: Box<dyn Bus>) -> Result<Self, String> {
        let mut out = Self {
            bus,
            target: config.clone(),
            column_offset: if config.controller == OledController::Sh1106 { 2 } else { 0 },
            scratch: Scratch::default(),
            image: Vec::new(),
            pages: Vec::new(),
            shown: Vec::new(),
            last_sent: None,
        };
        for command in init_commands(config) {
            out.command(&command)?;
        }
        log::info!("oled output: {} on i2c {}", config.format(), config.bus_name());
        Ok(out)
    }

    /// The panel size.
    pub fn size(&self) -> (u16, u16) {
        (self.target.width, self.target.height)
    }

    /// Whether this is what `config` asks for.
    pub fn is_for(&self, config: &OledConfig) -> bool {
        self.target == *config
    }

    /// One command of the controller, with its arguments.
    fn command(&mut self, bytes: &[u8]) -> Result<(), String> {
        let mut out = Vec::with_capacity(bytes.len() * 2);
        for byte in bytes {
            out.extend_from_slice(&[CONTROL_COMMAND, *byte]);
        }
        self.bus.write(self.target.address, &out)
    }

    /// Shows the frame; `mapping` is the "oled" entry of "#nodem", `phase` animates the border of an output with none.
    /// Whether anything was sent to the panel; an error is a panel that does not answer (the output is then opened again).
    pub fn present(&mut self, fb: &[u8], fb_w: u16, fb_h: u16, mapping: Option<Mapping>, phase: u32) -> Result<bool, String> {
        if self.last_sent.is_some_and(|at| at.elapsed() < MIN_INTERVAL) {
            return Ok(false);
        }
        let (width, height) = self.size();
        render(fb, fb_w, fb_h, mapping, (width, height), phase, &COLORS, COLORS.background, &mut self.scratch, &mut self.image);
        pack(&self.image, width as usize, height as usize, &mut self.pages);
        let page_len = width as usize;
        let known = self.shown.len() == self.pages.len();
        let mut sent = false;
        for page in 0..height as usize / 8 {
            let data = &self.pages[page * page_len..][..page_len];
            if known && self.shown[page * page_len..][..page_len] == *data {
                continue;
            }
            // the page and column to write at, then the page itself: one transfer
            let column = self.column_offset;
            let mut out = Vec::with_capacity(7 + page_len);
            for command in [0xB0 | page as u8, column & 0x0F, 0x10 | (column >> 4)] {
                out.extend_from_slice(&[CONTROL_COMMAND, command]);
            }
            out.push(CONTROL_DATA);
            out.extend_from_slice(data);
            if let Err(e) = self.bus.write(self.target.address, &out) {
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
        let _ = self.command(&[0xAE]);
    }
}

impl OledConfig {
    fn bus_name(&self) -> String {
        match &self.bus {
            OledBus::Number(n) => n.to_string(),
            OledBus::Path(p) => p.clone(),
        }
    }
}

/// The commands that start the controller, one entry per command with its arguments. The page addressing mode is what both
/// controllers have (the SH1106 has no other); the panel is the right way up with the segment and COM scan flipped, as the
/// usual modules are wired.
fn init_commands(config: &OledConfig) -> Vec<Vec<u8>> {
    let mut commands = vec![
        vec![0xAE],                                  // off
        vec![0xD5, 0x80],                            // clock
        vec![0xA8, (config.height - 1) as u8],       // multiplex ratio: the rows
        vec![0xD3, 0x00],                            // display offset
        vec![0x40],                                  // start line 0
    ];
    match config.controller {
        OledController::Ssd1306 => commands.extend([vec![0x8D, 0x14], vec![0x20, 0x02]]), // charge pump on, page addressing
        OledController::Sh1106 => commands.push(vec![0xAD, 0x8B]),                         // DC-DC on
    }
    commands.extend([
        vec![0xA1],                                                       // segment remap
        vec![0xC8],                                                       // COM scan reversed
        vec![0xDA, if config.height > 32 { 0x12 } else { 0x02 }],         // COM pins
        vec![0x81, 0xCF],                                                 // contrast
        vec![0xD9, 0xF1],                                                 // pre-charge
        vec![0xDB, 0x40],                                                 // VCOMH
        vec![0xA4],                                                       // follow the RAM
        vec![0xA6],                                                       // not inverted
        vec![0xAF],                                                       // on
    ]);
    commands
}

/// The pages of an RGB24 image of `width` x `height`: a byte is 8 rows of a column, the top one in bit 0.
fn pack(image: &[u8], width: usize, height: usize, out: &mut Vec<u8>) {
    out.clear();
    for page in 0..height / 8 {
        for x in 0..width {
            let mut byte = 0u8;
            for bit in 0..8 {
                let at = ((page * 8 + bit) * width + x) * 3;
                let [r, g, b] = [image[at] as u32, image[at + 1] as u32, image[at + 2] as u32];
                if (r * 299 + g * 587 + b * 114) / 1000 >= THRESHOLD {
                    byte |= 1 << bit;
                }
            }
            out.push(byte);
        }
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

    /// A bus that keeps what is written to it.
    struct Recorder(Rc<RefCell<Vec<(u8, Vec<u8>)>>>);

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

    fn open(config: &str) -> (OledOutput, Rc<RefCell<Vec<(u8, Vec<u8>)>>>) {
        let log = Rc::new(RefCell::new(Vec::new()));
        let config = OledConfig::parse(config).unwrap();
        (OledOutput::with_bus(&config, Box::new(Recorder(log.clone()))).unwrap(), log)
    }

    /// A frame of 16 x 16 with white pixels where asked and a dim one at (4, 2).
    fn frame(white: &[(i16, i16)]) -> Vec<u8> {
        let mut fb = vec![0u8; framebuffer_size(16, 16)];
        let surface = Surface::new(std::ptr::slice_from_raw_parts_mut(fb.as_mut_ptr(), fb.len()), 16, 16);
        for (x, y) in white {
            surface.draw_pixel(Point { x: *x, y: *y }, Color::from_rgb(255, 255, 255));
        }
        surface.draw_pixel(Point { x: 4, y: 2 }, Color::from_rgb(60, 60, 60));
        fb
    }

    const WHOLE: Option<Mapping> = Some(Mapping { x: 0, y: 0, scale_x: 1, scale_y: 1 });

    #[test]
    fn the_controller_is_started_with_the_rows_of_the_panel() {
        let (_oled, log) = open("1:0x3c:128x32:ssd1306");
        let log = log.borrow();
        assert!(log.iter().all(|(address, _)| *address == 0x3c));
        let flat: Vec<Vec<u8>> = log.iter().map(|(_, bytes)| bytes.chunks(2).map(|c| c[1]).collect()).collect();
        assert_eq!(flat.first().unwrap(), &[0xAE]);
        assert!(flat.contains(&vec![0xA8, 31]), "32 rows");
        assert!(flat.contains(&vec![0xDA, 0x02]), "the COM pins of a 32 row panel");
        assert!(flat.contains(&vec![0x8D, 0x14]), "the charge pump of an SSD1306");
        assert_eq!(flat.last().unwrap(), &[0xAF]);
        // a command is a control byte and the command, over and over
        assert!(log.iter().all(|(_, bytes)| bytes.chunks(2).all(|c| c[0] == CONTROL_COMMAND)));
        let (_oled, log) = open("1:0x3c:128x64:sh1106");
        assert!(log.borrow().iter().any(|(_, b)| b == &[CONTROL_COMMAND, 0xAD, CONTROL_COMMAND, 0x8B]), "the DC-DC of an SH1106");
    }

    #[test]
    fn pixels_become_the_bits_of_a_page() {
        // 8 x 16 image: (1, 0) lit, (1, 9) lit, (2, 7) lit
        let mut image = vec![0u8; 8 * 16 * 3];
        for (x, y) in [(1, 0), (1, 9), (2, 7)] {
            image[(y * 8 + x) * 3..][..3].copy_from_slice(&[255, 255, 255]);
        }
        // a dark grey is not lit
        image[(3 * 8 + 3) * 3..][..3].copy_from_slice(&[100, 100, 100]);
        let mut out = Vec::new();
        pack(&image, 8, 16, &mut out);
        assert_eq!(out.len(), 16);
        assert_eq!(out[1], 0b0000_0001);
        assert_eq!(out[2], 0b1000_0000);
        assert_eq!(out[3], 0);
        assert_eq!(out[8 + 1], 0b0000_0010);
    }

    #[test]
    fn a_page_is_one_transfer_and_only_what_changed_is_sent() {
        let (mut oled, log) = open("1:0x3c:16x16:ssd1306");
        let started = log.borrow().len();
        assert_eq!(oled.present(&frame(&[(3, 2)]), 16, 16, WHOLE, 0), Ok(true));
        {
            let log = log.borrow();
            // both pages of the first frame, each with its page, column 0 and the data
            assert_eq!(log.len() - started, 2);
            let (_, first) = &log[started];
            assert_eq!(&first[..7], [CONTROL_COMMAND, 0xB0, CONTROL_COMMAND, 0x00, CONTROL_COMMAND, 0x10, CONTROL_DATA]);
            assert_eq!(first.len(), 7 + 16);
            // (3, 2) is lit, the dim (4, 2) is not
            assert_eq!(first[7 + 3], 1 << 2);
            assert_eq!(first[7 + 4], 0);
            assert_eq!(log[started + 1].1[1], 0xB1);
        }
        // the same frame later sends nothing
        std::thread::sleep(MIN_INTERVAL + Duration::from_millis(5));
        let count = log.borrow().len();
        assert_eq!(oled.present(&frame(&[(3, 2)]), 16, 16, WHOLE, 0), Ok(false));
        assert_eq!(log.borrow().len(), count);
        // a pixel more in the first page sends that page only 
        std::thread::sleep(MIN_INTERVAL + Duration::from_millis(5));
        assert_eq!(oled.present(&frame(&[(3, 2), (9, 5)]), 16, 16, WHOLE, 0), Ok(true));
        assert_eq!(log.borrow().len(), count + 1);
        assert_eq!(log.borrow()[count].1[1], 0xB0);
    }

    #[test]
    fn frames_come_at_most_so_often() {
        let (mut oled, log) = open("1:0x3c:16x16:ssd1306");
        assert_eq!(oled.present(&frame(&[(3, 2)]), 16, 16, WHOLE, 0), Ok(true));
        let count = log.borrow().len();
        assert_eq!(oled.present(&frame(&[(5, 5)]), 16, 16, WHOLE, 0), Ok(false), "too soon");
        assert_eq!(log.borrow().len(), count);
    }

    #[test]
    fn an_sh1106_panel_is_in_the_middle_of_its_ram() {
        let (mut oled, log) = open("1:0x3c:16x16:sh1106");
        let started = log.borrow().len();
        oled.present(&frame(&[(0, 0)]), 16, 16, WHOLE, 0).unwrap();
        // column 2: low nibble 2, high nibble 0
        assert_eq!(&log.borrow()[started].1[..7], [CONTROL_COMMAND, 0xB0, CONTROL_COMMAND, 0x02, CONTROL_COMMAND, 0x10, CONTROL_DATA]);
    }

    #[test]
    fn an_output_without_a_mapping_shows_a_lit_border() {
        let (mut oled, log) = open("1:0x3c:16x8:ssd1306");
        let started = log.borrow().len();
        oled.present(&frame(&[]), 16, 16, None, 0).unwrap();
        let page = log.borrow()[started].1.clone();
        // phase 0: the first two pixels along the top edge are lit (and the dim 60 grey of the frame is not drawn at all)
        assert_eq!(page[7] & 1, 1);
        assert_eq!(page[7 + 1] & 1, 1);
        assert_eq!(page[7 + 2] & 1, 0);
        // the middle of the panel is dark
        assert_eq!(page[7 + 8] & 0b0111_1110, 0, "inside the border");
    }

    #[test]
    fn a_panel_that_does_not_answer_is_an_error() {
        let config = OledConfig::parse("1:0x3c").unwrap();
        assert!(OledOutput::with_bus(&config, Box::new(Broken)).is_err());
    }

    #[test]
    fn it_is_switched_off_when_it_is_closed() {
        let (oled, log) = open("1:0x3c:16x8:ssd1306");
        drop(oled);
        assert_eq!(log.borrow().last().unwrap().1, [CONTROL_COMMAND, 0xAE]);
    }
}
