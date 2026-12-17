//! Parsing and formatting of the "#nodem", "#sdl2" and "#hub75" values. "#nodem" and
//! "#hub75" have the syntax of nodem-nrf9151's nodem_config.c; "#sdl2" is the desktop's own.

use nodem_rs::{Color, SCREEN_SIZE};

pub const NODEM_KEY: &str = "nodem";
pub const SDL2_KEY: &str = "sdl2";
/// Where the window of the peripherals is, `<screen>:<x>:<y>` (x and y from the corner of the screen).
#[cfg(feature = "peripherals")]
pub const PERIPHERALS_POSITION_KEY: &str = "peripherals_position";

/// A place of a window: the screen (its number) and the position on it.
#[cfg(feature = "peripherals")]
pub type Place = (u32, i32, i32);

#[cfg(feature = "peripherals")]
pub fn parse_place(s: &str) -> Option<Place> {
    let mut parts = s.trim().split(':');
    let place = (parts.next()?.trim().parse().ok()?, parts.next()?.trim().parse().ok()?, parts.next()?.trim().parse().ok()?);
    parts.next().is_none().then_some(place)
}

#[cfg(feature = "peripherals")]
pub fn format_place((screen, x, y): Place) -> String {
    format!("{screen}:{x}:{y}")
}
pub const HUB75_KEY: &str = "hub75";

pub const OUTPUT_DEFAULT: &str = "window:0";
pub const OVERLAY_KEY: &str = "overlay";
pub const OVERLAY_DEFAULT: &str = "off";
pub const BACKGROUND_COLOR_KEY: &str = "background_color";
pub const BACKGROUND_COLOR_DEFAULT: &str = "#101010";
pub const COLORS_KEY: &str = "colors";
pub const COLORS_DEFAULT: &str = "#101010,#404040";
pub const MENU_KEY: &str = "menu";
pub const MENU_DEFAULT: &str = "sdl2popup";

/// Largest framebuffer: per side, and in pixels (24 bits per pixel: 96 MB). The buffers are
/// allocated to fit the resolution; only the output (the window) can show more than the internal
/// resolution of nodem (SCREEN_SIZE), the hub75 driver of a device is locked to it.
const MAX_DIMENSION: i64 = 8192;
const MAX_PIXELS: i64 = 32 * 1024 * 1024;
const MAX_SCALE: i64 = 16;

/// How a driver shows the nodem framebuffer: shifted by (x, y) framebuffer pixels, every
/// framebuffer pixel covering scale_x * scale_y driver pixels.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Mapping {
    pub x: i16,
    pub y: i16,
    pub scale_x: u8,
    pub scale_y: u8,
}

/// "<width>:<height>:<bits_per_pixel>[,<driver>:<x>:<y>:<scale_x>:<scale_y>...]"; the drivers are
/// "sdl2" (the window), "fb" (the framebuffer), "oled" (the OLED on i2c), "iled" (the LEDs on SPI) and "hub75". One that is not mapped shows the animated dotted
/// border instead of the framebuffer ("output" is the old name of "sdl2" and still read).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NodemConfig {
    pub width: u16,
    pub height: u16,
    pub sdl2: Option<Mapping>,
    pub fb: Option<Mapping>,
    pub oled: Option<Mapping>,
    pub iled: Option<Mapping>,
    pub hub75: Option<Mapping>,
}

impl Default for NodemConfig {
    fn default() -> Self {
        let whole = Some(Mapping { x: 0, y: 0, scale_x: 1, scale_y: 1 });
        Self { width: 128, height: 64, sdl2: whole, fb: whole, oled: whole, iled: whole, hub75: None }
    }
}

fn num(s: &mut Option<&str>, sep: char, min: i64, max: i64) -> Option<i64> {
    let rest = s.take()?;
    let (field, next) = match rest.split_once(sep) {
        Some((f, n)) => (f, Some(n)),
        None => (rest, None),
    };
    *s = next;
    let field = field.trim();
    if field.is_empty() || !field.bytes().enumerate().all(|(i, b)| b.is_ascii_digit() || (i == 0 && b == b'-')) {
        return None;
    }
    field.parse().ok().filter(|v| (min..=max).contains(v))
}

