//! The window that shows the simulated peripherals (`int_periph`): one tile for each, sorted into
//! a grid in the order of `peripherals.json`. A led shows its level, a button is held down with the
//! mouse and a switch flips with a click. Drawn with nodem's system font like the overlay.

use std::time::{Duration, Instant};

use sdl2::EventPump;
use sdl2::VideoSubsystem;
use sdl2::event::{Event, WindowEvent};
use sdl2::keyboard::Keycode;
use sdl2::mouse::{Cursor, MouseButton, SystemCursor};
use sdl2::pixels::Color;
use sdl2::rect::Rect;
use sdl2::video::Window;

use crate::int_periph::{Kind, Shared, lock};
use crate::overlay::TextOverlay;

/// Size of a tile, the space between tiles and around them, and the height of the status bar
/// at the bottom, in window pixels.
const TILE: (i32, i32) = (44, 32);
const GAP: i32 = 6;
const MARGIN: i32 = 8;
const STATUS_HEIGHT: i32 = 18;
/// Window pixels per pixel of the system font.
const TEXT_SCALE: i32 = 2;
/// The window is not drawn more often than this when a program flips a pin all the time.
const MIN_INTERVAL: Duration = Duration::from_millis(33);

const BACKDROP: [u8; 3] = [24, 24, 27];
const TILE_BG: [u8; 3] = [38, 38, 42];
const EDGE: [u8; 3] = [92, 92, 98];
const EDGE_HOVER: [u8; 3] = [190, 190, 200];
const BAR_BG: [u8; 3] = [32, 32, 36];
const BAR_TEXT: [u8; 3] = [226, 226, 226];
const BAR_IDLE: [u8; 3] = [116, 116, 120];
const DEFAULT_LED: [u8; 3] = [255, 48, 48];

fn rgb(c: [u8; 3]) -> Color {
    Color::RGB(c[0], c[1], c[2])
}

/// The tile at `cell` (column, row).
fn tile_rect(cell: (usize, usize)) -> Rect {
    Rect::new(MARGIN + cell.0 as i32 * (TILE.0 + GAP), MARGIN + cell.1 as i32 * (TILE.1 + GAP), TILE.0 as u32, TILE.1 as u32)
}

/// The size of a window with a grid of (columns, rows), and the status bar under it.
fn window_size(grid: (usize, usize)) -> (u32, u32) {
    let (columns, rows) = (grid.0.max(1) as i32, grid.1.max(1) as i32);
    let width = 2 * MARGIN + columns * TILE.0 + (columns - 1) * GAP;
    (width as u32, (2 * MARGIN + rows * TILE.1 + (rows - 1) * GAP + STATUS_HEIGHT) as u32)
}

/// The tile a window position is in.
fn tile_at(cells: &[(usize, usize)], x: i32, y: i32) -> Option<usize> {
    cells.iter().position(|cell| tile_rect(*cell).contains_point((x, y)))
}

/// `a` toward `b` by `t` (0 is `a`, 1 is `b`).
fn mix(a: [u8; 3], b: [u8; 3], t: f32) -> [u8; 3] {
    let channel = |i: usize| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t).round().clamp(0.0, 255.0) as u8;
    [channel(0), channel(1), channel(2)]
}

/// What the status bar says about a peripheral: "Pin 5 - Boot - Key: Space".
fn status_text(pin: i32, name: &str, keys: &[&str]) -> String {
    match keys {
        [] => format!("Pin {pin} - {name}"),
        [key] => format!("Pin {pin} - {name} - Key: {key}"),
        keys => format!("Pin {pin} - {name} - Keys: {}", keys.join(", ")),
    }
}

pub struct PeripheralsView {
    window: Window,
    shared: Shared,
    text: TextOverlay,
    /// The version of the state that is drawn.
    drawn: u64,
    stale: bool,
    last_draw: Instant,
    /// The button the mouse is holding down.
    held: Option<usize>,
    /// The tile the mouse is over.
    hover: Option<usize>,
    hand: Option<Cursor>,
    arrow: Option<Cursor>,
    close: bool,
    video: VideoSubsystem,
    /// Where the window is, and since when it has been moved there (not yet kept).
    place: Option<crate::config::Place>,
    moved: Option<Instant>,
    opened: Instant,
}

