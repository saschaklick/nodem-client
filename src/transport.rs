//! Command transports: the desktop's counterparts of the firmware's UART and websocket. Each
//! has its own input buffer and its own replies, so commands of different sources never mix.
//!
//! - Server: one client at a time (a new connection replaces the old one), over TCP (`--port`) or
//!   the local socket / named pipe of the instance (what `--attach` uses).
//! - Console: stdin / stdout, e.g. for typing commands in a terminal.

use std::io::{self, Read, Write};
use std::net::{TcpListener, ToSocketAddrs};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crate::control::ClientControl;
use crate::device::Device;

/// A line longer than this is not a command; dropped rather than stalling the buffer.
const INPUT_MAX: usize = 4096;

/// Input of one source that is not a complete line yet.
#[derive(Default)]
pub struct Input {
    buf: Vec<u8>,
}

impl Input {
    /// Feeds `data` to the device and returns the reply.
    pub fn feed(&mut self, data: &[u8], device: &mut Device, control: &mut ClientControl) -> String {
        self.buf.extend_from_slice(data);
        let mut reply = String::new();
        if self.buf.is_empty() {
            return reply;
        }
        // an empty line (the "\n" of a "\r\n", a blank line) is no command: nodem would answer
        // it with an error of its own
        loop {
            let line_end = if control.in_line_mode() { self.buf.iter().position(|&b| b == b'\n').map(|i| i + 1) } else { None };
            let Some(end) = line_end else { break };
            if self.buf[..end].iter().all(|b| b.is_ascii_whitespace()) {
                self.buf.drain(..end);
                continue;
            }
            // "\r\n" is one terminator: the device would take the "\n" as a line of its own
            let mut line = self.buf[..end].to_vec();
            while matches!(line.last(), Some(b'\n' | b'\r')) {
                line.pop();
            }
            line.push(b'\n');
            device.process_command(&line, &mut reply, control);
            self.buf.drain(..end);
        }
        let consumed = if self.buf.is_empty() { 0 } else { device.process_command(&self.buf, &mut reply, control) };
        self.buf.drain(..consumed);
        if consumed == 0 && self.buf.len() >= INPUT_MAX {
            log::warn!("input without a line terminator, dropping {} bytes", self.buf.len());
            self.buf.clear();
        }
        reply
    }
}

/// Which port the control interface listens on (on the address of `bind`, 127.0.0.1 unless told otherwise).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Port {
    /// This one; tried again every `RETRY` until it is free.
    Fixed(u16),
    /// A random one from 1024 up; another is tried when it is taken, `RANDOM_TRIES` times.
    Random,
}

/// The address the control interface listens on unless told otherwise: this machine only.
pub const BIND_DEFAULT: &str = "127.0.0.1";

/// "bind": an IP address (`127.0.0.1`, `0.0.0.0` for all interfaces, `::1`, `::`).
pub fn parse_bind(text: &str) -> Option<std::net::IpAddr> {
    text.trim().parse().ok()
}

/// How long a fixed port is left alone after it could not be taken.
const RETRY: Duration = Duration::from_secs(10);
/// How many random ports are tried before giving up.
const RANDOM_TRIES: u32 = 10;

impl Port {
    /// "random", or a port number 1-65535.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        if text.eq_ignore_ascii_case("random") {
            return Some(Self::Random);
        }
        text.parse::<u16>().ok().filter(|p| *p != 0).map(Self::Fixed)
    }
}

/// The control interface's TCP port as configured: bound now, or later, or never.
pub struct Listener {
    port: Option<Port>,
    bind: std::net::IpAddr,
    tcp: Option<Server>,
    /// When the next attempt is due, while there is one to make.
    next: Option<Instant>,
    seed: u64,
}

