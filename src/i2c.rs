//! A simulated i2c device: a register file at an address on a bus, answering the controller the VM
//! plays. Its registers live in a TOML file of the instance's directory (`i2c<bus>-0x<address>.toml`),
//! made from the `registers` of `peripherals.json` if it is not there yet. The file is watched: what
//! is put into it by hand is loaded while the instance runs, and what a program writes to the
//! registers is written to it.
//!
//! ```toml
//! [registers]
//! 0 = 2
//! 0x10 = 255
//! ```
//!
//! Like most devices it has a register pointer: the first byte of a write sets it, the bytes after
//! it are stored from there, and every byte written or read moves it on (after 255 it is 0 again).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// What of the file was seen last: its modification time and size.
type Stamp = (SystemTime, u64);

pub struct Device {
    pub address: u8,
    pub registers: [u8; 256],
    /// The registers the file names: the ones it keeps.
    defined: BTreeSet<u8>,
    pointer: u8,
    /// Register values that changed since the start, by a program or by the file.
    pub changes: u64,
    path: Option<PathBuf>,
    seen: Option<Stamp>,
    /// A program wrote registers that the file does not have yet.
    dirty: bool,
    /// The file could not be read: it is left alone until it is fixed.
    broken: bool,
}

/// A register number: decimal, or `0x`/`0b` prefixed.
pub fn parse_number(text: &str) -> Option<i64> {
    let text = text.trim().replace('_', "");
    if let Some(hex) = text.strip_prefix("0x") {
        i64::from_str_radix(hex, 16).ok()
    } else if let Some(bin) = text.strip_prefix("0b") {
        i64::from_str_radix(bin, 2).ok()
    } else {
        text.parse().ok()
    }
}

/// The registers of a `registers` table (`peripherals.json`, or the file).
pub fn registers_of<'a>(entries: impl Iterator<Item = (&'a str, i64)>) -> Result<BTreeMap<u8, u8>, String> {
    let mut registers = BTreeMap::new();
    for (key, value) in entries {
        let register = parse_number(key).filter(|r| (0..256).contains(r)).ok_or_else(|| format!("register {key:?} is not a number from 0 to 255"))?;
        let value = u8::try_from(value).map_err(|_| format!("register {key} is {value}, a byte is 0 to 255"))?;
        if registers.insert(register as u8, value).is_some() {
            return Err(format!("register {register} is there twice"));
        }
    }
    Ok(registers)
}

/// The registers a file holds.
pub fn parse_file(text: &str) -> Result<BTreeMap<u8, u8>, String> {
    let table: toml::Table = text.parse().map_err(|e: toml::de::Error| e.message().to_string())?;
    let Some(registers) = table.get("registers") else { return Ok(BTreeMap::new()) };
    let registers = registers.as_table().ok_or("registers is not a table")?;
    let mut entries = Vec::new();
    for (key, value) in registers {
        entries.push((key.as_str(), value.as_integer().ok_or_else(|| format!("register {key} is not an integer"))?));
    }
    registers_of(entries.into_iter())
}

fn stamp(path: &Path) -> Option<Stamp> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

impl Device {
    pub fn new(address: u8, defaults: &BTreeMap<u8, u8>) -> Self {
        let mut registers = [0u8; 256];
        for (r, v) in defaults {
            registers[*r as usize] = *v;
        }
        Self { address, registers, defined: defaults.keys().copied().collect(), pointer: 0, changes: 0, path: None, seen: None, dirty: false, broken: false }
    }

    /// The file `<dir>/i2c<bus>-0x<address>.toml` is the registers from now on: it is read if it is
    /// there, else made from what the device has.
    pub fn attach(&mut self, dir: &Path, bus: i32) {
        let path = dir.join(format!("i2c{bus}-0x{:02x}.toml", self.address));
        self.path = Some(path.clone());
        if path.exists() {
            self.reload();
            // what is there at the start is not a change
            self.changes = 0;
        } else {
            self.dirty = true;
            self.store();
        }
    }

    #[cfg(test)]
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    fn text(&self) -> String {
        let mut text = format!("# registers of the i2c device 0x{:02x}, changes are picked up while the client runs\n[registers]\n", self.address);
        for r in &self.defined {
            text.push_str(&format!("{r} = {}\n", self.registers[*r as usize]));
        }
        text
    }

    /// Writes the file; false if that was not possible.
    fn store(&mut self) -> bool {
        let Some(path) = self.path.clone() else { return true };
        if self.broken {
            return false;
        }
        match std::fs::write(&path, self.text()) {
            Ok(()) => {
                self.seen = stamp(&path);
                self.dirty = false;
                true
            }
            Err(e) => {
                log::warn!("{}: {e}", path.display());
                false
            }
        }
    }