/// The window is left alone this long after it was opened or moved before its place is kept.
const SETTLE: Duration = Duration::from_millis(500);

impl PeripheralsView {
    /// `place`: where it was last, if it is known and the screen is still there.
    pub fn open(video: &VideoSubsystem, title: &str, shared: Shared, place: Option<crate::config::Place>) -> Result<Self, String> {
        let grid = lock(&shared).grid;
        let (w, h) = window_size(grid);
        let mut builder = video.window(title, w, h);
        // a tool window: window managers give it a close button, but no minimize button
        let flags = builder.window_flags() | sdl2::sys::SDL_WindowFlags::SDL_WINDOW_UTILITY as u32;
        builder.set_window_flags(flags);
        let at = place.and_then(|(screen, x, y)| video.display_bounds(screen as i32).ok().map(|b| (b.x() + x, b.y() + y)));
        match at {
            Some((x, y)) => builder.position(x, y),
            None => builder.position_centered(),
        };
        let mut window = builder.build().map_err(|e| e.to_string())?;
        crate::display::set_icon(&mut window);
        Ok(Self { window, shared, text: TextOverlay::new(), drawn: 0, stale: true, last_draw: Instant::now(), held: None, hover: None, hand: Cursor::from_system(SystemCursor::Hand).ok(), arrow: Cursor::from_system(SystemCursor::Arrow).ok(), close: false, video: video.clone(), place: at.is_some().then_some(place).flatten(), moved: None, opened: Instant::now() })
    }

    pub fn id(&self) -> u32 {
        self.window.id()
    }

    pub fn raise(&mut self) {
        self.window.raise();
    }

    /// The peripherals were described anew (a restart): what is shown follows.
    pub fn set_shared(&mut self, shared: Shared) {
        self.release();
        let grid = lock(&shared).grid;
        self.shared = shared;
        let (w, h) = window_size(grid);
        let _ = self.window.set_size(w, h);
        self.stale = true;
    }

    /// Keeps the place the window is at now.
    fn note_moved(&mut self) {
        let Ok(index) = self.window.display_index() else { return };
        let Ok(bounds) = self.video.display_bounds(index) else { return };
        let (x, y) = self.window.position();
        let now = (index as u32, x - bounds.x(), y - bounds.y());
        if self.place != Some(now) {
            self.place = Some(now);
            self.moved = Some(Instant::now());
        }
    }

    /// The place of the window, once it has been moved and left there.
    pub fn take_moved(&mut self) -> Option<crate::config::Place> {
        if self.moved?.elapsed() < SETTLE {
            return None;
        }
        self.moved = None;
        self.place
    }

    pub fn wants_close(&self) -> bool {
        self.close
    }

    fn release(&mut self) {
        if let Some(index) = self.held.take() {
            lock(&self.shared).set_active(index, false);
        }
    }

    /// The mouse is over a tile (a hand shows it can be pressed), or not.
    fn set_hover(&mut self, hover: Option<usize>) {
        if hover != self.hover {
            self.hover = hover;
            self.stale = true;
            if let Some(cursor) = if hover.is_some() { &self.hand } else { &self.arrow } {
                cursor.set();
            }
        }
    }

