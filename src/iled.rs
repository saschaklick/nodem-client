//! The "iled" output, "#iled": a chain or matrix of intelligent LEDs (WS2812 and its relatives) on an SPI bus, as the
//! nodem-esp32 drives them through its I2S peripheral. The value of "#iled" is the one of the firmware, so a command (or the
//! cloud) that configures one configures the other:
//!
//! `<width>:<height>:<layout>,<protocol>,<color>,<off_color>`
//!
//! - `<layout>`: how the chain runs over the matrix, up to four letters in any order: `l`/`r` (the chain starts at the left or
//!   right edge), `t`/`b` (at the top or bottom), `x`/`y` (the lines are rows or columns, `x` by default) and `i` (every other
//!   line runs backwards: the usual wiring of panels).
//! - `<protocol>`: the name of a chip (`ws2816b_rgbw`, the default when it is empty) or `<high>:<low>:<pattern_ns>:<reset_ns>:
//!   <colors>`: the bit patterns (`1110`: sub-bits, 2 to 8 of them) that a 1 and a 0 are sent as, how long a pattern takes, the
//!   reset in nanoseconds and the order and depth of the color channels (`g8r8b8w8`: green, red, blue, warm white, 8 bits each;
//!   `c` is cold white).
//! - `<color>` and `<off_color>`: `#rrggbbwwcc` (trailing channels are 0) of a lit and of an unlit pixel; empty is a dim red and
//!   black. A pixel nodem draws in color is shown in that color (black is the unlit color), with the gamma of an LED corrected.
//!
//! The firmware shifts the sub-bits out of an I2S peripheral, whose clock is the rate of them. Here it is an SPI bus that does
//! that: the very same stream of bits goes out as the bytes of an SPI transfer at the sub-bit rate (`resolution` / `pattern_ns`,
//! 3.2 MHz for the default chip), whose clock the SPI hardware keeps. The data line of the chain is the MOSI of the bus.
//!
//! On a Raspberry Pi the framebuffer panels of the kernel are on SPI0 (MOSI GPIO10), so the LEDs are on SPI1 (MOSI GPIO20, header
//! pin 38, with `dtoverlay=spi1-1cs`): the device `/dev/spidev1.0`, which is where the "iled_dev" entry of the config points by
//! default. A transfer is one `write` and the driver (`spidev`) takes at most `bufsiz` bytes (4096, `spidev.bufsiz=` of the kernel
//! command line) of them, which is a frame of some 250 LEDs with 4 channels of 8 bits and the default patterns.
//!
//! The bus is behind the [`Spi`] trait, so another platform only needs its own backend (see `open_spi`).

use std::time::{Duration, Instant};

use crate::config::{Colors, Mapping};
use crate::display::{Scratch, render};

pub const ILED_KEY: &str = "iled";
pub const ILED_DEV_KEY: &str = "iled_dev";
pub const ILED_DEV_DEFAULT: &str = "/dev/spidev1.0";

/// More LEDs than this in a chain are refused.
pub const MAX_LEDS: usize = 1024;
const MIN_RESOLUTION: usize = 2;
const MAX_RESOLUTION: usize = 8;
const MIN_PATTERN_NS: u32 = 1_000;
const MAX_RESET_NS: u32 = 1_000_000;
const MAX_CHANNELS: usize = 5;
const MAX_CHANNEL_BITS: u8 = 8;

/// Chips by name: the protocol of each (`<high>:<low>:<pattern_ns>:<reset_ns>:<colors>`), as the firmware knows them.
const CHIP_PROTOCOLS: &[(&str, &str)] = &[
    ("ws2816", "110:100:1250:100:g8r8b8"),
    ("ws2816b", "1110:1000:1250:600:g8r8b8"),
    ("ws2816b_rgbw", "1110:1000:1250:600:g8r8b8w8"),
];
const DEFAULT_CHIP: &str = "ws2816b_rgbw";

type Color = (u8, u8, u8, u8, u8);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Channel {
    Red,
    Green,
    Blue,
    WarmWhite,
    ColdWhite,
}

impl Channel {
    fn letter(self) -> char {
        match self {
            Self::Red => 'r',
            Self::Green => 'g',
            Self::Blue => 'b',
            Self::WarmWhite => 'w',
            Self::ColdWhite => 'c',
        }
    }

