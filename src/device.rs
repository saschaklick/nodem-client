//! The emulated device: the nodem-rs runtime, its framebuffer and the stored package.
//! Corresponds to nodem-nrf9151's nodem_task.c plus nodem-ffi/lib.rs.

use nodem_rs::runtime::{Env, PKG_SYS, Runtime};
use nodem_rs::media::{Identifier, SYS_LOGO};
use nodem_rs::media;
use nodem_rs::surface::Surface;

use crate::config::NodemConfig;
use crate::control::ClientControl;
use crate::menu::{Info, Package};

/// Size of the framebuffer of a `width` x `height` surface: the pixels, followed by the stencil
/// (one bit per pixel, set where something was drawn), see nodem-rs' "stencil" feature.
pub fn framebuffer_size(width: u16, height: u16) -> usize {
    Surface::framebuffer_size(width, height)
}

/// What the device shows once the intro animation is over.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Start {
    /// Page 0, and if there is none, program 0.
    #[default]
    Default,
    Page(u8),
    Program(u8),
}

pub struct Device {
    env: Box<Env<'static>>,
    /// Allocated to fit the resolution, replaced when that changes. The runtime points into it.
    fb: Box<[u8]>,
    /// The loaded package. nodem-rs keeps pointers into it, so it lives as long as it is loaded.
    pkg: Option<Vec<u8>>,
    /// The start page or program is to be shown as soon as the intro animation is over.
    show_start: bool,
    start: Start,
    /// Commands run since `take_activity`: what they changed is shown by the next frame.
    commands: u32,
    /// The simulated peripherals of `peripherals.json`, if it has one.
    #[cfg(feature = "peripherals")]
    peripherals: Option<crate::int_periph::Shared>,
}

/// Frames the intro of nodem-rs' runtime waits after its logo has scrolled off (RuntimePrivate::INTRO_WAIT).
const INTRO_WAIT: usize = 16;

