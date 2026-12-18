//! The window of the vm debugger. Like the context menu it draws with nodem's own renderer: the
//! text of the dashboard (`debug::dump`) and the buttons are drawn into a buffer of a surface of
//! their own, and that image is what the window shows.
//!
//! Buttons (or keys): run / pause (Space), step one instruction (S), run to the next halt (H) and
//! start the program again (R). Escape or the close button of the window ends the debugger, and
//! the program runs on.

use std::time::{Duration, Instant};

use nodem_rs::media::font::Alignment;
use nodem_rs::Point;
use sdl2::EventPump;
use sdl2::event::{Event, WindowEvent};
use sdl2::keyboard::Keycode;
use sdl2::mouse::MouseButton;
use sdl2::rect::Rect;
use sdl2::video::Window;
use sdl2::VideoSubsystem;

use crate::debug::{self, Action};
use crate::menu::{BACKGROUND, DISABLED, EDGE, FONT, HIGHLIGHT, HIGHLIGHT_TEXT, Renderer, TEXT, color, fill};

/// Window pixels per pixel of the image.
const SCALE: i32 = 3;
/// Space around the text and between the buttons, in image pixels.
const PAD: i32 = 3;
const GAP: i32 = 2;
/// Height of a button: the 4 pixel font and the space above and below it.
const BUTTON_HEIGHT: i32 = 10;
const BUTTONS: usize = 4;
/// The window is not drawn more often than this.
const MIN_INTERVAL: Duration = Duration::from_millis(33);

/// The color of the error message.
const ERROR: [u8; 3] = [255, 72, 72];