fn parse_device(entry: &str, config: &mut NodemConfig) -> Option<()> {
    let (driver, rest) = entry.split_once(':')?;
    let mut rest = Some(rest);
    let mapping = Mapping {
        x: num(&mut rest, ':', i16::MIN as i64, i16::MAX as i64)? as i16,
        y: num(&mut rest, ':', i16::MIN as i64, i16::MAX as i64)? as i16,
        scale_x: num(&mut rest, ':', 1, MAX_SCALE)? as u8,
        scale_y: num(&mut rest, ':', 1, MAX_SCALE)? as u8,
    };
    if rest.is_some() {
        return None;
    }
    let slot = match driver.trim() {
        "sdl2" | "output" => &mut config.sdl2,
        "fb" => &mut config.fb,
        "oled" => &mut config.oled,
        "iled" => &mut config.iled,
        "hub75" => &mut config.hub75,
        _ => return None,
    };
    if slot.is_some() {
        return None; // each driver at most once
    }
    *slot = Some(mapping);
    Some(())
}

impl NodemConfig {
    /// An empty value is the default. The bits-per-pixel field is only there for format
    /// compatibility: the framebuffer always is in the pixel format this client was built with.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if s.is_empty() {
            return Some(Self::default());
        }
        let mut entries = s.split(',');
        let mut geometry = Some(entries.next()?.trim());
        let width = num(&mut geometry, ':', 1, MAX_DIMENSION)?;
        let height = num(&mut geometry, ':', 1, MAX_DIMENSION)?;
        num(&mut geometry, ':', 0, i16::MAX as i64)?;
        if geometry.is_some() || width * height > MAX_PIXELS {
            return None;
        }
        let mut config = Self { width: width as u16, height: height as u16, sdl2: None, fb: None, oled: None, iled: None, hub75: None };
        for entry in entries {
            let entry = entry.trim();
            if !entry.is_empty() {
                parse_device(entry, &mut config)?;
            }
        }
        // the LED matrix driver can not show more than nodem's internal resolution
        if config.hub75.is_some() && (width * height) as usize > SCREEN_SIZE {
            return None;
        }
        Some(config)
    }

    pub fn format(&self) -> String {
        let mut out = format!("{}:{}:{}", self.width, self.height, Color::BITS_PER_PIXEL);
        for (driver, mapping) in [("sdl2", &self.sdl2), ("fb", &self.fb), ("oled", &self.oled), ("iled", &self.iled), ("hub75", &self.hub75)] {
            if let Some(m) = mapping {
                out += &format!(",{driver}:{}:{}:{}:{}", m.x, m.y, m.scale_x, m.scale_y);
            }
        }
        out
    }

    pub fn default_string() -> String {
        Self::default().format()
    }
}

/// A screen: its number (as "--list-screens" shows it) or its id, the name of the screen.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Screen {
    Index(u32),
    Id(String),
}

impl std::fmt::Display for Screen {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            Screen::Index(i) => write!(f, "{i}"),
            Screen::Id(id) => f.write_str(id),
        }
    }
}

impl Screen {
    fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if s.is_empty() || s.contains([',', '=']) {
            return None;
        }
        Some(s.parse().map_or_else(|_| Screen::Id(s.to_string()), Screen::Index))
    }
}

/// Where the framebuffer is shown in a window, "#sdl2":
/// - `window:<screen>[:<width>:<height>[:<x>:<y>]]`: a window on the screen, <width> x <height>
///   pixels (0 or none: the size of the mapped framebuffer, times the scale) at <x>, <y> on the
///   screen (none: centered).
/// - `frame:<screen>[:<width>:<height>[:<x>:<y>]]`: the same without decoration or title bar. It
///   is moved by dragging its upper left corner, and keeps its new place (<x>, <y>).
/// - `screen:<screen>[:<width>:<height>[:<x>:<y>]]`: full screen on the screen, the image scaled
///   to fit. The size and place are not used, but kept for when it is a window or frame again.
///
/// - `off`: no window at all (the client runs with a framebuffer, see "fb", or without a screen).
///
/// What it shows of the framebuffer is up to the "sdl2" entry of "#nodem", as with the OLED
/// of the firmware; without one, an animated dotted border.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum OutputConfig {
    Window { screen: Screen, width: u16, height: u16, pos: Option<(i32, i32)>, frame: bool },
    Screen { screen: Screen, width: u16, height: u16, pos: Option<(i32, i32)> },
    /// No window.
    Off,
}

