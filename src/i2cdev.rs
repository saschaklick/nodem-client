//! The i2c buses of a Linux machine through `/dev/i2c-<bus>` (the `i2c-dev` of the kernel, on a Raspberry Pi and
//! on any other board that has i2c): the bus number is the port a program addresses it by. The speed of the bus is not up to a program here: the kernel sets it
//! (`dtparam=i2c_arm_baudrate=` in config.txt), `i2c_setup` only opens the bus.

use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;

const I2C_RDWR: libc::c_ulong = 0x0707;
const I2C_M_RD: u16 = 1;

#[repr(C)]
struct Message {
    addr: u16,
    flags: u16,
    len: u16,
    buf: *mut u8,
}

#[repr(C)]
struct Transfer {
    msgs: *mut Message,
    nmsgs: u32,
}

/// The negative status of a transfer a program sees, from the error of the kernel: -1 nothing answered the
/// address, -3 a bus error, -4 a timeout. (The kernel does not tell a data byte that was not acknowledged
/// from an address that was not: both are -1.)
pub fn status_of(errno: i32) -> i16 {
    match errno {
        libc::ENXIO | libc::EREMOTEIO | libc::ENODEV => -1,
        libc::ETIMEDOUT => -4,
        _ => -3,
    }
}

pub struct Bus {
    file: File,
}

impl Bus {
    pub fn open(number: i32) -> std::io::Result<Self> {
        Self::open_path(format!("/dev/i2c-{number}"))
    }

    /// An i2c-dev node by its path.
    pub fn open_path(path: impl AsRef<std::path::Path>) -> std::io::Result<Self> {
        Ok(Self { file: OpenOptions::new().read(true).write(true).open(path)? })
    }

    /// `write` is sent, then `read` bytes are read after a repeated start: the bytes read, or the errno.
    pub fn transfer(&mut self, address: u16, write: &[u8], read: usize) -> Result<Vec<u8>, i32> {
        let mut out = write.to_vec();
        let mut input = vec![0u8; read];
        let mut messages = Vec::new();
        // a transfer of nothing is a probe of the address: it is a write of no bytes
        if !write.is_empty() || read == 0 {
            messages.push(Message { addr: address, flags: 0, len: out.len() as u16, buf: out.as_mut_ptr() });
        }
        if read > 0 {
            messages.push(Message { addr: address, flags: I2C_M_RD, len: read as u16, buf: input.as_mut_ptr() });
        }
        if out.len() > u16::MAX as usize || read > u16::MAX as usize {
            return Err(libc::EINVAL);
        }
        let mut transfer = Transfer { msgs: messages.as_mut_ptr(), nmsgs: messages.len() as u32 };
        // SAFETY: the messages and the buffers they point to live for the call.
        let result = unsafe { libc::ioctl(self.file.as_raw_fd(), I2C_RDWR as _, &mut transfer as *mut Transfer) };
        if result >= 0 {
            return Ok(input);
        }
        let errno = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EIO);
        // not every adapter does a write of no bytes: the address is then probed by reading a byte
        if write.is_empty() && read == 0 && matches!(errno, libc::EOPNOTSUPP | libc::EINVAL) {
            return self.transfer(address, &[], 1).map(|_| Vec::new());
        }
        Err(errno)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_become_statuses() {
        assert_eq!(status_of(libc::ENXIO), -1);
        assert_eq!(status_of(libc::EREMOTEIO), -1);
        assert_eq!(status_of(libc::ETIMEDOUT), -4);
        assert_eq!(status_of(libc::EIO), -3);
    }
}