    /// Takes an event of this window; false for one of another.
    pub fn event(&mut self, event: &Event) -> bool {
        let id = self.id();
        match event {
            Event::Window { window_id, win_event, .. } if *window_id == id => {
                match win_event {
                    WindowEvent::Close => self.close = true,
                    WindowEvent::FocusLost => self.release(),
                    WindowEvent::Leave => self.set_hover(None),
                    // not restored here: SDL waits for the window manager to do it, and when that
                    // does not answer, the whole program (the cloud included) waits with it
                    WindowEvent::Minimized => {}
                    WindowEvent::Moved(..) if self.opened.elapsed() >= SETTLE => self.note_moved(),
                    WindowEvent::Exposed | WindowEvent::Shown | WindowEvent::Restored | WindowEvent::SizeChanged(..) | WindowEvent::Resized(..) => self.stale = true,
                    _ => {}
                }
                true
            }
            Event::MouseMotion { window_id, x, y, .. } if *window_id == id => {
                let hover = tile_at(&lock(&self.shared).cells, *x, *y);
                self.set_hover(hover);
                // an adc that is dragged follows the mouse, even past the end of its tile
                if let Some(index) = self.held {
                    let mut state = lock(&self.shared);
                    if state.adc_of(index).is_some() {
                        let rect = tile_rect(state.cells[index]);
                        state.set_adc(index, adc_value(rect, *x));
                    }
                }
                true
            }
            Event::MouseButtonDown { window_id, mouse_btn: MouseButton::Left, x, y, .. } if *window_id == id => {
                let mut state = lock(&self.shared);
                if let Some(index) = tile_at(&state.cells, *x, *y) {
                    match state.peripherals[index].kind {
                        Kind::Button => {
                            state.set_active(index, true);
                            self.held = Some(index);
                        }
                        Kind::Switch => {
                            let on = state.active[index];
                            state.set_active(index, !on);
                        }
                        Kind::Adc => {
                            let rect = tile_rect(state.cells[index]);
                            state.set_adc(index, adc_value(rect, *x));
                            self.held = Some(index);
                        }
                        Kind::Led | Kind::Pwm | Kind::Uart | Kind::I2c => {}
                    }
                }
                true
            }
            Event::MouseWheel { window_id, y, .. } if *window_id == id => {
                // a notch of the wheel is 5 percent
                if let Some(index) = self.hover {
                    let mut state = lock(&self.shared);
                    if let Some(value) = state.adc_of(index) {
                        state.set_adc(index, (value * 100.0 + 5.0 * *y as f64).round() / 100.0);
                    }
                }
                true
            }
            Event::MouseButtonUp { window_id, mouse_btn: MouseButton::Left, .. } if *window_id == id => {
                self.release();
                true
            }
            Event::KeyDown { window_id, keycode: Some(Keycode::Escape), .. } if *window_id == id => {
                self.close = true;
                true
            }
            Event::MouseButtonDown { window_id, .. } | Event::MouseButtonUp { window_id, .. } | Event::KeyDown { window_id, .. } | Event::KeyUp { window_id, .. } if *window_id == id => true,
            _ => false,
        }
    }