/// The framebuffer the client writes to besides (or instead of) the window, "fb" / "#fb":
/// - `<n>`: the framebuffer device `/dev/fb<n>`, such as the one the kernel makes of a small SPI panel (ILI9486,
///   ILI9488, ...): the image is written to it at the size and pixel format the device says.
/// - `vfb:<width>x<height>:<format>`: no device: a framebuffer in memory with the size and pixel format given
///   (`rgb565`, `bgr565`, `rgb888`, `bgr888`, `xrgb8888`, `xbgr8888`, as the kernel names them by where red is),
///   shown in a window of its own as the bytes of that format. It is to see what a device of that kind would be
///   given, and to test it.
///
/// Like the window it shows what the "fb" entry of "#nodem" maps onto it; without one, an animated dotted border.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum FbConfig {
    Device(u32),
    Virtual(VirtualFb),
}

impl FbConfig {
    /// `None`: malformed.
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if let Some(rest) = s.strip_prefix("vfb:") {
            let (size, format) = rest.split_once(':')?;
            let (width, height) = size.split_once('x')?;
            let virt = VirtualFb { width: width.trim().parse().ok().filter(|w| *w > 0)?, height: height.trim().parse().ok().filter(|h| *h > 0)?, kind: PixelKind::parse(format)? };
            return Some(Self::Virtual(virt));
        }
        s.parse::<u32>().ok().map(Self::Device)
    }

    pub fn format(&self) -> String {
        match self {
            Self::Device(n) => n.to_string(),
            Self::Virtual(v) => format!("vfb:{}x{}:{}", v.width, v.height, v.kind.name()),
        }
    }

    /// The framebuffer in memory, if that is it.
    pub fn virtual_fb(&self) -> Option<VirtualFb> {
        match self {
            Self::Virtual(v) => Some(*v),
            Self::Device(_) => None,
        }
    }

    /// The device file: `/dev/fb<n>`.
    pub fn path(&self) -> Option<std::path::PathBuf> {
        match self {
            Self::Device(n) => Some(format!("/dev/fb{n}").into()),
            Self::Virtual(_) => None,
        }
    }
}

pub const FB_KEY: &str = "fb";

/// The OLED on an i2c bus, "oled" / "#oled": `<bus>:<address>[:<width>x<height>[:<controller>]]`.
/// - `<bus>`: a bus number (`1` is `/dev/i2c-1`), or the path of an i2c device node.
/// - `<address>`: the 7 bit address of the display, `0x3c` (the usual one) or `0x3d`; decimal works too.
/// - `<width>x<height>`: the pixels of the panel, 128x64 if left out. The height is a multiple of 8, up to 64.
/// - `<controller>`: `ssd1306` (the default) or `sh1106`.
///
/// It shows what the "oled" entry of "#nodem" maps onto it (the animated dotted border without one), in two
/// colors: a pixel is lit when it is light enough.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct OledConfig {
    pub bus: OledBus,
    pub address: u8,
    pub width: u16,
    pub height: u16,
    pub controller: OledController,
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum OledBus {
    Number(u32),
    Path(String),
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum OledController {
    Ssd1306,
    Sh1106,
}

pub const OLED_KEY: &str = "oled";
pub const OLED_MAX_WIDTH: u16 = 128;
pub const OLED_MAX_HEIGHT: u16 = 64;

impl OledController {
    pub fn name(self) -> &'static str {
        match self {
            Self::Ssd1306 => "ssd1306",
            Self::Sh1106 => "sh1106",
        }
    }
}

impl OledConfig {
    /// `None`: malformed.
    pub fn parse(s: &str) -> Option<Self> {
        let mut parts = s.trim().split(':');
        let bus = parts.next()?.trim();
        let bus = if bus.starts_with('/') { OledBus::Path(bus.to_string()) } else { OledBus::Number(bus.parse().ok()?) };
        let address = parts.next()?.trim();
        let address = match address.strip_prefix("0x") {
            Some(hex) => u8::from_str_radix(hex, 16).ok()?,
            None => address.parse().ok()?,
        };
        if !(0x08..=0x77).contains(&address) {
            return None;
        }
        let (mut width, mut height) = (OLED_MAX_WIDTH, OLED_MAX_HEIGHT);
        let mut controller = OledController::Ssd1306;
        if let Some(size) = parts.next() {
            let (w, h) = size.trim().split_once('x')?;
            (width, height) = (w.trim().parse().ok()?, h.trim().parse().ok()?);
            if !(1..=OLED_MAX_WIDTH).contains(&width) || !(8..=OLED_MAX_HEIGHT).contains(&height) || height % 8 != 0 {
                return None;
            }
        }
        if let Some(name) = parts.next() {
            controller = match name.trim() {
                "ssd1306" => OledController::Ssd1306,
                "sh1106" => OledController::Sh1106,
                _ => return None,
            };
        }
        parts.next().is_none().then_some(Self { bus, address, width, height, controller })
    }

