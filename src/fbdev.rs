//! The framebuffers "fb=<n>" and "fb=vfb:<width>x<height>:<format>": the image goes to a framebuffer, as the bytes of the
//! pixel format it has.
//!
//! `<n>` is the Linux framebuffer device `/dev/fb<n>`, such as the one the kernel makes of a small SPI panel (an
//! ILI9486 or ILI9488 through `fbtft` or a `drm` panel driver with fbdev emulation). The driver does what the chip
//! needs (its init sequence, the SPI transfers, the conversion to the 18 bit its interface takes): this only writes
//! pixels in the format the device says it has, at its size. The device is written to with `write` rather than
//! mapped: the drivers notice that, where a mapped page is only seen by their deferred io.
//!
//! `vfb:...` is a framebuffer in memory of a size and format of choice, that a window (with the sdl2 feature) shows as
//! the bytes of that format: SDL is told what the memory is and converts it, so a wrong packing of the colors, or
//! of the rows, is something to see. Without a window it is memory only, which the tests read.
//!
//! Either shows what the "fb" of "#nodem" maps onto it (or the animated border, without), as a window does. Only the rows that changed since the last
//! frame are written, so that the deferred update of a driver, and with it the SPI bus, has as little as possible to send.

use crate::config::{Colors, FbConfig, Mapping, PixelKind, VirtualFb};
use crate::display::{Scratch, render};

/// How the pixels of a framebuffer are laid out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub width: u16,
    pub height: u16,
    /// Bytes from one row to the next.
    pub stride: usize,
    /// Bytes of a pixel: 2, 3 or 4.
    pub bytes: usize,
    /// Offset and length in bits of each color in the pixel.
    red: (u32, u32),
    green: (u32, u32),
    blue: (u32, u32),
}

impl Format {
    /// `None`: not something that is written: another depth, no size, a row that is shorter than its pixels, or
    /// colors that are not said or longer than a byte.
    pub fn build(width: u32, height: u32, stride: usize, bits: u32, red: (u32, u32), green: (u32, u32), blue: (u32, u32)) -> Result<Self, String> {
        let bytes = match bits {
            16 => 2,
            24 => 3,
            32 => 4,
            other => return Err(format!("{other} bits per pixel: 16, 24 and 32 are what is written")),
        };
        let format = Self { width: width.min(u16::MAX as u32) as u16, height: height.min(u16::MAX as u32) as u16, stride, bytes, red, green, blue };
        if format.width == 0 || format.height == 0 || stride < format.width as usize * bytes {
            return Err("the device has no size".into());
        }
        if [red, green, blue].iter().any(|(_, length)| *length == 0 || *length > 8) {
            return Err("the device does not say how its colors are packed".into());
        }
        Ok(format)
    }

    /// The format of a virtual framebuffer. A row is padded to 16 bytes, as the rows of hardware often are, so that
    /// the stride is not taken to be the width.
    pub fn of_kind(v: VirtualFb) -> Self {
        let (bits, red, green, blue) = match v.kind {
            PixelKind::Rgb565 => (16, (11, 5), (5, 6), (0, 5)),
            PixelKind::Bgr565 => (16, (0, 5), (5, 6), (11, 5)),
            PixelKind::Rgb888 => (24, (16, 8), (8, 8), (0, 8)),
            PixelKind::Bgr888 => (24, (0, 8), (8, 8), (16, 8)),
            PixelKind::Xrgb8888 => (32, (16, 8), (8, 8), (0, 8)),
            PixelKind::Xbgr8888 => (32, (0, 8), (8, 8), (16, 8)),
        };
        let stride = (v.width as usize * bits as usize / 8).div_ceil(16) * 16;
        Self::build(v.width as u32, v.height as u32, stride, bits, red, green, blue).expect("the formats are valid")
    }

    /// One pixel, `[r, g, b]` as 8 bits, in the bytes of the device (little endian, as the kernel's framebuffers are).
    fn pack(&self, rgb: [u8; 3]) -> u32 {
        let part = |value: u8, (offset, length): (u32, u32)| ((value as u32) >> (8 - length)) << offset;
        part(rgb[0], self.red) | part(rgb[1], self.green) | part(rgb[2], self.blue)
    }