    /// Draws the window if what it shows has changed.
    pub fn draw(&mut self, pump: &EventPump) {
        let version = lock(&self.shared).changes();
        if (!self.stale && version == self.drawn) || self.last_draw.elapsed() < MIN_INTERVAL {
            return;
        }
        let Ok(mut surface) = self.window.surface(pump) else { return };
        self.stale = false;
        self.drawn = version;
        self.last_draw = Instant::now();
        let _ = surface.fill_rect(None, rgb(BACKDROP));

        // what is drawn is copied out, the lock is not held while drawing
        let (cells, tiles, status): (Vec<(usize, usize)>, Vec<_>, Option<String>) = {
            let state = lock(&self.shared);
            let tiles: Vec<_> = (0..state.peripherals.len())
                .map(|i| {
                    let p = &state.peripherals[i];
                    let on = match p.kind {
                        Kind::Led => state.lit(i),
                        _ => state.active[i],
                    };
                    let color = p.color.as_deref().and_then(crate::config::parse_rgb).unwrap_or(DEFAULT_LED);
                    // what a pwm or adc shows: its percent, and the frequency of a pwm
                    let analog = match p.kind {
                        Kind::Pwm => state.pwm_of(i).map(|pwm| (pwm.duty, Some(pwm.frequency))),
                        Kind::Adc => state.adc_of(i).map(|value| (value, None)),
                        _ => None,
                    };
                    (p.kind, on, color, analog, state.uart_of(i), state.i2c_of(i))
                })
                .collect();
            let status = self.hover.and_then(|i| state.peripherals.get(i)).map(|p| {
                let name = p.label.clone().unwrap_or_else(|| match p.kind { Kind::Led => "LED", Kind::Button => "Button", Kind::Switch => "Switch", Kind::Pwm => "PWM", Kind::Adc => "ADC", Kind::Uart => "UART", Kind::I2c => "I2C" }.to_string());
                if p.kind == Kind::I2c {
                    let pins = [p.sda.map(|s| format!("SDA pin {s}")), p.scl.map(|s| format!("SCL pin {s}")), p.baudrate.map(|b| format!("{} kHz", b as f64 / 1000.0))].into_iter().flatten().collect::<Vec<_>>();
                    return [format!("I2C {} - {name} - 0x{:02x}", p.pin, p.address.unwrap_or(0))].into_iter().chain(pins).collect::<Vec<_>>().join(" - ");
                }
                if p.kind == Kind::Uart {
                    let pins = [p.tx.map(|t| format!("TX pin {t}")), p.rx.map(|r| format!("RX pin {r}"))].into_iter().flatten().collect::<Vec<_>>().join(", ");
                    return format!("Uart {} - {name} - {pins}", p.pin);
                }
                status_text(p.pin as i32, &name, &p.key.as_ref().map_or_else(Vec::new, |keys| keys.names()))
            });
            (state.cells.clone(), tiles, status)
        };

        for (i, (kind, on, color, analog, uart, i2c)) in tiles.iter().enumerate() {
            let rect = tile_rect(cells[i]);
            let edge = if self.hover == Some(i) { EDGE_HOVER } else { EDGE };
            let _ = surface.fill_rect(rect, rgb(edge));
            let _ = surface.fill_rect(Rect::new(rect.x() + 1, rect.y() + 1, rect.width() - 2, rect.height() - 2), rgb(TILE_BG));
            let (cx, cy) = (rect.x() + rect.width() as i32 / 2, rect.y() + rect.height() as i32 / 2);
            match kind {
                Kind::Led => draw_led(&mut surface, cx, cy, *on, *color),
                Kind::Button => draw_button(&mut surface, cx, cy, *on),
                Kind::Switch => draw_switch(&mut surface, cx, cy, *on),
                Kind::I2c => draw_i2c(&mut self.text, &mut surface, rect, *i2c),
                Kind::Uart => draw_uart(&mut self.text, &mut surface, rect, *uart),
                Kind::Pwm | Kind::Adc => {
                    let (fraction, frequency) = analog.unwrap_or((0.0, None));
                    draw_analog(&mut self.text, &mut surface, rect, fraction, *kind == Kind::Pwm, frequency, *color, self.hover == Some(i));
                }
            }
        }

        // the status bar: what the peripheral under the mouse is
        let (width, height) = (surface.width() as i32, surface.height() as i32);
        let bar = Rect::new(0, height - STATUS_HEIGHT, width as u32, STATUS_HEIGHT as u32);
        let _ = surface.fill_rect(bar, rgb(BAR_BG));
        let _ = surface.fill_rect(Rect::new(0, bar.y(), width as u32, 1), rgb(EDGE));
        let (text, color) = match &status {
            Some(text) => (text.clone(), BAR_TEXT),
            None => (format!("{} peripherals", tiles.len()), BAR_IDLE),
        };
        status_label(&mut self.text, &mut surface, &text, bar, color);
        let _ = surface.update_window();
    }
}

/// `text` at the left of the status bar, cut short where the bar ends.
fn status_label(overlay: &mut TextOverlay, surface: &mut sdl2::surface::SurfaceRef, text: &str, bar: Rect, color: [u8; 3]) {
    let room = bar.width() as i32 - 8;
    let mut text = text.to_string();
    // as large as fits; where the window is narrow, in the smaller size, and cut short at last
    let (image, scale) = loop {
        let Some(image) = overlay.image_with(&text, BAR_BG, color) else { return };
        let scale = if image.width() as i32 * TEXT_SCALE <= room { TEXT_SCALE } else { 1 };
        if image.width() as i32 * scale <= room || text.pop().is_none() {
            break (image, scale);
        }
    };
    let (w, h) = (image.width() as i32 * scale, image.height() as i32 * scale);
    if let Ok(image) = image.convert_format(surface.pixel_format_enum()) {
        let _ = image.blit_scaled(Rect::new(0, 0, image.width(), image.height()), surface, Rect::new(bar.x() + 4, bar.y() + 1 + (bar.height() as i32 - 1 - h) / 2, w as u32, h as u32));
    }
}

/// The part of the supply voltage a click at `x` is on a tile, from its left to its right edge.
fn adc_value(rect: Rect, x: i32) -> f64 {
    ((x - rect.x() - ANALOG_INSET) as f64 / (rect.width() as i32 - 2 * ANALOG_INSET) as f64).clamp(0.0, 1.0)
}

/// Space left and right of the bar of a pwm or adc, and of the percentage.
const ANALOG_INSET: i32 = 4;

