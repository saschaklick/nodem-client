//! The nodem cloud: one-time registration over HTTPS and the websocket the cloud sends its
//! commands (and packages) over - the same protocol as nodem-esp32's websocket.rs.
//!
//! TLS trusts the root certificates (`*.pem`) in the conf dir only, like the firmware trusts the
//! ones it has built in.

use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::path::Path;
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rustls::pki_types::{CertificateDer, ServerName, pem::PemObject};
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use tungstenite::client::IntoClientRequest;
use tungstenite::http::HeaderValue;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Connector, Message};

use crate::control::ClientControl;
use crate::device::Device;
use crate::transport::Input;

const TIMEOUT: Duration = Duration::from_secs(10);
const RECONNECT_DELAY: Duration = Duration::from_secs(5);

pub struct Credentials {
    pub id: String,
    pub secret: String,
    pub name: String,
}

/// What the websocket worker reports, and what it is told.
pub struct Shared {
    /// "connecting", "connected" or "disconnected"
    pub connection: &'static str,
    /// Seconds between the pings the cloud uses to see that the client is alive.
    pub ping_secs: u64,
}

pub type Status = Arc<Mutex<Shared>>;

/// A TLS configuration trusting the `*.pem` files of `conf`.
pub fn tls_config(conf: &Path) -> Result<Arc<ClientConfig>, String> {
    let mut roots = RootCertStore::empty();
    let entries = std::fs::read_dir(conf).map_err(|e| format!("{}: {e}", conf.display()))?;
    for path in entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|e| e == "pem")) {
        for cert in CertificateDer::pem_file_iter(&path).map_err(|e| format!("{}: {e}", path.display()))? {
            let cert = cert.map_err(|e| format!("{}: {e}", path.display()))?;
            roots.add(cert).map_err(|e| format!("{}: {e}", path.display()))?;
        }
    }
    if roots.is_empty() {
        return Err(format!("no root certificate (*.pem) in {}", conf.display()));
    }
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| e.to_string())?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Ok(Arc::new(config))
}

/// "host" or "host:port" (443 without), as the cloud host of the firmware.
fn split_host(host: &str) -> Result<(&str, u16), String> {
    match host.rsplit_once(':') {
        Some((name, port)) => Ok((name, port.parse().map_err(|_| format!("bad port in cloud host {host:?}"))?)),
        None => Ok((host, 443)),
    }
}

fn tcp_connect(name: &str, port: u16) -> Result<TcpStream, String> {
    let mut last = format!("{name}: no address");
    for addr in (name, port).to_socket_addrs().map_err(|e| format!("{name}: {e}"))? {
        match TcpStream::connect_timeout(&addr, TIMEOUT) {
            Ok(stream) => return Ok(stream),
            Err(e) => last = format!("{addr}: {e}"),
        }
    }
    Err(last)
}

/// "chunked" transfer encoding of an HTTP body.
fn dechunk(mut data: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let eol = data.windows(2).position(|w| w == b"\r\n")?;
        let size = usize::from_str_radix(std::str::from_utf8(&data[..eol]).ok()?.split(';').next()?.trim(), 16).ok()?;
        data = &data[eol + 2..];
        if size == 0 {
            return Some(out);
        }
        out.extend_from_slice(data.get(..size)?);
        data = data.get(size + 2..)?;
    }
}

/// The one-time registration: `POST /api/devices/register` with `#reg,<code>,<serial>,<name>`,
/// answered by `#id,<id>,<secret>,<name>`; the name is the one the cloud made unique.
pub fn register(host: &str, tls: &Arc<ClientConfig>, code: &str, serial: &str, name: &str) -> Result<Credentials, String> {
    let (hostname, port) = split_host(host)?;
    let tcp = tcp_connect(hostname, port)?;
    tcp.set_read_timeout(Some(TIMEOUT)).and_then(|_| tcp.set_write_timeout(Some(TIMEOUT))).map_err(|e| e.to_string())?;
    let server = ServerName::try_from(hostname.to_string()).map_err(|e| format!("{hostname}: {e}"))?;
    let connection = ClientConnection::new(tls.clone(), server).map_err(|e| e.to_string())?;
    let mut stream = StreamOwned::new(connection, tcp);

    let body = format!("#reg,{code},{serial},{name}\r\n");
    let request = format!(
        "POST /api/devices/register HTTP/1.1\r\nHost: {host}\r\nContent-Type: text/plain\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(request.as_bytes()).and_then(|_| stream.flush()).map_err(|e| format!("{host}: {e}"))?;

    // the peer may close without a TLS close_notify: whatever arrived up to then is the answer
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response);

    let split = response.windows(4).position(|w| w == b"\r\n\r\n").ok_or_else(|| format!("{host}: no HTTP response"))?;
    let head = String::from_utf8_lossy(&response[..split]).into_owned();
    let raw_body = &response[split + 4..];
    let status: u16 = head.split_whitespace().nth(1).and_then(|s| s.parse().ok()).ok_or("bad HTTP response")?;
    let chunked = head.lines().any(|l| l.to_ascii_lowercase().replace(' ', "").starts_with("transfer-encoding:chunked"));
    let body = if chunked { dechunk(raw_body).ok_or("bad chunked HTTP body")? } else { raw_body.to_vec() };
    let body = String::from_utf8_lossy(&body).trim().to_string();

    if !(200..300).contains(&status) {
        return Err(format!("registration rejected (HTTP {status}): {body}"));
    }
    let mut fields = body.splitn(4, ',');
    match (fields.next(), fields.next(), fields.next(), fields.next()) {
        (Some("#id"), Some(id), Some(secret), issued) if !id.is_empty() && !secret.is_empty() => {
            Ok(Credentials { id: id.to_string(), secret: secret.to_string(), name: issued.filter(|n| !n.is_empty()).unwrap_or(name).to_string() })
        }
        _ => Err(format!("unexpected registration response: {body:?}")),
    }
}