/// `text` in lines that `width` (of a text, in image pixels) holds, cut where the next character
/// would not fit.
fn wrap(text: &str, width: i32, measure: impl Fn(&str) -> i32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for c in text.chars().filter(|c| !c.is_control()) {
        line.push(c);
        if measure(&line) > width && line.chars().count() > 1 {
            line.pop();
            lines.push(std::mem::take(&mut line));
            if c != ' ' {
                line.push(c);
            }
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

/// The size of the image and where its buttons are (x, y, width, height), for a text of `text`
/// and an error message of `error` pixels in height (0 for none) under the buttons.
fn layout(text: (i32, i32), error: i32) -> ((i32, i32), [(i32, i32, i32, i32); BUTTONS]) {
    let width = (text.0 + 2 * PAD).max(BUTTONS as i32 * 20);
    let inner = width - 2 * PAD;
    let button_w = (inner - (BUTTONS as i32 - 1) * GAP) / BUTTONS as i32;
    let y = PAD + text.1 + PAD;
    let mut cells = [(0, 0, 0, 0); BUTTONS];
    for (i, cell) in cells.iter_mut().enumerate() {
        *cell = (PAD + i as i32 * (button_w + GAP), y, button_w, BUTTON_HEIGHT);
    }
    let below = if error > 0 { PAD + error } else { 0 };
    ((width, y + BUTTON_HEIGHT + below + PAD), cells)
}

/// What a key asks for.
fn key_action(key: Keycode) -> Option<Action> {
    match key {
        Keycode::Space => Some(Action::Toggle),
        Keycode::S => Some(Action::Step),
        Keycode::H => Some(Action::ToHalt),
        Keycode::R => Some(Action::Reset),
        _ => None,
    }
}

/// The action of each button, in the order they are drawn.
const ACTIONS: [Action; BUTTONS] = [Action::Toggle, Action::Step, Action::ToHalt, Action::Reset];

fn label(action: Action, paused: bool) -> &'static str {
    match action {
        Action::Toggle if paused => "RUN",
        Action::Toggle => "PAUSE",
        Action::Step => "STEP",
        Action::ToHalt => "HALT",
        Action::Reset => "RESET",
    }
}

pub struct DebugView {
    window: Window,
    renderer: Renderer,
    /// Size of the image drawn last and where its buttons are, in image pixels.
    size: (i32, i32),
    cells: [(i32, i32, i32, i32); BUTTONS],
    hover: Option<usize>,
    stale: bool,
    last_draw: Instant,
    close: bool,
}

impl DebugView {
    /// Opens the window and starts the debugger: from now on the vm can be held and stepped.
    pub fn open(video: &VideoSubsystem, title: &str) -> Result<Self, String> {
        let mut builder = video.window(title, (120 * SCALE) as u32, (100 * SCALE) as u32);
        // a tool window: window managers give it a close button, but no minimize button
        let flags = builder.window_flags() | sdl2::sys::SDL_WindowFlags::SDL_WINDOW_UTILITY as u32;
        builder.set_window_flags(flags).position_centered();
        let mut window = builder.build().map_err(|e| e.to_string())?;
        crate::display::set_icon(&mut window);
        debug::set_active(true);
        Ok(Self { window, renderer: Renderer::new(), size: (0, 0), cells: [(0, 0, 0, 0); BUTTONS], hover: None, stale: true, last_draw: Instant::now(), close: false })
    }

    pub fn id(&self) -> u32 {
        self.window.id()
    }

    pub fn raise(&mut self) {
        self.window.raise();
    }

    pub fn wants_close(&self) -> bool {
        self.close
    }

    /// The window shows something older than it could.
    pub fn due(&self) -> bool {
        self.stale || self.last_draw.elapsed() >= MIN_INTERVAL
    }

    fn button_at(&self, x: i32, y: i32) -> Option<usize> {
        let (x, y) = (x / SCALE, y / SCALE);
        self.cells.iter().position(|&(cx, cy, w, h)| x >= cx && y >= cy && x < cx + w && y < cy + h)
    }

    /// Handles the events of the window; whether it was one of its.
    pub fn event(&mut self, event: &Event) -> bool {
        let own = self.id();
        match event {
            Event::Window { window_id, win_event, .. } if *window_id == own => {
                match win_event {
                    WindowEvent::Close => self.close = true,
                    WindowEvent::Exposed | WindowEvent::Shown | WindowEvent::Restored | WindowEvent::SizeChanged(..) => self.stale = true,
                    WindowEvent::Leave => {
                        self.hover = None;
                        self.stale = true;
                    }
                    _ => {}
                }
                true
            }
            Event::MouseMotion { window_id, x, y, .. } if *window_id == own => {
                let hover = self.button_at(*x, *y);
                if hover != self.hover {
                    self.hover = hover;
                    self.stale = true;
                }
                true
            }
            Event::MouseButtonDown { window_id, mouse_btn: MouseButton::Left, x, y, .. } if *window_id == own => {
                if let Some(i) = self.button_at(*x, *y) {
                    debug::request(ACTIONS[i]);
                    self.stale = true;
                }
                true
            }
            Event::MouseButtonDown { window_id, .. } | Event::MouseButtonUp { window_id, .. } | Event::MouseWheel { window_id, .. } if *window_id == own => true,
            Event::KeyDown { window_id, keycode: Some(key), repeat: false, .. } if *window_id == own => {
                if *key == Keycode::Escape {
                    self.close = true;
                } else if let Some(action) = key_action(*key) {
                    debug::request(action);
                    self.stale = true;
                }
                true
            }
            Event::KeyDown { window_id, .. } | Event::KeyUp { window_id, .. } if *window_id == own => true,
            _ => false,
        }
    }

    /// Draws `dump` and the buttons.
    pub fn draw(&mut self, pump: &EventPump, dump: &str, error: Option<&str>) {
        let paused = debug::paused();
        // the dump is monospaced, the labels are not
        let surface = &mut self.renderer.surface;
        surface.media.typesetting.mono_spaced = Alignment::Center;
        let text = surface.get_text_size(FONT, dump);
        surface.media.typesetting.mono_spaced = Alignment::Proportional;
        let width = (text.width as i32).max(BUTTONS as i32 * 20 - 2 * PAD);
        let lines = error.map(|e| wrap(e, width, |s| surface.get_text_size(FONT, s).width as i32)).unwrap_or_default();
        let line_h = surface.get_text_size(FONT, "A").height as i32 + 1;
        let (size, cells) = layout((text.width as i32, text.height as i32), lines.len() as i32 * line_h);
        let hover = self.hover;
        let image = self.renderer.image_with(size.0, size.1, |surface| {
            surface.clip.reset(surface.width, surface.height);
            fill(surface, 0, 0, size.0, size.1, BACKGROUND);
            surface.palette = [color(BACKGROUND), color(TEXT)];
            surface.media.typesetting.mono_spaced = Alignment::Center;
            surface.draw_text(FONT, dump, Point { x: PAD as _, y: PAD as _ });
            surface.media.typesetting.mono_spaced = Alignment::Proportional;
            for (i, &(x, y, w, h)) in cells.iter().enumerate() {
                let on = hover == Some(i);
                let (bg, fg) = if on { (HIGHLIGHT, HIGHLIGHT_TEXT) } else { (EDGE, TEXT) };
                // a step while the program runs is not a step: the button is dimmed
                let fg = if ACTIONS[i] == Action::Step && !paused { DISABLED } else { fg };
                fill(surface, x, y, w, h, bg);
                surface.palette = [color(bg), color(fg)];
                let name = label(ACTIONS[i], paused);
                let tw = surface.get_text_size(FONT, name);
                surface.draw_text(FONT, name, Point { x: (x + (w - tw.width as i32) / 2) as _, y: (y + (h - tw.height as i32) / 2) as _ });
            }
            // what went wrong, in red under the buttons
            surface.palette = [color(BACKGROUND), color(ERROR)];
            let top = cells[0].1 + BUTTON_HEIGHT + PAD;
            for (i, line) in lines.iter().enumerate() {
                surface.draw_text(FONT, line, Point { x: PAD as _, y: (top + i as i32 * line_h) as _ });
            }
        });
        self.size = size;
        self.cells = cells;
        self.stale = false;
        self.last_draw = Instant::now();
        let target = ((size.0 * SCALE) as u32, (size.1 * SCALE) as u32);
        if self.window.size() != target {
            let _ = self.window.set_size(target.0, target.1);
        }
        let Some(image) = image else { return };
        let Ok(mut surface) = self.window.surface(pump) else { return };
        if let Ok(image) = image.convert_format(surface.pixel_format_enum()) {
            let _ = image.blit_scaled(Rect::new(0, 0, size.0 as u32, size.1 as u32), &mut surface, Rect::new(0, 0, target.0, target.1));
        }
        let _ = surface.update_window();
    }
}

impl Drop for DebugView {
    /// Without the window nothing holds the program.
    fn drop(&mut self) {
        debug::set_active(false);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_buttons_are_in_a_row_under_the_text() {
        let ((w, h), cells) = layout((100, 40), 0);
        assert_eq!(w, 100 + 2 * PAD);
        assert_eq!(h, PAD + 40 + PAD + BUTTON_HEIGHT + PAD);
        for pair in cells.windows(2) {
            assert_eq!(pair[0].1, pair[1].1, "one row");
            assert!(pair[0].0 + pair[0].2 + GAP <= pair[1].0, "no overlap");
        }
        let last = cells[BUTTONS - 1];
        assert!(last.0 + last.2 <= w - PAD, "inside the image");
        assert_eq!(cells[0].1, PAD + 40 + PAD);
    }

    #[test]
    fn an_error_makes_room_under_the_buttons() {
        let ((_, plain), _) = layout((100, 40), 0);
        let ((_, with), cells) = layout((100, 40), 10);
        assert_eq!(with, plain + PAD + 10);
        assert_eq!(cells, layout((100, 40), 0).1, "the buttons stay where they are");
    }

    #[test]
    fn an_error_is_cut_into_lines_that_fit() {
        let lines = wrap("ABCDEFGHIJ", 4, |s| s.chars().count() as i32);
        assert_eq!(lines, ["ABCD", "EFGH", "IJ"]);
        assert_eq!(wrap("AB CD", 2, |s| s.chars().count() as i32), ["AB", "CD"], "a space at a cut is dropped");
        assert!(wrap("", 4, |s| s.len() as i32).is_empty());
    }

    #[test]
    fn a_narrow_text_still_has_room_for_the_buttons() {
        let ((w, _), cells) = layout((10, 5), 0);
        assert!(w >= BUTTONS as i32 * 20);
        assert!(cells.iter().all(|c| c.2 >= 10));
    }

    #[test]
    fn keys_ask_for_what_the_buttons_do() {
        assert_eq!(key_action(Keycode::Space), Some(Action::Toggle));
        assert_eq!(key_action(Keycode::S), Some(Action::Step));
        assert_eq!(key_action(Keycode::H), Some(Action::ToHalt));
        assert_eq!(key_action(Keycode::R), Some(Action::Reset));
        assert_eq!(key_action(Keycode::A), None);
    }

    #[cfg(nodem_mode = "rgb24")]
    #[test]
    fn the_dump_and_the_buttons_are_drawn_with_the_renderer_of_the_menu() {
        let mut renderer = Renderer::new();
        let dump = debug::dump(&nodem_rs::virtmach::VirtMach::new());
        assert!(dump.contains("STA"), "the dashboard has a status row: {dump}");
        renderer.surface.media.typesetting.mono_spaced = Alignment::Center;
        let text = renderer.surface.get_text_size(FONT, &dump);
        assert!(text.width > 0 && text.height > 0);
        let ((w, h), cells) = layout((text.width as i32, text.height as i32), 0);
        let rgb = renderer
            .draw_with(w, h, |surface| {
                fill(surface, 0, 0, w, h, BACKGROUND);
                surface.palette = [color(BACKGROUND), color(TEXT)];
                surface.draw_text(FONT, &dump, Point { x: PAD as _, y: PAD as _ });
                let (x, y, bw, bh) = cells[0];
                fill(surface, x, y, bw, bh, EDGE);
            })
            .to_vec();
        assert_eq!(rgb.len(), (w * h * 3) as usize);
        let at = |x: i32, y: i32| rgb[((y * w + x) * 3) as usize..][..3].to_vec();
        assert!((0..h).any(|y| (0..w).any(|x| at(x, y) == TEXT.to_vec())), "text pixels");
        let (x, y, ..) = cells[0];
        assert_eq!(at(x, y), EDGE.to_vec(), "the first button");
    }

    #[test]
    fn the_toggle_says_what_it_does_next() {
        assert_eq!(label(Action::Toggle, true), "RUN");
        assert_eq!(label(Action::Toggle, false), "PAUSE");
    }
}