/// `text` with its top in the middle of `cx`, `scale` window pixels to a pixel of the font.
fn tile_text(overlay: &mut TextOverlay, surface: &mut sdl2::surface::SurfaceRef, text: &str, color: [u8; 3], scale: i32, cx: i32, top: i32) {
    let Some(image) = overlay.image_with(text, TILE_BG, color) else { return };
    let (w, h) = (image.width() as i32 * scale, image.height() as i32 * scale);
    let _ = image.blit_scaled(Rect::new(0, 0, image.width(), image.height()), surface, Rect::new(cx - w / 2, top, w as u32, h as u32));
}

/// Bytes as a short count: 999, 1.2k, 34k, 5M.
fn count_text(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=9_999 => format!("{}.{}k", n / 1000, n % 1000 / 100),
        10_000..=999_999 => format!("{}k", n / 1000),
        _ => format!("{}M", n / 1_000_000),
    }
}

/// An i2c device: its address, and under it the number of register changes (`CHG`).
fn draw_i2c(overlay: &mut TextOverlay, surface: &mut sdl2::surface::SurfaceRef, rect: Rect, i2c: Option<(u8, u64)>) {
    let cx = rect.x() + rect.width() as i32 / 2;
    let (address, changes) = i2c.unwrap_or((0, 0));
    tile_text(overlay, surface, &format!("0x{address:02X}"), BAR_TEXT, TEXT_SCALE, cx, rect.y() + 5);
    tile_text(overlay, surface, &format!("CHG {}", count_text(changes)), BAR_IDLE, 1, cx, rect.y() + 20);
}

/// A uart: `<port>:<baud rate>` (`--` until a program sets it up), and under it, each on a line,
/// the bytes sent (`TX`) and received (`RX`) of the ones it has.
fn draw_uart(overlay: &mut TextOverlay, surface: &mut sdl2::surface::SurfaceRef, rect: Rect, uart: Option<(i16, u32, Option<u64>, Option<u64>)>) {
    let cx = rect.x() + rect.width() as i32 / 2;
    let (port, baud, sent, received) = uart.unwrap_or((0, 0, None, None));
    let baud = if baud == 0 { "--".to_string() } else { baud.to_string() };
    let mut lines = vec![(format!("{port}:{baud}"), BAR_TEXT)];
    lines.extend(sent.map(|n| (format!("TX {}", count_text(n)), BAR_IDLE)));
    lines.extend(received.map(|n| (format!("RX {}", count_text(n)), BAR_IDLE)));
    // a line of the font with its padding is 6 pixels high, two apart, together in the middle
    const LINE: i32 = 6;
    const SPACE: i32 = 2;
    let total = lines.len() as i32 * LINE + (lines.len() as i32 - 1) * SPACE;
    let top = rect.y() + (rect.height() as i32 - total) / 2;
    for (i, (text, color)) in lines.iter().enumerate() {
        tile_text(overlay, surface, text, *color, 1, cx, top + i as i32 * (LINE + SPACE));
    }
}

/// A pwm or an adc: the percentage, for a pwm the frequency in Hz smaller below it, and a bar
/// along the lower edge that is filled that far. A pwm that is not running shows `off`.
#[allow(clippy::too_many_arguments)]
fn draw_analog(overlay: &mut TextOverlay, surface: &mut sdl2::surface::SurfaceRef, rect: Rect, fraction: f64, pwm: bool, frequency: Option<u32>, color: [u8; 3], hover: bool) {
    let cx = rect.x() + rect.width() as i32 / 2;
    let percent = format!("{}%", (fraction * 100.0).round() as i32);
    let accent = if pwm { [96, 176, 255] } else { [255, 190, 64] };
    let accent = if color == DEFAULT_LED { accent } else { color };
    // a pwm has two lines; an adc is in the middle of what is above the bar
    let top = if pwm { rect.y() + 3 } else { rect.y() + 7 };
    tile_text(overlay, surface, &percent, BAR_TEXT, TEXT_SCALE, cx, top);
    if pwm {
        let hz = match frequency {
            Some(0) | None => "off".to_string(),
            Some(f) => format!("{f}Hz"),
        };
        tile_text(overlay, surface, &hz, BAR_IDLE, 1, cx, top + 14);
    }
    let (x, y, w) = (rect.x() + ANALOG_INSET, rect.bottom() - 7, rect.width() as i32 - 2 * ANALOG_INSET);
    let _ = surface.fill_rect(Rect::new(x, y, w as u32, 3), rgb(if hover { EDGE } else { mix(TILE_BG, EDGE, 0.5) }));
    let filled = (fraction.clamp(0.0, 1.0) * w as f64).round() as i32;
    if filled > 0 {
        let _ = surface.fill_rect(Rect::new(x, y, filled as u32, 3), rgb(accent));
    }
}