impl Listener {
    /// `None`: no port is opened at all. It listens on `bind`.
    pub fn new(port: Option<Port>, bind: std::net::IpAddr) -> Self {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_nanos() as u64);
        Self { port, bind, tcp: None, next: port.map(|_| Instant::now()), seed: (nanos ^ ((std::process::id() as u64) << 32)) | 1 }
    }

    fn random_port(&mut self) -> u16 {
        // xorshift: the ports only have to differ from run to run
        self.seed ^= self.seed << 13;
        self.seed ^= self.seed >> 7;
        self.seed ^= self.seed << 17;
        1024 + (self.seed % (65536 - 1024)) as u16
    }

    /// Makes the due attempt to listen; the address once it succeeded.
    fn attempt(&mut self) -> Option<std::net::SocketAddr> {
        let bind = self.bind;
        match self.port? {
            Port::Fixed(port) => match Server::tcp((bind, port)) {
                Ok(tcp) => self.tcp = Some(tcp),
                Err(e) => {
                    log::warn!("cannot listen on {bind}:{port}: {e}; trying again in {} s", RETRY.as_secs());
                    self.next = Some(Instant::now() + RETRY);
                    return None;
                }
            },
            Port::Random => {
                for _ in 0..RANDOM_TRIES {
                    let port = self.random_port();
                    match Server::tcp((bind, port)) {
                        Ok(tcp) => {
                            self.tcp = Some(tcp);
                            break;
                        }
                        Err(e) => log::debug!("cannot listen on {bind}:{port}: {e}"),
                    }
                }
                if self.tcp.is_none() {
                    log::error!("no free port found in {RANDOM_TRIES} tries: not listening");
                }
            }
        }
        self.next = None;
        let addr = self.tcp.as_ref().and_then(|t| t.local_addr().ok());
        // the control interface has no login: only this machine is safe to let in
        if addr.is_some() && !bind.is_loopback() {
            log::warn!("the control interface listens on {bind}, which is not this machine only: anyone who can reach it controls the client");
        }
        addr
    }

    /// The address it listens on, while it does.
    pub fn addr(&self) -> Option<std::net::SocketAddr> {
        self.tcp.as_ref().and_then(|t| t.local_addr().ok())
    }

    /// Accepts and serves; returns the address when the port has just been opened.
    pub fn poll(&mut self, device: &mut Device, control: &mut ClientControl) -> Option<std::net::SocketAddr> {
        let opened = if self.next.is_some_and(|at| Instant::now() >= at) { self.attempt() } else { None };
        if let Some(tcp) = &mut self.tcp {
            tcp.poll(device, control);
        }
        opened
    }

    /// Whether replies are still waiting for a slow client.
    pub fn pending(&self) -> bool {
        self.tcp.as_ref().is_some_and(Server::pending)
    }
}

trait Duplex: Read + Write {}
impl<T: Read + Write> Duplex for T {}

/// Accepts a connection, without waiting: the stream (not blocking) and who it is.
type Accept = Box<dyn FnMut() -> Option<(Box<dyn Duplex>, String)>>;

/// A control interface that clients connect to, up to `MAX_CLIENTS` at a time (past that the
/// oldest is dropped): someone attached, and the peripherals of other instances that are linked
/// to this one. Over TCP, or over the local socket of the instance.
pub struct Server {
    accept: Accept,
    addr: Option<std::net::SocketAddr>,
    clients: Vec<(Box<dyn Duplex>, Input, Vec<u8>)>,
}

/// How many clients a control interface serves at once.
const MAX_CLIENTS: usize = 16;

/// Where the local control socket of the instance in `dir` is. On Unix a file in it (so the
/// permissions of the directory and the file say who may connect); on Windows a named pipe,
/// named after the directory.
pub fn local_name(dir: &std::path::Path) -> io::Result<interprocess::local_socket::Name<'static>> {
    local_name_of(dir, "control")
}

/// Where the local socket `<what>.sock` of the instance in `dir` is (`control`, `uart0`, ...).
pub fn local_name_of(dir: &std::path::Path, what: &str) -> io::Result<interprocess::local_socket::Name<'static>> {
    use interprocess::local_socket::{GenericFilePath, GenericNamespaced, ToFsName, ToNsName};
    if cfg!(windows) {
        let full = std::fs::canonicalize(dir)?;
        // FNV-1a: the same name on every start, for any directory
        let hash = full.to_string_lossy().bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0000_0100_0000_01b3));
        let suffix = if what == "control" { String::new() } else { format!("-{what}") };
        format!("nodem-client-{hash:016x}{suffix}").to_ns_name::<GenericNamespaced>().map(|n| n.into_owned())
    } else {
        dir.join(format!("{what}.sock")).to_fs_name::<GenericFilePath>().map(|n| n.into_owned())
    }
}

impl Server {
    pub fn tcp(addr: impl ToSocketAddrs) -> io::Result<Self> {
        let listener = TcpListener::bind(addr)?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr().ok();
        let accept = move || {
            let (stream, peer) = listener.accept().ok()?;
            stream.set_nonblocking(true).ok()?;
            let _ = stream.set_nodelay(true);
            Some((Box::new(stream) as Box<dyn Duplex>, peer.to_string()))
        };
        Ok(Self { accept: Box::new(accept), addr, clients: Vec::new() })
    }

