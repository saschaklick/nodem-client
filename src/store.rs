//! Persistent key/value store and package storage - the desktop stand-in for the firmware's
//! config_store.c / NVS ("config" file) and the "pkg" flash partition ("pkg.bin" file).

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Largest package that is accepted for an upload, the size of the "pkg" partition on a device.
pub const PKG_CAPACITY: usize = 16 * 1024 * 1024;

/// Name of the default package in the conf dir.
pub const DEFAULT_PKG: &str = "int.pkg";

type Map = BTreeMap<String, String>;

fn read_map(path: &Path) -> io::Result<Map> {
    let mut map = Map::new();
    match fs::read_to_string(path) {
        Ok(text) => {
            for line in text.lines() {
                if let Some((key, value)) = line.split_once('=') {
                    map.insert(key.to_string(), value.to_string());
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    Ok(map)
}

/// An instance's configuration and package, in `<conf>/<id>/`. Whatever it does not have itself
/// comes from the defaults in the conf dir: its `config` file and the package `int.pkg`.
pub struct Store {
    dir: PathBuf,
    conf: PathBuf,
    map: Map,
    defaults: Map,
}

/// A name for a device that was given none: "Nodem-" and six random lower-case hex digits.
pub fn random_name() -> String {
    use std::hash::{BuildHasher, Hasher};
    let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
    hasher.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos()));
    hasher.write_u32(std::process::id());
    format!("Nodem-{:06x}", hasher.finish() & 0xff_ffff)
}

/// Instance ids are directory names: nothing that could leave the conf dir.
pub fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The ids of the instances in `conf`: sub-directories with a config file (one that is not
/// registered yet gets its device id when it is run).
pub fn instances(conf: &Path) -> Vec<String> {
    let mut ids: Vec<String> = fs::read_dir(conf)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|id| valid_id(id))
        .filter(|id| conf.join(id).join("config").is_file())
        .collect();
    ids.sort();
    ids
}

/// Whether `name` matches `pattern`: `*` is any characters or none, `?` exactly one.
pub fn wildcard_match(pattern: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    let (mut pi, mut ni) = (0, 0);
    // where the last `*` was, and how much of the name it has taken so far
    let mut star: Option<(usize, usize)> = None;
    while ni < n.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ni));
            pi += 1;
        } else if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if let Some((sp, sn)) = star {
            pi = sp + 1;
            ni = sn + 1;
            star = Some((sp, sn + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

pub fn has_wildcard(text: &str) -> bool {
    text.contains(['*', '?'])
}

/// The instances of `conf` a name stands for: the name itself, or for one with wildcards all the
/// instances that match it (an error for none).
pub fn expand(conf: &Path, name: &str) -> Result<Vec<String>, String> {
    if !has_wildcard(name) {
        return Ok(vec![name.to_string()]);
    }
    let found: Vec<String> = instances(conf).into_iter().filter(|id| wildcard_match(name, id)).collect();
    if found.is_empty() {
        return Err(format!("no instance matches {name:?} in {}", conf.display()));
    }
    Ok(found)
}

impl Store {
    /// Opens (and creates) the instance `id` of the conf dir; the defaults are read again
    /// every time.
    pub fn open(conf: &Path, id: &str) -> io::Result<Self> {
        if !valid_id(id) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid id"));
        }
        let dir = conf.join(id);
        fs::create_dir_all(&dir)?;
        Ok(Self { map: read_map(&dir.join("config"))?, defaults: read_map(&conf.join("config"))?, dir, conf: conf.to_path_buf() })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The name of the instance: the `name` entry of its config, else the name of its directory.
    pub fn name(&self) -> String {
        self.get_str("name").filter(|n| !n.is_empty()).map(str::to_string).unwrap_or_else(|| self.dir.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned()))
    }

    /// The conf dir the instance is in.
    #[cfg(feature = "peripherals")]
    pub fn conf_dir(&self) -> &Path {
        &self.conf
    }

    #[cfg(feature = "peripherals")]
    /// A file of the instance (`peripherals.json`, ...), else the one of the same name in the conf dir.
    pub fn find_file(&self, name: &str) -> Option<PathBuf> {
        [self.dir.join(name), self.conf.join(name)].into_iter().find(|p| p.is_file())
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.map.get(key).or_else(|| self.defaults.get(key)).map(String::as_str)
    }

    pub fn get_i32(&self, key: &str) -> Option<i32> {
        self.get_str(key).and_then(|v| v.parse().ok())
    }

    pub fn set_str(&mut self, key: &str, value: &str) -> io::Result<()> {
        if key.is_empty() || key.contains(['=', '\r', '\n']) || value.contains(['\r', '\n']) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "invalid key or value"));
        }
        self.map.insert(key.to_string(), value.to_string());
        self.save()
    }

    /// Drops the instance's own value of `key`, so the default shows again.
    pub fn remove(&mut self, key: &str) -> io::Result<()> {
        self.map.remove(key);
        self.save()
    }

    pub fn set_i32(&mut self, key: &str, value: i32) -> io::Result<()> {
        self.set_str(key, &value.to_string())
    }

    /// `key=value` lines, as "#nvs" prints them: the instance's, else the defaults'.
    pub fn list(&self) -> String {
        let mut all = self.defaults.clone();
        all.extend(self.map.clone());
        all.iter().map(|(k, v)| format!("{k}={v}\r\n")).collect()
    }

    fn save(&self) -> io::Result<()> {
        let text: String = self.map.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
        let path = self.dir.join("config");
        write_atomic(&path, text.as_bytes())?;
        // holds the device secret
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o600))?;
        }
        Ok(())
    }

    fn pkg_path(&self) -> PathBuf {
        self.dir.join("pkg.bin")
    }

    /// The instance's package (received from the cloud or uploaded), else the default one of
    /// the conf dir; `None` if there is neither.
    pub fn read_pkg(&self) -> Option<Vec<u8>> {
        fs::read(self.pkg_path()).or_else(|_| fs::read(self.conf.join(DEFAULT_PKG))).ok()
    }

    pub fn write_pkg(&self, data: &[u8]) -> io::Result<()> {
        write_atomic(&self.pkg_path(), data)
    }
}

fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, data)?;
    fs::rename(&tmp, path)
}

/// The conf dir shared by all instances: `$NODEM_CLIENT_CONF`, else `conf` in the source tree of
/// the client.
pub fn default_conf_dir() -> PathBuf {
    match std::env::var_os("NODEM_CLIENT_CONF") {
        Some(dir) => dir.into(),
        None => Path::new(env!("CARGO_MANIFEST_DIR")).join("conf"),
    }
}

/// The defaults of the conf dir (its `config` file).
pub fn read_defaults(conf: &Path) -> io::Result<BTreeMap<String, String>> {
    read_map(&conf.join("config"))
}

#[cfg(test)]
mod tests {
    use super::wildcard_match as m;

    #[test]
    fn wildcards() {
        assert!(m("512-*", "512-1") && m("*", "") && m("5?2-?", "512-1") && m("*-1", "512-1") && m("a*b*c", "aXXbYYc") && m("**", "x"));
        assert!(!m("512-?", "512-10") && !m("512-?", "512-") && !m("a*b", "abc") && !m("x", "") && !m("?", ""));
    }
}