    /// The image (`width` x `height`, RGB24) as the device's rows, `stride` bytes each.
    pub fn convert(&self, image: &[u8], out: &mut Vec<u8>) {
        let (w, h) = (self.width as usize, self.height as usize);
        out.clear();
        out.resize(self.stride * h, 0);
        for y in 0..h {
            let row = &mut out[y * self.stride..][..w * self.bytes];
            for (x, pixel) in image[y * w * 3..][..w * 3].chunks_exact(3).enumerate() {
                let value = self.pack([pixel[0], pixel[1], pixel[2]]);
                row[x * self.bytes..][..self.bytes].copy_from_slice(&value.to_le_bytes()[..self.bytes]);
            }
        }
    }

    /// What `pack` made of a pixel, as 8 bits again: the lost low bits are those of the format.
    #[cfg(test)]
    fn unpack(&self, bytes: &[u8]) -> [u8; 3] {
        let mut value = 0u32;
        for (i, b) in bytes[..self.bytes].iter().enumerate() {
            value |= (*b as u32) << (8 * i);
        }
        let part = |(offset, length): (u32, u32)| {
            let v = (value >> offset) & ((1 << length) - 1);
            // the bits are repeated to fill the byte, so that full is 255
            let mut out = v << (8 - length);
            let mut have = length;
            while have < 8 {
                out |= out >> have;
                have *= 2;
            }
            out as u8
        };
        [part(self.red), part(self.green), part(self.blue)]
    }
}

/// Where the rows go: a device, or memory.
trait Sink {
    fn write_at(&mut self, offset: usize, bytes: &[u8]) -> std::io::Result<()>;
    /// What it is, for the log.
    fn name(&self) -> String;
    /// Looks at what the user does with it; false once it is to be closed.
    fn poll(&mut self) -> bool {
        true
    }
    /// All of its memory, for what has one.
    #[cfg(test)]
    fn memory(&self) -> Option<&[u8]> {
        None
    }
}

#[cfg(target_os = "linux")]
mod device {
    use super::*;
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::FileExt;

    /// `fb_bitfield`: where a color is in a pixel.
    #[repr(C)]
    #[derive(Clone, Copy, Default, Debug)]
    struct Bitfield {
        offset: u32,
        length: u32,
        msb_right: u32,
    }

    /// `fb_var_screeninfo`
    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct VarInfo {
        xres: u32,
        yres: u32,
        xres_virtual: u32,
        yres_virtual: u32,
        xoffset: u32,
        yoffset: u32,
        bits_per_pixel: u32,
        grayscale: u32,
        red: Bitfield,
        green: Bitfield,
        blue: Bitfield,
        transp: Bitfield,
        rest: [u32; 20],
    }

    /// `fb_fix_screeninfo`
    #[repr(C)]
    struct FixInfo {
        id: [u8; 16],
        smem_start: libc::c_ulong,
        smem_len: u32,
        kind: u32,
        kind_aux: u32,
        visual: u32,
        xpanstep: u16,
        ypanstep: u16,
        ywrapstep: u16,
        line_length: u32,
        mmio_start: libc::c_ulong,
        mmio_len: u32,
        accel: u32,
        capabilities: u16,
        reserved: [u16; 2],
    }

    const FBIOGET_VSCREENINFO: libc::c_ulong = 0x4600;
    const FBIOGET_FSCREENINFO: libc::c_ulong = 0x4602;

    impl VarInfo {
        /// The format a device says it has, with the stride of its rows.
        pub fn format(&self, stride: usize) -> Result<Format, String> {
            let field = |f: Bitfield| (f.offset, f.length);
            Format::build(self.xres, self.yres, stride, self.bits_per_pixel, field(self.red), field(self.green), field(self.blue))
        }

        #[cfg(test)]
        pub fn of(bits: u32, red: (u32, u32), green: (u32, u32), blue: (u32, u32)) -> Self {
            let field = |(offset, length)| Bitfield { offset, length, msb_right: 0 };
            Self { xres: 2, yres: 2, bits_per_pixel: bits, red: field(red), green: field(green), blue: field(blue), ..Default::default() }
        }
    }

    const FBIOGET_CON2FBMAP: libc::c_ulong = 0x460F;
    const KDGETMODE: libc::c_ulong = 0x4B3B;
    const KDSETMODE: libc::c_ulong = 0x4B3A;
    const KD_TEXT: libc::c_int = 0;
    const KD_GRAPHICS: libc::c_int = 1;
    const VT_GETSTATE: libc::c_ulong = 0x5603;

