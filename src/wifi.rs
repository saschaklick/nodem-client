//! The wifi of the machine the client runs on, handed through to the OS: "#wifi" sets the network, "#stat" and
//! "#nvs" read back what the OS says. Nothing of it is kept in the client's config.
//!
//! On Linux the stack is wpa_supplicant, driven with `wpa_cli` (the control socket of the default
//! `/var/run/wpa_supplicant`); the addresses come from `ip`. wpa_supplicant does not run a DHCP client:
//! whatever configures the interface of the system (udhcpc, dhcpcd, a wpa_cli action script) does. Other
//! systems have no backend yet: there, the wifi is reported as not connected and "#wifi" fails.

/// What the OS says of the wifi interface; what it does not say is empty.
#[derive(Debug, Default, PartialEq)]
pub struct Status {
    /// "connected", "connecting" or "disconnected" (as the firmware says)
    pub state: &'static str,
    pub ssid: String,
    pub ip: String,
    pub mask: String,
    pub gateway: String,
    pub rssi: String,
}

impl Status {
    /// The fields of the "#stat" line after "wifi,".
    pub fn stat_fields(&self) -> String {
        format!("{},{},{},{},{},{},", self.state, self.ssid, self.ip, self.mask, self.gateway, self.rssi)
    }
}

/// `key=value` lines of `wpa_cli status` / `signal_poll`.
fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    text.lines().find_map(|l| l.strip_prefix(key)?.strip_prefix('=')).filter(|v| !v.is_empty())
}

/// The state of `wpa_cli status`, as "#stat" names it.
fn state_of(wpa_state: &str) -> &'static str {
    match wpa_state {
        "COMPLETED" => "connected",
        "SCANNING" | "AUTHENTICATING" | "ASSOCIATING" | "ASSOCIATED" | "4WAY_HANDSHAKE" | "GROUP_HANDSHAKE" => "connecting",
        _ => "disconnected",
    }
}

/// Address and mask of `ip -o -4 addr show`: "2: wlan0 inet 192.168.1.5/24 brd ...".
pub(crate) fn address_of(text: &str) -> Option<(String, String)> {
    let cidr = text.split_whitespace().skip_while(|w| *w != "inet").nth(1)?;
    let (ip, bits) = cidr.split_once('/')?;
    let bits: u32 = bits.parse().ok().filter(|b| *b <= 32)?;
    let mask = if bits == 0 { 0 } else { u32::MAX << (32 - bits) };
    Some((ip.to_string(), std::net::Ipv4Addr::from(mask).to_string()))
}

/// The signal of `iw dev <if> link`: "signal: -52 dBm".
fn signal_of(text: &str) -> Option<String> {
    text.lines().find_map(|l| l.trim().strip_prefix("signal:")).and_then(|v| v.split_whitespace().next()).map(str::to_string)
}

/// The gateway of `ip -4 route show default`: "default via 192.168.1.1 dev wlan0".
pub(crate) fn gateway_of(text: &str) -> Option<String> {
    text.split_whitespace().skip_while(|w| *w != "via").nth(1).map(str::to_string)
}

/// The passphrase of the network block of a wpa_supplicant.conf that has `ssid`. A key that the file keeps
/// as 64 hex digits (what wpa_passphrase's `psk=` without quotes is) is not a passphrase and is not given.
fn passphrase_in(conf: &str, ssid: &str) -> Option<String> {
    let mut blocks = conf.split("network=").skip(1);
    blocks.find_map(|block| {
        let value = |key: &str| block.lines().find_map(|l| l.trim().strip_prefix(key)?.strip_prefix('=')).map(str::trim);
        let quoted = |v: &str| v.strip_prefix('"').and_then(|v| v.strip_suffix('"')).map(str::to_string);
        (value("ssid").and_then(quoted).as_deref() == Some(ssid)).then(|| value("psk").and_then(quoted)).flatten()
    })
}

/// The name of an SSID or passphrase as wpa_supplicant takes it, in double quotes.
fn valid_text(text: &str) -> bool {
    !text.contains(['"', '\r', '\n', '\0'])
}

#[cfg(target_os = "linux")]
mod os {
    use super::*;
    use std::process::Command;

    fn run(program: &str, args: &[&str]) -> Result<String, String> {
        let out = Command::new(program).args(args).output().map_err(|e| format!("{program}: {e}"))?;
        if out.status.success() { Ok(String::from_utf8_lossy(&out.stdout).into_owned()) } else { Err(format!("{program} {}: {}", args.join(" "), String::from_utf8_lossy(&out.stdout).trim())) }
    }

