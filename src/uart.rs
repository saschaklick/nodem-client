//! The wire of a simulated uart: a local socket `uart<no>.sock` in the instance's directory, made
//! when the instance starts and removed when it ends. What a program sends (`uart_write*`) goes out
//! to everything that is connected to it, what is sent into it arrives for the program to read
//! (`uart_read*`). The bytes other instances send over a `connect` (`^uart<no>=...`) arrive the
//! same way.

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Bytes that wait to be read; what arrives while it is full is lost, as in a receive buffer.
const INBOX_CAPACITY: usize = 4096;
/// How often the wire looks for clients and bytes.
const POLL: Duration = Duration::from_millis(5);

/// What has been received and not yet been read.
#[derive(Default)]
pub struct Inbox {
    pub queue: VecDeque<u8>,
    /// Bytes that arrived, since the start.
    pub received: u64,
}

impl Inbox {
    pub fn push(&mut self, bytes: &[u8]) {
        for b in bytes {
            if self.queue.len() < INBOX_CAPACITY {
                self.queue.push_back(*b);
                self.received += 1;
            }
        }
    }
}

pub type SharedInbox = Arc<Mutex<Inbox>>;

pub fn lock(inbox: &SharedInbox) -> std::sync::MutexGuard<'_, Inbox> {
    inbox.lock().unwrap_or_else(|e| e.into_inner())
}

/// The socket of a uart, served by a thread of its own until it is dropped.
pub struct Wire {
    tx: Sender<Vec<u8>>,
    stop: Arc<AtomicBool>,
    path: PathBuf,
    #[cfg(unix)]
    inode: u64,
}

impl Wire {
    /// `uart<port>.sock` in `dir`; what arrives is put into `inbox` (dropped if the uart does not `receive`). A file that is there is left
    /// over from a process that is gone (the pid file is held by now).
    pub fn open(dir: &std::path::Path, port: i32, inbox: SharedInbox, receive: bool) -> std::io::Result<Self> {
        use interprocess::local_socket::traits::{Listener as _, Stream as _};
        use interprocess::local_socket::{ListenerNonblockingMode, ListenerOptions};
        let what = format!("uart{port}");
        let path = dir.join(format!("{what}.sock"));
        let name = crate::transport::local_name_of(dir, &what)?;
        #[cfg(unix)]
        let _ = std::fs::remove_file(&path);
        // the name is removed by Drop, and only if it is still ours
        let listener = ListenerOptions::new().name(name).reclaim_name(false).nonblocking(ListenerNonblockingMode::Accept).create_sync()?;
        #[cfg(unix)]
        let inode = {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            std::fs::metadata(&path)?.ino()
        };
        let (tx, rx): (Sender<Vec<u8>>, Receiver<Vec<u8>>) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        std::thread::spawn(move || {
            // each client with what could not be written to it yet
            let mut clients: Vec<(interprocess::local_socket::Stream, Vec<u8>)> = Vec::new();
            while !stopped.load(Ordering::Relaxed) {
                if let Ok(stream) = listener.accept() {
                    if stream.set_nonblocking(true).is_ok() {
                        clients.push((stream, Vec::new()));
                    }
                }
                while let Ok(bytes) = rx.try_recv() {
                    for (_, out) in clients.iter_mut() {
                        out.extend_from_slice(&bytes);
                    }
                }
                clients.retain_mut(|(stream, out)| {
                    let mut buf = [0u8; 512];
                    loop {
                        match stream.read(&mut buf) {
                            Ok(0) => return false,
                            Ok(n) if receive => lock(&inbox).push(&buf[..n]),
                            Ok(_) => {}
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                            Err(_) => return false,
                        }
                    }
                    while !out.is_empty() {
                        match stream.write(out) {
                            Ok(0) => return false,
                            Ok(n) => {
                                out.drain(..n);
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                            Err(_) => return false,
                        }
                    }
                    true
                });
                std::thread::sleep(POLL);
            }
        });
        Ok(Self { tx, stop, path, #[cfg(unix)] inode })
    }

    /// What the program sent.
    pub fn send(&self, bytes: &[u8]) {
        let _ = self.tx.send(bytes.to_vec());
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // a newer instance of the same wire (a restart) has a file of its own by then
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            if std::fs::metadata(&self.path).is_ok_and(|m| m.ino() == self.inode) {
                let _ = std::fs::remove_file(&self.path);
            }
        }
        #[cfg(not(unix))]
        let _ = &self.path;
    }
}