    /// `fb_con2fbmap`: which framebuffer a console is on.
    #[repr(C)]
    #[derive(Default)]
    struct Con2Fb {
        console: u32,
        framebuffer: u32,
    }

    /// `vt_stat`
    #[repr(C)]
    #[derive(Default)]
    struct VtState {
        active: u16,
        signal: u16,
        state: u16,
    }

    /// The text console (fbcon) draws on the framebuffer too: its cursor blinks and its text
    /// comes back over a picture. While this is held the console is in graphics mode, where it
    /// draws nothing; it is text again when this goes.
    struct Console {
        tty: std::fs::File,
    }

    impl Console {
        /// Takes the console that is on the framebuffer `fb` (the open device, number `index`); `None`
        /// when there is none to take, or it is not on this framebuffer, or it is not ours to take.
        fn take(fb: &std::fs::File, index: Option<u32>) -> Option<Self> {
            let tty = ["/dev/tty0", "/dev/console"].into_iter().find_map(|p| std::fs::OpenOptions::new().read(true).write(true).open(p).ok());
            let Some(tty) = tty else {
                log::debug!("no console to take from the framebuffer");
                return None;
            };
            let fd = tty.as_raw_fd();
            // which framebuffer the console that is shown is on: another one is none of our business
            let mut vt = VtState::default();
            // SAFETY: the requests fill in structures of the size the kernel's are.
            unsafe {
                if libc::ioctl(fd, VT_GETSTATE as _, &mut vt as *mut VtState) == 0 {
                    let mut map = Con2Fb { console: vt.active as u32, framebuffer: 0 };
                    if libc::ioctl(fb.as_raw_fd(), FBIOGET_CON2FBMAP as _, &mut map as *mut Con2Fb) == 0 && index.is_some_and(|i| i != map.framebuffer) {
                        log::debug!("the console is on fb{}: left alone", map.framebuffer);
                        return None;
                    }
                }
            }
            let mut mode: libc::c_int = KD_TEXT;
            // SAFETY: KDGETMODE writes one int.
            if unsafe { libc::ioctl(fd, KDGETMODE as _, &mut mode as *mut libc::c_int) } < 0 {
                log::debug!("not a console: {}", std::io::Error::last_os_error());
                return None;
            }
            if mode != KD_TEXT {
                // something else (a display server) has it in graphics mode already
                return None;
            }
            // SAFETY: KDSETMODE takes the mode as its argument.
            if unsafe { libc::ioctl(fd, KDSETMODE as _, KD_GRAPHICS) } < 0 {
                log::warn!("cannot take the console off the framebuffer (its text may show over the picture): {}", std::io::Error::last_os_error());
                return None;
            }
            log::info!("console taken off the framebuffer");
            Some(Self { tty })
        }
    }

    impl Drop for Console {
        fn drop(&mut self) {
            // SAFETY: as above.
            if unsafe { libc::ioctl(self.tty.as_raw_fd(), KDSETMODE as _, KD_TEXT) } < 0 {
                log::warn!("cannot give the console back to the framebuffer: {}", std::io::Error::last_os_error());
            } else {
                log::info!("console back on the framebuffer");
            }
        }
    }

    /// The number of "/dev/fb<n>".
    fn fb_index(path: &std::path::Path) -> Option<u32> {
        path.file_name()?.to_str()?.strip_prefix("fb")?.parse().ok()
    }

    pub struct Device {
        file: std::fs::File,
        path: std::path::PathBuf,
        /// The text console is off the framebuffer while this is there (it is given back after the device is closed).
        _console: Option<Console>,
    }

    impl Device {
        /// Opens the device and asks it for its size and format.
        pub fn open(path: &std::path::Path) -> Result<(Self, Format), String> {
            let file = std::fs::OpenOptions::new().read(true).write(true).open(path).map_err(|e| format!("{}: {e}", path.display()))?;
            let mut var = VarInfo::default();
            // SAFETY: the structure has the size the kernel's has, and is plain data.
            let mut fix: FixInfo = unsafe { std::mem::zeroed() };
            // SAFETY: as above, the requests fill in the structures they are made for.
            unsafe {
                if libc::ioctl(file.as_raw_fd(), FBIOGET_VSCREENINFO as _, &mut var as *mut VarInfo) < 0 || libc::ioctl(file.as_raw_fd(), FBIOGET_FSCREENINFO as _, &mut fix as *mut FixInfo) < 0 {
                    return Err(format!("{}: not a framebuffer device ({})", path.display(), std::io::Error::last_os_error()));
                }
            }
            let format = var.format(fix.line_length as usize).map_err(|e| format!("{}: {e}", path.display()))?;
            let id = String::from_utf8_lossy(&fix.id).trim_end_matches('\0').to_string();
            log::info!("framebuffer {} ({id}): {}x{}, {} bits per pixel", path.display(), format.width, format.height, format.bytes * 8);
            let console = Console::take(&file, fb_index(path));
            Ok((Self { file, path: path.to_path_buf(), _console: console }, format))
        }
    }