    pub fn format(&self) -> String {
        let bus = match &self.bus {
            OledBus::Number(n) => n.to_string(),
            OledBus::Path(p) => p.clone(),
        };
        format!("{bus}:{:#04x}:{}x{}:{}", self.address, self.width, self.height, self.controller.name())
    }
}

/// The pixel formats of a framebuffer, named as the kernel's by where the colors are.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PixelKind {
    Rgb565,
    Bgr565,
    Rgb888,
    Bgr888,
    Xrgb8888,
    Xbgr8888,
}

impl PixelKind {
    pub const ALL: [(PixelKind, &'static str); 6] = [
        (PixelKind::Rgb565, "rgb565"),
        (PixelKind::Bgr565, "bgr565"),
        (PixelKind::Rgb888, "rgb888"),
        (PixelKind::Bgr888, "bgr888"),
        (PixelKind::Xrgb8888, "xrgb8888"),
        (PixelKind::Xbgr8888, "xbgr8888"),
    ];

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.iter().find(|(_, n)| *n == name.trim()).map(|(k, _)| *k)
    }

    pub fn name(self) -> &'static str {
        Self::ALL.iter().find(|(k, _)| *k == self).map_or("", |(_, n)| n)
    }
}

/// The size and format of a framebuffer in memory.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct VirtualFb {
    pub width: u16,
    pub height: u16,
    pub kind: PixelKind,
}

/// What a value of "#sdl2" says besides the kind and the screen.
struct Given {
    size: bool,
    pos: bool,
}

#[cfg_attr(not(feature = "sdl2"), allow(dead_code))] // the window is what uses most of it
impl OutputConfig {
    /// Full screen on `screen`.
    pub fn fullscreen(screen: Screen) -> Self {
        Self::Screen { screen, width: 0, height: 0, pos: None }
    }

    pub fn is_fullscreen(&self) -> bool {
        matches!(self, Self::Screen { .. })
    }

    /// There is no window.
    pub fn is_off(&self) -> bool {
        matches!(self, Self::Off)
    }

    pub fn is_frame(&self) -> bool {
        matches!(self, Self::Window { frame: true, .. })
    }

    pub fn screen(&self) -> &Screen {
        static FIRST: Screen = Screen::Index(0);
        match self {
            Self::Window { screen, .. } | Self::Screen { screen, .. } => screen,
            Self::Off => &FIRST,
        }
    }

    /// The window's own size in pixels, 0 x 0 for none. Not what a full screen is shown at, but
    /// it is kept.
    pub fn size(&self) -> (u16, u16) {
        match self {
            Self::Window { width, height, .. } | Self::Screen { width, height, .. } => (*width, *height),
            Self::Off => (0, 0),
        }
    }

    pub fn pos(&self) -> Option<(i32, i32)> {
        match self {
            Self::Window { pos, .. } | Self::Screen { pos, .. } => *pos,
            Self::Off => None,
        }
    }

    /// The window moved to `pos` on `screen`.
    pub fn moved_to(&mut self, screen: Screen, pos: (i32, i32)) {
        match self {
            Self::Window { screen: s, pos: p, .. } | Self::Screen { screen: s, pos: p, .. } => {
                *s = screen;
                *p = Some(pos);
            }
            // no window has no place to be moved to
            Self::Off => {}
        }
    }

