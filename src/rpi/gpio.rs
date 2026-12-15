//! The gpio of a Raspberry Pi through the gpio character device of the kernel (uAPI v2, `linux/gpio.h`):
//! the same on Raspberry Pi OS and on a minimal system, with no library and no access to the registers.
//! Pins are the BCM numbers. Every pin that is used is a line request of its own, so the pins are set up
//! and released one by one.

use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};

/// The pins of the 40 pin header.
pub const PINS: std::ops::RangeInclusive<i32> = 0..=27;

const GPIO_V2_LINE_FLAG_INPUT: u64 = 1 << 2;
const GPIO_V2_LINE_FLAG_OUTPUT: u64 = 1 << 3;
const GPIO_V2_LINE_FLAG_OPEN_DRAIN: u64 = 1 << 6;
const GPIO_V2_LINE_FLAG_BIAS_PULL_UP: u64 = 1 << 8;
const GPIO_V2_LINE_FLAG_BIAS_PULL_DOWN: u64 = 1 << 9;
const GPIO_V2_LINE_FLAG_BIAS_DISABLED: u64 = 1 << 10;
const GPIO_V2_LINE_ATTR_ID_OUTPUT_VALUES: u32 = 2;

#[repr(C)]
#[derive(Clone, Copy)]
struct Attribute {
    id: u32,
    padding: u32,
    /// the flags, or the values
    value: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct ConfigAttribute {
    attr: Attribute,
    mask: u64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct LineConfig {
    flags: u64,
    num_attrs: u32,
    padding: [u32; 5],
    attrs: [ConfigAttribute; 10],
}

#[repr(C)]
struct LineRequest {
    offsets: [u32; 64],
    consumer: [u8; 32],
    config: LineConfig,
    num_lines: u32,
    event_buffer_size: u32,
    padding: [u32; 5],
    fd: i32,
}

#[repr(C)]
struct LineValues {
    bits: u64,
    mask: u64,
}

#[repr(C)]
struct ChipInfo {
    name: [u8; 32],
    label: [u8; 32],
    lines: u32,
}

/// `_IOC` of linux for the architectures the Pi runs (arm, aarch64).
const fn ioc(dir: u32, nr: u32, size: usize) -> libc::c_ulong {
    ((dir << 30) | ((size as u32) << 16) | (0xB4 << 8) | nr) as libc::c_ulong
}
const GET_CHIPINFO: libc::c_ulong = ioc(2, 0x01, std::mem::size_of::<ChipInfo>());
const GET_LINE: libc::c_ulong = ioc(3, 0x07, std::mem::size_of::<LineRequest>());
const SET_CONFIG: libc::c_ulong = ioc(3, 0x0D, std::mem::size_of::<LineConfig>());
const GET_VALUES: libc::c_ulong = ioc(3, 0x0E, std::mem::size_of::<LineValues>());
const SET_VALUES: libc::c_ulong = ioc(3, 0x0F, std::mem::size_of::<LineValues>());

/// How a pin is set up.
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

/// A pin that was asked for: the line of the kernel, and what it is set up as.
struct Line {
    fd: OwnedFd,
    mode: Mode,
    pull: Pull,
    level: bool,
}

pub struct Chip {
    file: File,
    lines: std::collections::BTreeMap<i32, Line>,
}

fn flags(mode: Mode, pull: Pull) -> u64 {
    let direction = match mode {
        Mode::Input => GPIO_V2_LINE_FLAG_INPUT,
        Mode::Output => GPIO_V2_LINE_FLAG_OUTPUT,
        Mode::OpenDrain => GPIO_V2_LINE_FLAG_OUTPUT | GPIO_V2_LINE_FLAG_OPEN_DRAIN,
    };
    direction
        | match pull {
            Pull::None => GPIO_V2_LINE_FLAG_BIAS_DISABLED,
            Pull::Up => GPIO_V2_LINE_FLAG_BIAS_PULL_UP,
            Pull::Down => GPIO_V2_LINE_FLAG_BIAS_PULL_DOWN,
        }
}

/// The configuration of a line; an output starts at `level`, so it does not glitch.
fn config(flags: u64, level: bool) -> LineConfig {
    let mut config = LineConfig { flags, num_attrs: 0, padding: [0; 5], attrs: [ConfigAttribute { attr: Attribute { id: 0, padding: 0, value: 0 }, mask: 0 }; 10] };
    if flags & GPIO_V2_LINE_FLAG_OUTPUT != 0 {
        config.num_attrs = 1;
        config.attrs[0] = ConfigAttribute { attr: Attribute { id: GPIO_V2_LINE_ATTR_ID_OUTPUT_VALUES, padding: 0, value: level as u64 }, mask: 1 };
    }
    config
}

fn ioctl<T>(fd: RawFd, request: libc::c_ulong, argument: &mut T) -> std::io::Result<()> {
    // SAFETY: the argument is the structure the request is defined with, of the size it encodes.
    if unsafe { libc::ioctl(fd, request as _, argument as *mut T) } < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
}

/// The label of the gpio chip at `path`, and how many lines it has.
fn chip_info(path: &Path) -> Option<(String, u32)> {
    let file = File::open(path).ok()?;
    let mut info = ChipInfo { name: [0; 32], label: [0; 32], lines: 0 };
    ioctl(file.as_raw_fd(), GET_CHIPINFO, &mut info).ok()?;
    let end = info.label.iter().position(|b| *b == 0).unwrap_or(32);
    Some((String::from_utf8_lossy(&info.label[..end]).into_owned(), info.lines))
}

/// The chip of the header: the RP1 of a Pi 5 (`pinctrl-rp1`), else the one of the SoC (`pinctrl-bcm2835`
/// of the Pi 1 to 3, `pinctrl-bcm2711` of the Pi 4). Which of the `/dev/gpiochip*` that is differs from
/// kernel to kernel, so it is found by its label.
pub fn find_chip() -> Option<PathBuf> {
    let chips: Vec<(PathBuf, String)> = (0..16).map(|i| PathBuf::from(format!("/dev/gpiochip{i}"))).filter_map(|p| chip_info(&p).map(|(label, _)| (p, label))).collect();
    ["pinctrl-rp1", "pinctrl-bcm2835", "pinctrl-bcm2711", "pinctrl-bcm2712"].iter().find_map(|wanted| chips.iter().find(|(_, label)| label.contains(wanted)).map(|(p, _)| p.clone()))
}

impl Chip {
    pub fn open(path: &Path) -> std::io::Result<Self> {
        Ok(Self { file: File::open(path)?, lines: Default::default() })
    }

    fn check(pin: i32) -> Result<(), ()> {
        if PINS.contains(&pin) { Ok(()) } else { Err(()) }
    }

    /// The line of `pin`, asked for as an input when nothing else was set up.
    fn line(&mut self, pin: i32) -> Result<&mut Line, ()> {
        Self::check(pin)?;
        if !self.lines.contains_key(&pin) {
            self.request(pin, Mode::Input, Pull::None, false)?;
        }
        self.lines.get_mut(&pin).ok_or(())
    }

    /// Asks the kernel for the line, or changes the one that is there.
    fn request(&mut self, pin: i32, mode: Mode, pull: Pull, level: bool) -> Result<(), ()> {
        // a pull the chip cannot set is not worth failing for: it is tried without one
        for with_pull in [true, false] {
            let wanted = if with_pull { flags(mode, pull) } else { flags(mode, pull) & !(GPIO_V2_LINE_FLAG_BIAS_PULL_UP | GPIO_V2_LINE_FLAG_BIAS_PULL_DOWN | GPIO_V2_LINE_FLAG_BIAS_DISABLED) };
            let result = match self.lines.get_mut(&pin) {
                Some(line) => ioctl(line.fd.as_raw_fd(), SET_CONFIG, &mut config(wanted, level)).map(|_| None),
                None => {
                    let mut request = LineRequest { offsets: [0; 64], consumer: [0; 32], config: config(wanted, level), num_lines: 1, event_buffer_size: 0, padding: [0; 5], fd: -1 };
                    request.offsets[0] = pin as u32;
                    request.consumer[..6].copy_from_slice(b"nodem\0");
                    ioctl(self.file.as_raw_fd(), GET_LINE, &mut request).map(|_| Some(request.fd))
                }
            };
            match result {
                Ok(fd) => {
                    if let Some(fd) = fd {
                        // SAFETY: the kernel gave this descriptor with the request, nobody else has it.
                        self.lines.insert(pin, Line { fd: unsafe { OwnedFd::from_raw_fd(fd) }, mode, pull, level });
                    }
                    let line = self.lines.get_mut(&pin).ok_or(())?;
                    (line.mode, line.pull, line.level) = (mode, pull, level);
                    return Ok(());
                }
                Err(e) if with_pull && e.raw_os_error() == Some(libc::EINVAL) => continue,
                Err(e) => {
                    log::warn!("gpio {pin}: {e}");
                    return Err(());
                }
            }
        }
        Err(())
    }

    pub fn setup(&mut self, pin: i32, mode: Mode) -> Result<(), ()> {
        Self::check(pin)?;
        let (pull, level) = self.lines.get(&pin).map_or((Pull::None, false), |l| (l.pull, l.level));
        self.request(pin, mode, pull, level)
    }

    pub fn set_pull(&mut self, pin: i32, pull: Pull) -> Result<(), ()> {
        let (mode, level) = {
            let line = self.line(pin)?;
            (line.mode, line.level)
        };
        self.request(pin, mode, pull, level)
    }

    pub fn write(&mut self, pin: i32, high: bool) -> Result<(), ()> {
        let line = self.line(pin)?;
        line.level = high;
        // what a program writes to an input is kept for when the pin is made an output
        if line.mode == Mode::Input {
            return Ok(());
        }
        let mut values = LineValues { bits: high as u64, mask: 1 };
        ioctl(line.fd.as_raw_fd(), SET_VALUES, &mut values).map_err(|e| log::warn!("gpio {pin}: {e}"))
    }

    pub fn toggle(&mut self, pin: i32) -> Result<(), ()> {
        let level = self.line(pin)?.level;
        self.write(pin, !level)
    }

    pub fn read(&mut self, pin: i32) -> Result<bool, ()> {
        let line = self.line(pin)?;
        let mut values = LineValues { bits: 0, mask: 1 };
        ioctl(line.fd.as_raw_fd(), GET_VALUES, &mut values).map_err(|e| log::warn!("gpio {pin}: {e}"))?;
        Ok(values.bits & 1 != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_structures_are_the_size_of_the_kernel() {
        assert_eq!(std::mem::size_of::<Attribute>(), 16);
        assert_eq!(std::mem::size_of::<ConfigAttribute>(), 24);
        assert_eq!(std::mem::size_of::<LineConfig>(), 272);
        assert_eq!(std::mem::size_of::<LineRequest>(), 592);
        assert_eq!(std::mem::size_of::<LineValues>(), 16);
        assert_eq!(std::mem::size_of::<ChipInfo>(), 68);
    }

    #[test]
    fn the_requests_are_the_numbers_of_the_kernel() {
        // from linux/gpio.h, as 32 bit arm and aarch64 compute them
        assert_eq!(GET_LINE, 0xC250_B407);
        assert_eq!(SET_CONFIG, 0xC110_B40D);
        assert_eq!(GET_VALUES, 0xC010_B40E);
        assert_eq!(SET_VALUES, 0xC010_B40F);
        assert_eq!(GET_CHIPINFO, 0x8044_B401);
    }

    #[test]
    fn modes_and_pulls_become_flags() {
        assert_eq!(flags(Mode::Input, Pull::Up), GPIO_V2_LINE_FLAG_INPUT | GPIO_V2_LINE_FLAG_BIAS_PULL_UP);
        assert_eq!(flags(Mode::OpenDrain, Pull::None), GPIO_V2_LINE_FLAG_OUTPUT | GPIO_V2_LINE_FLAG_OPEN_DRAIN | GPIO_V2_LINE_FLAG_BIAS_DISABLED);
        assert_eq!(config(GPIO_V2_LINE_FLAG_OUTPUT, true).attrs[0].attr.value, 1);
        assert_eq!(config(GPIO_V2_LINE_FLAG_INPUT, true).num_attrs, 0);
    }
}
