//! Links between the peripherals of instances: an input of `peripherals.json` with a `connect`
//! (`"<instance>.<pin>"`) tells the instance named there, over its local control socket, the level
//! it has: `^<pin>=<0|1>`, answered with `^0`, or `^1` if it is not understood, `^2` if the pin is
//! no input there and `^3` if it is an input that does not take that kind of value. A `pwm`
//! with one tells its duty cycle, as a value from 0 to `PWM_MAX` (2^15, the whole period), and its
//! frequency: `^pwm<pin>=<value>,<hz>`, which an `adc` of that pin there takes as its voltage.
//!
//! The instance is told by its directory name (the id) or its `device_name`. It does not have
//! to be up: the level is delivered once it is, and again when it changes. A thread of its own
//! does the connecting, so that the client never waits for another one.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::{Duration, Instant};

/// How often what could not be delivered is tried again.
const RETRY: Duration = Duration::from_secs(2);
/// How long an instance has to answer.
const ANSWER: Duration = Duration::from_secs(2);

/// The duty cycle of a pwm that is the whole period, as it is told.
pub const PWM_MAX: i64 = 1 << 15;

/// What is told about a pin of another instance.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    /// The level of an input.
    Level(bool),
    /// A pwm: the duty cycle, 0 to 1, and the frequency in Hz (0 while it is stopped).
    Pwm { duty: f64, hz: u32 },
    /// Bytes a uart sent.
    Uart(Vec<u8>),
}

/// The most bytes of a uart that go into one command.
const UART_CHUNK: usize = 128;

/// Bytes as the ASCII payload of a `^uart` command: `\\`, `\n` and `\r` are escaped, anything else
/// that is not printable (and a space at either end) is `\xHH`.
pub fn escape(bytes: &[u8]) -> String {
    let mut out = String::new();
    for (i, b) in bytes.iter().enumerate() {
        match *b {
            b'\\' => out.push_str("\\\\"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b' ' if i == 0 || i + 1 == bytes.len() => out.push_str("\\x20"),
            0x20..=0x7e => out.push(*b as char),
            b => out.push_str(&format!("\\x{b:02x}")),
        }
    }
    out
}

/// The bytes of a payload made by `escape`; none if it is not ASCII or has a bad escape.
pub fn unescape(text: &str) -> Option<Vec<u8>> {
    if !text.is_ascii() {
        return None;
    }
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'\\' {
            out.push(bytes[i]);
            i += 1;
            continue;
        }
        match bytes.get(i + 1)? {
            b'\\' => { out.push(b'\\'); i += 2 }
            b'n' => { out.push(b'\n'); i += 2 }
            b'r' => { out.push(b'\r'); i += 2 }
            b'x' => {
                let hex = text.get(i + 2..i + 4)?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 4;
            }
            _ => return None,
        };
    }
    Some(out)
}

impl Value {
    /// The command line for `pin`.
    pub fn command(&self, pin: i32) -> String {
        match self {
            Value::Level(level) => format!("^{pin}={}", *level as u8),
            Value::Pwm { duty, hz } => format!("^pwm{pin}={},{hz}", (duty.clamp(0.0, 1.0) * PWM_MAX as f64).round() as i64),
            Value::Uart(bytes) => format!("^uart{pin}={}", escape(bytes)),
        }
    }
}

/// A value for a pin of another instance.
pub struct Message {
    pub target: String,
    pub pin: i32,
    pub value: Value,
}

/// What a `connect` says: the instance and its pin.
pub fn parse(text: &str) -> Result<(String, i32), String> {
    let (target, pin) = text.trim().rsplit_once('.').ok_or_else(|| format!("{text:?} is not <instance>.<pin>"))?;
    let pin: i32 = pin.trim().parse().ok().filter(|p| *p >= 0).ok_or_else(|| format!("{text:?}: {pin:?} is not a pin number"))?;
    let target = target.trim();
    if target.is_empty() {
        return Err(format!("{text:?} names no instance"));
    }
    Ok((target.to_string(), pin))
}

/// The directory of the instance of that id or name.
fn find(conf: &Path, target: &str) -> Option<PathBuf> {
    let ids = crate::store::instances(conf);
    let named = |id: &&String| crate::store::read_defaults(&conf.join(id)).is_ok_and(|c| c.get("device_name").is_some_and(|n| n == target));
    let id = ids.iter().find(|id| *id == target).or_else(|| ids.iter().find(named))?;
    Some(conf.join(id))
}

/// Tells the instance; `Err` if it cannot be reached (it is not up), else the code it answered.
fn deliver(conf: &Path, message: &Message) -> Result<u8, String> {
    use interprocess::local_socket::Stream;
    use interprocess::local_socket::traits::Stream as _;
    let dir = find(conf, &message.target).ok_or("no such instance")?;
    crate::pidfile::running(&dir).ok_or("it is not running")?;
    let name = crate::transport::local_name(&dir).map_err(|e| e.to_string())?;
    let mut stream = Stream::connect(name).map_err(|e| e.to_string())?;
    stream.set_nonblocking(true).map_err(|e| e.to_string())?;
    let line = format!("{}\n", message.value.command(message.pin));
    let mut data = line.as_bytes();
    let until = Instant::now() + ANSWER;
    while !data.is_empty() {
        match stream.write(data) {
            Ok(n) => data = &data[n..],
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
            Err(e) => return Err(e.to_string()),
        }
        if Instant::now() >= until {
            return Err("no answer".into());
        }
    }
    let mut reply = String::new();
    let mut buf = [0u8; 64];
    while Instant::now() < until {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => reply.push_str(&String::from_utf8_lossy(&buf[..n])),
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => std::thread::sleep(Duration::from_millis(5)),
            Err(e) => return Err(e.to_string()),
        }
        if let Some(code) = reply.lines().find_map(|l| l.trim().strip_prefix('^')?.parse::<u8>().ok()) {
            return Ok(code);
        }
    }
    Err("no answer".into())
}