    /// Whether both show the same: the size and place do not matter to a full screen.
    pub fn same_output(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Screen { screen: a, .. }, Self::Screen { screen: b, .. }) => a == b,
            _ => self == other,
        }
    }

    /// `None`: malformed. Whatever the value does not say is none / 0.
    pub fn parse(s: &str) -> Option<Self> {
        Self::parse_given(s).map(|(config, _)| config)
    }

    /// The value as a change of `current`: what it does not say about size and place stays as it
    /// is, so they are there again when the kind of output is changed back.
    pub fn parse_over(s: &str, current: &Self) -> Option<Self> {
        let (mut config, given) = Self::parse_given(s)?;
        let (width, height) = if given.size { config.size() } else { current.size() };
        let pos = if given.pos { config.pos() } else { current.pos() };
        match &mut config {
            Self::Window { width: w, height: h, pos: p, .. } | Self::Screen { width: w, height: h, pos: p, .. } => {
                (*w, *h, *p) = (width, height, pos);
            }
            Self::Off => {}
        }
        Some(config)
    }

    fn parse_given(s: &str) -> Option<(Self, Given)> {
        let s = s.trim();
        if s == "off" {
            return Some((Self::Off, Given { size: false, pos: false }));
        }
        let (kind, rest) = s.split_once(':')?;
        if !matches!(kind.trim(), "window" | "frame" | "screen") {
            return None;
        }
        let (screen, mut rest) = match rest.split_once(':') {
            Some((screen, rest)) => (screen, Some(rest)),
            None => (rest, None),
        };
        let screen = Screen::parse(screen)?;
        let (mut width, mut height, mut pos) = (0, 0, None);
        let given = Given { size: rest.is_some(), pos: false };
        if rest.is_some() {
            width = num(&mut rest, ':', 0, u16::MAX as i64)? as u16;
            height = num(&mut rest, ':', 0, u16::MAX as i64)? as u16;
            if rest.is_some() {
                let x = num(&mut rest, ':', i32::MIN as i64, i32::MAX as i64)? as i32;
                let y = num(&mut rest, ':', i32::MIN as i64, i32::MAX as i64)? as i32;
                pos = Some((x, y));
            }
            if rest.is_some() {
                return None;
            }
        }
        let given = Given { pos: pos.is_some(), ..given };
        let config = match kind.trim() {
            "screen" => Self::Screen { screen, width, height, pos },
            kind => Self::Window { screen, width, height, pos, frame: kind == "frame" },
        };
        Some((config, given))
    }

    pub fn format(&self) -> String {
        if self.is_off() {
            return "off".to_string();
        }
        let kind = match self {
            Self::Window { frame: true, .. } => "frame",
            Self::Window { .. } => "window",
            Self::Screen { .. } | Self::Off => "screen",
        };
        let (width, height) = self.size();
        let screen = self.screen();
        match self.pos() {
            Some((x, y)) => format!("{kind}:{screen}:{width}:{height}:{x}:{y}"),
            None if width == 0 && height == 0 => format!("{kind}:{screen}"),
            None => format!("{kind}:{screen}:{width}:{height}"),
        }
    }
}

/// Where the context menu is drawn, "#menu":
/// - `sdl2popup[:<scale>]`: in borderless windows of their own, one for the menu and each
///   submenu, `<scale>` window pixels per menu pixel (2 without).
/// - `sdl2:<scale>`: on top of the SDL window of the output, `<scale>` window pixels per menu pixel;
///   `sdl2` alone is scale 1.
/// - `surface`: into the nodem surface, at the same scale as the surface.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MenuDriver {
    Surface,
    Sdl2(u32),
    Sdl2Popup(u32),
}

impl Default for MenuDriver {
    fn default() -> Self {
        Self::Sdl2Popup(POPUP_SCALE)
    }
}

/// How a window is drawn ("render"): `gpu` on a renderer (SDL uses the GPU when there is one,
/// and its own software renderer when there is not), `cpu` on the surface of the window.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Render {
    #[default]
    Gpu,
    Cpu,
}

pub const RENDER_KEY: &str = "render";

impl Render {
    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "gpu" => Some(Self::Gpu),
            "cpu" => Some(Self::Cpu),
            _ => None,
        }
    }
}

/// The scale of the popup windows of the menu unless one is given.
const POPUP_SCALE: u32 = 2;

const MENU_SCALES: std::ops::RangeInclusive<u32> = 1..=16;

impl MenuDriver {
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        match s {
            "surface" => Some(Self::Surface),
            // without a scale: 2 for the popups, 1 on the window
            "sdl2popup" => Some(Self::Sdl2Popup(POPUP_SCALE)),
            "sdl2" => Some(Self::Sdl2(1)),
            _ => {
                let scale = |text: &str| text.trim().parse::<u32>().ok().filter(|v| MENU_SCALES.contains(v) && text.trim().bytes().all(|b| b.is_ascii_digit()));
                match (s.strip_prefix("sdl2popup:"), s.strip_prefix("sdl2:")) {
                    (Some(text), _) => Some(Self::Sdl2Popup(scale(text)?)),
                    (_, Some(text)) => Some(Self::Sdl2(scale(text)?)),
                    _ => None,
                }
            }
        }
    }

    pub fn format(&self) -> String {
        match self {
            Self::Surface => "surface".into(),
            Self::Sdl2(scale) => format!("sdl2:{scale}"),
            Self::Sdl2Popup(POPUP_SCALE) => "sdl2popup".into(),
            Self::Sdl2Popup(scale) => format!("sdl2popup:{scale}"),
        }
    }
}

