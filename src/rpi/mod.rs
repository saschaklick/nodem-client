//! The periph interrupt on the hardware of a Raspberry Pi (the `rpi` feature): gpio, i2c, uart and hardware
//! pwm of the machine instead of the simulated peripherals of `peripherals.json`. It uses only the interfaces
//! the kernel has (the gpio character device, `/dev/i2c-*`, tty devices, sysfs pwm), so it is the same on
//! Raspberry Pi OS and on a minimal system, and on all models: what differs between them (the gpio chip of
//! a Pi 5, the pwm chip) is found at run time.
//!
//! Pins are BCM numbers, 0 to 27 (the header). A pin is an input until a program sets it up; one the
//! kernel has given to another driver (i2c, uart, spi on their pins) is refused. There is no adc on a
//! Raspberry Pi: `adc_setup` says 0 for every pin, and the other adc functions are errors.
//!
//! The config of the instance can name what the defaults do not find: `gpio_chip` (path), `uart<port>`
//! (tty device) and `pwm<pin>` (`<chip>:<channel>`).

mod gpio;
mod pwm;
mod uart;

use std::collections::BTreeMap;
use std::path::PathBuf;

use nodem_rs::virtmach::VMAtom;

use crate::i2cdev as i2c;
use crate::int_periph::{Hw, unsigned};

/// What `uart_write_available` says at most.
const UART_ROOM: usize = 1024;

pub struct Rpi {
    gpio: gpio::Chip,
    i2c: BTreeMap<VMAtom, i2c::Bus>,
    uart: BTreeMap<VMAtom, uart::Port>,
    pwm: BTreeMap<VMAtom, pwm::Channel>,
    /// The entries of the config that name devices.
    named: BTreeMap<String, String>,
}

impl Rpi {
    /// The hardware of the machine, or why there is none: it is not a Raspberry Pi, or the kernel has no gpio character device.
    pub fn open(store: &crate::store::Store) -> Result<Self, String> {
        let named: BTreeMap<String, String> = store.list().lines().filter_map(|l| l.split_once('=')).filter(|(k, _)| k.starts_with("uart") || k.starts_with("pwm") || *k == "gpio_chip").map(|(k, v)| (k.to_string(), v.to_string())).collect();
        let path = named.get("gpio_chip").filter(|p| !p.is_empty()).map(PathBuf::from).or_else(gpio::find_chip).ok_or("no gpio chip of a Raspberry Pi (/dev/gpiochip*): not a Raspberry Pi, or the kernel has no gpio character device")?;
        let gpio = gpio::Chip::open(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        log::info!("gpio of the Raspberry Pi: {}", path.display());
        Ok(Self { gpio, i2c: BTreeMap::new(), uart: BTreeMap::new(), pwm: BTreeMap::new(), named })
    }

    /// The pins of a port of masked gpio: bit n of port p is pin p * VMAtom::BITS + n. The first pin and the bits of them that exist.
    fn port_pins(port: VMAtom) -> Option<(i32, u32)> {
        let first = (port as i32).checked_mul(VMAtom::BITS as i32).filter(|_| port >= 0)?;
        let bits = (0..VMAtom::BITS).filter(|bit| gpio::PINS.contains(&(first + *bit as i32))).fold(0u32, |acc, bit| acc | 1 << bit);
        (bits != 0).then_some((first, bits))
    }

    fn pwm(&mut self, pin: VMAtom) -> Result<&mut pwm::Channel, ()> {
        self.pwm.get_mut(&pin).ok_or(())
    }
}

impl Hw for Rpi {
    fn setup(&mut self, pin: VMAtom, mode: VMAtom) -> Result<(), ()> {
        let mode = match mode {
            0 => gpio::Mode::Input,
            1 => gpio::Mode::Output,
            2 => gpio::Mode::OpenDrain,
            _ => return Err(()),
        };
        self.gpio.setup(pin as i32, mode)
    }

    fn set_pull(&mut self, pin: VMAtom, pull: VMAtom) -> Result<(), ()> {
        let pull = match pull {
            0 => gpio::Pull::None,
            1 => gpio::Pull::Up,
            2 => gpio::Pull::Down,
            _ => return Err(()),
        };
        self.gpio.set_pull(pin as i32, pull)
    }

    fn write(&mut self, pin: VMAtom, high: bool) -> Result<(), ()> {
        self.gpio.write(pin as i32, high)
    }

    fn toggle(&mut self, pin: VMAtom) -> Result<(), ()> {
        self.gpio.toggle(pin as i32)
    }

    fn read(&mut self, pin: VMAtom) -> Result<bool, ()> {
        self.gpio.read(pin as i32)
    }

    fn write_mask(&mut self, port: VMAtom, mask: VMAtom, values: VMAtom) -> Result<(), ()> {
        let (first, pins) = Self::port_pins(port).ok_or(())?;
        for bit in (0..VMAtom::BITS).filter(|bit| unsigned(mask) & pins & (1 << bit) != 0) {
            self.gpio.write(first + bit as i32, unsigned(values) & (1 << bit) != 0)?;
        }
        Ok(())
    }

    fn read_mask(&mut self, port: VMAtom, mask: VMAtom) -> Result<VMAtom, ()> {
        let (first, pins) = Self::port_pins(port).ok_or(())?;
        let mut read = 0u32;
        for bit in (0..VMAtom::BITS).filter(|bit| unsigned(mask) & pins & (1 << bit) != 0) {
            if self.gpio.read(first + bit as i32)? {
                read |= 1 << bit;
            }
        }
        Ok(read as VMAtom)
    }

