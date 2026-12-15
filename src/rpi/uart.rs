//! A serial port of a Raspberry Pi through its tty device. Port 0 is `/dev/serial0` (the header's uart, which
//! the OS links to `ttyAMA0` or `ttyS0`), else `ttyAMA0`, `ttyS0`; port n is `ttyAMA<n>`. The `uart<n>`
//! entry of the instance's config names another device. Nothing else may use it: a login on it (the console)
//! has to be off.

use std::fs::{File, OpenOptions};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

/// The termios speed constant of a baud rate, none for one the kernel has no constant for.
pub fn speed_of(baud: u32) -> Option<libc::speed_t> {
    Some(match baud {
        1200 => libc::B1200,
        2400 => libc::B2400,
        4800 => libc::B4800,
        9600 => libc::B9600,
        19200 => libc::B19200,
        38400 => libc::B38400,
        57600 => libc::B57600,
        115200 => libc::B115200,
        230400 => libc::B230400,
        460800 => libc::B460800,
        921600 => libc::B921600,
        1000000 => libc::B1000000,
        2000000 => libc::B2000000,
        3000000 => libc::B3000000,
        4000000 => libc::B4000000,
        _ => return None,
    })
}

/// The device of port `port`, `configured` if the config says.
pub fn device_of(port: i32, configured: Option<&str>) -> Option<PathBuf> {
    if let Some(path) = configured.filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(path));
    }
    let candidates: Vec<String> = if port == 0 { vec!["/dev/serial0".into(), "/dev/ttyAMA0".into(), "/dev/ttyS0".into()] } else { vec![format!("/dev/ttyAMA{port}")] };
    candidates.into_iter().map(PathBuf::from).find(|p| p.exists())
}

pub struct Port {
    file: File,
}

impl Port {
    /// Opens the device raw: 8N1 at 9600 until `setup`.
    pub fn open(path: &PathBuf) -> std::io::Result<Self> {
        let file = OpenOptions::new().read(true).write(true).custom_flags(libc::O_NOCTTY | libc::O_NONBLOCK).open(path)?;
        Ok(Self { file })
    }

    /// `baud` in bits per second, `config` as `uart_setup`: bits 0-1 data bits (8 - n), bits 2-3 parity (0 none, 1 even, 2 odd), bit 4 two stop bits.
    pub fn setup(&mut self, baud: u32, config: i32) -> Result<(), ()> {
        let speed = speed_of(baud).ok_or(())?;
        // SAFETY: termios is plain data the kernel fills in; the descriptor is open.
        let mut tio: libc::termios = unsafe { std::mem::zeroed() };
        let fd = self.file.as_raw_fd();
        // SAFETY: as above, on a termios of the right type.
        unsafe {
            if libc::tcgetattr(fd, &mut tio) < 0 {
                return Err(());
            }
            libc::cfmakeraw(&mut tio);
            libc::cfsetispeed(&mut tio, speed);
            libc::cfsetospeed(&mut tio, speed);
        }
        tio.c_cflag |= libc::CLOCAL | libc::CREAD;
        tio.c_cflag &= !(libc::CSIZE | libc::PARENB | libc::PARODD | libc::CSTOPB);
        tio.c_cflag |= match config & 3 {
            0 => libc::CS8,
            1 => libc::CS7,
            2 => libc::CS6,
            _ => libc::CS5,
        };
        match (config >> 2) & 3 {
            0 => {}
            1 => tio.c_cflag |= libc::PARENB,
            2 => tio.c_cflag |= libc::PARENB | libc::PARODD,
            _ => return Err(()),
        }
        if config & 0x10 != 0 {
            tio.c_cflag |= libc::CSTOPB;
        }
        tio.c_cc[libc::VMIN] = 0;
        tio.c_cc[libc::VTIME] = 0;
        // SAFETY: the termios was filled in above.
        if unsafe { libc::tcsetattr(fd, libc::TCSANOW, &tio) } < 0 {
            return Err(());
        }
        // what was received before is not for the program
        // SAFETY: the descriptor is open.
        unsafe { libc::tcflush(fd, libc::TCIOFLUSH) };
        Ok(())
    }

    /// Bytes waiting to be read.
    pub fn available(&self) -> usize {
        let mut count: libc::c_int = 0;
        // SAFETY: FIONREAD writes an int.
        if unsafe { libc::ioctl(self.file.as_raw_fd(), libc::FIONREAD as _, &mut count as *mut libc::c_int) } < 0 { 0 } else { count.max(0) as usize }
    }

    /// Bytes that have been written and not gone out yet.
    pub fn queued(&self) -> usize {
        let mut count: libc::c_int = 0;
        // SAFETY: TIOCOUTQ writes an int.
        if unsafe { libc::ioctl(self.file.as_raw_fd(), libc::TIOCOUTQ as _, &mut count as *mut libc::c_int) } < 0 { 0 } else { count.max(0) as usize }
    }

    /// At most `max` of what has been received, without waiting.
    pub fn take(&mut self, max: usize) -> Vec<u8> {
        let mut buffer = vec![0u8; max.min(self.available())];
        // SAFETY: the buffer is as long as it is said to be.
        let n = unsafe { libc::read(self.file.as_raw_fd(), buffer.as_mut_ptr().cast(), buffer.len()) };
        buffer.truncate(n.max(0) as usize);
        buffer
    }

    /// Sends all of `bytes`, waiting for the room in the driver's buffer for up to a second.
    pub fn send(&mut self, bytes: &[u8]) -> Result<(), ()> {
        let mut sent = 0;
        while sent < bytes.len() {
            // SAFETY: the pointer and length are of the rest of the slice.
            let n = unsafe { libc::write(self.file.as_raw_fd(), bytes[sent..].as_ptr().cast(), bytes.len() - sent) };
            if n >= 0 {
                sent += n as usize;
                continue;
            }
            if std::io::Error::last_os_error().raw_os_error() != Some(libc::EAGAIN) {
                return Err(());
            }
            let mut wait = libc::pollfd { fd: self.file.as_raw_fd(), events: libc::POLLOUT, revents: 0 };
            // SAFETY: one pollfd.
            if unsafe { libc::poll(&mut wait, 1, 1000) } <= 0 {
                return Err(());
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn baud_rates_have_constants() {
        assert_eq!(speed_of(115200), Some(libc::B115200));
        assert_eq!(speed_of(12345), None);
    }

    #[test]
    fn a_configured_device_wins() {
        assert_eq!(device_of(3, Some("/dev/ttyUSB0")), Some(PathBuf::from("/dev/ttyUSB0")));
        assert_eq!(device_of(99, None), None);
    }
}