/// The corner of the window the frame rate is shown in, "#overlay".
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Corner {
    TopLeft,
    TopRight,
    BottomLeft,
    BottomRight,
}

impl Corner {
    /// The value of the "overlay" setting: a corner, or "off" (or nothing) for none. `None`:
    /// malformed.
    pub fn parse_setting(s: &str) -> Option<Option<Self>> {
        match s.trim() {
            "" | "off" => Some(None),
            "top-left" => Some(Some(Self::TopLeft)),
            "top-right" => Some(Some(Self::TopRight)),
            "bottom-left" => Some(Some(Self::BottomLeft)),
            "bottom-right" => Some(Some(Self::BottomRight)),
            _ => None,
        }
    }

    pub fn format_setting(corner: Option<Self>) -> &'static str {
        match corner {
            None => "off",
            Some(Self::TopLeft) => "top-left",
            Some(Self::TopRight) => "top-right",
            Some(Self::BottomLeft) => "bottom-left",
            Some(Self::BottomRight) => "bottom-right",
        }
    }
}

/// There is no LED matrix on a desktop: "#hub75" only checks the geometry ("<w>:<h>[:...]") of
/// a value and stores it, so a device's configuration can be replayed unchanged.
pub fn hub75_valid(s: &str) -> bool {
    let s = s.trim();
    if s.is_empty() {
        return true;
    }
    let geometry = s.split(',').next().unwrap_or("");
    let mut fields = geometry.split(':');
    let mut dim = || fields.next().map(str::trim).filter(|f| f.is_empty() || f.parse::<u16>().is_ok_and(|v| v > 0));
    dim().is_some() && dim().is_some()
}

/// The colors of the output window: `<background>,<dots>`, each `#rrggbb` (or `#rgb`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Colors {
    /// Where nothing was drawn (the stencil is clear) and around the image.
    pub background: [u8; 3],
    /// The dotted border of an output that nodem does not feed.
    pub dots: [u8; 3],
}

impl Default for Colors {
    fn default() -> Self {
        Self::parse(COLORS_DEFAULT).expect("the default colors are valid")
    }
}

/// `#rgb` or `#rrggbb`, as nodem reads a color; nothing else (no index, no "transparent").
pub fn parse_rgb(text: &str) -> Option<[u8; 3]> {
    let text = text.trim();
    let digits = text.strip_prefix('#')?;
    if !matches!(digits.len(), 3 | 6) || !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Color::parse(text).ok().map(Color::to_rgb)
}