    fn value(self, (r, g, b, w, c): Color) -> u8 {
        match self {
            Self::Red => r,
            Self::Green => g,
            Self::Blue => b,
            Self::WarmWhite => w,
            Self::ColdWhite => c,
        }
    }
}

/// The channels of one LED's packet in the order they are sent, with the bits of each.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct ColorPattern(Vec<(Channel, u8)>);

impl ColorPattern {
    fn parse(s: &str) -> Option<Self> {
        let bytes = s.as_bytes();
        let (mut channels, mut i) = (Vec::new(), 0);
        while i < bytes.len() {
            let channel = match bytes[i] {
                b'r' => Channel::Red,
                b'g' => Channel::Green,
                b'b' => Channel::Blue,
                b'w' => Channel::WarmWhite,
                b'c' => Channel::ColdWhite,
                _ => return None,
            };
            i += 1;
            let start = i;
            while i < bytes.len() && bytes[i].is_ascii_digit() {
                i += 1;
            }
            let bits: u8 = s[start..i].parse().ok().filter(|b| (1..=MAX_CHANNEL_BITS).contains(b))?;
            if channels.len() >= MAX_CHANNELS {
                return None;
            }
            channels.push((channel, bits));
        }
        (!channels.is_empty()).then_some(Self(channels))
    }

    fn total_bits(&self) -> usize {
        self.0.iter().map(|(_, bits)| *bits as usize).sum()
    }

    fn format(&self) -> String {
        self.0.iter().map(|(c, bits)| format!("{}{bits}", c.letter())).collect()
    }
}

/// How a 1 and a 0 are sent: `resolution` sub-bits each (the low bits of `high` and `low`, first one first) in `pattern_ns`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Timing {
    high: u8,
    low: u8,
    resolution: u8,
    pattern_ns: u32,
    reset_ns: u32,
}

impl Timing {
    /// Sub-bits per second: the clock of the SPI bus.
    pub fn bit_rate_hz(&self) -> u32 {
        (self.resolution as u64 * 1_000_000_000 / self.pattern_ns as u64) as u32
    }

    fn parse(high: &str, low: &str, pattern_ns: &str, reset_ns: &str) -> Option<Self> {
        let resolution = high.len();
        if low.len() != resolution || !(MIN_RESOLUTION..=MAX_RESOLUTION).contains(&resolution) {
            return None;
        }
        if !high.bytes().chain(low.bytes()).all(|b| b == b'0' || b == b'1') {
            return None;
        }
        let bits = |s: &str| s.bytes().fold(0u8, |acc, b| (acc << 1) | (b - b'0'));
        let (pattern_ns, reset_ns): (u32, u32) = (pattern_ns.parse().ok()?, reset_ns.parse().ok()?);
        if pattern_ns < MIN_PATTERN_NS || reset_ns > MAX_RESET_NS {
            return None;
        }
        Some(Self { high: bits(high), low: bits(low), resolution: resolution as u8, pattern_ns, reset_ns })
    }

