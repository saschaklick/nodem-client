// Everything below but the window itself is only used by the sdl2 window (and the tests).
#![cfg_attr(not(feature = "sdl2"), allow(dead_code))]

//! The output: a window or full screen on one of the screens ("#sdl2") that works like the OLED
//! of the firmware: it shows the part of the nodem framebuffer that the "sdl2" entry of
//! "#nodem" maps onto it, and an animated dotted border if there is no such entry.
//!
//! Without the "sdl2" feature this is a stub that never opens a window.

use crate::config::{Colors, Corner, MenuDriver, Mapping, OutputConfig, Render};
use crate::menu::{Action, Info};
use crate::device::framebuffer_size;

#[cfg(test)]
const BACKGROUND: [u8; 3] = [16, 16, 16];
#[cfg(test)]
const DOTTED: [u8; 3] = [64, 64, 64];

#[allow(dead_code)] // unused in the rgb24 / index1 modes
fn expand(v: u32, bits: u32) -> u8 {
    // bit replication, so full scale is exactly 255
    match bits {
        2 => (v * 85) as u8,
        3 => ((v << 5) | (v << 2) | (v >> 1)) as u8,
        4 => (v * 17) as u8,
        5 => ((v << 3) | (v >> 2)) as u8,
        6 => ((v << 2) | (v >> 4)) as u8,
        _ => v as u8,
    }
}

cfg_select! {
    nodem_mode = "rgb332" => {
        fn decode(fb: &[u8], i: usize) -> [u8; 3] {
            let v = fb[i] as u32;
            [expand(v >> 5, 3), expand((v >> 2) & 7, 3), expand(v & 3, 2)]
        }
    }
    nodem_mode = "rgb444" => {
        fn decode(fb: &[u8], i: usize) -> [u8; 3] {
            // r, g, b nibbles one after the other, high nibble first
            let nibble = |n: usize| {
                let v = fb[n >> 1] as u32;
                expand(if n & 1 == 1 { v & 0x0f } else { v >> 4 }, 4)
            };
            [nibble(i * 3), nibble(i * 3 + 1), nibble(i * 3 + 2)]
        }
    }
    nodem_mode = "rgb555" => {
        fn decode(fb: &[u8], i: usize) -> [u8; 3] {
            let v = fb[i * 2] as u32 | (fb[i * 2 + 1] as u32) << 8;
            [expand((v >> 10) & 31, 5), expand((v >> 5) & 31, 5), expand(v & 31, 5)]
        }
    }
    nodem_mode = "rgb565" => {
        fn decode(fb: &[u8], i: usize) -> [u8; 3] {
            let v = fb[i * 2] as u32 | (fb[i * 2 + 1] as u32) << 8;
            [expand(v >> 11, 5), expand((v >> 5) & 63, 6), expand(v & 31, 5)]
        }
    }
    nodem_mode = "rgb666" => {
        fn decode(fb: &[u8], i: usize) -> [u8; 3] {
            let c = |n: usize| expand(fb[i * 3 + n] as u32 & 0x3f, 6);
            [c(0), c(1), c(2)]
        }
    }
    nodem_mode = "rgb24" => {
        fn decode(fb: &[u8], i: usize) -> [u8; 3] {
            [fb[i * 3], fb[i * 3 + 1], fb[i * 3 + 2]]
        }
    }
    _ => {
        fn decode(fb: &[u8], i: usize) -> [u8; 3] {
            if fb[i >> 3] & (0x80 >> (i & 7)) != 0 { [196, 196, 196] } else { [32, 32, 32] }
        }
    }
}

/// Pixel `i` (row-major, packed without padding) of the framebuffer as 8-bit r, g, b, `None` if
/// it is transparent (nothing was drawn). The pixel format is the one nodem-rs was built with.
pub fn pixel_rgb(fb: &[u8], stencil_offset: usize, i: usize) -> Option<[u8; 3]> {
    let stencil = stencil_offset + (i >> 3);
    if stencil >= fb.len() || fb[stencil] & (0x80 >> (i & 7)) == 0 {
        return None;
    }
    Some(decode(fb, i))
}

/// Which framebuffer coordinate panel pixel `d` (of `size` along this axis) shows: a
/// framebuffer smaller than the panel once scaled is centered on it, then shifted. Same as
/// nodem_map_axis() of the firmware.
fn map_axis(d: i32, size: i32, fb_size: i32, scale: i32, shift: i32) -> i32 {
    let margin = ((size - fb_size * scale) / 2).max(0);
    shift + (d - margin).div_euclid(scale)
}

/// The size of the output's image: its own, else the mapped framebuffer's.
pub fn panel_size(output: &OutputConfig, mapping: Option<Mapping>, fb_w: u16, fb_h: u16) -> (u16, u16) {
    // a full screen has no size of its own, whatever is kept of one
    let (width, height) = output.size();
    if !output.is_fullscreen() && width > 0 && height > 0 {
        return (width, height);
    }
    let scaled = |size: u16, scale: u8| (size as u32 * scale as u32).clamp(1, u16::MAX as u32) as u16;
    match mapping {
        Some(m) => (scaled(fb_w, m.scale_x), scaled(fb_h, m.scale_y)),
        None => (fb_w.max(1), fb_h.max(1)),
    }
}

/// What rendering the image reuses from frame to frame, to not allocate it again.
#[derive(Default)]
pub struct Scratch {
    /// The framebuffer as RGB24, every pixel decoded once.
    decoded: Vec<u8>,
    /// The framebuffer column that every column of the image shows.
    columns: Vec<i32>,
}

/// The RGB24 image (`panel_w` x `panel_h`) that `mapping` makes of the framebuffer.
fn render_panel(fb: &[u8], fb_w: u16, fb_h: u16, mapping: Mapping, panel_w: u16, panel_h: u16, colors: &Colors, outside: [u8; 3], scratch: &mut Scratch, out: &mut Vec<u8>) {
    let (fw, fh, pw, ph) = (fb_w as usize, fb_h as usize, panel_w as usize, panel_h as usize);

    // every framebuffer pixel is decoded once, not once for each image pixel it covers
    let stencil = nodem_rs::surface::Surface::pixel_buffer_size(fb_w, fb_h);
    scratch.decoded.clear();
    scratch.decoded.reserve(fw * fh * 3);
    for i in 0..fw * fh {
        scratch.decoded.extend_from_slice(&pixel_rgb(fb, stencil, i).unwrap_or(colors.background));
    }
    if (mapping.scale_x, mapping.scale_y, mapping.x, mapping.y) == (1, 1, 0, 0) && (pw, ph) == (fw, fh) {
        std::mem::swap(out, &mut scratch.decoded);
        return;
    }

    scratch.columns.clear();
    scratch.columns.extend((0..pw as i32).map(|x| map_axis(x, panel_w as i32, fb_w as i32, mapping.scale_x as i32, mapping.x as i32)));
    out.clear();
    out.reserve(pw * ph * 3);
    // a row that shows the same framebuffer row as the one before is a copy of it
    let mut previous = None;
    for y in 0..ph as i32 {
        let fy = map_axis(y, panel_h as i32, fb_h as i32, mapping.scale_y as i32, mapping.y as i32);
        let fy = if (0..fh as i32).contains(&fy) { fy } else { -1 };
        if y > 0 && previous == Some(fy) {
            let row = pw * 3;
            out.extend_from_within(out.len() - row..);
        } else if fy < 0 {
            (0..pw).for_each(|_| out.extend_from_slice(&outside));
        } else {
            let row = &scratch.decoded[fy as usize * fw * 3..][..fw * 3];
            for &fx in &scratch.columns {
                match (fx >= 0).then(|| row.get(fx as usize * 3..fx as usize * 3 + 3)).flatten() {
                    Some(rgb) => out.extend_from_slice(rgb),
                    None => out.extend_from_slice(&outside),
                }
            }
        }
        previous = Some(fy);
    }
}