/// "#rrggbb" of a color, as the config keeps it.
pub fn format_rgb(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

impl Colors {
    pub fn parse(text: &str) -> Option<Self> {
        let (background, dots) = text.split_once(',')?;
        Some(Self { background: parse_rgb(background)?, dots: parse_rgb(dots)? })
    }

    pub fn format(&self) -> String {
        format!("{},{}", format_rgb(self.background), format_rgb(self.dots))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn render_is_gpu_or_cpu_and_gpu_by_default() {
        assert_eq!(Render::parse("cpu"), Some(Render::Cpu));
        assert_eq!(Render::parse(" GPU "), Some(Render::Gpu));
        assert_eq!(Render::parse("vulkan"), None);
        assert_eq!(Render::default(), Render::Gpu);
    }

    #[cfg(feature = "peripherals")]
    #[test]
    fn places() {
        assert_eq!(parse_place("1:-10:20"), Some((1, -10, 20)));
        assert_eq!(format_place((0, 5, 6)), "0:5:6");
        for bad in ["", "1", "1:2", "1:2:3:4", "a:2:3", "1:x:3"] {
            assert_eq!(parse_place(bad), None, "{bad}");
        }
    }

    #[test]
    fn a_framebuffer_is_a_device_number_or_a_virtual_one() {
        let fb = FbConfig::parse("1").unwrap();
        assert_eq!(fb.path(), Some("/dev/fb1".into()));
        assert_eq!(fb.format(), "1");
        for bad in ["", "fb:1", "/dev/fb1", "1:2", "-1", "off"] {
            assert!(FbConfig::parse(bad).is_none(), "{bad}");
        }
        let v = FbConfig::parse("vfb:320x480:rgb565").unwrap();
        assert_eq!(v.path(), None);
        assert_eq!(v.virtual_fb(), Some(VirtualFb { width: 320, height: 480, kind: PixelKind::Rgb565 }));
        assert_eq!(v.format(), "vfb:320x480:rgb565");
        for (kind, name) in PixelKind::ALL {
            assert_eq!(FbConfig::parse(&format!("vfb:8x8:{name}")).unwrap().virtual_fb().unwrap().kind, kind);
        }
        for bad in ["vfb:", "vfb:320x480", "vfb:0x480:rgb565", "vfb:320x480:rgb555", "vfb:320:rgb565"] {
            assert!(FbConfig::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn the_nodem_line_maps_the_window_and_the_framebuffer_separately() {
        let both = NodemConfig::parse("128:64:24,sdl2:0:0:2:2,fb:1:2:1:1").unwrap();
        assert_eq!(both.sdl2, Some(Mapping { x: 0, y: 0, scale_x: 2, scale_y: 2 }));
        assert_eq!(both.fb, Some(Mapping { x: 1, y: 2, scale_x: 1, scale_y: 1 }));
        assert_eq!(both.format(), "128:64:24,sdl2:0:0:2:2,fb:1:2:1:1");
        // "output" is the old name of "sdl2"
        let old = NodemConfig::parse("256:256:24,output:0:0:2:2").unwrap();
        assert_eq!((old.sdl2.is_some(), old.fb), (true, None));
        assert_eq!(old.format(), "256:256:24,sdl2:0:0:2:2");
        assert!(NodemConfig::parse("128:64:24,sdl2:0:0:1:1,output:0:0:1:1").is_none(), "one window at most");
    }

    #[test]
    fn the_window_can_be_off_and_keeps_its_size_for_later() {
        let off = OutputConfig::parse("off").unwrap();
        assert!(off.is_off());
        assert_eq!(off.format(), "off");
        let window = OutputConfig::parse("window:0:300:200:10:10").unwrap();
        assert_eq!(OutputConfig::parse_over("off", &window), Some(OutputConfig::Off));
        assert_eq!(OutputConfig::parse_over("window:1", &window).unwrap().size(), (300, 200));
        assert!(OutputConfig::parse("fb:1").is_none(), "a framebuffer is not an output of the window");
    }

    #[test]
    fn output_values() {
        for value in ["window:0", "window:0:640:480", "window:1:640:480:-10:20", "screen:2", "window:HDMI-1:0:0:5:5", "screen:DP 1", "frame:0", "frame:0:300:200:10:10", "screen:1:300:200:10:10"] {
            let parsed = OutputConfig::parse(value).unwrap_or_else(|| panic!("{value}"));
            assert_eq!(OutputConfig::parse(&parsed.format()), Some(parsed), "{value}");
        }
        assert_eq!(OutputConfig::parse("window:0:0:0").unwrap().format(), "window:0");
        assert_eq!(OutputConfig::parse("screen:1"), Some(OutputConfig::fullscreen(Screen::Index(1))));
        for value in ["", "window", "window:", "window:0:640", "window:0:640:480:1", "window:0:1:1:1:1:1", "screen:", "ssd1306:128:64:0:0", "window:0:x:1"] {
            assert_eq!(OutputConfig::parse(value), None, "{value}");
        }
    }

    #[test]
    fn size_and_place_survive_a_change_of_kind() {
        let window = OutputConfig::parse("window:0:300:200:10:20").unwrap();
        let full = OutputConfig::parse_over("screen:1", &window).unwrap();
        assert_eq!(full.format(), "screen:1:300:200:10:20");
        let back = OutputConfig::parse_over("frame:0", &full).unwrap();
        assert_eq!(back.format(), "frame:0:300:200:10:20");
        // what the value says wins, bare "0:0" asks for no size
        assert_eq!(OutputConfig::parse_over("window:0:0:0", &back).unwrap().format(), "window:0:0:0:10:20");
        assert_eq!(OutputConfig::parse_over("window:0:50:60:1:2", &back).unwrap().format(), "window:0:50:60:1:2");
        assert!(full.same_output(&OutputConfig::parse("screen:1").unwrap()), "the size is of no matter to a full screen");
        assert!(!full.same_output(&back));
    }

    #[test]
    fn menu_drivers() {
        assert_eq!(MenuDriver::parse("surface"), Some(MenuDriver::Surface));
        assert_eq!(MenuDriver::parse("sdl2popup"), Some(MenuDriver::Sdl2Popup(2)));
        assert_eq!(MenuDriver::parse("sdl2popup:3"), Some(MenuDriver::Sdl2Popup(3)));
        assert_eq!(MenuDriver::Sdl2Popup(2).format(), "sdl2popup", "the default scale is left out");
        assert_eq!(MenuDriver::Sdl2Popup(1).format(), "sdl2popup:1");
        assert_eq!(MenuDriver::parse(" sdl2:3 "), Some(MenuDriver::Sdl2(3)));
        assert_eq!(MenuDriver::parse("sdl2"), Some(MenuDriver::Sdl2(1)));
        assert_eq!(MenuDriver::default(), MenuDriver::parse(MENU_DEFAULT).unwrap());
        for value in ["", "sdl2:", "sdl2:0", "sdl2:17", "sdl2:x", "sdl2:-1", "sdl2popup:", "sdl2popup:0", "sdl2popup:17", "sdl2popup:x", "popup", "Surface"] {
            assert_eq!(MenuDriver::parse(value), None, "{value}");
        }
        for driver in [MenuDriver::Surface, MenuDriver::Sdl2(2), MenuDriver::Sdl2Popup(2), MenuDriver::Sdl2Popup(4)] {
            assert_eq!(MenuDriver::parse(&driver.format()), Some(driver));
        }
    }

    #[test]
    fn colors() {
        assert_eq!(Colors::parse("#101010,#404040"), Some(Colors { background: [16, 16, 16], dots: [64, 64, 64] }));
        assert_eq!(Colors::parse(" #fff , #0a0 "), Some(Colors { background: [255, 255, 255], dots: [0, 170, 0] }));
        assert_eq!(Colors::default().format(), COLORS_DEFAULT);
        assert_eq!(Colors::parse("#FF8001,#000000").unwrap().format(), "#ff8001,#000000");
        for bad in ["", "#101010", "#101010,", "101010,404040", "#10101,#404040", "#gg0000,#404040", "1,2", "#101010,transparent", "#1010101,#404040"] {
            assert_eq!(Colors::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn background_color() {
        assert_eq!(parse_rgb(BACKGROUND_COLOR_DEFAULT), Some([16, 16, 16]));
        assert_eq!(format_rgb(parse_rgb(" #0A0 ").unwrap()), "#00aa00");
        for bad in ["", "#", "#12", "123456", "#12345g", "5", "transparent", "#101010,#404040"] {
            assert_eq!(parse_rgb(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn overlay_corners() {
        assert_eq!(Corner::parse_setting("top-left"), Some(Some(Corner::TopLeft)));
        assert_eq!(Corner::parse_setting(" bottom-right "), Some(Some(Corner::BottomRight)));
        assert_eq!(Corner::parse_setting("off"), Some(None));
        assert_eq!(Corner::parse_setting(""), Some(None));
        assert_eq!(Corner::parse_setting(OVERLAY_DEFAULT), Some(None));
        for value in ["top", "left", "topleft", "Top-Left", "center"] {
            assert_eq!(Corner::parse_setting(value), None, "{value}");
        }
        for corner in [None, Some(Corner::TopLeft), Some(Corner::TopRight), Some(Corner::BottomLeft), Some(Corner::BottomRight)] {
            assert_eq!(Corner::parse_setting(Corner::format_setting(corner)), Some(corner));
        }
    }

    #[test]
    fn oled_config() {
        let c = OledConfig::parse("1:0x3c").unwrap();
        assert_eq!((c.bus.clone(), c.address, c.width, c.height, c.controller), (OledBus::Number(1), 0x3c, 128, 64, OledController::Ssd1306));
        assert_eq!(c.format(), "1:0x3c:128x64:ssd1306");
        let c = OledConfig::parse("/dev/i2c-3:61:128x32:sh1106").unwrap();
        assert_eq!((c.bus.clone(), c.address, c.height, c.controller), (OledBus::Path("/dev/i2c-3".into()), 61, 32, OledController::Sh1106));
        assert_eq!(OledConfig::parse(&c.format()), Some(c));
        for bad in ["", "1", "x:0x3c", "1:0x80", "1:0x3c:129x64", "1:0x3c:128x60", "1:0x3c:128x72", "1:0x3c:128x64:st7789", "1:0x3c:128x64:sh1106:1"] {
            assert!(OledConfig::parse(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn oled_in_the_nodem_line() {
        let c = NodemConfig::parse("128:64:24,oled:0:0:1:1").unwrap();
        assert!(c.oled.is_some() && c.sdl2.is_none() && c.fb.is_none());
        assert_eq!(c.format(), "128:64:24,oled:0:0:1:1");
        assert!(NodemConfig::parse("128:64:24,oled:0:0:1:1,oled:0:0:1:1").is_none());
    }
}