    /// Reads the file; the registers it names get its values, the others are 0. Returns whether
    /// anything changed.
    fn reload(&mut self) -> bool {
        let Some(path) = self.path.clone() else { return false };
        self.seen = stamp(&path);
        let parsed = std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|text| parse_file(&text));
        match parsed {
            Ok(file) => {
                self.broken = false;
                let mut registers = [0u8; 256];
                for (r, v) in &file {
                    registers[*r as usize] = *v;
                }
                let changed = (0..256).filter(|r| registers[*r] != self.registers[*r]).count() as u64;
                self.registers = registers;
                self.defined = file.keys().copied().collect();
                self.changes += changed;
                // what a program wrote meanwhile is gone: the file wins
                self.dirty = false;
                changed > 0
            }
            Err(e) => {
                log::warn!("{}: {e}; the registers stay as they are until it is fixed", path.display());
                self.broken = true;
                false
            }
        }
    }

    /// Looks at the file: loads it if it changed, writes it if a program changed registers, makes
    /// it again if it is gone. True if the registers changed.
    pub fn poll(&mut self) -> bool {
        let Some(path) = self.path.clone() else { return false };
        match stamp(&path) {
            Some(now) if Some(now) != self.seen => self.reload(),
            None => {
                self.broken = false;
                self.dirty = true;
                self.store();
                false
            }
            _ => {
                if self.dirty {
                    self.store();
                }
                false
            }
        }
    }

    /// A register is written; by a program, not the file.
    fn put(&mut self, register: u8, value: u8) {
        let new = self.defined.insert(register);
        if self.registers[register as usize] != value {
            self.registers[register as usize] = value;
            self.changes += 1;
            self.dirty = true;
        } else if new {
            self.dirty = true;
        }
    }

    /// A write transfer: the first byte is the register pointer, the rest is stored from there.
    pub fn write(&mut self, bytes: &[u8]) {
        let Some((first, data)) = bytes.split_first() else { return };
        self.pointer = *first;
        for b in data {
            self.put(self.pointer, *b);
            self.pointer = self.pointer.wrapping_add(1);
        }
    }

    /// A read transfer: `count` registers from the pointer on.
    pub fn read(&mut self, count: usize) -> Vec<u8> {
        (0..count)
            .map(|_| {
                let value = self.registers[self.pointer as usize];
                self.pointer = self.pointer.wrapping_add(1);
                value
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defaults() -> BTreeMap<u8, u8> {
        BTreeMap::from([(0, 2), (1, 0)])
    }

    #[test]
    fn registers_are_read_and_written_with_a_pointer() {
        let mut d = Device::new(0x48, &defaults());
        d.write(&[0]);
        assert_eq!(d.read(3), [2, 0, 0]);
        d.write(&[0x10, 7, 8]);
        assert_eq!(d.changes, 2);
        d.write(&[0x10]);
        assert_eq!(d.read(2), [7, 8]);
        d.write(&[0x10, 7]);
        assert_eq!(d.changes, 2, "the same value is no change");
        d.write(&[255, 1, 2]);
        assert_eq!((d.registers[255], d.registers[0]), (1, 2), "the pointer wraps");
    }

    #[test]
    fn the_file_holds_the_registers_and_is_watched() {
        let dir = std::env::temp_dir().join(format!("nodem-i2c-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut d = Device::new(0x48, &defaults());
        d.attach(&dir, 0);
        let path = d.path().unwrap().to_path_buf();
        assert_eq!(path.file_name().unwrap(), "i2c0-0x48.toml");
        assert_eq!(parse_file(&std::fs::read_to_string(&path).unwrap()), Ok(defaults()));
        // a program writes: the file follows
        d.write(&[5, 9]);
        assert!(!d.poll());
        assert_eq!(parse_file(&std::fs::read_to_string(&path).unwrap()).unwrap().get(&5), Some(&9));
        // the file is edited: the registers follow, and the changes are counted
        let before = d.changes;
        std::fs::write(&path, "[registers]\n0 = 3\n0x05 = 9\n7 = 1\n").unwrap();
        assert!(d.poll());
        assert_eq!((d.registers[0], d.registers[1], d.registers[5], d.registers[7]), (3, 0, 9, 1));
        assert_eq!(d.changes - before, 2, "0 and 7 changed (1 was 0 already)");
        // a broken file is left alone, and loaded when it is fixed
        std::fs::write(&path, "[registers\n").unwrap();
        assert!(!d.poll());
        d.write(&[0, 4]);
        d.poll();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "[registers\n");
        std::fs::write(&path, "[registers]\n0 = 6\n").unwrap();
        assert!(d.poll());
        assert_eq!(d.registers[0], 6);
        // a file that is gone is made again
        std::fs::remove_file(&path).unwrap();
        d.poll();
        assert_eq!(parse_file(&std::fs::read_to_string(&path).unwrap()), Ok(BTreeMap::from([(0, 6)])));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn bad_registers_say_what_is_wrong() {
        for bad in ["[registers]\n300 = 1\n", "[registers]\n1 = 256\n", "[registers]\nx = 1\n", "[registers]\n1 = \"a\"\n", "[registers", "registers = 3"] {
            assert!(parse_file(bad).is_err(), "{bad}");
        }
        assert_eq!(parse_file("# nothing\n"), Ok(BTreeMap::new()));
        assert_eq!(registers_of([("0x10", 5), ("0b11", 6)].into_iter()), Ok(BTreeMap::from([(16, 5), (3, 6)])));
        assert!(registers_of([("1", 5), ("0x01", 6)].into_iter()).is_err());
    }
}