    impl Sink for Device {
        fn write_at(&mut self, offset: usize, bytes: &[u8]) -> std::io::Result<()> {
            self.file.write_all_at(bytes, offset as u64)
        }

        fn name(&self) -> String {
            self.path.display().to_string()
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn the_number_of_a_device_is_in_its_name() {
            assert_eq!(fb_index(std::path::Path::new("/dev/fb1")), Some(1));
            assert_eq!(fb_index(std::path::Path::new("/dev/fb")), None);
            assert_eq!(fb_index(std::path::Path::new("/dev/tty1")), None);
            assert_eq!(std::mem::size_of::<Con2Fb>(), 8);
            assert_eq!(std::mem::size_of::<VtState>(), 6);
        }

        #[test]
        fn the_structures_are_the_size_of_the_kernel() {
            assert_eq!(std::mem::size_of::<VarInfo>(), 160);
            // 68 bytes with 32 bit longs, 80 with 64 bit ones
            assert_eq!(std::mem::size_of::<FixInfo>(), if cfg!(target_pointer_width = "64") { 80 } else { 68 });
        }

        #[test]
        fn a_device_says_its_format() {
            let var = VarInfo::of(16, (11, 5), (5, 6), (0, 5));
            assert_eq!(var.format(4).unwrap().bytes, 2);
            assert!(VarInfo::of(8, (0, 3), (3, 3), (6, 2)).format(2).is_err());
            assert!(VarInfo::of(16, (0, 0), (0, 0), (0, 0)).format(4).is_err());
            assert!(VarInfo::of(16, (11, 5), (5, 6), (0, 5)).format(2).is_err());
        }
    }
}

/// A framebuffer in memory, and the window that shows it.
struct Memory {
    data: Vec<u8>,
    format: Format,
    spec: VirtualFb,
    #[cfg(feature = "sdl2")]
    view: Option<viewer::Viewer>,
}

impl Sink for Memory {
    fn write_at(&mut self, offset: usize, bytes: &[u8]) -> std::io::Result<()> {
        self.data.get_mut(offset..offset + bytes.len()).ok_or(std::io::ErrorKind::UnexpectedEof)?.copy_from_slice(bytes);
        #[cfg(feature = "sdl2")]
        if let Some(view) = &mut self.view {
            view.show(&mut self.data, &self.format, self.spec.kind);
        }
        Ok(())
    }

    fn name(&self) -> String {
        format!("{}x{} {}", self.spec.width, self.spec.height, self.spec.kind.name())
    }

    fn poll(&mut self) -> bool {
        #[cfg(feature = "sdl2")]
        if let Some(view) = &mut self.view {
            return view.poll();
        }
        true
    }

    #[cfg(test)]
    fn memory(&self) -> Option<&[u8]> {
        Some(&self.data)
    }
}

#[cfg(feature = "sdl2")]
mod viewer {
    use super::*;
    use sdl2::event::Event;
    use sdl2::pixels::PixelFormatEnum;
    use sdl2::rect::Rect;
    use sdl2::surface::Surface;

    /// The window that shows the bytes of a framebuffer.
    pub struct Viewer {
        canvas: sdl2::render::Canvas<sdl2::video::Window>,
        creator: sdl2::render::TextureCreator<sdl2::video::WindowContext>,
        /// Only one thing can own the events of SDL: with the window of the output there it has them (and
        /// the window of the framebuffer is closed with that one), without it this window has.
        pump: Option<sdl2::EventPump>,
        scale: u32,
        _sdl: sdl2::Sdl,
    }