    fn pwm_setup(&mut self, pin: VMAtom, frequency: VMAtom) -> Result<VMAtom, ()> {
        if !self.pwm.contains_key(&pin) {
            let channel = pwm::Channel::open(pin as i32, self.named.get(&format!("pwm{pin}")).map(String::as_str))?;
            self.pwm.insert(pin, channel);
        }
        if frequency <= 0 {
            return Ok(0);
        }
        // a frequency the channel cannot run at leaves it as it was
        Ok(self.pwm(pin)?.setup(frequency as u32).unwrap_or(0).min(VMAtom::MAX as u32) as VMAtom)
    }

    fn pwm_duty(&mut self, pin: VMAtom, value: VMAtom, max: VMAtom) -> Result<(), ()> {
        let channel = self.pwm(pin).ok().filter(|c| c.running()).ok_or(())?;
        if value < 0 || max <= 0 {
            return Err(());
        }
        channel.duty(value as i64, max as i64)
    }

    fn pwm_pulse(&mut self, pin: VMAtom, microseconds: VMAtom) -> Result<(), ()> {
        let channel = self.pwm(pin).ok().filter(|c| c.running()).ok_or(())?;
        if microseconds < 0 {
            return Err(());
        }
        channel.duty_ns(microseconds as u64 * 1000)
    }

    fn pwm_stop(&mut self, pin: VMAtom) -> Result<(), ()> {
        self.pwm(pin)?.stop()
    }

    // a Raspberry Pi has no adc: no pin can be used, as `adc_setup` says
    fn adc_setup(&mut self, _pin: VMAtom, _bits: VMAtom) -> Result<VMAtom, ()> {
        Ok(0)
    }
    fn adc_reference(&mut self, _reference: VMAtom) -> Result<(), ()> {
        Err(())
    }
    fn adc_read(&mut self, _pin: VMAtom) -> Result<VMAtom, ()> {
        Err(())
    }
    fn adc_read_mv(&mut self, _pin: VMAtom) -> Result<VMAtom, ()> {
        Err(())
    }
    fn adc_read_scaled(&mut self, _pin: VMAtom, _max: VMAtom) -> Result<VMAtom, ()> {
        Err(())
    }

    fn uart_setup(&mut self, port: VMAtom, baud: VMAtom, config: VMAtom) -> Result<(), ()> {
        if port < 0 || baud <= 0 || !(0..0x20).contains(&config) {
            return Err(());
        }
        if !self.uart.contains_key(&port) {
            let device = uart::device_of(port as i32, self.named.get(&format!("uart{port}")).map(String::as_str)).ok_or_else(|| log::warn!("uart {port}: no device (the `uart{port}` entry of the config names one)"))?;
            let opened = uart::Port::open(&device).map_err(|e| log::warn!("uart {port}: {}: {e}", device.display()))?;
            self.uart.insert(port, opened);
        }
        self.uart.get_mut(&port).ok_or(())?.setup(baud as u32 * 10, config as i32)
    }

    fn uart_available(&mut self, port: VMAtom) -> Result<VMAtom, ()> {
        Ok(self.uart.get(&port).ok_or(())?.available().min(VMAtom::MAX as usize) as VMAtom)
    }

    fn uart_take(&mut self, port: VMAtom, max: usize) -> Result<Vec<u8>, ()> {
        Ok(self.uart.get_mut(&port).ok_or(())?.take(max))
    }

    fn uart_send(&mut self, port: VMAtom, bytes: &[u8]) -> Result<(), ()> {
        self.uart.get_mut(&port).ok_or(())?.send(bytes)
    }

    fn uart_room(&mut self, port: VMAtom) -> Result<VMAtom, ()> {
        Ok(UART_ROOM.saturating_sub(self.uart.get(&port).ok_or(())?.queued()).min(VMAtom::MAX as usize) as VMAtom)
    }

    fn i2c_setup(&mut self, port: VMAtom, speed: VMAtom) -> Result<(), ()> {
        if port < 0 || speed <= 0 {
            return Err(());
        }
        if !self.i2c.contains_key(&port) {
            let bus = i2c::Bus::open(port as i32).map_err(|e| log::warn!("i2c {port}: /dev/i2c-{port}: {e} (is i2c on in config.txt, and i2c-dev in the kernel?)"))?;
            self.i2c.insert(port, bus);
        }
        // the clock of the bus is the kernel's (dtparam=i2c_arm_baudrate), not the program's
        log::debug!("i2c {port}: {speed} kHz asked for, the bus keeps the speed the kernel set");
        Ok(())
    }

    fn i2c_transfer(&mut self, port: VMAtom, address: VMAtom, write: &[u8], read: usize) -> Result<Result<Vec<u8>, VMAtom>, ()> {
        let bus = self.i2c.get_mut(&port).ok_or(())?;
        if !(0..128).contains(&address) {
            return Err(());
        }
        Ok(bus.transfer(address as u16, write, read).map_err(|errno| i2c::status_of(errno) as VMAtom))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ports_hold_the_pins_of_the_header() {
        let (first, bits) = Rpi::port_pins(0).unwrap();
        assert_eq!(first, 0);
        assert_eq!(bits, 0xFFFF);
        let (first, bits) = Rpi::port_pins(1).unwrap();
        assert_eq!(first, VMAtom::BITS as i32);
        // pins 16 to 27 of a port of 16 pins
        assert_eq!(bits.count_ones(), 28 - VMAtom::BITS);
        assert!(Rpi::port_pins(2).is_none());
        assert!(Rpi::port_pins(-1).is_none());
    }
}
