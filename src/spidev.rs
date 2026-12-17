//! The SPI buses of a Linux machine through `/dev/spidev<bus>.<chip select>` (the `spidev` of the kernel, on a Raspberry Pi and on
//! any other board with SPI): a device is opened for a clock, and written to with `write`, which is one transfer.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::os::fd::AsRawFd;

// the ioctls of <linux/spi/spidev.h> ("k", with the size of the argument): the numbers of x86 and ARM
const SPI_IOC_WR_MODE: libc::c_ulong = 0x4001_6B01;
const SPI_IOC_WR_BITS_PER_WORD: libc::c_ulong = 0x4001_6B03;
const SPI_IOC_WR_MAX_SPEED_HZ: libc::c_ulong = 0x4004_6B04;

/// What spidev takes of a `write` at most, when the module does not say (its `bufsiz`).
const BUFSIZ_DEFAULT: usize = 4096;

/// The most bytes one transfer takes: `bufsiz` of the spidev module.
pub fn bufsiz() -> usize {
    std::fs::read_to_string("/sys/module/spidev/parameters/bufsiz").ok().and_then(|s| s.trim().parse().ok()).unwrap_or(BUFSIZ_DEFAULT)
}

pub struct Device {
    file: File,
}

impl Device {
    /// Mode 0, 8 bits per word, clocked at `speed_hz` (the controller uses the next lower one it can make).
    pub fn open(path: &str, speed_hz: u32) -> std::io::Result<Self> {
        let file = OpenOptions::new().write(true).open(path)?;
        let set = |request: libc::c_ulong, value: *const libc::c_void| -> std::io::Result<()> {
            // SAFETY: the argument points to a value of the size the request says, which lives for the call.
            if unsafe { libc::ioctl(file.as_raw_fd(), request as _, value) } < 0 { Err(std::io::Error::last_os_error()) } else { Ok(()) }
        };
        let (mode, bits) = (0u8, 8u8);
        set(SPI_IOC_WR_MODE, &mode as *const u8 as *const _)?;
        set(SPI_IOC_WR_BITS_PER_WORD, &bits as *const u8 as *const _)?;
        set(SPI_IOC_WR_MAX_SPEED_HZ, &speed_hz as *const u32 as *const _)?;
        Ok(Self { file })
    }

    /// One transfer of all the bytes.
    pub fn write(&mut self, bytes: &[u8]) -> std::io::Result<()> {
        self.file.write_all(bytes)
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_transfer_size_is_known() {
        assert!(super::bufsiz() >= 1);
    }
}