    /// The local socket of the instance in `dir`. The pid file is held by now, so a socket file
    /// that is there is left over from a process that is gone.
    pub fn local(dir: &std::path::Path) -> io::Result<Self> {
        use interprocess::local_socket::traits::{Listener as _, Stream as _};
        use interprocess::local_socket::{ListenerNonblockingMode, ListenerOptions};
        let name = local_name(dir)?;
        #[cfg(unix)]
        let _ = std::fs::remove_file(dir.join("control.sock"));
        let listener = ListenerOptions::new().name(name).nonblocking(ListenerNonblockingMode::Accept).create_sync()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(dir.join("control.sock"), std::fs::Permissions::from_mode(0o600))?;
        }
        let accept = move || {
            let stream = listener.accept().ok()?;
            stream.set_nonblocking(true).ok()?;
            Some((Box::new(stream) as Box<dyn Duplex>, "local".to_string()))
        };
        Ok(Self { accept: Box::new(accept), addr: None, clients: Vec::new() })
    }

    pub fn local_addr(&self) -> io::Result<std::net::SocketAddr> {
        self.addr.ok_or_else(|| io::Error::other("not a TCP server"))
    }

    pub fn poll(&mut self, device: &mut Device, control: &mut ClientControl) {
        if let Some((stream, who)) = (self.accept)() {
            log::info!("control client connected: {who}");
            // the oldest goes when there are too many
            if self.clients.len() >= MAX_CLIENTS {
                self.clients.remove(0);
            }
            self.clients.push((stream, Input::default(), Vec::new()));
        }

        self.clients.retain_mut(|(stream, input, out)| {
            let mut buf = [0u8; 4096];
            let mut closed = false;
            loop {
                match stream.read(&mut buf) {
                    Ok(0) => {
                        closed = true;
                        break;
                    }
                    Ok(n) => out.extend_from_slice(input.feed(&buf[..n], device, control).as_bytes()),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => {
                        closed = true;
                        break;
                    }
                }
            }

            while !out.is_empty() {
                match stream.write(out) {
                    Ok(0) => break,
                    Ok(n) => {
                        out.drain(..n);
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(_) => {
                        closed = true;
                        break;
                    }
                }
            }

            let gone = closed && out.is_empty();
            if gone {
                log::info!("control client disconnected");
            }
            !gone
        });
    }

    /// Whether replies are still waiting for a slow client.
    pub fn pending(&self) -> bool {
        self.clients.iter().any(|(_, _, out)| !out.is_empty())
    }
}

pub struct Console {
    rx: Receiver<Vec<u8>>,
    input: Input,
}

impl Console {
    pub fn start() -> Self {
        let (tx, rx) = mpsc::channel();
        thread::spawn(move || {
            let mut stdin = io::stdin().lock();
            let mut buf = [0u8; 4096];
            while let Ok(n) = stdin.read(&mut buf) {
                if n == 0 || tx.send(buf[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        Self { rx, input: Input::default() }
    }

    pub fn poll(&mut self, device: &mut Device, control: &mut ClientControl) {
        loop {
            match self.rx.try_recv() {
                Ok(data) => {
                    let reply = self.input.feed(&data, device, control);
                    if !reply.is_empty() {
                        let mut stdout = io::stdout().lock();
                        let _ = stdout.write_all(reply.as_bytes());
                        let _ = stdout.flush();
                    }
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
    }
}

#[cfg(test)]
mod port_tests {
    use super::*;

    #[test]
    fn parses_ports() {
        assert_eq!(Port::parse("1234"), Some(Port::Fixed(1234)));
        assert_eq!(Port::parse(" Random "), Some(Port::Random));
        assert_eq!(Port::parse("0"), None);
        assert_eq!(Port::parse("65536"), None);
        assert_eq!(Port::parse("x"), None);
    }

    #[test]
    fn random_ports_are_from_1024_up() {
        let mut l = Listener::new(Some(Port::Random), std::net::Ipv4Addr::LOCALHOST.into());
        assert!((0..1000).all(|_| l.random_port() >= 1024));
    }

    #[test]
    fn bind_is_an_ip_address() {
        assert_eq!(parse_bind("0.0.0.0"), Some(std::net::Ipv4Addr::UNSPECIFIED.into()));
        assert_eq!(parse_bind(" ::1 "), Some(std::net::Ipv6Addr::LOCALHOST.into()));
        assert_eq!(parse_bind(BIND_DEFAULT), Some(std::net::Ipv4Addr::LOCALHOST.into()));
        assert_eq!(parse_bind("localhost"), None);
        assert_eq!(parse_bind(""), None);
    }

    #[test]
    fn random_binds_and_none_does_not() {
        let mut l = Listener::new(Some(Port::Random), std::net::Ipv4Addr::LOCALHOST.into());
        assert!(l.attempt().is_some_and(|a| a.port() >= 1024));
        assert!(Listener::new(None, std::net::Ipv4Addr::LOCALHOST.into()).next.is_none());
    }

    #[test]
    fn a_taken_fixed_port_is_tried_again_later() {
        let taken = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut l = Listener::new(Some(Port::Fixed(taken.local_addr().unwrap().port())), std::net::Ipv4Addr::LOCALHOST.into());
        assert!(l.attempt().is_none());
        assert!(l.next.is_some_and(|at| at > Instant::now() + Duration::from_secs(9)));
        drop(taken);
        l.next = Some(Instant::now());
        assert!(l.attempt().is_some());
        assert!(l.next.is_none());
    }
}