/// A dotted border running around the image, what an output gets that nodem does not feed.
fn render_frame(panel_w: u16, panel_h: u16, phase: u32, colors: &Colors, outside: [u8; 3], out: &mut Vec<u8>) {
    let (w, h) = (panel_w as u32, panel_h as u32);
    out.clear();
    for y in 0..h {
        for x in 0..w {
            let edge = x == 0 || y == 0 || x == w - 1 || y == h - 1;
            // distance along the border, clockwise from the top left corner
            let along = if y == 0 {
                x
            } else if x == w - 1 {
                (w - 1) + y
            } else if y == h - 1 {
                (w - 1) + (h - 1) + (w - 1 - x)
            } else {
                2 * (w - 1) + (h - 1) + (h - 1 - y)
            };
            out.extend_from_slice(if edge && (along.wrapping_add(phase)) % 4 < 2 { &colors.dots } else { &outside });
        }
    }
}

/// What the output shows: the RGB24 image of size `panel_size()`.
pub(crate) fn render(fb: &[u8], fb_w: u16, fb_h: u16, mapping: Option<Mapping>, panel: (u16, u16), phase: u32, colors: &Colors, outside: [u8; 3], scratch: &mut Scratch, out: &mut Vec<u8>) {
    debug_assert!(fb.len() == framebuffer_size(fb_w, fb_h));
    match mapping {
        Some(mapping) => render_panel(fb, fb_w, fb_h, mapping, panel.0, panel.1, colors, outside, scratch, out),
        None => render_frame(panel.0, panel.1, phase, colors, outside, out),
    }
}

/// The size an image of `w` x `h` is shown at in an area of `area_w` x `area_h`: as large as
/// fits, keeping the aspect ratio.
fn fit(w: u32, h: u32, area_w: u32, area_h: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (0, 0);
    }
    if area_w as u64 * h as u64 <= area_h as u64 * w as u64 {
        (area_w, (h as u64 * area_w as u64 / w as u64) as u32)
    } else {
        ((w as u64 * area_h as u64 / h as u64) as u32, area_h)
    }
}

#[cfg(feature = "sdl2")]
mod window {
    use super::*;
    use crate::config::Screen;
    use crate::menu::{ContextMenu, Key, Outcome};
    use sdl2::event::{Event, WindowEvent};
    use sdl2::keyboard::Keycode;
    use sdl2::pixels::{Color, PixelFormatEnum};
    use sdl2::rect::Rect;
    use sdl2::surface::Surface;
    use sdl2::mouse::{Cursor, MouseButton, SystemCursor};
    use sdl2::render::{Canvas, TextureCreator};
    use sdl2::video::{Window, WindowContext, WindowPos};
    use sdl2::{EventPump, VideoSubsystem};
    use sdl2::video::DisplayMode;

    /// The display mode of screen `index` for a full screen of `size`: of the modes that have exactly
    /// that width and height, the one with the highest refresh rate; of those, the desktop's pixel
    /// format if it has one, else the lowest format value. So the same request always gives the same
    /// mode. `None` (with a warning) if the screen has no mode of that size: it stays in its desktop mode.
    pub fn pick_mode(video: &VideoSubsystem, index: i32, size: (u16, u16)) -> Option<DisplayMode> {
        let desktop = video.desktop_display_mode(index).ok().map(|m| m.format as u32);
        let count = video.num_display_modes(index).unwrap_or(0);
        let best = (0..count)
            .filter_map(|i| video.display_mode(index, i).ok())
            .filter(|m| m.w == size.0 as i32 && m.h == size.1 as i32)
            .max_by_key(|m| (m.refresh_rate, Some(m.format as u32) == desktop, std::cmp::Reverse(m.format as u32)));
        if best.is_none() {
            log::warn!("screen {index} has no display mode of {}x{}: staying in its desktop mode", size.0, size.1);
        }
        best
    }
    use std::time::{Duration, Instant};

    /// One line per screen: "<index>: <id> <width>x<height> at <x>,<y>". The id is the name SDL
    /// knows the screen by.
    pub fn list_screens() -> Result<Vec<String>, String> {
        let video = sdl2::init()?.video()?;
        let count = video.num_video_displays()?;
        (0..count)
            .map(|i| {
                let name = video.display_name(i)?;
                let b = video.display_bounds(i)?;
                Ok(format!("{i}: {name} {}x{} at {},{}", b.width(), b.height(), b.x(), b.y()))
            })
            .collect()
    }

    fn screen_index(video: &VideoSubsystem, screen: &Screen) -> Result<i32, String> {
        let count = video.num_video_displays()?;
        let found = match screen {
            Screen::Index(i) => Some(*i as i32).filter(|i| *i < count),
            Screen::Id(id) => (0..count).find(|i| video.display_name(*i).is_ok_and(|n| n.eq_ignore_ascii_case(id))),
        };
        found.ok_or_else(|| format!("no screen {screen}: there are {count} (see --list-screens)"))
    }

    /// What was drawn last: the frame is only drawn again when something differs.
    #[derive(Default)]
    struct Shown {
        fb: Vec<u8>,
        panel: (u16, u16),
        mapping: Option<Mapping>,
        overlay: Option<String>,
        /// A menu was there: the window is drawn once more without it.
        menu: bool,
        /// Something outside of the frame changed (the window, the output, the overlay, ...).
        stale: bool,
    }

    /// How the output shows the framebuffer, as of the last frame: to find what a position in the
    /// window is on the surface.
    #[derive(Clone, Copy)]
    struct View {
        /// Where the image is in the window: x, y, width, height.
        target: (i32, i32, i32, i32),
        /// The size of the image, and of the framebuffer.
        panel: (u16, u16),
        fb: (u16, u16),
        mapping: Option<Mapping>,
    }