impl Device {
    /// Boots a device sized and loaded from `control`'s store, with a framebuffer to fit.
    pub fn boot(control: &mut ClientControl, start: Start) -> Self {
        let config = control.nodem_config();
        let mut fb = vec![0u8; framebuffer_size(config.width, config.height)].into_boxed_slice();
        let slice: &'static mut [u8] = unsafe { &mut *std::ptr::slice_from_raw_parts_mut(fb.as_mut_ptr(), fb.len()) };

        #[allow(unused_mut)] // only the vm needs it
        let mut env = Box::new(Env::new(slice, config.width, config.height));
        #[cfg(feature = "vm")]
        {
            env.set_vm_interrupt(crate::time::INDEX, Box::new(crate::time::Time));
            env.vm_gate = Some(crate::debug::gate);
        }
        // the real peripherals of a Raspberry Pi: with `periph=hw` in the config, or when there is no peripherals.json
        // to simulate (`periph=sim` keeps the simulation); what has no hardware stays as it was
        #[cfg(all(feature = "rpi", target_os = "linux"))]
        let hardware = {
            let setting = control.store.get_str("periph").unwrap_or("auto");
            let wanted = match setting {
                "hw" => true,
                "sim" => false,
                _ => control.store.find_file("peripherals.json").is_none(),
            };
            wanted
                && match crate::rpi::Rpi::open(&control.store) {
                    Ok(rpi) => {
                        env.set_vm_interrupt(crate::int_periph::INDEX, Box::new(crate::int_periph::PeripheralInt::hardware(Box::new(rpi))));
                        log::info!("periph: the hardware of the Raspberry Pi");
                        true
                    }
                    Err(e) if setting == "hw" => {
                        log::error!("periph=hw: {e}");
                        false
                    }
                    Err(e) => {
                        log::debug!("no hardware peripherals: {e}");
                        false
                    }
                }
        };
        #[cfg(not(all(feature = "rpi", target_os = "linux")))]
        let hardware = false;
        #[cfg(feature = "peripherals")]
        let peripherals = if hardware { Ok(None) } else { crate::int_periph::State::load(&control.store) };
        #[cfg(feature = "peripherals")]
        let peripherals = match peripherals {
            Ok(Some(shared)) => {
                env.set_vm_interrupt(crate::int_periph::INDEX, Box::new(crate::int_periph::PeripheralInt::new(shared.clone())));
                log::info!("{} simulated peripherals", crate::int_periph::lock(&shared).peripherals.len());
                Some(shared)
            }
            Ok(None) => None,
            Err(e) => {
                log::error!("no peripherals: {e}");
                None
            }
        };
        #[cfg(feature = "peripherals")]
        {
            control.has_peripherals = peripherals.is_some();
            control.peripherals = peripherals.clone();
        }

        let mut device = Self { env, fb, pkg: None, show_start: false, start, commands: 0, #[cfg(feature = "peripherals")] peripherals };
        // The first frame is nodem's own initialization: it loads the built-in system package
        // as source 0. The stored package is source 1 and has to land after that.
        device.env.run();
        device.load_pkg(control);
        device
    }

    /// One frame. Once the intro is over, the start page or program is shown.
    pub fn run(&mut self, control: &mut ClientControl) {
        #[cfg(feature = "vm")]
        {
            self.env.vm_max_ops = crate::debug::begin_frame(&mut self.env.vm);
        }
        self.env.run();
        #[cfg(feature = "vm")]
        crate::debug::end_frame(&self.env.vm);
        if self.show_start && self.env.run_cnt() > self.intro_frames() {
            self.show_start = false;
            self.start(control);
        }
    }

    /// Shows page `page`; whether there was one.
    fn show_page(&mut self, page: u8, control: &mut ClientControl) -> bool {
        let mut reply = String::new();
        self.process_command(format!("page={page}\n").as_bytes(), &mut reply, control);
        let shown = reply.trim() == "0";
        if shown {
            log::info!("showing page {page}");
        } else {
            log::warn!("page {page} could not be shown (error {}): no such page in the loaded packages", reply.trim());
        }
        shown
    }

    /// Runs program `program`; whether there was one.
    #[cfg(feature = "vm")]
    fn start_program(&mut self, program: u8, control: &mut ClientControl) -> bool {
        if self.env.surface.media.get_program(nodem_rs::media::Identifier::Index(program)).data.len() == 0 {
            log::warn!("program {program} could not be started: no such program in the loaded packages");
            return false;
        }
        let mut reply = String::new();
        self.process_command(format!("vm.prg={program}\nvm.run\n").as_bytes(), &mut reply, control);
        log::info!("running program {program}");
        true
    }

    #[cfg(not(feature = "vm"))]
    fn start_program(&mut self, _program: u8, _control: &mut ClientControl) -> bool {
        log::warn!("programs need the vm feature");
        false
    }

    fn start(&mut self, control: &mut ClientControl) {
        match self.start {
            Start::Page(page) => {
                self.show_page(page, control);
            }
            Start::Program(program) => {
                self.start_program(program, control);
            }
            Start::Default => {
                if !self.show_page(0, control) {
                    self.start_program(0, control);
                }
            }
        }
    }

    /// Frames the intro lasts: the logo scrolls off the screen in at most 64 steps, then a short
    /// wait (RuntimePrivate::intro).
    fn intro_frames(&self) -> usize {
        let surface = &self.env.surface;
        let logo = surface.get_image_size(Identifier::Index(SYS_LOGO));
        let dist = surface.height.max(logo.height) as usize;
        dist / (dist / 64).max(1) + INTRO_WAIT
    }

    /// What the context menu tells: nodem's version, architecture and color mode as its own
    /// "info" command gives them, the loaded packages with their meta, and the pages and
    /// programs there are.
    pub fn info(&mut self, control: &mut ClientControl) -> Info {
        let mut reply = String::new();
        self.process_command(b"info\n", &mut reply, control);
        // "<name>,<arch>,<version>,\"COPYRIGHT ...\"" and "<color mode>,std,control,..."
        let mut lines = reply.lines();
        let mut first = lines.next().unwrap_or("").splitn(4, ',');
        let (name, arch, version) = (first.next().unwrap_or(""), first.next().unwrap_or(""), first.next().unwrap_or(""));
        let color_mode = lines.next().unwrap_or("").split(',').next().unwrap_or("");

        let mut packages = vec![describe_pkg(0, PKG_SYS, PKG_SYS.len())];
        if let Some(data) = &self.pkg {
            packages.push(describe_pkg(1, data, control.pkg_size));
        }

        #[cfg(any(feature = "dom", feature = "vm"))]
        let media = &self.env.surface.media;
        #[cfg(feature = "dom")]
        let pages = (0..=u8::MAX).map(|id| media.get_page(nodem_rs::media::Identifier::Index(id))).enumerate().filter(|(_, p)| !p.content.is_empty()).map(|(id, p)| (id as u8, p.id.to_string())).collect();
        #[cfg(not(feature = "dom"))]
        let pages = Vec::new();
        #[cfg(feature = "vm")]
        let programs = (0..=u8::MAX).map(|id| media.get_program(nodem_rs::media::Identifier::Index(id))).enumerate().filter(|(_, p)| !p.data.is_empty()).map(|(id, p)| (id as u8, p.id.to_string())).collect();
        #[cfg(not(feature = "vm"))]
        let programs = Vec::new();

        let instance = control.store.dir().file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        #[cfg(feature = "peripherals")]
        let peripherals = self.peripherals.is_some();
        #[cfg(not(feature = "peripherals"))]
        let peripherals = false;
        let state = control.control_state.clone();
        Info { instance, pid: std::process::id(), version: format!("{name} {version} {arch}/{color_mode}"), packages, pages, programs, peripherals, debugger: cfg!(all(feature = "vm", feature = "sdl2")), tcp_on: state.tcp_on, tcp_addr: state.tcp_addr, socket_on: state.socket_on }
    }

    /// The simulated peripherals, for the window that shows them.
    #[cfg(feature = "peripherals")]
    pub fn peripherals(&self) -> Option<crate::int_periph::Shared> {
        self.peripherals.clone()
    }

    /// What the debugger window shows of the vm.
    #[cfg(feature = "vm")]
    pub fn debug_dump(&self) -> (String, Option<String>) {
        (crate::debug::dump(&self.env.vm), crate::debug::error_text(&self.env.vm))
    }

    /// Period until the next frame, in ms.
    pub fn period_ms(&self) -> u32 {
        #[cfg(feature = "vm")]
        return crate::time::period_ms();
        #[cfg(not(feature = "vm"))]
        return 17;
    }

    /// Feeds input into the command interpreter, appends its reply to `res` and returns the
    /// number of input bytes consumed.
    pub fn process_command(&mut self, input: &[u8], res: &mut String, control: &mut ClientControl) -> usize {
        self.commands += 1;
        self.env.process_command(input, res, control).0
    }

    /// Whether commands came in since the last call. Frames are far apart while a program waits;
    /// what a command changed must not wait for the next of them.
    pub fn take_activity(&mut self) -> bool {
        std::mem::take(&mut self.commands) > 0
    }

    /// The current frame: framebuffer (pixels followed by the stencil), width, height.
    pub fn frame(&self) -> (&[u8], u16, u16) {
        (&self.fb, self.env.surface.width, self.env.surface.height)
    }

    /// Applies a new "#nodem" size live: the framebuffer is allocated again to fit. Everything
    /// is redrawn every frame, so the current page comes up at the new size on the next one.
    pub fn resize(&mut self, config: &NodemConfig) {
        let mut fb = vec![0u8; framebuffer_size(config.width, config.height)].into_boxed_slice();
        let ptr = std::ptr::slice_from_raw_parts_mut(fb.as_mut_ptr(), fb.len());
        // the surface points at the new buffer before the old one goes
        self.env.surface.resize(ptr, config.width, config.height);
        self.fb = fb;
        // a running program clips to the size it started with
        #[cfg(feature = "vm")]
        self.env.vm.reset();
    }

    /// (Re)loads the package from the store as source 1, same as nodem_load_pkg(): call at boot
    /// and whenever an upload has stored a new one. Without a (valid) package the device is
    /// left as after a fresh boot.
    pub fn load_pkg(&mut self, control: &mut ClientControl) {
        // everything built from the old package points into it
        #[cfg(feature = "vm")]
        self.env.vm.unload();
        #[cfg(feature = "dom")]
        self.env.dom.clear();
        self.env.surface.media.unload_pkg();
        self.pkg = None;
        control.pkg_size = 0;
        // the page of the old package is gone
        self.show_start = true;

        if let Some(data) = control.store.read_pkg() {
            match Self::check_pkg(&data) {
                Some(length) => {
                    let ret = self.env.surface.media.load_pkg(data.as_ptr(), length, 1);
                    if matches!(ret, media::Ret::Ok) {
                        log::info!("loaded pkg [{length}b]");
                        self.pkg = Some(data);
                        control.pkg_size = length;
                    } else {
                        log::error!("pkg failed to load: {}", ret as u8);
                    }
                }
                None => log::error!("stored pkg is invalid"),
            }
        } else {
            log::info!("no pkg stored");
        }

        if control.pkg_size == 0 {
            // what a failed load touched (e.g. the single meta slot) may no longer be source 0's
            self.env.surface.media.unload_pkg();
            let ret = self.env.surface.media.load_pkg(PKG_SYS.as_ptr(), PKG_SYS.len(), 0);
            if !matches!(ret, media::Ret::Ok) {
                log::error!("sys pkg failed to reload: {}", ret as u8);
            }
        }
    }

    /// "PKG0", the total length (header included), then the package; returns that length if it
    /// fits the data. nodem-rs' CRC covers every byte it is given, so it must not see more.
    fn check_pkg(data: &[u8]) -> Option<usize> {
        if data.len() < 12 || &data[0..4] != b"PKG0" {
            return None;
        }
        let length = u32::from_le_bytes([data[4], data[5], data[6], data[7]]) as usize;
        (12..=data.len()).contains(&length).then_some(length)
    }
}

/// The libraries of a package, "PKG0" + length + checksum followed by (id, length, data) entries
/// up to an end mark, as nodem-rs' Media::load_pkg reads them.
fn pkg_libs(data: &[u8]) -> Vec<(u8, &[u8])> {
    let mut libs = Vec::new();
    let mut pos = 10;
    while let Some(&id) = data.get(pos) {
        let Some(len) = data.get(pos + 1..pos + 3).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize) else { break };
        // the end mark, or an empty library: nothing follows
        if id == 255 || len == 0 {
            break;
        }
        let Some(lib) = data.get(pos + 3..pos + 3 + len) else { break };
        libs.push((id, lib));
        pos += 3 + len;
    }
    libs
}

fn describe_pkg(source: u8, data: &[u8], size: usize) -> Package {
    let meta = pkg_libs(&data[..size.min(data.len())])
        .into_iter()
        .find(|(id, _)| *id == 10)
        .map(|(_, lib)| String::from_utf8_lossy(lib).into_owned())
        .filter(|meta| !meta.trim().is_empty());
    Package { source, size, meta }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meta_of_the_system_package() {
        let package = describe_pkg(0, PKG_SYS, PKG_SYS.len());
        assert_eq!(package.meta.as_deref(), Some("src2"));
        assert_eq!(package.size, PKG_SYS.len());
    }

    #[test]
    fn damaged_packages_do_not_panic() {
        assert!(pkg_libs(&[]).is_empty());
        assert!(pkg_libs(b"PKG0").is_empty());
        let mut data = PKG_SYS.to_vec();
        data.truncate(100);
        let _ = describe_pkg(1, &data, 5000);
    }
}
