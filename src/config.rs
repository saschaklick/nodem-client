//! Parsing and formatting of the "#nodem", "#output" and "#hub75" values. "#nodem" and
//! "#hub75" have the syntax of nodem-nrf9151's nodem_config.c; "#output" is the desktop's own.

use nodem_rs::{Color, SCREEN_SIZE};

pub const NODEM_KEY: &str = "nodem";
pub const OUTPUT_KEY: &str = "output";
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
/// "output" (the window) and "hub75". One that is not mapped shows nothing of the framebuffer.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NodemConfig {
    pub width: u16,
    pub height: u16,
    pub output: Option<Mapping>,
    pub hub75: Option<Mapping>,
}

impl Default for NodemConfig {
    fn default() -> Self {
        Self { width: 128, height: 64, output: Some(Mapping { x: 0, y: 0, scale_x: 1, scale_y: 1 }), hub75: None }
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
        "output" => &mut config.output,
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
        let mut config = Self { width: width as u16, height: height as u16, output: None, hub75: None };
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
        for (driver, mapping) in [("output", &self.output), ("hub75", &self.hub75)] {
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

/// Where the framebuffer is shown, "#output":
/// - `window:<screen>[:<width>:<height>[:<x>:<y>]]`: a window on the screen, <width> x <height>
///   pixels (0 or none: the size of the mapped framebuffer, times the scale) at <x>, <y> on the
///   screen (none: centered).
/// - `frame:<screen>[:<width>:<height>[:<x>:<y>]]`: the same without decoration or title bar. It
///   is moved by dragging its upper left corner, and keeps its new place (<x>, <y>).
/// - `screen:<screen>[:<width>:<height>[:<x>:<y>]]`: full screen on the screen, the image scaled
///   to fit. The size and place are not used, but kept for when it is a window or frame again.
///
/// - `vfb:<width>x<height>:<format>`: no device: a framebuffer in memory with the size and pixel format given
///   (`rgb565`, `bgr565`, `rgb888`, `bgr888`, `xrgb8888`, `xbgr8888`, as the kernel names them by where red is),
///   shown in a window of its own as the bytes of that format. It is the output to see what a device of that
///   kind would be given, and to test it.
/// - `fb:<n>`: the framebuffer device `/dev/fb<n>`, such as the one the kernel makes of a small SPI panel (ILI9486,
///   ILI9488, ...): the image is written to it at the size and pixel format the device says. There is no window, so
///   no menu and no mouse. <n> is the number of the device, not of a screen of the window kinds.
///
/// What it shows of the framebuffer is up to the "output" entry of "#nodem", as with the OLED
/// of the firmware; without one, an animated dotted border.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum OutputConfig {
    Window { screen: Screen, width: u16, height: u16, pos: Option<(i32, i32)>, frame: bool },
    Screen { screen: Screen, width: u16, height: u16, pos: Option<(i32, i32)> },
    /// A framebuffer device; its `screen` is the number of `/dev/fb<n>` (`Screen::Index`). With a `virt` it is
    /// a framebuffer in memory instead (the screen is 0 then).
    Fb { screen: Screen, virt: Option<VirtualFb> },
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

/// What a value of "#output" says besides the kind and the screen.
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

    /// Whether it is a framebuffer device.
    pub fn is_fb(&self) -> bool {
        matches!(self, Self::Fb { .. })
    }

    /// The framebuffer in memory, if that is the output.
    pub fn virtual_fb(&self) -> Option<VirtualFb> {
        match self {
            Self::Fb { virt, .. } => *virt,
            _ => None,
        }
    }

    /// The device file of a framebuffer output: `/dev/fb<n>`.
    pub fn fb_path(&self) -> Option<std::path::PathBuf> {
        match self {
            Self::Fb { screen, virt: None } => Some(format!("/dev/fb{screen}").into()),
            _ => None,
        }
    }

    pub fn is_frame(&self) -> bool {
        matches!(self, Self::Window { frame: true, .. })
    }

    pub fn screen(&self) -> &Screen {
        match self {
            Self::Window { screen, .. } | Self::Screen { screen, .. } | Self::Fb { screen, .. } => screen,
        }
    }

    /// The window's own size in pixels, 0 x 0 for none. Not what a full screen is shown at, but
    /// it is kept.
    pub fn size(&self) -> (u16, u16) {
        match self {
            Self::Window { width, height, .. } | Self::Screen { width, height, .. } => (*width, *height),
            Self::Fb { .. } => (0, 0),
        }
    }

    pub fn pos(&self) -> Option<(i32, i32)> {
        match self {
            Self::Window { pos, .. } | Self::Screen { pos, .. } => *pos,
            Self::Fb { .. } => None,
        }
    }

    /// The window moved to `pos` on `screen`.
    pub fn moved_to(&mut self, screen: Screen, pos: (i32, i32)) {
        match self {
            Self::Window { screen: s, pos: p, .. } | Self::Screen { screen: s, pos: p, .. } => {
                *s = screen;
                *p = Some(pos);
            }
            // a framebuffer device has no place to be moved to
            Self::Fb { .. } => {}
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
            Self::Fb { .. } => {}
        }
        Some(config)
    }

    fn parse_given(s: &str) -> Option<(Self, Given)> {
        let s = s.trim();
        let (kind, rest) = s.split_once(':')?;
        if kind.trim() == "vfb" {
            let (size, format) = rest.split_once(':')?;
            let (width, height) = size.split_once('x')?;
            let virt = VirtualFb { width: width.trim().parse().ok().filter(|w| *w > 0)?, height: height.trim().parse().ok().filter(|h| *h > 0)?, kind: PixelKind::parse(format)? };
            return Some((Self::Fb { screen: Screen::Index(0), virt: Some(virt) }, Given { size: false, pos: false }));
        }
        if kind.trim() == "fb" {
            // the rest is the number of the device, which has no size or place
            let number = rest.trim().parse::<u32>().ok()?;
            return Some((Self::Fb { screen: Screen::Index(number), virt: None }, Given { size: false, pos: false }));
        }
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
        if let Self::Fb { screen, virt } = self {
            return match virt {
                Some(v) => format!("vfb:{}x{}:{}", v.width, v.height, v.kind.name()),
                None => format!("fb:{screen}"),
            };
        }
        let kind = match self {
            Self::Window { frame: true, .. } => "frame",
            Self::Window { .. } => "window",
            Self::Screen { .. } | Self::Fb { .. } => "screen",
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
    fn a_framebuffer_output_has_a_path_instead_of_a_screen() {
        let fb = OutputConfig::parse("fb:1").unwrap();
        assert!(fb.is_fb());
        assert_eq!(fb.fb_path(), Some("/dev/fb1".into()));
        assert_eq!(fb.format(), "fb:1");
        assert!(OutputConfig::parse("fb:").is_none());
        assert!(OutputConfig::parse("fb:/dev/fb1").is_none());
        assert!(OutputConfig::parse("fb:1:2").is_none());
        assert!(OutputConfig::parse("window:0").unwrap().fb_path().is_none());
        // from a window to a device and back, what the window kept is still there
        let window = OutputConfig::parse("window:0:300:200:10:10").unwrap();
        assert_eq!(OutputConfig::parse_over("fb:1", &window), Some(fb_of(1)));
        assert_eq!(OutputConfig::parse_over("window:1", &window).unwrap().size(), (300, 200));
    }

    #[test]
    fn a_virtual_framebuffer_has_a_size_and_a_format() {
        let v = OutputConfig::parse("vfb:320x480:rgb565").unwrap();
        assert!(v.is_fb());
        assert_eq!(v.fb_path(), None);
        assert_eq!(v.virtual_fb(), Some(VirtualFb { width: 320, height: 480, kind: PixelKind::Rgb565 }));
        assert_eq!(v.format(), "vfb:320x480:rgb565");
        for (kind, name) in PixelKind::ALL {
            assert_eq!(OutputConfig::parse(&format!("vfb:8x8:{name}")).unwrap().virtual_fb().unwrap().kind, kind);
        }
        for bad in ["vfb:", "vfb:320x480", "vfb:0x480:rgb565", "vfb:320x480:rgb555", "vfb:320:rgb565"] {
            assert!(OutputConfig::parse(bad).is_none(), "{bad}");
        }
    }

    fn fb_of(number: u32) -> OutputConfig {
        OutputConfig::Fb { screen: Screen::Index(number), virt: None }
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
}