/// Starts the thread that delivers messages; it ends when the returned sender is dropped.
pub fn start(conf: PathBuf) -> Sender<Message> {
    let (tx, rx) = mpsc::channel::<Message>();
    std::thread::spawn(move || {
        // per (instance, pin): the level that is to be there, and whether it was delivered
        let mut wanted: BTreeMap<(String, i32), (Value, bool)> = BTreeMap::new();
        let mut warned: BTreeMap<(String, i32), bool> = BTreeMap::new();
        loop {
            // bytes of uarts are a stream: all of them, in order, and tried once
            let mut streams: Vec<Message> = Vec::new();
            let mut take = |message: Message, wanted: &mut BTreeMap<(String, i32), (Value, bool)>| match message.value {
                Value::Uart(bytes) => match streams.last_mut() {
                    Some(Message { target, pin, value: Value::Uart(last) }) if *target == message.target && *pin == message.pin && last.len() + bytes.len() <= UART_CHUNK => last.extend(bytes),
                    _ => streams.push(Message { value: Value::Uart(bytes), ..message }),
                },
                value => {
                    wanted.insert((message.target, message.pin), (value, false));
                }
            };
            match rx.recv_timeout(RETRY) {
                Ok(message) => {
                    take(message, &mut wanted);
                    // whatever else is waiting is there already: the latest level counts
                    while let Ok(message) = rx.try_recv() {
                        take(message, &mut wanted);
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
            for message in streams {
                let key = (message.target.clone(), message.pin);
                match deliver(&conf, &message) {
                    Ok(0) => {
                        warned.remove(&key);
                    }
                    Ok(code) => log::warn!("{}.{}: refused uart data (^{code})", message.target, message.pin),
                    Err(e) => {
                        if !warned.insert(key, true).unwrap_or(false) {
                            log::warn!("{}.{}: uart data not delivered ({e}), dropped", message.target, message.pin);
                        }
                    }
                }
            }
            for ((target, pin), (value, delivered)) in wanted.iter_mut().filter(|(_, (_, delivered))| !delivered) {
                let message = Message { target: target.clone(), pin: *pin, value: value.clone() };
                let key = (target.clone(), *pin);
                match deliver(&conf, &message) {
                    Ok(0) => {
                        *delivered = true;
                        warned.remove(&key);
                    }
                    Ok(code) => {
                        *delivered = true;
                        log::warn!("{target}.{pin}: refused {} (^{code})", value.command(*pin));
                    }
                    Err(e) => {
                        if !warned.insert(key, true).unwrap_or(false) {
                            log::warn!("{target}.{pin}: not delivered ({e}), trying again until it is");
                        }
                    }
                }
            }
        }
    });
    tx
}

#[cfg(test)]
mod tests {
    use super::{Value, parse};

    #[test]
    fn values_are_sent_as_commands() {
        assert_eq!(Value::Level(true).command(4), "^4=1");
        assert_eq!(Value::Level(false).command(4), "^4=0");
        assert_eq!(Value::Pwm { duty: 0.5, hz: 1000 }.command(2), "^pwm2=16384,1000");
        assert_eq!(Value::Pwm { duty: 1.0 / 3.0, hz: 50 }.command(2), "^pwm2=10923,50");
        assert_eq!(Value::Pwm { duty: 0.0, hz: 0 }.command(7), "^pwm7=0,0");
        assert_eq!(Value::Pwm { duty: 3.0, hz: 1 }.command(7), "^pwm7=32768,1");
        assert_eq!(Value::Uart(b"hi there".to_vec()).command(0), "^uart0=hi there");
    }

    #[test]
    fn uart_bytes_survive_the_escaping() {
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(super::unescape(&super::escape(&all)), Some(all));
        assert_eq!(super::unescape(&super::escape(b" a b ")), Some(b" a b ".to_vec()));
        assert_eq!(super::escape(b"a\r\n\\"), "a\\r\\n\\\\");
        assert!(super::escape(&[0x80, 7, b' ']).is_ascii());
        for bad in ["\\q", "\\", "\\x4", "\\xzz", "é"] {
            assert_eq!(super::unescape(bad), None, "{bad}");
        }
    }

    #[test]
    fn connections_name_an_instance_and_a_pin() {
        assert_eq!(parse("512-1.4"), Ok(("512-1".to_string(), 4)));
        assert_eq!(parse(" my.device.12 "), Ok(("my.device".to_string(), 12)));
        for bad in ["", "512-1", ".4", "512-1.", "512-1.x", "512-1.-3"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
