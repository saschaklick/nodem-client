//! Keeps track of whether and where an instance runs: while it does, `<instance dir>/pid` holds
//! its process id and `<instance dir>/listen` the address of its control interface. Both are gone
//! once it exits.
//!
//! The pid file is also locked, for as long as the process lives. The operating system releases the
//! lock when the process ends, however it ends, so a file that a crash or `kill -9` left behind
//! can be told from a running instance: a second client of the same instance (which would
//! connect to the cloud as the same device) finds the lock taken and does not start.

use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub struct PidFile {
    /// Holds the lock.
    _file: File,
    pid_path: PathBuf,
    listen_path: PathBuf,
}

impl PidFile {
    /// Records this process as the one running the instance in `dir`; an error if another is.
    pub fn acquire(dir: &Path) -> Result<Self, String> {
        let pid_path = dir.join("pid");
        let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&pid_path).map_err(|e| format!("{}: {e}", pid_path.display()))?;
        match file.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                let mut text = String::new();
                let _ = file.read_to_string(&mut text);
                return Err(match text.trim().parse::<u32>() {
                    Ok(pid) => format!("this instance is already running (pid {pid}, {})", pid_path.display()),
                    Err(_) => format!("this instance is already running ({})", pid_path.display()),
                });
            }
            Err(TryLockError::Error(e)) => return Err(format!("{}: {e}", pid_path.display())),
        }
        // ours now: whatever a dead process left in it goes
        file.set_len(0).and_then(|_| writeln!(file, "{}", std::process::id())).and_then(|_| file.flush()).map_err(|e| format!("{}: {e}", pid_path.display()))?;
        let listen_path = dir.join("listen");
        let _ = fs::remove_file(&listen_path);
        Ok(Self { _file: file, pid_path, listen_path })
    }

    /// The TCP port is closed.
    pub fn clear_listen(&self) {
        let _ = fs::remove_file(&self.listen_path);
    }

    /// Where the control interface listens, e.g. "127.0.0.1:1234".
    pub fn set_listen(&self, addr: &str) {
        if let Err(e) = fs::write(&self.listen_path, format!("{addr}\n")) {
            log::warn!("{}: {e}", self.listen_path.display());
        }
    }
}

/// The pid of the process running the instance in `dir`, if there is one: its pid file is locked
/// (0 if it has no readable pid yet). A file that is not locked was left behind by a process
/// that is gone.
pub fn running(dir: &Path) -> Option<u32> {
    let mut file = File::open(dir.join("pid")).ok()?;
    match file.try_lock_shared() {
        Ok(()) => {
            let _ = file.unlock();
            None
        }
        Err(TryLockError::WouldBlock) => {
            let mut text = String::new();
            let _ = file.read_to_string(&mut text);
            Some(text.trim().parse().unwrap_or(0))
        }
        Err(TryLockError::Error(_)) => None,
    }
}

impl Drop for PidFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.listen_path);
        let _ = fs::remove_file(&self.pid_path);
        // uart sockets that a crash or a signal kept from cleaning up after themselves
        if let Some(dir) = self.pid_path.parent() {
            for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if name.starts_with("uart") && name.ends_with(".sock") {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("nodem-client-test-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn running_tells_a_held_pid_file_from_a_stale_one() {
        let dir = std::env::temp_dir().join(format!("nodem-client-running-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(running(&dir), None, "no file");
        let held = PidFile::acquire(&dir).unwrap();
        assert_eq!(running(&dir), Some(std::process::id()));
        drop(held);
        assert_eq!(running(&dir), None, "released");
        fs::write(dir.join("pid"), "4242\n").unwrap();
        assert_eq!(running(&dir), None, "left behind");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_instance_runs_once_and_leaves_nothing_behind() {
        let dir = temp_dir("pid");
        let first = PidFile::acquire(&dir).unwrap();
        first.set_listen("127.0.0.1:1234");
        assert_eq!(fs::read_to_string(dir.join("pid")).unwrap().trim(), std::process::id().to_string());
        assert_eq!(fs::read_to_string(dir.join("listen")).unwrap().trim(), "127.0.0.1:1234");

        let err = PidFile::acquire(&dir).err().expect("a second one must not start");
        assert!(err.contains(&format!("pid {}", std::process::id())), "{err}");

        drop(first);
        assert!(!dir.join("pid").exists() && !dir.join("listen").exists(), "removed on exit");
        // free again
        let again = PidFile::acquire(&dir).unwrap();
        drop(again);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_file_left_by_a_dead_process_is_taken_over() {
        let dir = temp_dir("stale");
        // what a crash leaves: a pid file and a listen file nobody holds
        fs::write(dir.join("pid"), "999999\n").unwrap();
        fs::write(dir.join("listen"), "127.0.0.1:9\n").unwrap();
        let pid = PidFile::acquire(&dir).unwrap();
        assert_eq!(fs::read_to_string(dir.join("pid")).unwrap().trim(), std::process::id().to_string());
        assert!(!dir.join("listen").exists(), "the old address is not left standing");
        drop(pid);
        let _ = fs::remove_dir_all(&dir);
    }
}
