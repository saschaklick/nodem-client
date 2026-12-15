//! The ethernet of the machine the client runs on, as "#stat" shows it: the status of the first wired
//! interface the OS has. It is only read, the OS configures it (Linux only for now; elsewhere it is
//! reported as not connected). The connection to the cloud does not depend on it, or on the wifi: it
//! uses whatever route the OS has.

use crate::wifi::{address_of, gateway_of};

/// What the OS says of the interface; what it does not say is empty.
#[derive(Debug, Default, PartialEq)]
pub struct Status {
    /// "connected" (link and an address), "connecting" (link, no address yet) or "disconnected"
    pub state: &'static str,
    pub interface: String,
    pub ip: String,
    pub mask: String,
    pub gateway: String,
    /// The link speed in Mbit/s
    pub speed: String,
}

impl Status {
    /// The fields of the "#stat" line after "eth,".
    pub fn stat_fields(&self) -> String {
        format!("{},{},{},{},{},{},", self.state, self.interface, self.ip, self.mask, self.gateway, self.speed)
    }
}

/// The state from what the kernel says of the link and whether the interface has an address.
fn state_of(operstate: &str, carrier: bool, has_ip: bool) -> &'static str {
    match (operstate, carrier, has_ip) {
        ("up" | "unknown", true, true) => "connected",
        ("up" | "unknown", true, false) => "connecting",
        _ => "disconnected",
    }
}

/// The link speed of sysfs: "1000", or "-1" when the link is down.
fn speed_of(text: &str) -> String {
    text.trim().parse::<i32>().ok().filter(|s| *s > 0).map(|s| s.to_string()).unwrap_or_default()
}

#[cfg(target_os = "linux")]
mod os {
    use super::*;
    use std::path::Path;

    /// The first wired interface: a real device (it has a `device` entry in sysfs, which loopback, bridges, vlans,
    /// veth and tunnels do not) that is not wireless, by name.
    pub fn default_interface() -> Option<String> {
        let mut names: Vec<String> = std::fs::read_dir("/sys/class/net")
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().join("device").exists() && !e.path().join("wireless").exists() && !e.path().join("phy80211").exists())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort();
        names.into_iter().next()
    }

    fn run(program: &str, args: &[&str]) -> Option<String> {
        let out = std::process::Command::new(program).args(args).output().ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }

    pub fn status(configured: Option<&str>) -> Status {
        let Some(interface) = configured.filter(|i| !i.is_empty()).map(str::to_string).or_else(default_interface) else { return Status { state: "disconnected", ..Default::default() } };
        let sys = Path::new("/sys/class/net").join(&interface);
        let read = |file: &str| std::fs::read_to_string(sys.join(file)).unwrap_or_default();
        let address = run("ip", &["-o", "-4", "addr", "show", "dev", &interface]).and_then(|t| address_of(&t));
        let state = state_of(read("operstate").trim(), read("carrier").trim() == "1", address.is_some());
        let (ip, mask) = address.unwrap_or_default();
        let gateway = run("ip", &["-4", "route", "show", "default", "dev", &interface]).and_then(|t| gateway_of(&t)).unwrap_or_default();
        Status { state, speed: if state == "disconnected" { String::new() } else { speed_of(&read("speed")) }, interface, ip, mask, gateway }
    }
}

#[cfg(not(target_os = "linux"))]
mod os {
    use super::*;

    pub fn status(_: Option<&str>) -> Status {
        Status { state: "disconnected", ..Default::default() }
    }
}

/// The ethernet interface `eth_if` of the config, else the first wired one the OS has.
pub fn status(configured: Option<&str>) -> Status {
    os::status(configured)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_state() {
        assert_eq!(state_of("up", true, true), "connected");
        assert_eq!(state_of("up", true, false), "connecting");
        assert_eq!(state_of("down", false, false), "disconnected");
        assert_eq!(state_of("up", false, true), "disconnected");
        assert_eq!(speed_of("1000\n"), "1000");
        assert_eq!(speed_of("-1\n"), "");
    }
}