    /// `wpa_cli -i <interface> <args>`; the answer must not be FAIL.
    fn wpa(interface: &str, args: &[&str]) -> Result<String, String> {
        let mut all = vec!["-i", interface];
        all.extend_from_slice(args);
        let text = run("wpa_cli", &all)?;
        if text.trim().ends_with("FAIL") { Err(format!("wpa_cli {}: FAIL", args.join(" "))) } else { Ok(text) }
    }

    /// The first wireless interface (it has a `wireless` directory in sysfs), else wlan0.
    pub fn default_interface() -> String {
        let mut names: Vec<String> = std::fs::read_dir("/sys/class/net")
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().join("wireless").is_dir())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        names.sort();
        names.into_iter().next().unwrap_or_else(|| "wlan0".to_string())
    }

    pub fn set(interface: &str, ssid: &str, pass: &str) -> Result<(), String> {
        // the network is replaced: what a device with one wifi setting does
        let listed = wpa(interface, &["list_networks"])?;
        for id in listed.lines().skip_while(|l| !l.starts_with("network id")).skip(1).filter_map(|l| l.split('\t').next()) {
            wpa(interface, &["remove_network", id])?;
        }
        let id = wpa(interface, &["add_network"])?.trim().to_string();
        let id = id.as_str();
        wpa(interface, &["set_network", id, "ssid", &format!("\"{ssid}\"")])?;
        wpa(interface, &["set_network", id, "psk", &format!("\"{pass}\"")])?;
        wpa(interface, &["enable_network", id])?;
        wpa(interface, &["select_network", id])?;
        // wpa_supplicant may not be allowed to write its config (update_config=0): the network is then not kept
        // over a restart of it, which is not an error of this command
        let _ = wpa(interface, &["save_config"]);
        Ok(())
    }

    /// Logs what went wrong with the wifi of the OS once, not at every "#stat".
    fn note(error: &str) {
        static LAST: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());
        if let Ok(mut last) = LAST.lock() {
            if *last != error {
                log::warn!("wifi: {error}");
                *last = error.to_string();
            }
        }
    }

    pub fn status(interface: &str) -> Status {
        // wpa_supplicant knows the state; without it (not running, socket not reachable, another stack) the
        // kernel and iw say what they can
        let mut status = match wpa(interface, &["status"]) {
            Ok(text) if field(&text, "wpa_state").is_some() => Status { state: state_of(field(&text, "wpa_state").unwrap_or("")), ssid: field(&text, "ssid").unwrap_or("").to_string(), ..Default::default() },
            Ok(text) => {
                note(&format!("wpa_cli -i {interface} status says no state: {}", text.trim()));
                from_kernel(interface)
            }
            Err(e) => {
                note(&e);
                from_kernel(interface)
            }
        };
        if let Some((ip, mask)) = run("ip", &["-o", "-4", "addr", "show", "dev", interface]).ok().and_then(|t| address_of(&t)) {
            (status.ip, status.mask) = (ip, mask);
        }
        if let Ok(route) = run("ip", &["-4", "route", "show", "default", "dev", interface]) {
            status.gateway = gateway_of(&route).unwrap_or_default();
        }
        if status.state == "connected" && status.rssi.is_empty() {
            status.rssi = wpa(interface, &["signal_poll"]).ok().and_then(|t| field(&t, "RSSI").map(str::to_string)).or_else(|| run("iw", &["dev", interface, "link"]).ok().and_then(|t| signal_of(&t))).unwrap_or_default();
        }
        status
    }

    /// State, SSID and signal from `iw dev <if> link`, and whether the interface is up.
    fn from_kernel(interface: &str) -> Status {
        let link = run("iw", &["dev", interface, "link"]).unwrap_or_default();
        let up = std::fs::read_to_string(format!("/sys/class/net/{interface}/operstate")).is_ok_and(|s| s.trim() == "up");
        let ssid = link.lines().find_map(|l| l.trim().strip_prefix("SSID:")).map(|v| v.trim().to_string()).unwrap_or_default();
        let associated = link.contains("Connected to");
        Status { state: if associated || (up && !ssid.is_empty()) { "connected" } else { "disconnected" }, ssid, rssi: signal_of(&link).unwrap_or_default(), ..Default::default() }
    }

    /// The configured network: its SSID, and its passphrase if the config file of wpa_supplicant is readable.
    pub fn configured(interface: &str) -> (Option<String>, Option<String>) {
        let ssid = wpa(interface, &["status"]).ok().and_then(|t| field(&t, "ssid").map(str::to_string));
        let conf = ["/etc/wpa_supplicant.conf", "/etc/wpa_supplicant/wpa_supplicant.conf", &format!("/etc/wpa_supplicant/wpa_supplicant-{interface}.conf")].iter().find_map(|p| std::fs::read_to_string(p).ok());
        let pass = ssid.as_deref().zip(conf).and_then(|(ssid, conf)| passphrase_in(&conf, ssid));
        (ssid, pass)
    }
}