/// A small push button seen from the side, raised or pressed: a cap with a lit top and left edge
/// and a dark lip under it; pressed, the cap sits lower, the lip is gone and the light is on the
/// other side.
fn draw_button(surface: &mut sdl2::surface::SurfaceRef, cx: i32, cy: i32, pressed: bool) {
    let rect = |surface: &mut sdl2::surface::SurfaceRef, x: i32, y: i32, w: u32, h: u32, c: [u8; 3]| {
        let _ = surface.fill_rect(Rect::new(x, y, w, h), rgb(c));
    };
    let (x, y) = (cx - 13, cy - 9);
    // the housing the cap sits in
    rect(surface, x, y, 26, 18, [18, 18, 22]);
    if pressed {
        rect(surface, x + 1, y + 3, 24, 14, [78, 104, 166]);
        rect(surface, x + 1, y + 3, 24, 1, [38, 50, 88]);
        rect(surface, x + 1, y + 3, 1, 14, [38, 50, 88]);
        rect(surface, x + 24, y + 4, 1, 13, [118, 148, 210]);
        rect(surface, x + 2, y + 16, 23, 1, [118, 148, 210]);
    } else {
        rect(surface, x + 1, y + 14, 24, 3, [66, 68, 80]);
        rect(surface, x + 1, y + 1, 24, 13, [124, 126, 138]);
        rect(surface, x + 1, y + 1, 24, 1, [180, 182, 194]);
        rect(surface, x + 1, y + 1, 1, 13, [180, 182, 194]);
        rect(surface, x + 24, y + 2, 1, 12, [84, 86, 98]);
        rect(surface, x + 2, y + 13, 23, 1, [84, 86, 98]);
    }
}

/// A toggle switch in the design of the button: a raised cap in a housing, at the left for off and
/// at the right for on, where the housing turns blue.
fn draw_switch(surface: &mut sdl2::surface::SurfaceRef, cx: i32, cy: i32, on: bool) {
    let rect = |surface: &mut sdl2::surface::SurfaceRef, x: i32, y: i32, w: u32, h: u32, c: [u8; 3]| {
        let _ = surface.fill_rect(Rect::new(x, y, w, h), rgb(c));
    };
    let (x, y) = (cx - 15, cy - 9);
    rect(surface, x, y, 30, 18, [18, 18, 22]);
    rect(surface, x + 1, y + 1, 28, 16, if on { [50, 78, 140] } else { [40, 40, 46] });
    let cap = if on { x + 15 } else { x + 2 };
    rect(surface, cap, y + 13, 13, 3, [66, 68, 80]);
    rect(surface, cap, y + 2, 13, 11, [124, 126, 138]);
    rect(surface, cap, y + 2, 13, 1, [180, 182, 194]);
    rect(surface, cap, y + 2, 1, 11, [180, 182, 194]);
    rect(surface, cap + 12, y + 3, 1, 10, [84, 86, 98]);
    rect(surface, cap + 1, y + 12, 12, 1, [84, 86, 98]);
}