    impl View {
        /// The surface pixel at a window position; none where the output does not show the surface.
        fn to_surface(&self, p: (i32, i32)) -> Option<(i32, i32)> {
            let mapping = self.mapping?;
            let (tx, ty, tw, th) = self.target;
            if tw <= 0 || th <= 0 {
                return None;
            }
            let px = ((p.0 - tx) as i64 * self.panel.0 as i64).div_euclid(tw as i64) as i32;
            let py = ((p.1 - ty) as i64 * self.panel.1 as i64).div_euclid(th as i64) as i32;
            Some((
                map_axis(px, self.panel.0 as i32, self.fb.0 as i32, mapping.scale_x as i32, mapping.x as i32),
                map_axis(py, self.panel.1 as i32, self.fb.1 as i32, mapping.scale_y as i32, mapping.y as i32),
            ))
        }
    }

    /// Where a position in a window of the menu is, in the pixels of its driver.
    fn menu_point(menu: &ContextMenu, view: &Option<View>, main_id: u32, window_id: u32, local: (i32, i32)) -> Option<(i32, i32)> {
        if menu.is_popup() {
            menu.popup_point(window_id, local)
        } else if window_id != main_id {
            None
        } else if menu.is_surface() {
            view.as_ref()?.to_surface(local)
        } else {
            Some(local)
        }
    }

    /// What the window is drawn with: the surface of the window (the CPU copies and scales every
    /// frame), or a renderer (the GPU scales textures; SDL falls back to its own software
    /// renderer when there is no GPU, the drawing is the same).
    enum Target {
        Cpu(Window),
        Gpu { canvas: Canvas<Window>, creator: TextureCreator<WindowContext> },
    }

    impl Target {
        fn window(&self) -> &Window {
            match self {
                Self::Cpu(window) => window,
                Self::Gpu { canvas, .. } => canvas.window(),
            }
        }

        fn window_mut(&mut self) -> &mut Window {
            match self {
                Self::Cpu(window) => window,
                Self::Gpu { canvas, .. } => canvas.window_mut(),
            }
        }
    }

    /// Where the frame rate and the status go: the frame rate in the corner, the status next to
    /// it on the side of the window's middle. The sizes are of the images, the result is of the
    /// window (`ww` x `wh`).
    fn overlay_places(corner: Corner, (ww, wh): (i32, i32), fps: (i32, i32), status: Option<(i32, i32)>) -> (Rect, Option<Rect>) {
        let m = crate::overlay::MARGIN;
        let size = |(w, h): (i32, i32)| (w * crate::overlay::SCALE, h * crate::overlay::SCALE);
        let right = matches!(corner, Corner::TopRight | Corner::BottomRight);
        let (w, h) = size(fps);
        let y = match corner {
            Corner::TopLeft | Corner::TopRight => m,
            Corner::BottomLeft | Corner::BottomRight => wh - h - m,
        };
        let x = if right { ww - w - m } else { m };
        let status = status.map(|status| {
            let (sw, sh) = size(status);
            let gap = 2 * crate::overlay::SCALE;
            let sx = if right { x - gap - sw } else { x + w + gap };
            Rect::new(sx, y + (h - sh) / 2, sw as u32, sh as u32)
        });
        (Rect::new(x, y, w as u32, h as u32), status)
    }

    /// The window icon: 128x128 RGBA, rendered from assets/nodem-client.svg (assets/make-icons.sh).
    const ICON: &[u8] = include_bytes!("../assets/icon-128.rgba");

    pub fn set_icon(window: &mut Window) {
        let mut pixels = ICON.to_vec();
        if let Ok(icon) = Surface::from_data(&mut pixels, 128, 128, 128 * 4, PixelFormatEnum::RGBA32) {
            window.set_icon(icon);
        }
    }

    /// The upper left corner of a frame that it is dragged by, in window pixels.
    const GRIP: i32 = 16;
    /// How long a window is left alone after it was made, and how long it has to stand still
    /// before its place is kept.
    const SETTLE: Duration = Duration::from_millis(500);
    /// How long the cursor stays visible in full screen after the mouse moved.
    const CURSOR_SHOWN: Duration = Duration::from_secs(5);

    /// Mouse position on the desktop: window events only know the one in the window, and the
    /// window moves while it is dragged.
    fn global_mouse() -> (i32, i32) {
        let (mut x, mut y) = (0, 0);
        unsafe { sdl2::sys::SDL_GetGlobalMouseState(&mut x, &mut y) };
        (x, y)
    }

    /// A drag of a frame: where the mouse and the window were when it started.
    struct Drag {
        mouse: (i32, i32),
        window: (i32, i32),
    }

    pub struct Display {
        target: Target,
        render: Render,
        /// The window title: the name of the instance.
        title: String,
        colors: Colors,
        /// The window of the simulated peripherals, while it is open, and what it shows.
        #[cfg(feature = "peripherals")]
        peripherals_view: Option<crate::peripherals_view::PeripheralsView>,
        /// The window of the vm debugger.
        #[cfg(feature = "vm")]
        debugger_view: Option<crate::debug_view::DebugView>,
        #[cfg(feature = "peripherals")]
        peripherals: Option<crate::int_periph::Shared>,
        /// Where the window of the peripherals goes, and was left.
        #[cfg(feature = "peripherals")]
        peripherals_place: Option<crate::config::Place>,
        /// The color of the window outside of what the surface is drawn on.
        outside: [u8; 3],
        drag: Option<Drag>,
        /// The context menu a right click opens, while it is open, and what its Info shows.
        menu: Option<ContextMenu>,
        menu_driver: MenuDriver,
        /// The corner the frame rate is shown in, and what it takes to: frames counted since
        /// `fps_since`, the rate of the last second or so, the text renderer.
        overlay: Option<Corner>,
        fps_frames: u32,
        fps_since: Instant,
        fps: Option<f32>,
        /// "onln", "offl" or "reg", shown next to the frame rate.
        online: &'static str,
        text: Option<crate::overlay::TextOverlay>,
        /// What the window shows now, so that a frame that is no different is not drawn again.
        shown: Shown,
        scratch: Scratch,
        info: Info,
        /// Whether the status line is on, which the menu shows as a checkbox.
        status: bool,
        view: Option<View>,
        /// What was picked from it, until taken.
        picked: Option<Action>,
        /// When the mouse cursor is hidden again, in full screen: it shows when the mouse moves.
        cursor_hide_at: Option<Instant>,
        /// When a window lost the focus while the menu is open (to see where it went).
        focus_lost: Option<Instant>,
        /// When the window was last moved (the output has the new place): it is reported once it
        /// has stopped, not for every step of a drag.
        moved: Option<Instant>,
        /// Moves up to then are our own (a window just made or placed), not the user's.
        quiet_until: Instant,
        move_cursor: Option<Cursor>,
        arrow_cursor: Option<Cursor>,
        pump: EventPump,
        video: VideoSubsystem,
        scale: u32,
        output: OutputConfig,
        /// Size of the image shown.
        size: (u16, u16),
        image: Vec<u8>,
        sdl: sdl2::Sdl,
    }