    /// What SDL calls the layout of memory: by the value of a pixel (red high), not by the order of its bytes.
    fn sdl_format(kind: PixelKind) -> PixelFormatEnum {
        match kind {
            PixelKind::Rgb565 => PixelFormatEnum::RGB565,
            PixelKind::Bgr565 => PixelFormatEnum::BGR565,
            // 24 bits are bytes in memory order: red at bit 16 is blue first
            PixelKind::Rgb888 => PixelFormatEnum::BGR24,
            PixelKind::Bgr888 => PixelFormatEnum::RGB24,
            PixelKind::Xrgb8888 => PixelFormatEnum::RGB888,
            PixelKind::Xbgr8888 => PixelFormatEnum::BGR888,
        }
    }

    impl Viewer {
        pub fn open(title: &str, spec: VirtualFb) -> Result<Self, String> {
            let sdl = sdl2::init()?;
            let video = sdl.video()?;
            // a small framebuffer is shown larger, so that its pixels are to see
            let scale = (800 / spec.width as u32).clamp(1, 4);
            let window = video.window(title, spec.width as u32 * scale, spec.height as u32 * scale).position_centered().build().map_err(|e| e.to_string())?;
            let pump = sdl.event_pump().ok();
            // a renderer of its own: the surface of a window needs the event pump, which may be the output window's
            sdl2::hint::set("SDL_RENDER_SCALE_QUALITY", "0");
            let canvas = window.into_canvas().build().map_err(|e| e.to_string())?;
            let creator = canvas.texture_creator();
            Ok(Self { canvas, creator, pump, scale, _sdl: sdl })
        }

        /// Shows the memory as the format it is said to be in.
        pub fn show(&mut self, data: &mut [u8], format: &Format, kind: PixelKind) {
            let Ok(surface) = Surface::from_data(data, format.width as u32, format.height as u32, format.stride as u32, sdl_format(kind)) else { return };
            // the renderer is told what the memory is, and converts it
            let Ok(texture) = self.creator.create_texture_from_surface(&surface) else { return };
            self.canvas.clear();
            let _ = self.canvas.copy(&texture, None, Rect::new(0, 0, format.width as u32 * self.scale, format.height as u32 * self.scale));
            self.canvas.present();
        }

        pub fn poll(&mut self) -> bool {
            self.pump.as_mut().is_none_or(|pump| !pump.poll_iter().any(|e| matches!(e, Event::Quit { .. })))
        }
    }
}

pub struct FbOutput {
    sink: Box<dyn Sink>,
    /// What it was opened for, to see if the output still asks for it.
    target: FbConfig,
    pub format: Format,
    colors: Colors,
    outside: [u8; 3],
    scratch: Scratch,
    /// The RGB24 image of the frame, and the device's rows of it.
    image: Vec<u8>,
    packed: Vec<u8>,
    /// What the framebuffer has, for the rows that did not change.
    shown: Vec<u8>,
}

impl FbOutput {
    /// The framebuffer `output` names: a device, or one in memory that a window shows.
    pub fn open(output: &FbConfig) -> Result<Self, String> {
        Self::open_with(output, true)
    }

