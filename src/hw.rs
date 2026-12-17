//! What this build of the client can drive: an output is there when its feature is on and the OS has what it needs. The client
//! neither reports an output it cannot drive (in "#stat" and "#cfg") nor accepts a setting for it (a command, an entry of the config,
//! a driver of the "#nodem" line).
//!
//! - `fb`: a framebuffer device (`/dev/fb<n>`) of Linux, or one in memory; the `fb` feature (the `rpi` feature has it).
//! - `oled`: an OLED on the i2c bus of the machine (`/dev/i2c-<n>` of Linux); the `oled` feature (the `rpi` feature has it).
//! - `iled`: intelligent LEDs on an SPI bus of the machine (`/dev/spidev<n>.<m>` of Linux); the `iled` feature (the `rpi` feature has it).
//! - `hub75`: an LED matrix; there is no driver for it yet.

pub const SDL2: bool = cfg!(feature = "sdl2");
pub const FB: bool = cfg!(all(feature = "fb", target_os = "linux"));
pub const OLED: bool = cfg!(all(feature = "oled", target_os = "linux"));
pub const ILED: bool = cfg!(all(feature = "iled", target_os = "linux"));
pub const HUB75: bool = false;

/// Whether the output of that name ("fb", "oled", "iled", "hub75"; the window "sdl2" or its old name "output" is always taken) can be driven.
pub fn supported(driver: &str) -> bool {
    match driver {
        "fb" => FB,
        "oled" => OLED,
        "iled" => ILED,
        "hub75" => HUB75,
        _ => true,
    }
}

/// The entries of a config that are for outputs that cannot be driven: their keys.
pub const UNSUPPORTED_KEYS: [(&str, &[&str]); 4] = [("fb", &["fb"]), ("oled", &["oled", "oled_dev"]), ("iled", &["iled", "iled_dev"]), ("hub75", &["hub75"])];