    impl Display {
        /// `scale`: window pixels per image pixel of a window that has no size of its own; `size`:
        /// the image's, see `panel_size()`.
        pub fn new(title: &str, scale: u32, output: &OutputConfig, size: (u16, u16), render: Render) -> Result<Self, String> {
            let sdl = sdl2::init()?;
            let video = sdl.video()?;
            let target = Self::target(&sdl, &video, title, output, scale, size, render)?;
            let pump = sdl.event_pump()?;
            let move_cursor = Cursor::from_system(SystemCursor::SizeAll).ok();
            let arrow_cursor = Cursor::from_system(SystemCursor::Arrow).ok();
            Ok(Self { target, render, title: title.to_string(), colors: Colors::default(), #[cfg(feature = "peripherals")] peripherals_view: None, #[cfg(feature = "vm")] debugger_view: None, #[cfg(feature = "peripherals")] peripherals: None, #[cfg(feature = "peripherals")] peripherals_place: None, outside: [16, 16, 16], drag: None, menu: None, menu_driver: MenuDriver::default(), overlay: None, fps_frames: 0, fps_since: Instant::now(), fps: None, online: "offl", text: None, shown: Shown { stale: true, ..Shown::default() }, scratch: Scratch::default(), info: Info::default(), status: true, view: None, picked: None, focus_lost: None, cursor_hide_at: None, moved: None, quiet_until: Instant::now() + SETTLE, move_cursor, arrow_cursor, pump, video, scale, output: output.clone(), size, image: Vec::new(), sdl })
        }

        /// The window of `output`, drawn the way `render` says. When there is no renderer to have
        /// (SDL says so), the surface of the window is what is drawn on.
        fn target(sdl: &sdl2::Sdl, video: &VideoSubsystem, title: &str, output: &OutputConfig, scale: u32, size: (u16, u16), render: Render) -> Result<Target, String> {
            let window = Self::build(sdl, video, title, output, scale, size)?;
            if render == Render::Cpu {
                return Ok(Target::Cpu(window));
            }
            // the picture is scaled by whole pixels, not smoothed
            sdl2::hint::set("SDL_RENDER_SCALE_QUALITY", "0");
            // no vsync: the client paces the frames itself
            match window.into_canvas().build() {
                Ok(canvas) => {
                    let info = canvas.info();
                    let gpu = info.flags & sdl2::sys::SDL_RendererFlags::SDL_RENDERER_ACCELERATED as u32 != 0;
                    log::info!("renderer {} ({})", info.name, if gpu { "gpu" } else { "cpu" });
                    let creator = canvas.texture_creator();
                    Ok(Target::Gpu { canvas, creator })
                }
                Err(e) => {
                    // the window went with it: another one for the surface
                    log::warn!("no renderer ({e}): drawing on the surface of the window");
                    Ok(Target::Cpu(Self::build(sdl, video, title, output, scale, size)?))
                }
            }
        }

        fn build(sdl: &sdl2::Sdl, video: &VideoSubsystem, title: &str, output: &OutputConfig, scale: u32, size: (u16, u16)) -> Result<Window, String> {
            let fullscreen = output.is_fullscreen();
            let index = screen_index(video, output.screen())?;
            let bounds = video.display_bounds(index)?;
            if fullscreen {
                let window = Self::build_fullscreen(video, title, index, output.size())?;
                sdl.mouse().show_cursor(false);
                return Ok(window);
            }
            let (w, h) = Self::window_size(output, scale, size);
            let mut builder = video.window(title, w, h);
            if output.is_frame() {
                builder.borderless();
            }
            let (x, y) = match output.pos() {
                Some((x, y)) => (bounds.x() + x, bounds.y() + y),
                None => (bounds.x() + (bounds.width() as i32 - w as i32) / 2, bounds.y() + (bounds.height() as i32 - h as i32) / 2),
            };
            builder.position(x, y);
            let mut window = builder.build().map_err(|e| e.to_string())?;
            set_icon(&mut window);
            sdl.mouse().show_cursor(true);
            Ok(window)
        }

        /// A real full screen window on the screen `index`. On some X11 setups the window
        /// manager numbers the monitors differently than SDL and puts the window on another one
        /// than asked for; the window then lands where it really is, so the other screens are
        /// asked for until it is on the right one.
        fn build_fullscreen(video: &VideoSubsystem, title: &str, index: i32, size: (u16, u16)) -> Result<Window, String> {
            let mode = if size.0 > 0 && size.1 > 0 { pick_mode(video, index, size) } else { None };
            let count = video.num_video_displays()?;
            let target = video.display_bounds(index)?;
            let mut fallback = None;
            for ask in std::iter::once(index).chain((0..count).filter(|i| *i != index)) {
                let at = video.display_bounds(ask)?;
                let mut builder = video.window(title, at.width(), at.height());
                builder.position(at.x(), at.y());
                if mode.is_none() {
                    builder.fullscreen_desktop();
                }
                let mut window = builder.build().map_err(|e| e.to_string())?;
                if let Some(mode) = mode {
                    // the mode is of the display the window is on, so it is asked for there
                    let set = window.set_display_mode(Some(mode)).and_then(|()| window.set_fullscreen(sdl2::video::FullscreenType::True));
                    if let Err(e) = set {
                        log::warn!("display mode {}x{} on screen {ask}: {e}", size.0, size.1);
                    }
                }
                set_icon(&mut window);
                // the window manager answers asynchronously
                let deadline = Instant::now() + Duration::from_millis(400);
                let mut landed = false;
                while Instant::now() < deadline {
                    unsafe { sdl2::sys::SDL_PumpEvents() };
                    let (x, y) = window.position();
                    if (x, y) == (target.x(), target.y()) {
                        landed = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                if landed {
                    if ask != index {
                        log::info!("full screen on screen {index}: the window manager needed a request for screen {ask}");
                    }
                    return Ok(window);
                }
                if ask == index {
                    // keeps what was asked for if nothing does better
                    fallback = Some(window);
                }
            }
            fallback.ok_or_else(|| format!("no full screen window on screen {index}"))
        }

        fn window_size(output: &OutputConfig, scale: u32, size: (u16, u16)) -> (u32, u32) {
            match output.size() {
                (width, height) if !output.is_fullscreen() && width > 0 && height > 0 => (width as u32, height as u32),
                _ => ((size.0 as u32 * scale).max(1), (size.1 as u32 * scale).max(1)),
            }
        }

        /// Shows the output somewhere else (another screen, size, or full screen). On an error
        /// the old window stays.
        pub fn apply(&mut self, output: &OutputConfig) -> Result<(), String> {
            if !output.same_output(&self.output) {
                self.target = Self::target(&self.sdl, &self.video, &self.title, output, self.scale, self.size, self.render)?;
                self.output = output.clone();
                self.drag = None;
                self.moved = None;
                self.shown.stale = true;
                self.cursor_hide_at = None;
                self.quiet_until = Instant::now() + SETTLE;
            } else {
                // the same window, with what is only kept for later (size and place)
                self.output = output.clone();
            }
            Ok(())
        }

        /// The screens as "--list-screens" prints them.
        fn screen_lines(video: &VideoSubsystem) -> Vec<String> {
            let count = video.num_video_displays().unwrap_or(0);
            (0..count)
                .filter_map(|i| {
                    let b = video.display_bounds(i).ok()?;
                    Some(format!("{i}: {} {}x{} at {},{}", video.display_name(i).ok()?, b.width(), b.height(), b.x(), b.y()))
                })
                .collect()
        }

        /// A frame of the surface was rendered: counted for the frame rate of the overlay.
        pub fn count_frame(&mut self) {
            self.fps_frames += 1;
            let since = self.fps_since.elapsed();
            if since >= Duration::from_millis(500) {
                self.fps = Some(self.fps_frames as f32 / since.as_secs_f32());
                self.fps_frames = 0;
                self.fps_since = Instant::now();
            }
        }

        /// Whether the window needs drawing although the surface has not been rendered again:
        /// it was uncovered or resized, something about the output changed, or a menu is
        /// open (or has just closed) and follows the mouse.
        pub fn wants_present(&self) -> bool {
            self.shown.stale || self.menu.is_some() || self.shown.menu
        }

        /// How the client is connected to the cloud, shown next to the frame rate.
        pub fn set_online(&mut self, online: &'static str) {
            if self.online != online {
                self.online = online;
            }
        }

        /// The corner the frame rate is shown in; none: not shown.
        pub fn set_overlay(&mut self, corner: Option<Corner>) {
            self.overlay = corner;
            self.shown.stale = true;
            // measured anew
            self.fps_frames = 0;
            self.fps_since = Instant::now();
            self.fps = None;
        }

        /// What the window of the peripherals shows: a restart describes them anew.
        #[cfg(feature = "peripherals")]
        pub fn set_peripherals(&mut self, shared: Option<crate::int_periph::Shared>) {
            match (&mut self.peripherals_view, &shared) {
                (Some(view), Some(shared)) => view.set_shared(shared.clone()),
                (Some(_), None) => self.peripherals_view = None,
                _ => {}
            }
            self.peripherals = shared;
        }

        /// Opens the window of the peripherals, or brings it to the front.
        #[cfg(feature = "peripherals")]
        pub fn open_peripherals(&mut self) {
            if let Some(view) = &mut self.peripherals_view {
                view.raise();
                return;
            }
            let Some(shared) = self.peripherals.clone() else {
                log::warn!("there are no peripherals to show");
                return;
            };
            match crate::peripherals_view::PeripheralsView::open(&self.video, &format!("{} - peripherals", self.title), shared, self.peripherals_place) {
                Ok(view) => self.peripherals_view = Some(view),
                Err(e) => log::error!("peripherals window: {e}"),
            }
        }

        /// Where the window of the peripherals opens.
        #[cfg(feature = "peripherals")]
        pub fn set_peripherals_place(&mut self, place: Option<crate::config::Place>) {
            self.peripherals_place = place;
        }

        /// The place of the window of the peripherals, once it has been moved and left there.
        #[cfg(feature = "peripherals")]
        pub fn take_peripherals_moved(&mut self) -> Option<crate::config::Place> {
            let place = self.peripherals_view.as_mut()?.take_moved()?;
            self.peripherals_place = Some(place);
            Some(place)
        }

        /// Draws the window of the peripherals when something about them changed.
        #[cfg(feature = "peripherals")]
        pub fn update_peripherals(&mut self) {
            if let Some(view) = &mut self.peripherals_view {
                view.draw(&self.pump);
            }
        }

        /// Opens the window of the vm debugger, or brings it to the front.
        #[cfg(feature = "vm")]
        pub fn open_debugger(&mut self) {
            if let Some(view) = &mut self.debugger_view {
                view.raise();
                return;
            }
            match crate::debug_view::DebugView::open(&self.video, &format!("{} - debugger", self.title)) {
                Ok(view) => self.debugger_view = Some(view),
                Err(e) => log::error!("debugger window: {e}"),
            }
        }

        /// Draws the window of the debugger when it is due; `dump` is what it shows (the dashboard and the
        /// error of the vm, if it has one), asked for only then.
        #[cfg(feature = "vm")]
        pub fn update_debugger(&mut self, dump: impl FnOnce() -> (String, Option<String>)) {
            if let Some(view) = &mut self.debugger_view {
                if view.due() {
                    let (dump, error) = dump();
                    view.draw(&self.pump, &dump, error.as_deref());
                }
            }
        }

        /// The color of the window outside of what the surface is drawn on.
        pub fn set_background_color(&mut self, color: [u8; 3]) {
            if color != self.outside {
                self.outside = color;
                self.shown.stale = true;
            }
        }

        /// The colors of the background and of the dotted border.
        pub fn set_colors(&mut self, colors: Colors) {
            if colors != self.colors {
                self.colors = colors;
                self.shown.stale = true;
            }
        }

        /// Where the context menu is drawn.
        pub fn set_menu_driver(&mut self, driver: MenuDriver) {
            if driver != self.menu_driver {
                self.menu_driver = driver;
                self.menu = None;
                self.shown.stale = true;
            }
        }

        /// Whether the status line is on, for the checkbox of the context menu.
        pub fn set_status(&mut self, on: bool) {
            self.status = on;
        }

        /// What the Info item of the context menu shows.
        pub fn set_info(&mut self, info: Info) {
            self.info = info;
        }

        /// What was picked from the context menu.
        pub fn take_picked(&mut self) -> Option<Action> {
            self.picked.take()
        }

        /// The output with its new place, once a window or frame has been moved and left there.
        pub fn take_moved(&mut self) -> Option<OutputConfig> {
            let at = self.moved?;
            if at.elapsed() < SETTLE || self.drag.is_some() {
                return None;
            }
            self.moved = None;
            Some(self.output.clone())
        }

        /// Keeps the place the window is at now in the output.
        fn note_moved(&mut self) {
            let Ok(index) = self.target.window().display_index() else { return };
            let Ok(bounds) = self.video.display_bounds(index) else { return };
            let (x, y) = self.target.window().position();
            if !self.output.is_fullscreen() {
                let new = Some((x - bounds.x(), y - bounds.y()));
                // may have been moved to another screen
                let on = Screen::Index(index as u32);
                if self.output.pos() != new || *self.output.screen() != on {
                    self.output.moved_to(on, (x - bounds.x(), y - bounds.y()));
                    self.moved = Some(Instant::now());
                }
            }
        }

        /// Handles window events (and moving a frame); false once the window is to be closed.
        pub fn poll_events(&mut self) -> bool {
            let frame = self.output.is_frame();
            let mut moved = false;
            let main_id = self.target.window().id();
            for event in self.pump.poll_iter() {
                // the window of the debugger has its own events (its keys are not the peripherals' keys)
                #[cfg(feature = "vm")]
                if let Some(view) = &mut self.debugger_view {
                    if view.event(&event) {
                        if view.wants_close() {
                            self.debugger_view = None;
                        }
                        continue;
                    }
                }
                // keys that press the buttons of the peripherals, whichever window has the keyboard
                #[cfg(feature = "peripherals")]
                if let Some(shared) = &self.peripherals {
                    match &event {
                        Event::KeyDown { keycode: Some(key), repeat: false, .. } if self.menu.is_none() => {
                            crate::int_periph::lock(shared).key((*key).into(), true);
                        }
                        Event::KeyUp { keycode: Some(key), .. } => {
                            crate::int_periph::lock(shared).key((*key).into(), false);
                        }
                        Event::Window { win_event: WindowEvent::FocusLost, .. } => crate::int_periph::lock(shared).release_keys(),
                        _ => {}
                    }
                }
                // the window of the peripherals has its own events
                #[cfg(feature = "peripherals")]
                if let Some(view) = &mut self.peripherals_view {
                    if view.event(&event) {
                        if view.wants_close() {
                            self.peripherals_view = None;
                        }
                        // the cursor is hidden for the whole program in full screen: it is
                        // shown over this window too, for as long as it moves
                        if self.output.is_fullscreen() && matches!(event, Event::MouseMotion { .. }) {
                            self.sdl.mouse().show_cursor(true);
                            self.cursor_hide_at = Some(Instant::now() + CURSOR_SHOWN);
                        }
                        continue;
                    }
                }
                // the window has to be drawn again when it was uncovered, shown or resized
                if let Event::Window { win_event, window_id, .. } = &event {
                    if *window_id == main_id && matches!(win_event, WindowEvent::Exposed | WindowEvent::Shown | WindowEvent::Restored | WindowEvent::Maximized | WindowEvent::SizeChanged(..) | WindowEvent::Resized(..)) {
                        self.shown.stale = true;
                    }
                }
                // in full screen the cursor is there for a while after the mouse moved
                if self.output.is_fullscreen() && matches!(event, Event::MouseMotion { .. }) {
                    self.sdl.mouse().show_cursor(true);
                    self.cursor_hide_at = Some(Instant::now() + CURSOR_SHOWN);
                }
                if let Some(menu) = &mut self.menu {
                    // what is for the menu, and what ends it
                    let mut outcome = Outcome::Keep;
                    let for_menu = match &event {
                        Event::MouseMotion { window_id, x, y, .. } => match menu_point(menu, &self.view, main_id, *window_id, (*x, *y)) {
                            Some(p) => {
                                menu.motion(p);
                                true
                            }
                            None => false,
                        },
                        Event::MouseButtonDown { mouse_btn, window_id, x, y, .. } if *mouse_btn != MouseButton::Right || menu.owns(*window_id) => {
                            match menu_point(menu, &self.view, main_id, *window_id, (*x, *y)) {
                                Some(p) => {
                                    if *mouse_btn == MouseButton::Left {
                                        outcome = menu.press(p);
                                    } else if menu.is_popup() {
                                        // the other buttons do nothing on the menu itself
                                    } else if menu.press_outside(p) {
                                        outcome = Outcome::Close;
                                    }
                                    true
                                }
                                None => false,
                            }
                        }
                        Event::MouseButtonUp { window_id, .. } => menu.owns(*window_id),
                        Event::KeyDown { keycode: Some(key), .. } => {
                            let key = match *key {
                                Keycode::Escape => {
                                    outcome = Outcome::Close;
                                    None
                                }
                                Keycode::Up => Some(Key::Up),
                                Keycode::Down => Some(Key::Down),
                                Keycode::Left => Some(Key::Left),
                                Keycode::Right => Some(Key::Right),
                                Keycode::Return | Keycode::KpEnter => Some(Key::Enter),
                                _ => None,
                            };
                            if let Some(key) = key {
                                outcome = menu.key(key);
                            }
                            true
                        }
                        _ => false,
                    };
                    match outcome {
                        Outcome::Keep => {}
                        Outcome::Close => self.menu = None,
                        Outcome::Pick(action) => {
                            self.menu = None;
                            self.picked = Some(action);
                        }
                    }
                    if for_menu {
                        continue;
                    }
                    match &event {
                        // a click on the output itself (a right click opens it anew below)
                        Event::MouseButtonDown { mouse_btn, window_id, .. } if *window_id == main_id && *mouse_btn != MouseButton::Right => self.menu = None,
                        Event::Window { win_event: WindowEvent::Moved(..) | WindowEvent::Minimized | WindowEvent::Hidden | WindowEvent::Close, window_id, .. } if *window_id == main_id => self.menu = None,
                        Event::Window { win_event: WindowEvent::FocusLost, .. } => self.focus_lost = Some(Instant::now()),
                        _ => {}
                    }
                }
                match event {
                    Event::MouseButtonDown { mouse_btn: MouseButton::Right, window_id, x, y, .. } if window_id == main_id => {
                        // built anew: what is set now is marked in it
                        let items = crate::menu::default_items(&Self::screen_lines(&self.video), &self.output, &self.info, self.status, self.overlay);
                        let local = (x, y);
                        let opened = match self.menu_driver {
                            MenuDriver::Sdl2Popup(_) => Some((global_mouse(), (0, 0))),
                            MenuDriver::Sdl2(_) => {
                                let (w, h) = self.target.window().size();
                                Some((local, (w as i32, h as i32)))
                            }
                            // where the output shows the surface
                            MenuDriver::Surface => match self.view.as_ref().and_then(|v| v.to_surface(local).map(|at| (at, (v.fb.0 as i32, v.fb.1 as i32)))) {
                                Some(opened) => Some(opened),
                                None => {
                                    log::warn!("the menu is drawn into the surface, but the output does not show it there (no \"output\" entry in #nodem)");
                                    None
                                }
                            },
                        };
                        if let Some((at, area)) = opened {
                            match ContextMenu::open(self.menu_driver, &self.video, items, at, area) {
                                Ok(menu) => self.menu = Some(menu),
                                Err(e) => log::error!("context menu: {e}"),
                            }
                        }
                    }
                    Event::Quit { .. } | Event::KeyDown { keycode: Some(Keycode::Escape), .. } => return false,
                    Event::MouseMotion { x, y, .. } if frame => match &self.drag {
                        Some(drag) => {
                            let mouse = global_mouse();
                            let at = |axis: i32| WindowPos::Positioned(axis);
                            self.target.window_mut().set_position(at(drag.window.0 + mouse.0 - drag.mouse.0), at(drag.window.1 + mouse.1 - drag.mouse.1));
                        }
                        None => {
                            // the move cursor shows where the frame can be grabbed
                            let cursor = if x < GRIP && y < GRIP { &self.move_cursor } else { &self.arrow_cursor };
                            if let Some(cursor) = cursor {
                                cursor.set();
                            }
                        }
                    },
                    Event::MouseButtonDown { mouse_btn: MouseButton::Left, x, y, .. } if frame && x < GRIP && y < GRIP => {
                        self.drag = Some(Drag { mouse: global_mouse(), window: self.target.window().position() });
                        unsafe { sdl2::sys::SDL_CaptureMouse(sdl2::sys::SDL_bool::SDL_TRUE) };
                    }
                    Event::MouseButtonUp { mouse_btn: MouseButton::Left, .. } if self.drag.take().is_some() => {
                        unsafe { sdl2::sys::SDL_CaptureMouse(sdl2::sys::SDL_bool::SDL_FALSE) };
                        moved = true;
                    }
                    Event::Window { win_event: WindowEvent::Moved(..), .. } => moved = true,
                    _ => {}
                }
            }
            if moved && Instant::now() >= self.quiet_until {
                self.note_moved();
            }
            if let Some(at) = self.cursor_hide_at {
                if !self.output.is_fullscreen() {
                    self.cursor_hide_at = None;
                } else if self.menu.is_some() {
                    // a menu needs it: the time starts over once it is closed
                    self.cursor_hide_at = Some(Instant::now() + CURSOR_SHOWN);
                } else if Instant::now() >= at {
                    self.cursor_hide_at = None;
                    self.sdl.mouse().show_cursor(false);
                }
            }
            // focus went to another program: a context menu does not stay behind
            if self.focus_lost.is_some_and(|at| at.elapsed() >= Duration::from_millis(150)) {
                self.focus_lost = None;
                if self.menu.is_some() && unsafe { sdl2::sys::SDL_GetKeyboardFocus() }.is_null() {
                    self.menu = None;
                }
            }
            true
        }

        /// `mapping`: the "sdl2" entry of "#nodem"; `phase` animates the border.
        pub fn present(&mut self, fb: &[u8], fb_w: u16, fb_h: u16, mapping: Option<Mapping>, phase: u32) {
            let panel = panel_size(&self.output, mapping, fb_w, fb_h);
            let fps_text = self.overlay.map(|_| match self.fps {
                Some(fps) => format!("{:.0}", fps),
                None => "...".to_string(),
            });
            // what the overlay shows, to see if it changed
            let overlay_text = fps_text.as_ref().map(|fps| format!("{fps} {}", self.online));

            // a frame that looks like the one shown is not drawn again (a window costs more than
            // the nodem frame does): unless something moves, or is on top of it
            let menu_open = self.menu.is_some();
            let unchanged = !self.shown.stale
                && !menu_open
                && !self.shown.menu
                && mapping.is_some() // the border of an unmapped output runs
                && self.shown.panel == panel
                && self.shown.mapping == mapping
                && self.shown.overlay == overlay_text
                && self.shown.fb == fb;
            if unchanged {
                return;
            }
            self.shown.stale = false;
            self.shown.menu = menu_open;
            self.shown.panel = panel;
            self.shown.mapping = mapping;
            self.shown.overlay = overlay_text.clone();
            self.shown.fb.clear();
            self.shown.fb.extend_from_slice(fb);

            // a menu in the surface is part of what the output shows
            let composed = self.menu.as_mut().and_then(|menu| menu.composite(fb, fb_w, fb_h));
            render(composed.unwrap_or(fb), fb_w, fb_h, mapping, panel, phase, &self.colors, self.outside, &mut self.scratch, &mut self.image);
            let fb_size = (fb_w, fb_h);
            let (fb_w, fb_h) = panel;
            if panel != self.size {
                self.size = panel;
                // a window without a size of its own follows the image
                let (width, height) = self.output.size();
                if !self.output.is_fullscreen() && (width == 0 || height == 0) {
                    let (w, h) = Self::window_size(&self.output, self.scale, self.size);
                    let _ = self.target.window_mut().set_size(w, h);
                    self.quiet_until = Instant::now() + SETTLE;
                    // keeps it where it was, unless it has a place of its own
                    if self.output.pos().is_none() {
                        let _ = self.target.window_mut().set_position(WindowPos::Centered, WindowPos::Centered);
                    }
                }
            }

            let Ok(image) = Surface::from_data(&mut self.image, fb_w as u32, fb_h as u32, fb_w as u32 * 3, PixelFormatEnum::RGB24) else {
                return;
            };
            let overlay = match (self.overlay, fps_text) {
                (Some(corner), Some(fps)) => {
                    let online = self.online;
                    let text = self.text.get_or_insert_with(crate::overlay::TextOverlay::new);
                    let mut images = [fps.as_str(), online].into_iter().filter_map(|t| text.image(t));
                    images.next().map(|fps| (corner, fps, images.next()))
                }
                _ => None,
            };
            let view = |view: &mut Option<View>, target: Rect| {
                *view = Some(View { target: (target.x(), target.y(), target.width() as i32, target.height() as i32), panel, fb: fb_size, mapping });
            };
            match &mut self.target {
                Target::Cpu(window) => {
                    let Ok(mut window_surface) = window.surface(&self.pump) else { return };
                    let (ww, wh) = (window_surface.width(), window_surface.height());
                    let (tw, th) = fit(fb_w as u32, fb_h as u32, ww, wh);
                    let target = Rect::new((ww.saturating_sub(tw) / 2) as i32, (wh.saturating_sub(th) / 2) as i32, tw.max(1), th.max(1));
                    // the image covers the window, or the rest of it is the background
                    if tw < ww || th < wh {
                        let _ = window_surface.fill_rect(None, Color::RGB(self.outside[0], self.outside[1], self.outside[2]));
                    }
                    // blitting converts to the format of the window
                    let _ = image.blit_scaled(Rect::new(0, 0, fb_w as u32, fb_h as u32), &mut window_surface, target);
                    view(&mut self.view, target);
                    if let Some((corner, fps, status)) = &overlay {
                        let format = window_surface.pixel_format_enum();
                        let (fps, status) = (fps.convert_format(format).ok(), status.as_ref().and_then(|s| s.convert_format(format).ok()));
                        if let Some(fps) = fps {
                            let size = |i: &Surface| (i.width() as i32, i.height() as i32);
                            let (at, status_at) = overlay_places(*corner, (ww as i32, wh as i32), size(&fps), status.as_ref().map(size));
                            let _ = fps.blit_scaled(Rect::new(0, 0, fps.width(), fps.height()), &mut window_surface, at);
                            if let (Some(status), Some(at)) = (&status, status_at) {
                                let _ = status.blit_scaled(Rect::new(0, 0, status.width(), status.height()), &mut window_surface, at);
                            }
                        }
                    }
                    if let Some(menu) = &mut self.menu {
                        menu.draw_overlay(&mut window_surface);
                    }
                    let _ = window_surface.update_window();
                }
                Target::Gpu { canvas, creator } => {
                    let (ww, wh) = canvas.output_size().unwrap_or((1, 1));
                    let (tw, th) = fit(fb_w as u32, fb_h as u32, ww, wh);
                    let target = Rect::new((ww.saturating_sub(tw) / 2) as i32, (wh.saturating_sub(th) / 2) as i32, tw.max(1), th.max(1));
                    canvas.set_draw_color(Color::RGB(self.outside[0], self.outside[1], self.outside[2]));
                    canvas.clear();
                    // a texture of the frame, scaled by the renderer
                    if let Ok(texture) = creator.create_texture_from_surface(&image) {
                        let _ = canvas.copy(&texture, None, target);
                    }
                    view(&mut self.view, target);
                    if let Some((corner, fps, status)) = &overlay {
                        let size = |i: &Surface| (i.width() as i32, i.height() as i32);
                        let (at, status_at) = overlay_places(*corner, (ww as i32, wh as i32), size(fps), status.as_ref().map(|s| size(s)));
                        if let Ok(texture) = creator.create_texture_from_surface(fps.as_ref()) {
                            let _ = canvas.copy(&texture, None, at);
                        }
                        if let (Some(status), Some(at)) = (status, status_at) {
                            if let Ok(texture) = creator.create_texture_from_surface(status.as_ref()) {
                                let _ = canvas.copy(&texture, None, at);
                            }
                        }
                    }
                    if let Some(menu) = &mut self.menu {
                        menu.draw_overlay_gpu(canvas, creator);
                    }
                    canvas.present();
                }
            }
            if let Some(menu) = &mut self.menu {
                menu.redraw(&self.pump);
            }
        }
    }
}

#[cfg(not(feature = "sdl2"))]
mod window {
    use super::*;

    pub fn list_screens() -> Result<Vec<String>, String> {
        Err("built without the sdl2 feature: there are no screens".into())
    }

    pub struct Display;

    impl Display {
        pub fn new(_title: &str, _scale: u32, _output: &OutputConfig, _size: (u16, u16), _render: Render) -> Result<Self, String> {
            Ok(Self)
        }

        pub fn apply(&mut self, _output: &OutputConfig) -> Result<(), String> {
            Ok(())
        }

        pub fn take_moved(&mut self) -> Option<OutputConfig> {
            None
        }

        pub fn set_info(&mut self, _info: Info) {}

        pub fn set_status(&mut self, _on: bool) {}

        pub fn set_online(&mut self, _online: &'static str) {}

        pub fn take_picked(&mut self) -> Option<Action> {
            None
        }

        pub fn poll_events(&mut self) -> bool {
            true
        }

        pub fn set_menu_driver(&mut self, _driver: MenuDriver) {}

        pub fn set_overlay(&mut self, _corner: Option<Corner>) {}

        pub fn set_colors(&mut self, _colors: Colors) {}

        pub fn set_background_color(&mut self, _color: [u8; 3]) {}

        #[cfg(feature = "peripherals")]
        pub fn set_peripherals(&mut self, _shared: Option<crate::int_periph::Shared>) {}

        #[cfg(feature = "vm")]
        pub fn open_debugger(&mut self) {
            log::warn!("no window: the debugger cannot be shown");
        }

        #[cfg(feature = "vm")]
        pub fn update_debugger(&mut self, _dump: impl FnOnce() -> (String, Option<String>)) {}

        #[cfg(feature = "peripherals")]
        pub fn open_peripherals(&mut self) {
            log::warn!("no window: the peripherals cannot be shown");
        }

        #[cfg(feature = "peripherals")]
        pub fn update_peripherals(&mut self) {}

        #[cfg(feature = "peripherals")]
        pub fn set_peripherals_place(&mut self, _place: Option<crate::config::Place>) {}

        #[cfg(feature = "peripherals")]
        pub fn take_peripherals_moved(&mut self) -> Option<crate::config::Place> {
            None
        }

        pub fn count_frame(&mut self) {}

        pub fn wants_present(&self) -> bool {
            false
        }

        pub fn present(&mut self, _fb: &[u8], _fb_w: u16, _fb_h: u16, _mapping: Option<Mapping>, _phase: u32) {}
    }
}

#[cfg(all(feature = "sdl2", feature = "peripherals"))]
pub use window::set_icon;
pub use window::{Display, list_screens};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn axis_mapping() {
        assert_eq!(map_axis(5, 128, 128, 1, 0), 5);
        assert_eq!(map_axis(32, 128, 64, 1, 0), 0);
        assert_eq!(map_axis(31, 128, 64, 1, 0), -1);
        assert_eq!(map_axis(5, 128, 64, 2, 0), 2);
        assert_eq!(map_axis(0, 128, 128, 1, 10), 10);
    }

    #[test]
    fn unmapped_output_is_an_animated_border() {
        let (mut a, mut b) = (Vec::new(), Vec::new());
        render_frame(8, 6, 0, &Colors::default(), BACKGROUND, &mut a);
        render_frame(8, 6, 1, &Colors::default(), BACKGROUND, &mut b);
        assert_ne!(a, b, "the dots move");
        let at = |img: &[u8], x: usize, y: usize| img[(y * 8 + x) * 3..][..3].to_vec();
        assert_eq!(at(&a, 4, 3), BACKGROUND, "the inside stays empty");
        assert_eq!(at(&a, 0, 0), DOTTED);
        assert_eq!(at(&a, 2, 0), BACKGROUND);
    }

    #[test]
    fn fits_keeping_the_aspect_ratio() {
        assert_eq!(fit(128, 64, 1920, 1080), (1920, 960));
        assert_eq!(fit(64, 128, 1920, 1080), (540, 1080));
        assert_eq!(fit(128, 64, 640, 320), (640, 320));
        assert_eq!(fit(0, 64, 640, 320), (0, 0));
    }
}

#[cfg(all(test, nodem_mode = "rgb24"))]
mod render_tests {
    use super::*;
    use nodem_rs::surface::Surface;
    use nodem_rs::Point;

    #[test]
    fn drawn_pixels_reach_the_image() {
        let mut fb = vec![0u8; framebuffer_size(64, 32)];
        let surface = Surface::new(std::ptr::slice_from_raw_parts_mut(fb.as_mut_ptr(), fb.len()), 64, 32);
        surface.draw_pixel(Point { x: 3, y: 2 }, nodem_rs::Color::from_rgb(255, 128, 1));

        let i = 2 * 64 + 3;
        let stencil = Surface::pixel_buffer_size(64, 32);
        assert_eq!(pixel_rgb(&fb, stencil, i), Some([255, 128, 1]));
        assert_eq!(pixel_rgb(&fb, stencil, i + 1), None, "undrawn pixels are transparent");

        // 64x32 framebuffer at scale 2 on a 128x64 panel: pixel (3, 2) covers panel (6..8, 4..6)
        let mapping = Some(Mapping { x: 0, y: 0, scale_x: 2, scale_y: 2 });
        let output = OutputConfig::parse("window:0").unwrap();
        let panel = panel_size(&output, mapping, 64, 32);
        assert_eq!(panel, (128, 64));
        let mut out = Vec::new();
        render(&fb, 64, 32, mapping, panel, 0, &Colors::default(), BACKGROUND, &mut Scratch::default(), &mut out);
        let at = |x: usize, y: usize| out[(y * 128 + x) * 3..][..3].to_vec();
        assert_eq!(at(6, 4), [255, 128, 1]);
        assert_eq!(at(7, 5), [255, 128, 1]);
        assert_eq!(at(8, 4), BACKGROUND);
    }
}