    /// `window`: whether a framebuffer in memory is shown in a window (it needs the sdl2 feature).
    pub fn open_with(output: &FbConfig, window: bool) -> Result<Self, String> {
        let (sink, format): (Box<dyn Sink>, Format) = match (output.virtual_fb(), output.path()) {
            (Some(spec), _) => {
                let format = Format::of_kind(spec);
                #[cfg(feature = "sdl2")]
                let view = if window { Some(viewer::Viewer::open(&format!("nodem {} {}x{}", spec.kind.name(), spec.width, spec.height), spec)?) } else { None };
                #[cfg(not(feature = "sdl2"))]
                let _ = window;
                (Box::new(Memory { data: vec![0; format.stride * format.height as usize], format, spec, #[cfg(feature = "sdl2")] view }), format)
            }
            (None, Some(path)) => Self::device(&path)?,
            (None, None) => return Err("not a framebuffer output".into()),
        };
        log::info!("framebuffer output: {}", sink.name());
        Ok(Self { sink, target: output.clone(), format, colors: Colors::default(), outside: [16, 16, 16], scratch: Scratch::default(), image: Vec::new(), packed: Vec::new(), shown: Vec::new() })
    }

    #[cfg(target_os = "linux")]
    fn device(path: &std::path::Path) -> Result<(Box<dyn Sink>, Format), String> {
        let (device, format) = device::Device::open(path)?;
        Ok((Box::new(device), format))
    }

    #[cfg(not(target_os = "linux"))]
    fn device(_: &std::path::Path) -> Result<(Box<dyn Sink>, Format), String> {
        Err("a framebuffer device is only there on Linux (vfb: is a framebuffer in memory)".into())
    }

    /// A framebuffer in memory, which has a window of its own.
    pub fn is_virtual(&self) -> bool {
        self.target.virtual_fb().is_some()
    }

    /// Whether this is what `output` asks for.
    pub fn is_for(&self, output: &FbConfig) -> bool {
        self.target == *output
    }

    /// Looks at the window of a framebuffer in memory; false once it is closed.
    pub fn poll(&mut self) -> bool {
        self.sink.poll()
    }

    pub fn set_colors(&mut self, colors: Colors) {
        self.colors = colors;
        self.shown.clear();
    }

    pub fn set_background_color(&mut self, color: [u8; 3]) {
        self.outside = color;
        self.shown.clear();
    }

    /// Writes the frame; `mapping` is the "fb" entry of "#nodem", `phase` animates the border of an output with none.
    pub fn present(&mut self, fb: &[u8], fb_w: u16, fb_h: u16, mapping: Option<Mapping>, phase: u32) {
        let panel = (self.format.width, self.format.height);
        render(fb, fb_w, fb_h, mapping, panel, phase, &self.colors, self.outside, &mut self.scratch, &mut self.image);
        self.format.convert(&self.image, &mut self.packed);
        let stride = self.format.stride;
        let rows = self.format.height as usize;
        // the rows from the first to the last one that differ from what is there
        let (first, last) = if self.shown.len() == self.packed.len() {
            let differs = |y: usize| self.shown[y * stride..][..stride] != self.packed[y * stride..][..stride];
            match ((0..rows).find(|y| differs(*y)), (0..rows).rev().find(|y| differs(*y))) {
                (Some(first), Some(last)) => (first, last),
                _ => return,
            }
        } else {
            (0, rows - 1)
        };
        let range = first * stride..(last + 1) * stride;
        match self.sink.write_at(range.start, &self.packed[range.clone()]) {
            Ok(()) => {
                self.shown.resize(self.packed.len(), 0);
                self.shown[range.clone()].copy_from_slice(&self.packed[range]);
            }
            Err(e) => {
                log::warn!("framebuffer {}: {e}", self.sink.name());
                self.shown.clear();
            }
        }
    }

    /// The memory of a framebuffer in memory.
    #[cfg(test)]
    fn memory(&self) -> &[u8] {
        self.sink.memory().expect("a framebuffer in memory")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::framebuffer_size;
    use nodem_rs::surface::Surface;
    use nodem_rs::{Color, Point};

    fn format(bits: u32, red: (u32, u32), green: (u32, u32), blue: (u32, u32), stride: usize) -> Result<Format, String> {
        Format::build(2, 2, stride, bits, red, green, blue)
    }

    #[test]
    fn rgb565_is_packed_as_the_device_says() {
        let f = format(16, (11, 5), (5, 6), (0, 5), 4).unwrap();
        assert_eq!(f.pack([255, 255, 255]), 0xFFFF);
        assert_eq!(f.pack([255, 0, 0]), 0xF800);
        assert_eq!(f.pack([0, 255, 0]), 0x07E0);
        assert_eq!(f.pack([0, 0, 255]), 0x001F);
        // a device that has blue first
        assert_eq!(format(16, (0, 5), (5, 6), (11, 5), 4).unwrap().pack([255, 0, 0]), 0x001F);
    }

    #[test]
    fn rows_have_the_stride_of_the_device() {
        // 2 x 2 pixels of 16 bits, a row padded to 6 bytes
        let f = format(16, (11, 5), (5, 6), (0, 5), 6).unwrap();
        let image = [255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255];
        let mut out = Vec::new();
        f.convert(&image, &mut out);
        assert_eq!(out, [0x00, 0xF8, 0xE0, 0x07, 0, 0, 0x1F, 0x00, 0xFF, 0xFF, 0, 0]);
        // 32 bits, as xrgb8888
        format(32, (16, 8), (8, 8), (0, 8), 8).unwrap().convert(&image, &mut out);
        assert_eq!(&out[..8], [0x00, 0x00, 0xFF, 0x00, 0x00, 0xFF, 0x00, 0x00]);
    }

    #[test]
    fn what_it_cannot_write_is_refused() {
        assert!(format(8, (0, 3), (3, 3), (6, 2), 2).is_err());
        assert!(format(16, (0, 0), (0, 0), (0, 0), 4).is_err());
        assert!(format(16, (11, 5), (5, 6), (0, 5), 2).is_err());
    }

    /// A frame of 8 x 4 with a few drawn pixels.
    fn frame() -> Vec<u8> {
        let mut fb = vec![0u8; framebuffer_size(8, 4)];
        let surface = Surface::new(std::ptr::slice_from_raw_parts_mut(fb.as_mut_ptr(), fb.len()), 8, 4);
        for (x, y, c) in [(0, 0, (255, 0, 0)), (1, 0, (0, 255, 0)), (2, 0, (0, 0, 255)), (7, 3, (255, 255, 255)), (3, 2, (200, 100, 50))] {
            surface.draw_pixel(Point { x, y }, Color::from_rgb(c.0, c.1, c.2));
        }
        fb
    }

    #[test]
    fn every_virtual_format_gets_the_colors_in_the_right_place() {
        let mapping = Some(Mapping { x: 0, y: 0, scale_x: 1, scale_y: 1 });
        for (kind, name) in PixelKind::ALL {
            let output = FbConfig::parse(&format!("vfb:8x4:{name}")).unwrap();
            let mut fb = FbOutput::open_with(&output, false).unwrap();
            assert!(fb.is_for(&output));
            fb.set_background_color([0, 0, 0]);
            fb.set_colors(Colors { background: [0, 0, 0], dots: [64, 64, 64] });
            fb.present(&frame(), 8, 4, mapping, 0);
            let (f, memory) = (fb.format, fb.memory());
            let at = |x: usize, y: usize| f.unpack(&memory[y * f.stride + x * f.bytes..]);
            // what the format keeps of 8 bits: all of them, or the top 5 or 6
            let near = |got: [u8; 3], want: [u8; 3]| got.iter().zip(want).all(|(g, w)| (*g as i32 - w as i32).abs() <= 8);
            assert!(near(at(0, 0), [255, 0, 0]), "{name}: red is {:?}", at(0, 0));
            assert!(near(at(1, 0), [0, 255, 0]), "{name}: green is {:?}", at(1, 0));
            assert!(near(at(2, 0), [0, 0, 255]), "{name}: blue is {:?}", at(2, 0));
            assert!(near(at(7, 3), [255, 255, 255]), "{name}: white is {:?}", at(7, 3));
            assert!(near(at(3, 2), [200, 100, 50]), "{name}: orange is {:?}", at(3, 2));
            assert!(near(at(5, 1), [0, 0, 0]), "{name}: nothing drawn is {:?}", at(5, 1));
            // the padding of a row is not touched
            assert!(memory[f.stride - 1] == 0 || f.stride == 8 * f.bytes, "{name}: the padding");
            assert_eq!(kind, output.virtual_fb().unwrap().kind);
        }
    }

    #[test]
    fn only_the_rows_that_changed_are_written() {
        let output = FbConfig::parse("vfb:8x4:rgb565").unwrap();
        let mut fb = FbOutput::open_with(&output, false).unwrap();
        let mapping = Some(Mapping { x: 0, y: 0, scale_x: 1, scale_y: 1 });
        let mut frame = frame();
        fb.present(&frame, 8, 4, mapping, 0);
        let before = fb.memory().to_vec();
        // the same frame is not written again, one with a pixel more is
        fb.present(&frame, 8, 4, mapping, 0);
        assert_eq!(fb.memory(), before);
        let surface = Surface::new(std::ptr::slice_from_raw_parts_mut(frame.as_mut_ptr(), frame.len()), 8, 4);
        surface.draw_pixel(Point { x: 5, y: 1 }, Color::from_rgb(255, 255, 255));
        fb.present(&frame, 8, 4, mapping, 0);
        let f = fb.format;
        assert_ne!(fb.memory()[f.stride + 5 * 2..][..2], before[f.stride + 5 * 2..][..2]);
        assert_eq!(fb.memory()[..f.stride], before[..f.stride]);
    }

    #[test]
    fn an_output_is_only_opened_for_what_it_asks() {
        let a = FbConfig::parse("vfb:8x4:rgb565").unwrap();
        let fb = FbOutput::open_with(&a, false).unwrap();
        assert!(!fb.is_for(&FbConfig::parse("vfb:8x4:bgr565").unwrap()));
        assert!(!fb.is_for(&FbConfig::parse("1").unwrap()));
        
    }
}