#[cfg(not(target_os = "linux"))]
mod os {
    use super::*;

    pub fn default_interface() -> String {
        String::new()
    }
    pub fn set(_: &str, _: &str, _: &str) -> Result<(), String> {
        Err("no wifi backend for this OS".into())
    }
    pub fn status(_: &str) -> Status {
        Status { state: "disconnected", ..Default::default() }
    }
    pub fn configured(_: &str) -> (Option<String>, Option<String>) {
        (None, None)
    }
}

/// The wifi interface: `wifi_if` of the config, else the first the OS has.
pub fn interface(configured: Option<&str>) -> String {
    configured.filter(|i| !i.is_empty()).map(str::to_string).unwrap_or_else(os::default_interface)
}

/// Makes the OS join `ssid`; the same limits as the firmware (SSID 1-32, passphrase 8-63 characters).
pub fn set(interface: &str, ssid: &str, pass: &str) -> Result<(), String> {
    if !(1..=32).contains(&ssid.len()) || !(8..=63).contains(&pass.len()) || !valid_text(ssid) || !valid_text(pass) {
        return Err("malformed ssid or password".into());
    }
    os::set(interface, ssid, pass)
}

pub fn status(interface: &str) -> Status {
    os::status(interface)
}

/// The SSID and passphrase the OS has set, as far as it tells.
pub fn configured(interface: &str) -> (Option<String>, Option<String>) {
    os::configured(interface)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_status() {
        let text = "bssid=aa:bb\nssid=Home\nwpa_state=COMPLETED\nip_address=10.0.0.5\n";
        assert_eq!(field(text, "ssid"), Some("Home"));
        assert_eq!(field(text, "wpa_state").map(state_of), Some("connected"));
        assert_eq!(state_of("SCANNING"), "connecting");
        assert_eq!(state_of("DISCONNECTED"), "disconnected");
        assert_eq!(field("ssid=\n", "ssid"), None);
    }

    #[test]
    fn reads_the_addresses() {
        assert_eq!(address_of("3: wlan0    inet 192.168.1.5/24 brd 192.168.1.255 scope global wlan0"), Some(("192.168.1.5".into(), "255.255.255.0".into())));
        assert_eq!(address_of("3: wlan0 inet 10.1.2.3/20 scope global").unwrap().1, "255.255.240.0");
        assert_eq!(address_of("3: wlan0 inet6 fe80::1/64"), None);
        assert_eq!(gateway_of("default via 192.168.1.1 dev wlan0 metric 600"), Some("192.168.1.1".into()));
        assert_eq!(signal_of("Connected to aa:bb\n\tSSID: Home\n\tsignal: -52 dBm\n"), Some("-52".into()));
        assert_eq!(signal_of("Not connected."), None);
        assert_eq!(gateway_of(""), None);
    }

    #[test]
    fn finds_the_passphrase() {
        let conf = "ctrl_interface=/var/run/wpa_supplicant\nnetwork={\n\tssid=\"Other\"\n\tpsk=\"wrongpass\"\n}\nnetwork={\n\tssid=\"Home\"\n\tpsk=\"secret123\"\n}\n";
        assert_eq!(passphrase_in(conf, "Home"), Some("secret123".into()));
        assert_eq!(passphrase_in(conf, "Nope"), None);
        let hashed = "network={\n\tssid=\"Home\"\n\tpsk=0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n}\n";
        assert_eq!(passphrase_in(hashed, "Home"), None);
    }

    #[test]
    fn checks_the_values() {
        assert!(set("wlan0", "", "password1").is_err());
        assert!(set("wlan0", "x", "short").is_err());
        assert!(set("wlan0", "a\"b", "password1").is_err());
    }
}