    fn format(&self) -> String {
        let show = |pattern: u8| -> String { (0..self.resolution).rev().map(|i| if (pattern >> i) & 1 == 1 { '1' } else { '0' }).collect() };
        format!("{}:{}:{}:{}", show(self.high), show(self.low), self.pattern_ns, self.reset_ns)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum HEdge {
    Left,
    Right,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum VEdge {
    Top,
    Bottom,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Axis {
    Row,
    Column,
}

/// How the lines (rows or columns) of the matrix are wired into one chain.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Layout {
    h_edge: HEdge,
    v_edge: VEdge,
    axis: Axis,
    serpentine: bool,
}

impl Layout {
    fn parse(s: &str) -> Option<Self> {
        let (mut h, mut v, mut axis, mut serpentine) = (None, None, None, false);
        for c in s.chars() {
            match c {
                'r' if h.is_none() => h = Some(HEdge::Right),
                'l' if h.is_none() => h = Some(HEdge::Left),
                't' if v.is_none() => v = Some(VEdge::Top),
                'b' if v.is_none() => v = Some(VEdge::Bottom),
                'x' if axis.is_none() => axis = Some(Axis::Row),
                'y' if axis.is_none() => axis = Some(Axis::Column),
                'i' if !serpentine => serpentine = true,
                _ => return None,
            }
        }
        Some(Self { h_edge: h.unwrap_or(HEdge::Left), v_edge: v.unwrap_or(VEdge::Top), axis: axis.unwrap_or(Axis::Row), serpentine })
    }

    fn format(&self) -> String {
        let mut s = String::new();
        s.push(if self.h_edge == HEdge::Right { 'r' } else { 'l' });
        s.push(if self.v_edge == VEdge::Bottom { 'b' } else { 't' });
        s.push(if self.axis == Axis::Column { 'y' } else { 'x' });
        if self.serpentine {
            s.push('i');
        }
        s
    }

    fn line_forward(&self, line: usize) -> bool {
        let base = match self.axis {
            Axis::Row => self.h_edge == HEdge::Left,
            Axis::Column => self.v_edge == VEdge::Top,
        };
        if self.serpentine && line % 2 == 1 { !base } else { base }
    }

    /// The place in the chain of the pixel (x, y) of a `width` x `height` matrix.
    fn led_index(&self, x: usize, y: usize, width: usize, height: usize) -> usize {
        match self.axis {
            Axis::Row => {
                let line = if self.v_edge == VEdge::Top { y } else { height - 1 - y };
                let pos = if self.line_forward(line) { x } else { width - 1 - x };
                line * width + pos
            }
            Axis::Column => {
                let line = if self.h_edge == HEdge::Left { x } else { width - 1 - x };
                let pos = if self.line_forward(line) { y } else { height - 1 - y };
                line * height + pos
            }
        }
    }
}

/// The value of "#iled", see the top of this file.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct IledConfig {
    pub width: usize,
    pub height: usize,
    pub layout: Layout,
    pub on_color: Color,
    pub off_color: Color,
    pub timing: Timing,
    pub color_pattern: ColorPattern,
}

fn parse_dimension(s: &str) -> Option<usize> {
    if s.is_empty() {
        return Some(1);
    }
    let n: usize = s.parse().ok()?;
    Some(n.max(1))
}

/// `#` and up to 10 hex digits, 2 for each of red, green, blue, warm white and cold white; what is left out is 0.
fn parse_color(s: &str, empty: Color) -> Option<Color> {
    if s.is_empty() {
        return Some(empty);
    }
    let hex = s.strip_prefix('#')?;
    if hex.len() > 10 || !hex.is_ascii() {
        return None;
    }
    let mut values = [0u8; 5];
    for (i, chunk) in hex.as_bytes().chunks(2).enumerate() {
        values[i] = u8::from_str_radix(std::str::from_utf8(chunk).ok()?, 16).ok()?;
    }
    Some((values[0], values[1], values[2], values[3], values[4]))
}

fn format_color((r, g, b, w, c): Color) -> String {
    format!("#{r:02x}{g:02x}{b:02x}{w:02x}{c:02x}")
}

impl IledConfig {
    /// `None`: malformed.
    pub fn parse(line: &str) -> Option<Self> {
        let mut fields = line.split(',').map(str::trim);
        let (geometry, protocol, color, off_color) = (fields.next()?, fields.next().unwrap_or(""), fields.next().unwrap_or(""), fields.next().unwrap_or(""));
        if fields.next().is_some() {
            return None;
        }
        let mut geometry = geometry.split(':').map(str::trim);
        let width = parse_dimension(geometry.next().unwrap_or(""))?;
        let height = parse_dimension(geometry.next().unwrap_or(""))?;
        let layout = Layout::parse(geometry.next().unwrap_or(""))?;
        if geometry.next().is_some() {
            return None;
        }
        let find = |name: &str| CHIP_PROTOCOLS.iter().find(|(chip, _)| *chip == name).map(|(_, p)| *p);
        let protocol = if protocol.is_empty() { find(DEFAULT_CHIP)? } else { find(protocol).unwrap_or(protocol) };
        let mut parts = protocol.split(':');
        let (high, low, pattern_ns, reset_ns, colors) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() {
            return None;
        }
        let timing = Timing::parse(high, low, pattern_ns, reset_ns)?;
        let color_pattern = ColorPattern::parse(colors)?;
        let on_color = parse_color(color, (16, 0, 0, 0, 0))?;
        let off_color = parse_color(off_color, (0, 0, 0, 0, 0))?;
        // an LED's packet is a whole number of bytes, so that the chain is built byte by byte
        if width.checked_mul(height)? > MAX_LEDS || (color_pattern.total_bits() * timing.resolution as usize) % 8 != 0 {
            return None;
        }
        Some(Self { width, height, layout, on_color, off_color, timing, color_pattern })
    }

    pub fn format(&self) -> String {
        // the protocol is one field: the timing and the colors, joined by a colon
        format!("{}:{}:{},{}:{},{},{}", self.width, self.height, self.layout.format(), self.timing.format(), self.color_pattern.format(), format_color(self.on_color), format_color(self.off_color))
    }
}

/// An SPI bus the data line of the LEDs is on: a transfer of bytes, shifted out at the clock set when the bus was opened.
pub trait Spi {
    /// The most bytes one transfer takes.
    fn max_transfer(&self) -> usize;
    /// Shifts `bytes` out as one transfer, with the data line low afterwards.
    fn transmit(&mut self, bytes: &[u8]) -> Result<(), String>;
}

/// The spidev nodes of Linux.
#[cfg(target_os = "linux")]
impl Spi for crate::spidev::Device {
    fn max_transfer(&self) -> usize {
        crate::spidev::bufsiz()
    }

    fn transmit(&mut self, bytes: &[u8]) -> Result<(), String> {
        self.write(bytes).map_err(|e| format!("spi write: {e}"))
    }
}

/// The SPI device a configuration names, clocked at `speed_hz`.
pub fn open_spi(device: &str, speed_hz: u32) -> Result<Box<dyn Spi>, String> {
    #[cfg(target_os = "linux")]
    {
        crate::spidev::Device::open(device, speed_hz).map(|d| Box::new(d) as Box<dyn Spi>).map_err(|e| format!("{device}: {e} (is the spi bus on, e.g. dtoverlay=spi1-1cs, and spidev in the kernel?)"))
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (device, speed_hz);
        Err("there is no SPI backend for this platform (implement iled::Spi for it)".into())
    }
}

/// An unchanged picture is sent again after this long: the chain heals from a glitch on its line.
const REFRESH: Duration = Duration::from_millis(500);
/// Frames are sent at most this often.
const MIN_INTERVAL: Duration = Duration::from_millis(20);
/// A pixel is lit in the border (nothing is mapped): the two colors of the image `render` makes.
const COLORS: Colors = Colors { background: [0, 0, 0], dots: [255, 255, 255] };

/// The gamma of an LED: its brightness is linear in the duty, the eye's is not.
fn gamma(v: u8) -> u8 {
    ((v as f32 / 255.0).powf(2.2) * 255.0).round() as u8
}

pub struct IledOutput {
    spi: Box<dyn Spi>,
    target: (IledConfig, String),
    scratch: Scratch,
    image: Vec<u8>,
    /// The bytes of the chain and the reset after it.
    frame: Vec<u8>,
    shown: Vec<u8>,
    last_sent: Option<Instant>,
}

impl IledOutput {
    /// Opens the SPI device, clocked at the rate of the sub-bits.
    pub fn open(config: &IledConfig, device: &str) -> Result<Self, String> {
        Self::with_spi(config, device, open_spi(device, config.timing.bit_rate_hz())?)
    }

    pub fn with_spi(config: &IledConfig, device: &str, spi: Box<dyn Spi>) -> Result<Self, String> {
        let bytes = config.width * config.height * Self::bytes_per_led(config) + Self::reset_bytes(config);
        if bytes > spi.max_transfer() {
            return Err(format!("a frame of {bytes} bytes does not fit one transfer of the spi driver ({} bytes: raise spidev.bufsiz, or use fewer LEDs)", spi.max_transfer()));
        }
        log::info!("iled output: {} on {device} at {} Hz", config.format(), config.timing.bit_rate_hz());
        Ok(Self { spi, target: (config.clone(), device.to_string()), scratch: Scratch::default(), image: Vec::new(), frame: Vec::new(), shown: Vec::new(), last_sent: None })
    }

    fn bytes_per_led(config: &IledConfig) -> usize {
        config.color_pattern.total_bits() * config.timing.resolution as usize / 8
    }

    /// The low bytes after the chain: the reset, as a chip of the config says it needs it (the gap between frames is far longer).
    fn reset_bytes(config: &IledConfig) -> usize {
        (config.timing.reset_ns as u64 * config.timing.bit_rate_hz() as u64 / 1_000_000_000).div_ceil(8) as usize
    }

    /// The LED matrix size.
    pub fn size(&self) -> (u16, u16) {
        (self.target.0.width as u16, self.target.0.height as u16)
    }

    pub fn is_for(&self, config: &IledConfig, device: &str) -> bool {
        self.target.0 == *config && self.target.1 == device
    }

    /// The color an LED shows for a pixel of the image.
    fn color_of(config: &IledConfig, mapped: bool, rgb: [u8; 3]) -> Color {
        if rgb == [0, 0, 0] {
            config.off_color
        } else if mapped {
            (gamma(rgb[0]), gamma(rgb[1]), gamma(rgb[2]), 0, 0)
        } else {
            config.on_color
        }
    }

    /// Shows the frame; `mapping` is the "iled" entry of "#nodem", `phase` animates the border of an output with none.
    /// Whether the chain was sent to; an error is a bus that does not work (the output is opened again).
    pub fn present(&mut self, fb: &[u8], fb_w: u16, fb_h: u16, mapping: Option<Mapping>, phase: u32) -> Result<bool, String> {
        if self.last_sent.is_some_and(|at| at.elapsed() < MIN_INTERVAL) {
            return Ok(false);
        }
        let config = &self.target.0;
        render(fb, fb_w, fb_h, mapping, (config.width as u16, config.height as u16), phase, &COLORS, COLORS.background, &mut self.scratch, &mut self.image);
        let bytes_per_led = Self::bytes_per_led(config);
        self.frame.clear();
        self.frame.resize(config.width * config.height * bytes_per_led + Self::reset_bytes(config), 0);
        let mut encoded = vec![0u8; bytes_per_led];
        let mut encoded_color = None;
        for y in 0..config.height {
            for x in 0..config.width {
                let rgb = [self.image[(y * config.width + x) * 3], self.image[(y * config.width + x) * 3 + 1], self.image[(y * config.width + x) * 3 + 2]];
                let color = Self::color_of(config, mapping.is_some(), rgb);
                if encoded_color != Some(color) {
                    encoded.fill(0);
                    encode_led(&mut encoded, color, &config.color_pattern, &config.timing);
                    encoded_color = Some(color);
                }
                let led = config.layout.led_index(x, y, config.width, config.height);
                self.frame[led * bytes_per_led..][..bytes_per_led].copy_from_slice(&encoded);
            }
        }
        let due = self.last_sent.is_none_or(|at| at.elapsed() >= REFRESH);
        if self.frame == self.shown && !due {
            return Ok(false);
        }
        self.spi.transmit(&self.frame).inspect_err(|_| self.shown.clear())?;
        self.shown.clear();
        self.shown.extend_from_slice(&self.frame);
        self.last_sent = Some(Instant::now());
        Ok(true)
    }
}

impl Drop for IledOutput {
    /// The LEDs keep what they show: they are switched off, as the firmware does when the output goes away.
    fn drop(&mut self) {
        let config = &self.target.0;
        let mut off = vec![0u8; config.width * config.height * Self::bytes_per_led(config) + Self::reset_bytes(config)];
        let mut encoded = vec![0u8; Self::bytes_per_led(config)];
        encode_led(&mut encoded, config.off_color, &config.color_pattern, &config.timing);
        for led in 0..config.width * config.height {
            off[led * encoded.len()..][..encoded.len()].copy_from_slice(&encoded);
        }
        let _ = self.spi.transmit(&off);
    }
}

/// The bits of one LED's `color` into `buf` (`bytes_per_led` bytes, zeroed): every channel with its most significant bits, every bit as
/// the sub-bits of the pattern of a 1 or a 0.
fn encode_led(buf: &mut [u8], color: Color, pattern: &ColorPattern, timing: &Timing) {
    let mut at = 0usize;
    for &(channel, bits) in &pattern.0 {
        let value = channel.value(color) >> (8 - bits);
        for i in (0..bits).rev() {
            let symbol = if (value >> i) & 1 == 1 { timing.high } else { timing.low };
            for j in (0..timing.resolution).rev() {
                if (symbol >> j) & 1 == 1 {
                    buf[at / 8] |= 0x80 >> (at % 8);
                }
                at += 1;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::framebuffer_size;
    use nodem_rs::surface::Surface;
    use nodem_rs::{Color as NodemColor, Point};
    use std::cell::RefCell;
    use std::rc::Rc;

    struct Recorder(Rc<RefCell<Vec<Vec<u8>>>>, usize);

    impl Spi for Recorder {
        fn max_transfer(&self) -> usize {
            self.1
        }

        fn transmit(&mut self, bytes: &[u8]) -> Result<(), String> {
            self.0.borrow_mut().push(bytes.to_vec());
            Ok(())
        }
    }

    fn open(config: &str, max: usize) -> Result<(IledOutput, Rc<RefCell<Vec<Vec<u8>>>>), String> {
        let log = Rc::new(RefCell::new(Vec::new()));
        let config = IledConfig::parse(config).unwrap();
        IledOutput::with_spi(&config, "/dev/spidev1.0", Box::new(Recorder(log.clone(), max))).map(|o| (o, log))
    }

    const WHOLE: Option<Mapping> = Some(Mapping { x: 0, y: 0, scale_x: 1, scale_y: 1 });

    fn frame(w: u16, h: u16, pixels: &[(i16, i16, (u8, u8, u8))]) -> Vec<u8> {
        let mut fb = vec![0u8; framebuffer_size(w, h)];
        let surface = Surface::new(std::ptr::slice_from_raw_parts_mut(fb.as_mut_ptr(), fb.len()), w, h);
        for (x, y, c) in pixels {
            surface.draw_pixel(Point { x: *x, y: *y }, NodemColor::from_rgb(c.0, c.1, c.2));
        }
        fb
    }

    #[test]
    fn the_value_of_the_firmware_is_understood() {
        let c = IledConfig::parse("8:4:lti,,,").unwrap();
        assert_eq!((c.width, c.height), (8, 4));
        assert_eq!(c.timing.bit_rate_hz(), 3_200_000);
        assert_eq!(c.on_color, (16, 0, 0, 0, 0));
        assert_eq!(c.format(), "8:4:ltxi,1110:1000:1250:600:g8r8b8w8,#1000000000,#0000000000");
        assert_eq!(IledConfig::parse(&c.format()), Some(c));
        // a chip by name, a protocol by hand, a color
        assert_eq!(IledConfig::parse("2:2:,ws2816,#00ff00,").unwrap().color_pattern.format(), "g8r8b8");
        let c = IledConfig::parse("4:1:rb,110:100:1250:100:g8r8b8,#0000ff,#010101").unwrap();
        assert_eq!((c.on_color, c.off_color), ((0, 0, 255, 0, 0), (1, 1, 1, 0, 0)));
        // an empty value is the default: one LED
        assert_eq!(IledConfig::parse("").map(|c| (c.width, c.height)), Some((1, 1)));
        for bad in ["8:4:z", "8:4:lr", "8:4:xy", "2:2:,nochip", "2:2:,11:100:1250:100:g8", "2:2:,1:0:1250:100:g8", "2:2:,110:100:500:100:g8", "2:2:,110:100:1250:100:g8x", "2:2:,,#zz", "2000:2000", "2:2,,,,", "2:2:,110:100:1250:100:g5"] {
            assert!(IledConfig::parse(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn a_led_is_the_bits_of_its_colors() {
        let c = IledConfig::parse("1:1:").unwrap();
        let mut buf = vec![0u8; 16];
        encode_led(&mut buf, (16, 0, 0, 0, 0), &c.color_pattern, &c.timing);
        // green 0 is 8 times 1000, red 16 is 00010000: the fourth bit is 1110
        assert_eq!(buf, [0x88, 0x88, 0x88, 0x88, 0x88, 0x8E, 0x88, 0x88, 0x88, 0x88, 0x88, 0x88, 0x88, 0x88, 0x88, 0x88]);
        // a channel of less than 8 bits sends the most significant ones
        let c = IledConfig::parse("1:1:,110:100:1250:100:r4g4").unwrap();
        let mut buf = vec![0u8; 3];
        encode_led(&mut buf, (0xA0, 0, 0, 0, 0), &c.color_pattern, &c.timing);
        // 1010 is 110 100 110 100, and 0000 four times 100
        assert_eq!(buf, [0xD3, 0x49, 0x24]);
    }

    #[test]
    fn the_chain_runs_as_wired() {
        let serpentine = Layout::parse("lti").unwrap();
        // 3 x 2: the second row runs back
        let order: Vec<usize> = (0..2).flat_map(|y| (0..3).map(move |x| (x, y))).map(|(x, y)| serpentine.led_index(x, y, 3, 2)).collect();
        assert_eq!(order, [0, 1, 2, 5, 4, 3]);
        // from the right and from the bottom: the first pixel is the last one of the first line, which is the bottom row
        assert_eq!(Layout::parse("rb").unwrap().led_index(0, 0, 3, 2), 5);
        let columns = Layout::parse("lty").unwrap();
        assert_eq!(columns.led_index(1, 0, 3, 2), 2);
    }

    #[test]
    fn pixels_become_leds_with_their_gamma_and_black_is_off() {
        let (mut iled, log) = open("2:1:,,#0000ff,", 4096).unwrap();
        let pixels = [(1, 0, (255, 255, 255))];
        iled.present(&frame(2, 1, &pixels), 2, 1, WHOLE, 0).unwrap();
        let sent = log.borrow()[0].clone();
        let bytes_per_led = 16;
        // 2 LEDs of 16 bytes and the reset (600 ns at 3.2 MHz: one byte)
        assert_eq!(sent.len(), 2 * bytes_per_led + 1);
        let off = &sent[..bytes_per_led];
        assert!(off.iter().all(|b| *b == 0x88), "black is the off color: all zeros");
        let white = &sent[bytes_per_led..2 * bytes_per_led];
        assert!(white.iter().any(|b| *b != 0x88));
        // the white of a pixel is white, not the on color blue of the config: the pixel has its own color
        assert_ne!(white, &sent[..bytes_per_led]);
        assert_eq!(gamma(255), 255);
        assert_eq!(gamma(0), 0);
        assert!(gamma(128) < 64);
    }

    #[test]
    fn unchanged_frames_are_not_sent_again_at_once() {
        let (mut iled, log) = open("2:1:,,,", 4096).unwrap();
        let fb = frame(2, 1, &[(0, 0, (255, 0, 0))]);
        assert_eq!(iled.present(&fb, 2, 1, WHOLE, 0), Ok(true));
        std::thread::sleep(MIN_INTERVAL + Duration::from_millis(5));
        assert_eq!(iled.present(&fb, 2, 1, WHOLE, 0), Ok(false));
        assert_eq!(log.borrow().len(), 1);
        std::thread::sleep(MIN_INTERVAL + Duration::from_millis(5));
        assert_eq!(iled.present(&frame(2, 1, &[(1, 0, (255, 0, 0))]), 2, 1, WHOLE, 0), Ok(true));
        assert_eq!(log.borrow().len(), 2);
    }

    #[test]
    fn without_a_mapping_the_border_is_the_on_color() {
        let (mut iled, log) = open("4:4:,,#00ff00,", 4096).unwrap();
        iled.present(&frame(4, 4, &[]), 4, 4, None, 0).unwrap();
        let sent = log.borrow()[0].clone();
        let lit = sent.chunks(16).take(16).filter(|led| led.iter().any(|b| *b != 0x88)).count();
        // phase 0: the pixels of the border at an even place of 4 along it (2 in 4) are on; the inside is off
        assert!(lit > 0 && lit < 16, "{lit} of 16 LEDs are on");
        assert!(sent[5 * 16..6 * 16].iter().all(|b| *b == 0x88), "the inside is off");
    }

    #[test]
    fn a_frame_that_does_not_fit_a_transfer_is_refused() {
        assert!(open("16:16:", 4096).is_err());
        assert!(open("16:8:", 4096).is_ok());
        assert!(open("1:1:", 16).is_err(), "the reset byte does not fit");
    }

    #[test]
    fn the_chain_is_switched_off_when_it_is_closed() {
        let (iled, log) = open("2:1:,,#ff0000,#000100", 4096).unwrap();
        drop(iled);
        let off = log.borrow().last().unwrap().clone();
        // both LEDs the off color: green 1 (seven 1000, then 1110), red 0, blue 0
        assert_eq!(&off[..16], &off[16..32]);
        assert_eq!(off[..4], [0x88, 0x88, 0x88, 0x8E]);
        assert_eq!(off[8..12], [0x88; 4]);
    }
}
