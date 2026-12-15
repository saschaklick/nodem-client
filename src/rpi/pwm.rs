//! Hardware pwm through the kernel's sysfs pwm (`/sys/class/pwm/pwmchip<n>`). The pin has to be routed to the
//! pwm by the device tree (`dtoverlay=pwm-2chan`, or `pwm` for one channel in config.txt): the kernel then
//! has a pwm chip, and this module only drives it. Which channel a pin has is that of the Pi's SoC: BCM 12 and
//! 18 are channel 0 and 13 and 19 are channel 1 of the two channel chip of a Pi 1 to 4 (so 12 and 18 can not be
//! used together); the four channel chip of a Pi 5 has 12, 13 as 0, 1 and 18, 19 as 2, 3. The `pwm<pin>` entry
//! of the config (`<chip>:<channel>`) names another one.

use std::path::{Path, PathBuf};

const ROOT: &str = "/sys/class/pwm";

/// The pwm chip and channel a pin is on, from the number of channels the chip has.
pub fn channel_of(pin: i32, channels: u32) -> Option<u32> {
    match (pin, channels) {
        (12, _) => Some(0),
        (13, _) => Some(1),
        (18, 4..) => Some(2),
        (19, 4..) => Some(3),
        (18, _) => Some(0),
        (19, _) => Some(1),
        _ => None,
    }
}

/// The first pwm chip the kernel has, with its number of channels.
fn first_chip() -> Option<(PathBuf, u32)> {
    let mut chips: Vec<PathBuf> = std::fs::read_dir(ROOT).ok()?.flatten().map(|e| e.path()).collect();
    chips.sort();
    chips.into_iter().find_map(|p| std::fs::read_to_string(p.join("npwm")).ok()?.trim().parse().ok().map(|n| (p, n)))
}

/// A channel of a pwm chip, exported.
pub struct Channel {
    dir: PathBuf,
    /// The period it runs at, in nanoseconds; 0 until set up.
    period: u64,
}

fn write(path: &Path, value: impl ToString) -> Result<(), ()> {
    std::fs::write(path, value.to_string()).map_err(|e| log::warn!("pwm: {}: {e}", path.display()))
}

impl Channel {
    /// The channel of `pin`; `configured` is `<chip>:<channel>`.
    pub fn open(pin: i32, configured: Option<&str>) -> Result<Self, ()> {
        let (chip, channel) = match configured.filter(|c| !c.is_empty()) {
            Some(text) => {
                let (chip, channel) = text.split_once(':').ok_or(())?;
                (PathBuf::from(format!("{ROOT}/pwmchip{}", chip.trim().parse::<u32>().map_err(|_| ())?)), channel.trim().parse::<u32>().map_err(|_| ())?)
            }
            None => {
                let (chip, channels) = first_chip().ok_or_else(|| log::warn!("pwm: the kernel has no pwm chip (is the pwm overlay in config.txt?)"))?;
                (chip, channel_of(pin, channels).ok_or(())?)
            }
        };
        let dir = chip.join(format!("pwm{channel}"));
        if !dir.exists() {
            write(&chip.join("export"), channel)?;
            // the entry shows up a moment after the export
            for _ in 0..50 {
                if dir.join("enable").exists() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }
        Ok(Self { dir, period: 0 })
    }

    /// Runs at `frequency` Hz with no duty; the frequency it runs at.
    pub fn setup(&mut self, frequency: u32) -> Result<u32, ()> {
        if frequency == 0 {
            return Ok(0);
        }
        let period = 1_000_000_000u64 / frequency as u64;
        if period == 0 {
            return Ok(0);
        }
        // the duty cycle must not be above the period at any moment
        write(&self.dir.join("duty_cycle"), 0)?;
        write(&self.dir.join("period"), period)?;
        write(&self.dir.join("enable"), 1)?;
        self.period = period;
        Ok((1_000_000_000u64 / period) as u32)
    }

    pub fn running(&self) -> bool {
        self.period > 0
    }

    /// The high time in nanoseconds, up to the period.
    pub fn duty_ns(&mut self, nanoseconds: u64) -> Result<(), ()> {
        write(&self.dir.join("duty_cycle"), nanoseconds.min(self.period))
    }

    pub fn duty(&mut self, value: i64, max: i64) -> Result<(), ()> {
        self.duty_ns((self.period as i128 * value.min(max) as i128 / max as i128) as u64)
    }

    pub fn stop(&mut self) -> Result<(), ()> {
        self.period = 0;
        write(&self.dir.join("duty_cycle"), 0)?;
        write(&self.dir.join("enable"), 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_have_the_channels_of_their_chip() {
        assert_eq!(channel_of(12, 2), Some(0));
        assert_eq!(channel_of(18, 2), Some(0));
        assert_eq!(channel_of(19, 2), Some(1));
        assert_eq!(channel_of(18, 4), Some(2));
        assert_eq!(channel_of(19, 4), Some(3));
        assert_eq!(channel_of(13, 4), Some(1));
        assert_eq!(channel_of(5, 2), None);
    }
}