/// A led: a round dome, lit from the upper left like the buttons, with its drop shadow on the tile
/// below and to the right of it. Off it is dark, a hint of its color; on it glows in its color,
/// and the light spreads around it.
fn draw_led(surface: &mut sdl2::surface::SurfaceRef, cx: i32, cy: i32, on: bool, color: [u8; 3]) {
    let rect = |surface: &mut sdl2::surface::SurfaceRef, x: i32, y: i32, w: u32, h: u32, c: [u8; 3]| {
        let _ = surface.fill_rect(Rect::new(x, y, w, h), rgb(c));
    };
    if on {
        // the light on the tile, kept inside its border, fainter the farther from the dome
        for (r, t) in [(14, 0.1), (13, 0.17), (12, 0.26), (11, 0.4)] {
            fill_circle(surface, cx, cy - 1, r, mix(TILE_BG, color, t));
        }
    }
    // the drop shadow: the footprint of the dome, lower and to the right, darker than the tile
    fill_circle(surface, cx + 1, cy + 3, 9, mix(TILE_BG, [0, 0, 0], 0.6));
    let (edge, shade, body, light, shine) = if on {
        (mix(color, [0, 0, 0], 0.5), mix(color, [0, 0, 0], 0.28), color, mix(color, [255, 255, 255], 0.4), mix(color, [255, 255, 255], 0.85))
    } else {
        let body = mix([24, 24, 28], color, 0.22);
        (mix([16, 16, 20], color, 0.12), mix(body, [0, 0, 0], 0.35), body, mix(body, [255, 255, 255], 0.2), mix(body, [255, 255, 255], 0.5))
    };
    // from the dark side in: the rim and the shaded lower right, the body, the lit side, the shine
    fill_circle(surface, cx, cy - 1, 9, edge);
    fill_circle(surface, cx, cy - 1, 8, shade);
    fill_circle(surface, cx - 1, cy - 2, 7, body);
    fill_circle(surface, cx - 2, cy - 3, 5, light);
    rect(surface, cx - 5, cy - 7, 3, 2, shine);
    rect(surface, cx - 6, cy - 5, 2, 2, shine);
}

/// A disc, drawn as one row of pixels at a time.
fn fill_circle(surface: &mut sdl2::surface::SurfaceRef, cx: i32, cy: i32, r: i32, color: [u8; 3]) {
    for dy in -r..=r {
        // measured to the middle of the edge pixels: no one-pixel spikes at the poles
        let dx = (((r as f64 + 0.5).powi(2) - (dy * dy) as f64).sqrt()) as i32;
        let _ = surface.fill_rect(Rect::new(cx - dx, cy + dy, (2 * dx + 1) as u32, 1), rgb(color));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_stand_where_their_cell_is() {
        let (a, b, d) = (tile_rect((0, 0)), tile_rect((1, 0)), tile_rect((0, 1)));
        assert_eq!((a.x(), a.y()), (MARGIN, MARGIN));
        assert_eq!((b.x(), b.y()), (MARGIN + TILE.0 + GAP, MARGIN));
        assert_eq!((d.x(), d.y()), (MARGIN, MARGIN + TILE.1 + GAP));
        assert!(a.width() > a.height(), "still a rectangle");
        // the window holds the grid and the status bar under it, and is wide enough for the text
        let (w, h) = window_size((8, 2));
        assert_eq!((w as i32, h as i32), (2 * MARGIN + 8 * TILE.0 + 7 * GAP, 2 * MARGIN + 2 * TILE.1 + GAP + STATUS_HEIGHT));
        assert_eq!(window_size((1, 1)).0 as i32, 2 * MARGIN + TILE.0, "as wide as the grid, no wider");
        assert_eq!(window_size((0, 0)), window_size((1, 1)));
        // the tiles are well inside it
        assert!(tile_rect((7, 1)).right() < w as i32 && tile_rect((7, 1)).bottom() < h as i32 - STATUS_HEIGHT);
    }

    #[test]
    fn a_click_finds_its_tile() {
        let cells = [(0, 0), (1, 0), (4, 2)];
        let b = tile_rect((1, 0));
        assert_eq!(tile_at(&cells, b.x() + 5, b.y() + 5), Some(1));
        assert_eq!(tile_at(&cells, b.x() - 1, b.y() + 5), None, "the gap between tiles");
        assert_eq!(tile_at(&cells, 1, 1), None, "the margin");
        let far = tile_rect((4, 2));
        assert_eq!(tile_at(&cells, far.x() + 1, far.y() + 1), Some(2));
        assert_eq!(tile_at(&cells, tile_rect((2, 0)).x() + 1, MARGIN + 1), None, "an empty cell");
    }

    #[test]
    fn the_status_bar_names_pin_name_and_key() {
        assert_eq!(status_text(5, "Boot", &["Space"]), "Pin 5 - Boot - Key: Space");
        assert_eq!(status_text(5, "Boot", &["Space", "Return"]), "Pin 5 - Boot - Keys: Space, Return");
        assert_eq!(status_text(4, "LED", &[]), "Pin 4 - LED");
    }
}