/// The websocket connection to the cloud: a worker thread connects (again and again), sends
/// the pings and passes what the cloud sends; commands are run here, on the thread of the device.
pub struct Cloud {
    incoming: Receiver<Vec<u8>>,
    outgoing: Sender<String>,
    input: Input,
    pub status: Status,
}

impl Cloud {
    pub fn start(host: String, credentials: &Credentials, tls: Arc<ClientConfig>, ping_secs: u64) -> Self {
        let (in_tx, incoming) = mpsc::channel();
        let (outgoing, out_rx) = mpsc::channel();
        let status = Arc::new(Mutex::new(Shared { connection: "connecting", ping_secs }));
        let worker = Worker { host, id: credentials.id.clone(), secret: credentials.secret.clone(), tls, status: status.clone(), in_tx, out_rx };
        thread::spawn(move || worker.run());
        Self { incoming, outgoing, input: Input::default(), status }
    }

    pub fn poll(&mut self, device: &mut Device, control: &mut ClientControl) {
        loop {
            match self.incoming.try_recv() {
                Ok(message) => {
                    control.remote = true;
                    let reply = self.input.feed(&message, device, control);
                    control.remote = false;
                    if !reply.is_empty() {
                        let _ = self.outgoing.send(reply);
                    }
                }
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => break,
            }
        }
    }
}

struct Worker {
    host: String,
    id: String,
    secret: String,
    tls: Arc<ClientConfig>,
    status: Status,
    in_tx: Sender<Vec<u8>>,
    out_rx: Receiver<String>,
}

type Socket = tungstenite::WebSocket<MaybeTlsStream<TcpStream>>;

impl Worker {
    fn set_connection(&self, connection: &'static str) {
        if let Ok(mut status) = self.status.lock() {
            status.connection = connection;
        }
    }

    fn connect(&self) -> Result<Socket, String> {
        let (name, port) = split_host(&self.host)?;
        let tcp = tcp_connect(name, port)?;
        tcp.set_read_timeout(Some(TIMEOUT)).and_then(|_| tcp.set_write_timeout(Some(TIMEOUT))).map_err(|e| e.to_string())?;

        let mut request = format!("wss://{}/ws/device", self.host).into_client_request().map_err(|e| e.to_string())?;
        for (header, value) in [("X-Device-Id", &self.id), ("X-Device-Secret", &self.secret)] {
            request.headers_mut().insert(header, HeaderValue::from_str(value).map_err(|e| e.to_string())?);
        }
        let (socket, _) = tungstenite::client_tls_with_config(request, tcp, None, Some(Connector::Rustls(self.tls.clone())))
            .map_err(|e| e.to_string())?;
        Ok(socket)
    }

    fn run(self) {
        loop {
            self.set_connection("connecting");
            match self.connect() {
                Ok(mut socket) => {
                    log::info!("connected to {}", self.host);
                    self.set_connection("connected");
                    let reason = self.serve(&mut socket);
                    log::warn!("disconnected from {}: {reason}", self.host);
                }
                Err(e) => log::warn!("connecting to {} failed: {e}", self.host),
            }
            self.set_connection("disconnected");
            thread::sleep(RECONNECT_DELAY);
            // nothing queued for the old connection is of any use on the next one
            while self.out_rx.try_recv().is_ok() {}
        }
    }

    /// Runs the connection until it ends; returns why.
    fn serve(&self, socket: &mut Socket) -> String {
        // short reads, so sending and pinging are not held up by a quiet cloud
        let timeout = Some(Duration::from_millis(50));
        let _ = match socket.get_mut() {
            MaybeTlsStream::Plain(tcp) => tcp.set_read_timeout(timeout),
            MaybeTlsStream::Rustls(stream) => stream.sock.set_read_timeout(timeout),
            _ => Ok(()),
        };

        let started = Instant::now();
        let mut last_ping = Instant::now();
        loop {
            match socket.read() {
                Ok(Message::Text(text)) => {
                    if self.in_tx.send(text.as_bytes().to_vec()).is_err() {
                        return "shutting down".into();
                    }
                }
                Ok(Message::Binary(data)) => {
                    if self.in_tx.send(data.to_vec()).is_err() {
                        return "shutting down".into();
                    }
                }
                Ok(Message::Close(frame)) => return format!("closed by the cloud ({frame:?})"),
                Ok(_) => {}
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => {}
                Err(e) => return e.to_string(),
            }

            while let Ok(reply) = self.out_rx.try_recv() {
                if let Err(e) = socket.send(Message::text(reply)) {
                    return e.to_string();
                }
            }

            let ping_secs = self.status.lock().map_or(60, |s| s.ping_secs).max(1);
            if last_ping.elapsed() >= Duration::from_secs(ping_secs) {
                last_ping = Instant::now();
                // "ping,<uptime_s>,<events>": the client has no events to report
                if let Err(e) = socket.send(Message::text(format!("ping,{},0", started.elapsed().as_secs()))) {
                    return e.to_string();
                }
            }
        }
    }
}
