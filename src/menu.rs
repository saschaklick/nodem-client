//! The context menu of the output: opened by a right click on it, drawn with nodem's own renderer
//! (its font and drawing primitives). Where it is drawn is the "menu" driver:
//! - `sdl2popup[:<scale>]`: one small borderless SDL window per menu level, a main menu and a window for
//!   every submenu that is open (the default),
//! - `sdl2:<scale>`: an overlay on the SDL window of the output, `<scale>` window pixels per menu
//!   pixel,
//! - `surface`: into the nodem surface itself, so it is shown the way the output shows the
//!   surface (the menu pixel is a surface pixel).
//!
//! Same look on every platform, and nothing to install.
//!
//! Closes like a context menu does: when an item is picked, on Escape, on a click anywhere else
//! in the output, when the output moves, is hidden or loses the focus, and when it is opened
//! again by another right click.
//!
//! Mouse: hovering highlights, hovering a submenu item opens its window, a left click picks.
//! Keyboard: Up / Down, Right opens a submenu, Left closes it, Enter picks, Escape closes.
//!
//! The model (`Item`, `Action`), the layout and the handling of the pointer and keys (`Core`) are
//! plain code; the drivers need the "sdl2" feature.

#![cfg_attr(not(feature = "sdl2"), allow(dead_code))]

use crate::config::{Corner, OutputConfig, Screen};

/// What picking an item does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    /// A command line as the control interface takes it: "#reset", "page=1", ...
    Command(String),
    /// Closes the client.
    Quit,
}

#[derive(Clone, Debug)]
pub enum Kind {
    Action(Action),
    Submenu(Vec<Item>),
    Separator,
    /// A line of information: not something to pick.
    Text,
}

#[derive(Clone, Debug)]
pub struct Item {
    pub label: String,
    pub kind: Kind,
    pub enabled: bool,
    /// A check box before the label (empty, or filled while `checked`) instead of a mark that is
    /// only there while `checked`.
    pub boxed: bool,
    /// Set now: the option of a list that is selected, or what the check box says.
    pub checked: bool,
}

impl Item {
    pub fn command(label: impl Into<String>, command: impl Into<String>) -> Self {
        Self { label: label.into(), kind: Kind::Action(Action::Command(command.into())), enabled: true, checked: false, boxed: false }
    }

    pub fn quit(label: impl Into<String>) -> Self {
        Self { label: label.into(), kind: Kind::Action(Action::Quit), enabled: true, checked: false, boxed: false }
    }

    pub fn submenu(label: impl Into<String>, items: Vec<Item>) -> Self {
        Self { label: label.into(), kind: Kind::Submenu(items), enabled: true, checked: false, boxed: false }
    }

    pub fn text(label: impl Into<String>) -> Self {
        Self { label: label.into(), kind: Kind::Text, enabled: true, checked: false, boxed: false }
    }

    pub fn separator() -> Self {
        Self { label: String::new(), kind: Kind::Separator, enabled: false, checked: false, boxed: false }
    }

    /// An option of a list: marked with a small 2 x 2 box while it is the selected one.
    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    /// A setting that is on or off: a 4 x 4 check box, empty or filled.
    pub fn checkbox(mut self, on: bool) -> Self {
        self.boxed = true;
        self.checked = on;
        self
    }

    /// Whether the item can be hovered and clicked.
    fn selectable(&self) -> bool {
        self.enabled && !matches!(self.kind, Kind::Separator | Kind::Text)
    }
}

/// A package that is loaded.
#[derive(Clone, Debug, Default)]
pub struct Package {
    /// The library slot it was loaded as: 0 is the one built into nodem.
    pub source: u8,
    pub size: usize,
    pub meta: Option<String>,
}

/// What the "Info" item of the menu shows.
#[derive(Clone, Debug, Default)]
pub struct Info {
    /// The name of the directory of the instance that runs, and the process id of it.
    pub instance: String,
    pub pid: u32,
    /// "<name> <version> <architecture>/<color mode>" of nodem.
    pub version: String,
    pub packages: Vec<Package>,
    /// The pages and programs there are, by id and name.
    pub pages: Vec<(u8, String)>,
    pub programs: Vec<(u8, String)>,
    /// There are simulated peripherals to show (the menu has an entry for them).
    pub peripherals: bool,
    /// There is a vm to debug and a window to do it in (the menu has an entry for the debugger).
    pub debugger: bool,
    /// The control interfaces: the TCP port (with "<bind>:<port>") and the local socket.
    pub tcp_on: bool,
    pub tcp_addr: String,
    pub socket_on: bool,
}

/// A line is a menu row: one line, not wider than this.
fn row_text(text: &str) -> String {
    const MAX: usize = 56;
    let one_line: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
    // an indent is kept
    let one_line = one_line.trim_end();
    if one_line.chars().count() > MAX {
        format!("{}...", one_line.chars().take(MAX - 3).collect::<String>())
    } else {
        one_line.to_string()
    }
}

/// What a package is called: SYS is the one built into nodem, INT the one in the instance (or the
/// conf dir), EXT one from elsewhere.
fn package_name(source: u8) -> String {
    match source {
        0 => "SYS".into(),
        1 => "INT".into(),
        3 => "EXT".into(),
        other => other.to_string(),
    }
}

/// The rows of the Info submenu: nodem's version, then the packages, a line between all of them.
fn info_items(info: &Info) -> Vec<Item> {
    let mut items = vec![Item::text(row_text(&info.version))];
    for package in &info.packages {
        items.push(Item::separator());
        items.push(Item::text(row_text(&format!("{}: {} bytes", package_name(package.source), package.size))));
        if let Some(meta) = &package.meta {
            items.push(Item::text(row_text(&format!("    {meta}"))));
        }
    }
    items
}

/// "<id>: <name>" of a page or program.
fn entry_label(id: u8, name: &str) -> String {
    if name.trim().is_empty() { id.to_string() } else { row_text(&format!("{id}: {name}")) }
}

/// A submenu of `entries`; picking one runs the command that `command` makes of its id.
fn entries_submenu(label: &str, entries: &[(u8, String)], command: impl Fn(u8) -> String) -> Item {
    let items = if entries.is_empty() { vec![Item::text("none")] } else { entries.iter().map(|(id, name)| Item::command(entry_label(*id, name), command(*id))).collect() };
    Item::submenu(label, items)
}

/// Whether the line of `--list-screens` ("<n>: <name> <w>x<h> at <x>,<y>") is `screen`.
fn is_screen(line: &str, screen: &Screen) -> bool {
    let Some((n, rest)) = line.split_once(": ") else { return false };
    match screen {
        Screen::Index(i) => n.parse() == Ok(*i),
        Screen::Id(id) => rest.get(..id.len()).is_some_and(|name| name.eq_ignore_ascii_case(id)) && rest[id.len()..].starts_with(' '),
    }
}

/// The menu of the client. `screens` are the lines of `--list-screens`; `output` is what is set
/// now, which the Type and Screen submenus show.
pub fn default_items(screens: &[String], output: &OutputConfig, info: &Info, status: bool, overlay: Option<Corner>) -> Vec<Item> {
    let kind = match output {
        OutputConfig::Window { frame: true, .. } => "frame",
        OutputConfig::Window { .. } => "window",
        OutputConfig::Screen { .. } => "screen",
        OutputConfig::Off => "off",
    };
    // without a window the kinds start at the first screen
    let current_screen = output.screen().to_string();
    // the kind and the screen are changed one at a time, the other stays as it is
    let mut types: Vec<Item> = ["window", "frame", "screen"]
        .into_iter()
        .zip(["Window", "Frame", "Fullscreen"])
        .map(|(value, label)| Item::command(label, format!("#sdl2,{value}:{current_screen}")).checked(kind == value))
        .collect();
    // no window: a framebuffer (the "fb" entry) can be what shows the output
    types.push(Item::command("Off", "#sdl2,off").checked(kind == "off"));
    let on_screens = screens
        .iter()
        .filter(|_| !output.is_off())
        .filter_map(|line| {
            let (n, rest) = line.split_once(": ")?;
            Some(Item::command(format!("{n}: {rest}"), format!("#sdl2,{kind}:{n}")).checked(is_screen(line, output.screen())))
        })
        .collect::<Vec<_>>();
    let mut menu = vec![Item::submenu("Type", types)];
    if !on_screens.is_empty() {
        menu.push(Item::submenu("Screen", on_screens));
    }
    // the status line is one row that flips what is set, marked like the active item of a submenu
    let status_item = Item::command("Status", format!("#status,{}", if status { 0 } else { 1 })).checkbox(status);
    let corners = [
        ("Hidden", None),
        ("Top left", Some(Corner::TopLeft)),
        ("Top right", Some(Corner::TopRight)),
        ("Bottom left", Some(Corner::BottomLeft)),
        ("Bottom right", Some(Corner::BottomRight)),
    ];
    let overlay_items = corners.into_iter().map(|(label, corner)| Item::command(label, format!("#overlay,{}", Corner::format_setting(corner))).checked(overlay == corner)).collect();
    // the check boxes open and close the interfaces; what they listen on is in the label
    let control_items = vec![
        Item::command(row_text(&format!("TCP {}", info.tcp_addr)), format!("#control,tcp,{}", u8::from(!info.tcp_on))).checkbox(info.tcp_on),
        Item::command(row_text(&format!("Socket - pid {}", info.pid)), format!("#control,socket,{}", u8::from(!info.socket_on))).checkbox(info.socket_on),
    ];
    let general = vec![Item::submenu("Info", info_items(info)), Item::submenu("Output", menu), Item::separator(), status_item, Item::submenu("Overlay", overlay_items), Item::submenu("Control", control_items), Item::command("Restart", "#reset")];
    // what runs is the first thing the menu says
    let mut items = Vec::new();
    if !info.instance.is_empty() {
        items.push(Item::text(row_text(&format!("{} - {}", info.instance, info.pid))));
        items.push(Item::separator());
    }
    items.extend([
        entries_submenu("Pages", &info.pages, |id| format!("page={id}")),
        entries_submenu("Programs", &info.programs, |id| format!("vm.prg={id}\nvm.run")),
    ]);
    if info.peripherals {
        items.push(Item::command("Peripherals", "#peripherals"));
    }
    if info.debugger {
        items.push(Item::command("Debugger", "#debugger"));
    }
    items.extend([
        Item::separator(),
        Item::submenu("Settings", general),
        Item::separator(),
        Item::quit("Quit"),
    ]);
    items
}

/// The items a path of item indices leads to; the root for an empty path.
fn items_at<'a>(root: &'a [Item], path: &[usize]) -> &'a [Item] {
    let mut items = root;
    for &i in path {
        match items.get(i).map(|item| &item.kind) {
            Some(Kind::Submenu(sub)) => items = sub,
            _ => return &[],
        }
    }
    items
}

/// Where a window of `size` goes: at `want`, moved to lie inside `bounds` (x, y, width, height).
fn clamp_into(want: (i32, i32), size: (i32, i32), bounds: (i32, i32, i32, i32)) -> (i32, i32) {
    let x = want.0.min(bounds.0 + bounds.2 - size.0).max(bounds.0);
    let y = want.1.min(bounds.1 + bounds.3 - size.1).max(bounds.1);
    (x, y)
}

/// Where a submenu goes: right of its parent window (`parent`: x, y, width), level with the item
/// (`item_y`); left of the parent if there is no room on the right.
fn submenu_position(parent: (i32, i32, i32), item_y: i32, size: (i32, i32), bounds: (i32, i32, i32, i32)) -> (i32, i32) {
    let right = parent.0 + parent.2 - 1;
    let x = if right + size.0 <= bounds.0 + bounds.2 { right } else { parent.0 - size.0 + 1 };
    clamp_into((x, item_y), size, bounds)
}

/// Rows of a menu of `heights`, top to bottom after a border of `border` pixels: (y, height).
fn rows(heights: &[i32], border: i32) -> Vec<(i32, i32)> {
    let mut y = border;
    heights
        .iter()
        .map(|&h| {
            let row = (y, h);
            y += h;
            row
        })
        .collect()
}

/// The index of the row at `y`.
fn row_at(rows: &[(i32, i32)], y: i32) -> Option<usize> {
    rows.iter().position(|&(top, h)| y >= top && y < top + h)
}

/// What `Core` needs to know of where it is drawn.
pub trait Host {
    /// The size of `text` in menu pixels.
    fn text(&self, text: &str) -> (i32, i32);
    /// The area (x, y, width, height) in driver pixels a menu opened near `near` has to stay in.
    fn bounds(&self, near: (i32, i32)) -> (i32, i32, i32, i32);
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    Enter,
}

/// What the menu wants after an input.
#[derive(Debug, PartialEq, Eq)]
pub enum Outcome {
    Keep,
    Close,
    Pick(Action),
}

const BORDER: i32 = 1;
const PAD_X: i32 = 7;
/// Padding in front of every row, before the mark of an active item and the text.
const LEAD: i32 = 1;
const PAD_Y: i32 = 3;
const ARROW_GAP: i32 = 10;
const SEPARATOR_HEIGHT: i32 = 5;

/// One open menu: the main menu or a submenu.
#[derive(Debug)]
pub struct Level {
    /// The item indices that lead here from the main menu.
    pub path: Vec<usize>,
    /// Top left in driver pixels.
    pub pos: (i32, i32),
    /// Size in menu pixels.
    pub size: (i32, i32),
    pub rows: Vec<(i32, i32)>,
    pub hover: Option<usize>,
}

/// The state of an open menu, whatever it is drawn on. Positions and pointers are in the pixels
/// of the driver; a menu pixel is `scale` of them.
pub struct Core {
    root: Vec<Item>,
    pub levels: Vec<Level>,
    scale: i32,
}

impl Core {
    /// Opens the menu of `root` with its corner at `at`; none if there is nothing in it.
    pub fn open(root: Vec<Item>, at: (i32, i32), scale: i32, host: &dyn Host) -> Option<Self> {
        if root.is_empty() {
            return None;
        }
        let mut core = Self { root, levels: Vec::new(), scale: scale.max(1) };
        core.push(Vec::new(), at, host, |size, bounds| clamp_into(at, size, bounds));
        Some(core)
    }

    /// The size of the menu at `path` and its rows.
    fn layout(&self, path: &[usize], host: &dyn Host) -> ((i32, i32), Vec<(i32, i32)>) {
        let items = items_at(&self.root, path);
        let line = host.text("Ag").1;
        let arrow = host.text(">").0;
        let widest = items.iter().map(|item| host.text(&item.label).0 + if matches!(item.kind, Kind::Submenu(_)) { ARROW_GAP + arrow } else { 0 }).max().unwrap_or(0);
        let heights: Vec<i32> = items.iter().map(|item| if matches!(item.kind, Kind::Separator) { SEPARATOR_HEIGHT } else { line + 2 * PAD_Y }).collect();
        ((widest + LEAD + 2 * (BORDER + PAD_X), heights.iter().sum::<i32>() + 2 * BORDER), rows(&heights, BORDER))
    }

    /// Opens the menu at `path` where `place` (given its size in driver pixels and the bounds) puts it.
    fn push(&mut self, path: Vec<usize>, near: (i32, i32), host: &dyn Host, place: impl FnOnce((i32, i32), (i32, i32, i32, i32)) -> (i32, i32)) {
        let (size, rows) = self.layout(&path, host);
        let pos = place((size.0 * self.scale, size.1 * self.scale), host.bounds(near));
        self.levels.push(Level { path, pos, size, rows, hover: None });
    }

    pub fn items(&self, level: &Level) -> &[Item] {
        items_at(&self.root, &level.path)
    }

    /// The size of a level in driver pixels.
    pub fn extent(&self, level: &Level) -> (i32, i32) {
        (level.size.0 * self.scale, level.size.1 * self.scale)
    }

    /// The level `p` is on, the innermost where they overlap.
    pub fn level_at(&self, p: (i32, i32)) -> Option<usize> {
        self.levels.iter().rposition(|l| {
            let (w, h) = self.extent(l);
            p.0 >= l.pos.0 && p.1 >= l.pos.1 && p.0 < l.pos.0 + w && p.1 < l.pos.1 + h
        })
    }

    /// The row of `level` at `p`, if it can be picked.
    fn row_of(&self, depth: usize, p: (i32, i32)) -> (Option<usize>, Option<usize>) {
        let level = &self.levels[depth];
        let row = row_at(&level.rows, (p.1 - level.pos.1).div_euclid(self.scale));
        let selectable = row.filter(|&i| self.items(level)[i].selectable());
        (row, selectable)
    }

    fn set_hover(&mut self, depth: usize, hover: Option<usize>) {
        self.levels[depth].hover = hover;
    }

    /// Hovering `index` of level `depth`: a submenu item opens its menu, anything else closes the
    /// ones below.
    fn hover(&mut self, depth: usize, index: Option<usize>, host: &dyn Host) {
        self.set_hover(depth, index);
        let path = self.levels[depth].path.clone();
        let opens = index.filter(|&i| {
            let item = &items_at(&self.root, &path)[i];
            item.enabled && matches!(&item.kind, Kind::Submenu(sub) if !sub.is_empty())
        });
        match opens {
            // already open
            Some(i) if self.levels.get(depth + 1).is_some_and(|l| l.path.last() == Some(&i)) => {}
            Some(i) => {
                self.levels.truncate(depth + 1);
                let parent = &self.levels[depth];
                let item_y = parent.pos.1 + parent.rows[i].0 * self.scale;
                let anchor = (parent.pos.0, parent.pos.1, parent.size.0 * self.scale);
                let mut sub = path;
                sub.push(i);
                self.push(sub, (anchor.0, item_y), host, |size, bounds| submenu_position(anchor, item_y, size, bounds));
            }
            None => self.levels.truncate(depth + 1),
        }
    }

    /// The pointer moved to `p`.
    pub fn motion(&mut self, p: (i32, i32), host: &dyn Host) {
        if let Some(depth) = self.level_at(p) {
            let (_, selectable) = self.row_of(depth, p);
            self.hover(depth, selectable, host);
        }
    }

    /// The main button was pressed at `p`: an item is picked, a click outside ends the menu.
    pub fn press(&mut self, p: (i32, i32), host: &dyn Host) -> Outcome {
        let Some(depth) = self.level_at(p) else { return Outcome::Close };
        match self.row_of(depth, p).0 {
            Some(i) => self.activate(depth, i, host),
            None => Outcome::Keep,
        }
    }

    /// Picks item `index` of level `depth`: an action ends the menu, a submenu opens.
    fn activate(&mut self, depth: usize, index: usize, host: &dyn Host) -> Outcome {
        let path = self.levels[depth].path.clone();
        let Some(item) = items_at(&self.root, &path).get(index) else { return Outcome::Keep };
        if !item.selectable() {
            return Outcome::Keep;
        }
        match &item.kind {
            Kind::Action(action) => Outcome::Pick(action.clone()),
            Kind::Submenu(_) => {
                self.hover(depth, Some(index), host);
                Outcome::Keep
            }
            Kind::Separator | Kind::Text => Outcome::Keep,
        }
    }

    /// Moves the highlight of the innermost menu by `step` over its selectable items.
    fn step(&mut self, step: i32) {
        let depth = self.levels.len() - 1;
        let items = items_at(&self.root, &self.levels[depth].path);
        let count = items.len() as i32;
        let mut i = self.levels[depth].hover.map_or(if step > 0 { -1 } else { count }, |i| i as i32);
        for _ in 0..count {
            i = (i + step).rem_euclid(count);
            if items[i as usize].selectable() {
                self.set_hover(depth, Some(i as usize));
                return;
            }
        }
    }

    pub fn key(&mut self, key: Key, host: &dyn Host) -> Outcome {
        let depth = self.levels.len() - 1;
        match key {
            Key::Down => self.step(1),
            Key::Up => self.step(-1),
            Key::Right | Key::Enter => {
                if let Some(i) = self.levels[depth].hover {
                    if let Outcome::Pick(action) = self.activate(depth, i, host) {
                        return Outcome::Pick(action);
                    }
                    // into the submenu that opened
                    if key == Key::Right && self.levels.len() > depth + 1 {
                        self.step(1);
                    }
                }
            }
            Key::Left => {
                if self.levels.len() > 1 {
                    self.levels.pop();
                }
            }
        }
        Outcome::Keep
    }
}

#[cfg(feature = "sdl2")]
pub use driver::ContextMenu;
/// What the debugger window draws with too: the renderer of the menu and its colors.
#[cfg(all(feature = "sdl2", feature = "vm"))]
pub use driver::{BACKGROUND, DISABLED, EDGE, FONT, HIGHLIGHT, HIGHLIGHT_TEXT, Renderer, TEXT, color, fill};

#[cfg(feature = "sdl2")]
mod driver {
    use super::*;

    use crate::config::MenuDriver;
    use nodem_rs::media::{Identifier, SYS_FONT};
    use nodem_rs::runtime::PKG_SYS;
    use nodem_rs::surface::Surface;
    use nodem_rs::{Area, Color, Point, Size};
    use sdl2::pixels::PixelFormatEnum;
    use sdl2::rect::Rect;
    use sdl2::video::Window;
    use sdl2::{EventPump, VideoSubsystem};

    /// The system font of nodem, 4 pixels high.
    pub const FONT: Identifier = Identifier::Index(SYS_FONT);

    // SDL_WINDOW_BORDERLESS | ALWAYS_ON_TOP | SKIP_TASKBAR | POPUP_MENU: a popup that the window
    // manager neither decorates nor lists, where the platform has such a window type.
    const WINDOW_FLAGS: u32 = 0x0000_0010 | 0x0000_8000 | 0x0001_0000 | 0x0008_0000;

    pub const BACKGROUND: [u8; 3] = [38, 38, 42];
    pub const TEXT: [u8; 3] = [226, 226, 226];
    pub const HIGHLIGHT: [u8; 3] = [58, 110, 200];
    pub const HIGHLIGHT_TEXT: [u8; 3] = [255, 255, 255];
    pub const DISABLED: [u8; 3] = [116, 116, 120];
    const LINE: [u8; 3] = [92, 92, 98];
    pub const EDGE: [u8; 3] = [150, 150, 158];

    pub fn color(rgb: [u8; 3]) -> nodem_rs::ColorType {
        Color::from_rgb(rgb[0], rgb[1], rgb[2])
    }

    pub fn text_size(surface: &Surface, text: &str) -> (i32, i32) {
        let size = surface.get_text_size(FONT, text);
        (size.width as i32, size.height as i32)
    }

    pub fn fill(surface: &Surface, x: i32, y: i32, w: i32, h: i32, rgb: [u8; 3]) {
        surface.fill_rect(Area { point: Point { x: x as _, y: y as _ }, size: Size { width: w.max(0) as _, height: h.max(0) as _ } }, color(rgb));
    }

    /// Draws one level of `core` with its corner at `origin` of `surface`, the pixels of which are
    /// menu pixels. What is outside the surface is cut off.
    fn draw_level(surface: &mut Surface, origin: (i32, i32), items: &[Item], level: &Level) {
        let saved = (surface.palette, surface.clip);
        surface.clip.reset(surface.width, surface.height);
        let (w, h) = level.size;
        let (ox, oy) = origin;

        fill(surface, ox, oy, w, h, EDGE);
        fill(surface, ox + BORDER, oy + BORDER, w - 2 * BORDER, h - 2 * BORDER, BACKGROUND);
        for (i, (item, &(y, row_h))) in items.iter().zip(&level.rows).enumerate() {
            let y = oy + y;
            if matches!(item.kind, Kind::Separator) {
                fill(surface, ox + BORDER + 3, y + row_h / 2, w - 2 * BORDER - 6, 1, LINE);
                continue;
            }
            let (bg, fg) = match (level.hover == Some(i) && item.selectable(), item.enabled) {
                (true, _) => (HIGHLIGHT, HIGHLIGHT_TEXT),
                (false, true) => (BACKGROUND, TEXT),
                (false, false) => (BACKGROUND, DISABLED),
            };
            fill(surface, ox + BORDER, y, w - 2 * BORDER, row_h, bg);
            if item.boxed {
                // a 4 x 4 check box in the margin before the label: a frame, filled when checked
                let (bx, by) = (ox + BORDER + LEAD + 1, y + (row_h - 4) / 2);
                fill(surface, bx, by, 4, 4, fg);
                if !item.checked {
                    fill(surface, bx + 1, by + 1, 2, 2, bg);
                }
            } else if item.checked {
                // the selected option of a list: a small filled 2 x 2 box
                fill(surface, ox + BORDER + LEAD + 1, y + row_h / 2 - 1, 2, 2, fg);
            }
            surface.palette = [color(bg), color(fg)];
            let text_h = text_size(surface, &item.label).1;
            let text_y = y + (row_h - text_h) / 2;
            surface.draw_text(FONT, &item.label, Point { x: (ox + BORDER + LEAD + PAD_X) as _, y: text_y as _ });
            if matches!(item.kind, Kind::Submenu(_)) {
                let arrow_w = text_size(surface, ">").0;
                surface.draw_text(FONT, ">", Point { x: (ox + w - BORDER - PAD_X - arrow_w) as _, y: text_y as _ });
            }
        }
        (surface.palette, surface.clip) = saved;
    }

    /// Draws menus into an image of their own with nodem's renderer, for the drivers that put
    /// the menu on an SDL window. Also what the text is measured with.
    pub struct Renderer {
        pub surface: Surface,
        fb: Vec<u8>,
        /// RGB24 of the last drawing.
        rgb: Vec<u8>,
    }

    impl Renderer {
        pub fn new() -> Self {
            let mut surface = Surface::new(std::ptr::slice_from_raw_parts_mut(std::ptr::NonNull::<u8>::dangling().as_ptr(), 0), 0, 0);
            // the built-in package has the font
            surface.media.load_pkg(PKG_SYS.as_ptr(), PKG_SYS.len(), 0);
            Self { surface, fb: Vec::new(), rgb: Vec::new() }
        }

        /// The RGB24 image of `level`.
        fn draw(&mut self, items: &[Item], level: &Level) -> &[u8] {
            let (w, h) = level.size;
            self.draw_with(w, h, |surface| draw_level(surface, (0, 0), items, level))
        }

        /// The RGB24 image of a buffer of `w` x `h` of its own that `f` draws on, with nodem's renderer.
        pub fn draw_with(&mut self, w: i32, h: i32, f: impl FnOnce(&mut Surface)) -> &[u8] {
            self.fb.clear();
            self.fb.resize(crate::device::framebuffer_size(w as u16, h as u16), 0);
            self.surface.resize(std::ptr::slice_from_raw_parts_mut(self.fb.as_mut_ptr(), self.fb.len()), w as u16, h as u16);
            f(&mut self.surface);

            let stencil = Surface::pixel_buffer_size(w as u16, h as u16);
            self.rgb.clear();
            for i in 0..(w * h) as usize {
                self.rgb.extend_from_slice(&crate::display::pixel_rgb(&self.fb, stencil, i).unwrap_or(BACKGROUND));
            }
            &self.rgb
        }

        /// `level` as an SDL image of its own.
        fn image(&mut self, items: &[Item], level: &Level) -> Option<sdl2::surface::Surface<'static>> {
            let (w, h) = level.size;
            let rgb = self.draw(items, level).to_vec();
            Self::sdl_image(rgb, w, h)
        }

        /// What `f` draws on a buffer of `w` x `h` as an SDL image.
        pub fn image_with(&mut self, w: i32, h: i32, f: impl FnOnce(&mut Surface)) -> Option<sdl2::surface::Surface<'static>> {
            let rgb = self.draw_with(w, h, f).to_vec();
            Self::sdl_image(rgb, w, h)
        }

        fn sdl_image(mut rgb: Vec<u8>, w: i32, h: i32) -> Option<sdl2::surface::Surface<'static>> {
            let image = sdl2::surface::Surface::from_data(&mut rgb, w as u32, h as u32, w as u32 * 3, PixelFormatEnum::RGB24).ok()?;
            // a copy that owns its pixels
            image.convert_format(PixelFormatEnum::RGB24).ok()
        }
    }

    /// Text measured with `surface`, a fixed area to stay in.
    struct SurfaceHost<'a> {
        surface: &'a Surface,
        bounds: (i32, i32, i32, i32),
    }

    impl Host for SurfaceHost<'_> {
        fn text(&self, text: &str) -> (i32, i32) {
            text_size(self.surface, text)
        }

        fn bounds(&self, _near: (i32, i32)) -> (i32, i32, i32, i32) {
            self.bounds
        }
    }

    /// The bounds (x, y, width, height) of the screen that has `p`, else of the first.
    fn screen_bounds(video: &VideoSubsystem, p: (i32, i32)) -> (i32, i32, i32, i32) {
        let count = video.num_video_displays().unwrap_or(1);
        let mut first = None;
        for i in 0..count {
            if let Ok(b) = video.display_bounds(i) {
                let b = (b.x(), b.y(), b.width() as i32, b.height() as i32);
                if p.0 >= b.0 && p.1 >= b.1 && p.0 < b.0 + b.2 && p.1 < b.1 + b.3 {
                    return b;
                }
                first.get_or_insert(b);
            }
        }
        first.unwrap_or((0, 0, 1920, 1080))
    }

    struct PopupHost<'a> {
        surface: &'a Surface,
        video: &'a VideoSubsystem,
    }

    impl Host for PopupHost<'_> {
        fn text(&self, text: &str) -> (i32, i32) {
            text_size(self.surface, text)
        }

        fn bounds(&self, near: (i32, i32)) -> (i32, i32, i32, i32) {
            screen_bounds(self.video, near)
        }
    }

    /// What a window was made for: the menu (path), where it is and how big. A level that is
    /// replaced by another has another key, so its window is not reused.
    type LevelKey = (Vec<usize>, (i32, i32), (i32, i32));

    fn key_of(level: &Level) -> LevelKey {
        (level.path.clone(), level.pos, level.size)
    }

    enum Backend {
        /// A window for every level of the core, in the same order.
        Popup { windows: Vec<(Window, LevelKey)>, video: VideoSubsystem },
        /// On the SDL window of the output; the area is the window's.
        Overlay,
        /// In the nodem surface.
        Surface,
    }

    pub struct ContextMenu {
        core: Core,
        backend: Backend,
        renderer: Renderer,
        /// The area of the overlay or surface menu (width, height).
        area: (i32, i32),
    }

    impl ContextMenu {
        /// Opens the menu of `root` for `driver` where the pointer is: `at` is in the pixels of
        /// the driver (the desktop for popups, the window for overlays, the surface for the
        /// surface), `area` the size of the window or surface.
        pub fn open(driver: MenuDriver, video: &VideoSubsystem, root: Vec<Item>, at: (i32, i32), area: (i32, i32)) -> Result<Self, String> {
            let renderer = Renderer::new();
            let bounds = (0, 0, area.0, area.1);
            let (core, backend) = match driver {
                MenuDriver::Sdl2Popup(scale) => {
                    let host = PopupHost { surface: &renderer.surface, video };
                    (Core::open(root, at, scale as i32, &host), Backend::Popup { windows: Vec::new(), video: video.clone() })
                }
                MenuDriver::Sdl2(scale) => (Core::open(root, at, scale as i32, &SurfaceHost { surface: &renderer.surface, bounds }), Backend::Overlay),
                MenuDriver::Surface => (Core::open(root, at, 1, &SurfaceHost { surface: &renderer.surface, bounds }), Backend::Surface),
            };
            let core = core.ok_or("the menu is empty")?;
            let mut menu = Self { core, backend, renderer, area };
            menu.sync_windows()?;
            Ok(menu)
        }

        /// Runs `f` with what the driver has to say about text and bounds.
        fn with_host<R>(&mut self, f: impl FnOnce(&mut Core, &dyn Host) -> R) -> R {
            let bounds = (0, 0, self.area.0, self.area.1);
            let renderer = &self.renderer;
            match &self.backend {
                Backend::Popup { video, .. } => f(&mut self.core, &PopupHost { surface: &renderer.surface, video }),
                Backend::Overlay | Backend::Surface => f(&mut self.core, &SurfaceHost { surface: &renderer.surface, bounds }),
            }
        }

        /// Popup windows follow the levels: a window that is not (or no longer) of the level at
        /// its place closes with everything above it, and the missing ones appear. A submenu that
        /// replaced another at the same depth is a new window.
        fn sync_windows(&mut self) -> Result<(), String> {
            let Backend::Popup { windows, video } = &mut self.backend else { return Ok(()) };
            let current = self.core.levels.iter().zip(windows.iter()).take_while(|(level, (_, key))| key_of(level) == *key).count();
            windows.truncate(current);
            for level in &self.core.levels[current..] {
                let (w, h) = self.core.extent(level);
                let window = video
                    .window("nodem menu", w as u32, h as u32)
                    .position(level.pos.0, level.pos.1)
                    .set_window_flags(WINDOW_FLAGS)
                    .build()
                    .map_err(|e| e.to_string())?;
                windows.push((window, key_of(level)));
            }
            Ok(())
        }

        /// A popup window's id is the menu's if it is one of its windows.
        pub fn owns(&self, window_id: u32) -> bool {
            matches!(&self.backend, Backend::Popup { windows, .. } if windows.iter().any(|(w, _)| w.id() == window_id))
        }

        pub fn is_surface(&self) -> bool {
            matches!(self.backend, Backend::Surface)
        }

        /// Whether `p` is on none of the menu's levels (what ends it when it is a click).
        pub fn press_outside(&self, p: (i32, i32)) -> bool {
            self.core.level_at(p).is_none()
        }

        pub fn is_popup(&self) -> bool {
            matches!(self.backend, Backend::Popup { .. })
        }

        /// Where a position in a popup window is on the desktop.
        pub fn popup_point(&self, window_id: u32, local: (i32, i32)) -> Option<(i32, i32)> {
            let Backend::Popup { windows, .. } = &self.backend else { return None };
            let depth = windows.iter().position(|(w, _)| w.id() == window_id)?;
            let pos = self.core.levels.get(depth)?.pos;
            Some((pos.0 + local.0, pos.1 + local.1))
        }

        pub fn motion(&mut self, p: (i32, i32)) {
            self.with_host(|core, host| core.motion(p, host));
            let _ = self.sync_windows();
        }

        pub fn press(&mut self, p: (i32, i32)) -> Outcome {
            let outcome = self.with_host(|core, host| core.press(p, host));
            let _ = self.sync_windows();
            outcome
        }

        pub fn key(&mut self, key: Key) -> Outcome {
            let outcome = self.with_host(|core, host| core.key(key, host));
            let _ = self.sync_windows();
            outcome
        }

        /// Draws the popup windows.
        pub fn redraw(&mut self, pump: &EventPump) {
            let Backend::Popup { windows, .. } = &self.backend else { return };
            for (level, (window, _)) in self.core.levels.iter().zip(windows) {
                let Some(image) = self.renderer.image(self.core.items(level), level) else { continue };
                let Ok(mut surface) = window.surface(pump) else { continue };
                if let Ok(image) = image.convert_format(surface.pixel_format_enum()) {
                    let (w, h) = self.core.extent(level);
                    let _ = image.blit_scaled(Rect::new(0, 0, level.size.0 as u32, level.size.1 as u32), &mut surface, Rect::new(0, 0, w as u32, h as u32));
                }
                let _ = surface.update_window();
            }
        }

        /// Draws the overlay onto the window's surface (the output's image is there already).
        pub fn draw_overlay(&mut self, target: &mut sdl2::video::WindowSurfaceRef) {
            if !matches!(self.backend, Backend::Overlay) {
                return;
            }
            for level in &self.core.levels {
                let Some(image) = self.renderer.image(self.core.items(level), level) else { continue };
                if let Ok(image) = image.convert_format(target.pixel_format_enum()) {
                    let (w, h) = self.core.extent(level);
                    let _ = image.blit_scaled(Rect::new(0, 0, level.size.0 as u32, level.size.1 as u32), target, Rect::new(level.pos.0, level.pos.1, w as u32, h as u32));
                }
            }
        }

        /// The same on a renderer: the menu is textures over what the canvas has.
        pub fn draw_overlay_gpu(&mut self, canvas: &mut sdl2::render::Canvas<sdl2::video::Window>, creator: &sdl2::render::TextureCreator<sdl2::video::WindowContext>) {
            if !matches!(self.backend, Backend::Overlay) {
                return;
            }
            for level in &self.core.levels {
                let Some(image) = self.renderer.image(self.core.items(level), level) else { continue };
                if let Ok(texture) = creator.create_texture_from_surface(&image) {
                    let (w, h) = self.core.extent(level);
                    let _ = canvas.copy(&texture, None, Rect::new(level.pos.0, level.pos.1, w as u32, h as u32));
                }
            }
        }

        /// For the surface driver: `fb` (the framebuffer of the nodem surface, `w` x `h`) with the
        /// menu drawn into a copy of it, so that what nodem draws is left alone.
        pub fn composite(&mut self, fb: &[u8], w: u16, h: u16) -> Option<&[u8]> {
            if !matches!(self.backend, Backend::Surface) || fb.len() != crate::device::framebuffer_size(w, h) {
                return None;
            }
            let renderer = &mut self.renderer;
            renderer.fb.clear();
            renderer.fb.extend_from_slice(fb);
            renderer.surface.resize(std::ptr::slice_from_raw_parts_mut(renderer.fb.as_mut_ptr(), renderer.fb.len()), w, h);
            for level in &self.core.levels {
                draw_level(&mut renderer.surface, level.pos, items_at(&self.core.root, &level.path), level);
            }
            Some(&renderer.fb)
        }
    }

    #[cfg(all(test, nodem_mode = "rgb24"))]
    mod tests {
        use super::*;

        #[test]
        fn text_is_drawn_with_the_system_font() {
            let mut renderer = Renderer::new();
            assert_eq!(text_size(&renderer.surface, "Ag").1, 4, "the system font is 4 pixels high");

            let items = vec![Item::command("Restart", "#reset"), Item::submenu("More", vec![Item::quit("Quit")])];
            let host = SurfaceHost { surface: &renderer.surface, bounds: (0, 0, 500, 500) };
            let core = Core::open(items, (0, 0), 1, &host).unwrap();
            let level = &core.levels[0];
            let (w, h) = level.size;
            let image = renderer.draw(core.items(level), level).to_vec();
            assert_eq!(image.len(), (w * h * 3) as usize);
            let at = |x: i32, y: i32| image[((y * w + x) * 3) as usize..][..3].to_vec();
            assert_eq!(at(0, 0), EDGE.to_vec(), "border");
            assert_eq!(at(w - 1, h - 1), EDGE.to_vec());
            assert_eq!(at(w - 3, level.rows[0].0), BACKGROUND.to_vec());
            // text pixels in the text colour
            let has = |row: usize, rgb: [u8; 3]| {
                let (y, rh) = level.rows[row];
                (y..y + rh).any(|y| (BORDER..w - BORDER).any(|x| at(x, y) == rgb.to_vec()))
            };
            assert!(has(0, TEXT), "text of the first row");
            assert!(has(1, TEXT), "text of the second row");
        }

        #[test]
        fn check_boxes_are_empty_4x4_frames_or_filled() {
            let mut renderer = Renderer::new();
            let items = vec![Item::command("Off", "a").checkbox(false), Item::command("On", "b").checkbox(true), Item::command("None", "c")];
            let host = SurfaceHost { surface: &renderer.surface, bounds: (0, 0, 500, 500) };
            let core = Core::open(items, (0, 0), 1, &host).unwrap();
            let level = &core.levels[0];
            let w = level.size.0;
            let image = renderer.draw(core.items(level), level).to_vec();
            let at = |x: i32, y: i32| image[((y * w + x) * 3) as usize..][..3].to_vec();
            let bx = BORDER + LEAD + 1;
            let top = |row: usize| level.rows[row].0 + (level.rows[row].1 - 4) / 2;
            for (row, filled) in [(0usize, false), (1, true)] {
                let by = top(row);
                for dy in 0..4 {
                    for dx in 0..4 {
                        let frame = dx == 0 || dx == 3 || dy == 0 || dy == 3;
                        let want = if frame || filled { TEXT } else { BACKGROUND };
                        assert_eq!(at(bx + dx, by + dy), want.to_vec(), "row {row} at {dx},{dy}");
                    }
                }
                // and nothing beyond 4 x 4
                assert_eq!(at(bx + 4, by + 1), BACKGROUND.to_vec());
                assert_eq!(at(bx + 1, by + 4), BACKGROUND.to_vec());
                assert_eq!(at(bx - 1, by + 1), BACKGROUND.to_vec());
                assert_eq!(at(bx + 1, by - 1), BACKGROUND.to_vec());
            }
            // an item without a check box has none
            let by = top(2);
            assert!((0..4).all(|d| at(bx + d, by) == BACKGROUND.to_vec() && at(bx, by + d) == BACKGROUND.to_vec()));
        }

        #[test]
        fn the_selected_option_of_a_list_is_a_filled_2x2_box_and_the_others_have_none() {
            let mut renderer = Renderer::new();
            let items = vec![Item::command("A", "a").checked(false), Item::command("B", "b").checked(true)];
            let host = SurfaceHost { surface: &renderer.surface, bounds: (0, 0, 500, 500) };
            let core = Core::open(items, (0, 0), 1, &host).unwrap();
            let level = &core.levels[0];
            let w = level.size.0;
            let image = renderer.draw(core.items(level), level).to_vec();
            let at = |x: i32, y: i32| image[((y * w + x) * 3) as usize..][..3].to_vec();
            let bx = BORDER + LEAD + 1;
            let cy = |row: usize| level.rows[row].0 + level.rows[row].1 / 2;
            // the unselected one has nothing in front of it
            assert!((0..4).all(|d| (-2..2).all(|e| at(bx + d, cy(0) + e) == BACKGROUND.to_vec())));
            // the selected one: 2 x 2 and no more
            let y = cy(1) - 1;
            for (dx, dy, want) in [(0, 0, TEXT), (1, 0, TEXT), (0, 1, TEXT), (1, 1, TEXT), (2, 0, BACKGROUND), (2, 1, BACKGROUND), (0, 2, BACKGROUND), (1, -1, BACKGROUND), (-1, 0, BACKGROUND)] {
                assert_eq!(at(bx + dx, y + dy), want.to_vec(), "at {dx},{dy}");
            }
        }

        #[test]
        fn a_menu_draws_into_another_surface_at_its_place() {
            let renderer = Renderer::new();
            let host = SurfaceHost { surface: &renderer.surface, bounds: (0, 0, 64, 32) };
            let core = Core::open(vec![Item::command("Restart", "#reset")], (10, 6), 1, &host).unwrap();
            let level = &core.levels[0];

            let (w, h) = (64u16, 32u16);
            let mut fb = vec![0u8; crate::device::framebuffer_size(w, h)];
            let mut surface = Surface::new(std::ptr::slice_from_raw_parts_mut(fb.as_mut_ptr(), fb.len()), w, h);
            surface.media.load_pkg(PKG_SYS.as_ptr(), PKG_SYS.len(), 0);
            let before = (surface.palette, surface.clip.p1.x);
            draw_level(&mut surface, level.pos, core.items(level), level);
            assert_eq!(before, (surface.palette, surface.clip.p1.x), "the surface is left as it was");

            let stencil = Surface::pixel_buffer_size(w, h);
            let at = |x: usize, y: usize| crate::display::pixel_rgb(&fb, stencil, y * w as usize + x);
            assert_eq!(at(level.pos.0 as usize, level.pos.1 as usize), Some(EDGE), "the border is where the menu is");
            assert_eq!(at(0, 0), None, "nothing outside of it");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn screens() -> Vec<String> {
        vec!["0: DP-1 1920x1080 at 0,0".into(), "1: HDMI-1 1280x720 at 1920,0".into()]
    }

    #[test]
    fn output_menu_has_type_and_screen_and_marks_what_is_set() {
        let output = OutputConfig::parse("frame:1:300:200:10:10").unwrap();
        let items = default_items(&screens(), &output, &Info::default(), true, None);
        let menu = items_at(&items, &[3, 1]);
        assert_eq!(menu.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["Type", "Screen"]);
        assert_eq!(items_at(&items, &[3])[1].label, "Output", "under Info in the Settings");

        let types = items_at(&items, &[3, 1, 0]);
        assert_eq!(types.iter().map(|i| (i.label.as_str(), i.checked)).collect::<Vec<_>>(), [("Window", false), ("Frame", true), ("Fullscreen", false), ("Off", false)]);
        // changing the type keeps the screen
        assert!(matches!(&types[2].kind, Kind::Action(Action::Command(c)) if c == "#sdl2,screen:1"));

        let on_screen = items_at(&items, &[3, 1, 1]);
        assert_eq!(on_screen.iter().map(|i| i.checked).collect::<Vec<_>>(), [false, true]);
        // changing the screen keeps the type
        assert!(matches!(&on_screen[0].kind, Kind::Action(Action::Command(c)) if c == "#sdl2,frame:0"));
        assert!(items_at(&items, &[3, 6]).is_empty(), "an action has no items");
    }

    #[test]
    fn control_has_check_boxes_for_the_tcp_port_and_the_socket() {
        let output = OutputConfig::parse("window:0").unwrap();
        let info = Info { pid: 4242, tcp_on: true, tcp_addr: "127.0.0.1:4997".into(), socket_on: false, ..Info::default() };
        let items = default_items(&[], &output, &info, true, None);
        let control = items_at(&items, &[3, 5]);
        assert_eq!(control.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["TCP 127.0.0.1:4997", "Socket - pid 4242"]);
        assert_eq!(control.iter().map(|i| (i.boxed, i.checked)).collect::<Vec<_>>(), [(true, true), (true, false)]);
        // a click flips each
        assert!(matches!(&control[0].kind, Kind::Action(Action::Command(c)) if c == "#control,tcp,0"));
        assert!(matches!(&control[1].kind, Kind::Action(Action::Command(c)) if c == "#control,socket,1"));
    }

    #[test]
    fn info_lists_version_and_packages() {
        let info = Info {
            version: "nodem-rs 0.1.2 DESKTOP/rgb24".into(),
            packages: vec![Package { source: 0, size: 1477, meta: Some("src2".into()) }, Package { source: 1, size: 3144, meta: None }],
            ..Info::default()
        };
        let items = default_items(&screens(), &OutputConfig::parse("window:0").unwrap(), &info, true, None);
        let rows = items_at(&items, &[3, 0]);
        let labels: Vec<&str> = rows.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["nodem-rs 0.1.2 DESKTOP/rgb24", "", "SYS: 1477 bytes", "    src2", "", "INT: 3144 bytes"]);
        assert!(matches!(rows[1].kind, Kind::Separator) && matches!(rows[4].kind, Kind::Separator), "a line between packages");
        assert!(rows.iter().all(|i| !i.selectable()), "information is not picked");
    }

    #[test]
    fn packages_are_named_by_where_they_come_from() {
        assert_eq!((package_name(0), package_name(1), package_name(3)), ("SYS".into(), "INT".into(), "EXT".into()));
    }

    #[test]
    fn pages_and_programs_are_listed_by_id_and_name_and_run_on_a_click() {
        let info = Info { pages: vec![(0, "main".into()), (7, String::new())], programs: vec![(2, "blink".into())], ..Info::default() };
        let items = default_items(&screens(), &OutputConfig::parse("window:0").unwrap(), &info, true, None);
        assert_eq!(items[0].label, "Pages");
        let pages = items_at(&items, &[0]);
        assert_eq!(pages.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["0: main", "7"]);
        assert!(matches!(&pages[0].kind, Kind::Action(Action::Command(c)) if c == "page=0"));
        assert_eq!(items[1].label, "Programs");
        let programs = items_at(&items, &[1]);
        assert_eq!(programs[0].label, "2: blink");
        assert!(matches!(&programs[0].kind, Kind::Action(Action::Command(c)) if c == "vm.prg=2\nvm.run"));
        // nothing to list says so
        let none = default_items(&screens(), &OutputConfig::parse("window:0").unwrap(), &Info::default(), true, None);
        assert_eq!(items_at(&none, &[0])[0].label, "none");
        assert!(!items_at(&none, &[0])[0].selectable());
    }

    #[test]
    fn long_text_is_one_short_row() {
        assert_eq!(row_text("a\nb\tc"), "a b c");
        assert_eq!(row_text("    meta  "), "    meta");
        let long = row_text(&"x".repeat(200));
        assert_eq!(long.chars().count(), 56);
        assert!(long.ends_with("..."));
    }

    #[test]
    fn a_screen_is_marked_by_name_too() {
        let output = OutputConfig::parse("window:hdmi-1").unwrap();
        let items = default_items(&screens(), &output, &Info::default(), true, None);
        assert_eq!(items_at(&items, &[3, 1, 1]).iter().map(|i| i.checked).collect::<Vec<_>>(), [false, true]);
    }

    #[test]
    fn no_screens_no_screen_submenu() {
        let items = default_items(&[], &OutputConfig::parse("window:0").unwrap(), &Info::default(), true, None);
        assert!(matches!(&items[0].kind, Kind::Submenu(sub) if sub.len() == 1));
    }

    #[test]
    fn windows_stay_on_the_screen() {
        let screen = (0, 0, 1000, 800);
        assert_eq!(clamp_into((100, 100), (200, 300), screen), (100, 100));
        assert_eq!(clamp_into((900, 700), (200, 300), screen), (800, 500));
        assert_eq!(clamp_into((-5, -5), (200, 300), screen), (0, 0));
        // a submenu goes to the right, or the left where there is no room
        assert_eq!(submenu_position((100, 100, 200), 120, (150, 100), screen), (299, 120));
        assert_eq!(submenu_position((800, 100, 190), 120, (150, 100), screen), (651, 120));
        // and does not hang off the bottom
        assert_eq!(submenu_position((100, 100, 200), 780, (150, 100), screen), (299, 700));
    }

    #[test]
    fn rows_are_found_by_position() {
        let r = rows(&[10, 5, 10], 1);
        assert_eq!(r, vec![(1, 10), (11, 5), (16, 10)]);
        assert_eq!(row_at(&r, 0), None);
        assert_eq!(row_at(&r, 1), Some(0));
        assert_eq!(row_at(&r, 11), Some(1));
        assert_eq!(row_at(&r, 25), Some(2));
        assert_eq!(row_at(&r, 26), None);
    }

    /// Text of 6 x 4 pixels a letter, a screen of 300 x 300.
    struct Fake;

    impl Host for Fake {
        fn text(&self, text: &str) -> (i32, i32) {
            (text.chars().count() as i32 * 6, 4)
        }

        fn bounds(&self, _near: (i32, i32)) -> (i32, i32, i32, i32) {
            (0, 0, 300, 300)
        }
    }

    fn tree() -> Vec<Item> {
        vec![
            Item::command("Restart", "#reset"),
            Item::separator(),
            Item::submenu("More", vec![Item::command("One", "one"), Item::text("info"), Item::command("Two", "two")]),
            Item::quit("Quit"),
        ]
    }

    /// The point in the middle of row `row` of level `depth`.
    fn row_point(core: &Core, depth: usize, row: usize) -> (i32, i32) {
        let level = &core.levels[depth];
        let (y, h) = level.rows[row];
        (level.pos.0 + 5 * core.scale, level.pos.1 + (y + h / 2) * core.scale)
    }

    #[test]
    fn hovering_a_submenu_opens_it_next_to_the_item() {
        for scale in [1, 2] {
            let mut core = Core::open(tree(), (10, 10), scale, &Fake).unwrap();
            assert_eq!(core.levels.len(), 1);
            core.motion(row_point(&core, 0, 2), &Fake);
            assert_eq!(core.levels.len(), 2, "scale {scale}");
            assert_eq!(core.levels[1].path, vec![2]);
            let (parent, sub) = (&core.levels[0], &core.levels[1]);
            assert_eq!(sub.pos.0, parent.pos.0 + parent.size.0 * scale - 1, "right of its parent");
            assert_eq!(sub.pos.1, parent.pos.1 + parent.rows[2].0 * scale, "level with its item");

            // another item closes it, the same one keeps it
            core.motion(row_point(&core, 0, 2), &Fake);
            assert_eq!(core.levels.len(), 2);
            core.motion(row_point(&core, 0, 0), &Fake);
            assert_eq!(core.levels.len(), 1);
        }
    }

    #[test]
    fn clicks_pick_and_clicks_elsewhere_close() {
        let mut core = Core::open(tree(), (10, 10), 2, &Fake).unwrap();
        assert_eq!(core.press(row_point(&core, 0, 0), &Fake), Outcome::Pick(Action::Command("#reset".into())));
        assert_eq!(core.press(row_point(&core, 0, 3), &Fake), Outcome::Pick(Action::Quit));
        assert_eq!(core.press(row_point(&core, 0, 1), &Fake), Outcome::Keep, "a separator");
        assert_eq!(core.press((199, 199), &Fake), Outcome::Close, "outside");
        // a submenu opens by a click, its items are picked there
        assert_eq!(core.press(row_point(&core, 0, 2), &Fake), Outcome::Keep);
        assert_eq!(core.levels.len(), 2);
        assert_eq!(core.press(row_point(&core, 1, 2), &Fake), Outcome::Pick(Action::Command("two".into())));
        assert_eq!(core.press(row_point(&core, 1, 1), &Fake), Outcome::Keep, "information");
    }

    #[test]
    fn the_keyboard_walks_the_menu() {
        let mut core = Core::open(tree(), (10, 10), 1, &Fake).unwrap();
        core.key(Key::Down, &Fake);
        assert_eq!(core.levels[0].hover, Some(0));
        core.key(Key::Down, &Fake);
        assert_eq!(core.levels[0].hover, Some(2), "the separator is skipped");
        core.key(Key::Right, &Fake);
        assert_eq!(core.levels.len(), 2);
        assert_eq!(core.levels[1].hover, Some(0), "into the submenu");
        core.key(Key::Down, &Fake);
        assert_eq!(core.levels[1].hover, Some(2), "information is skipped");
        assert_eq!(core.key(Key::Enter, &Fake), Outcome::Pick(Action::Command("two".into())));
        core.key(Key::Left, &Fake);
        assert_eq!(core.levels.len(), 1);
        core.key(Key::Up, &Fake);
        assert_eq!(core.levels[0].hover, Some(0));
        core.key(Key::Up, &Fake);
        assert_eq!(core.levels[0].hover, Some(3), "wraps around");
    }

    #[test]
    fn a_menu_stays_in_its_area() {
        let core = Core::open(tree(), (299, 299), 2, &Fake).unwrap();
        let level = &core.levels[0];
        let (w, h) = core.extent(level);
        assert!(level.pos.0 + w <= 300 && level.pos.1 + h <= 300, "{:?} {w}x{h}", level.pos);
        assert!(Core::open(Vec::new(), (0, 0), 1, &Fake).is_none());
    }

    #[test]
    fn a_submenu_replaced_at_the_same_depth_is_another_level() {
        // what keeps a popup window of the old one from being reused for the new one: depth and
        // number of levels are the same, the menu, size and place are not
        let items = vec![
            Item::submenu("Small", vec![Item::command("One", "1"), Item::command("Two", "2")]),
            Item::submenu("Big", (0..8).map(|i| Item::command(format!("Entry {i}"), "x")).collect()),
        ];
        let mut core = Core::open(items, (10, 10), 2, &Fake).unwrap();
        core.motion(row_point(&core, 0, 0), &Fake);
        let small = (core.levels.len(), core.levels[1].path.clone(), core.levels[1].pos, core.levels[1].size);
        core.motion(row_point(&core, 0, 1), &Fake);
        let big = (core.levels.len(), core.levels[1].path.clone(), core.levels[1].pos, core.levels[1].size);
        assert_eq!((small.0, big.0), (2, 2), "two levels both times");
        assert_ne!(small.1, big.1);
        assert_ne!(small.3, big.3, "the big one is taller: all of its items fit");
        assert_eq!(core.items(&core.levels[1]).len(), 8);
        assert!(core.levels[1].rows.len() == 8 && core.levels[1].size.1 >= 8 * 10);
    }

    #[test]
    fn general_has_info_restart_and_a_status_checkbox() {
        let output = OutputConfig::parse("window:0").unwrap();
        let on = default_items(&[], &output, &Info::default(), true, None);
        assert_eq!(on.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["Pages", "Programs", "", "Settings", "", "Quit"]);
        let general = items_at(&on, &[3]);
        assert_eq!(general.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["Info", "Output", "", "Status", "Overlay", "Control", "Restart"]);
        assert!(general[3].checked, "marked while it is on");
        assert!(matches!(&general[0].kind, Kind::Submenu(_)), "Info is on top");
        assert!(matches!(&general[6].kind, Kind::Action(Action::Command(c)) if c == "#reset"), "Restart is last");
        // a click flips it
        assert!(matches!(&general[3].kind, Kind::Action(Action::Command(c)) if c == "#status,0"));

        let off = default_items(&[], &output, &Info::default(), false, None);
        let general = items_at(&off, &[3]);
        assert_eq!(general[3].label, "Status");
        assert!(!general[3].checked, "not marked while it is off");
        assert!(matches!(&general[3].kind, Kind::Action(Action::Command(c)) if c == "#status,1"));
    }

    #[test]
    fn overlay_menu_offers_hidden_and_the_corners_and_marks_the_one_set() {
        let output = OutputConfig::parse("window:0").unwrap();
        let hidden = default_items(&[], &output, &Info::default(), true, None);
        let options = items_at(&hidden, &[3, 4]);
        assert_eq!(options.iter().map(|i| (i.label.as_str(), i.checked)).collect::<Vec<_>>(), [("Hidden", true), ("Top left", false), ("Top right", false), ("Bottom left", false), ("Bottom right", false)]);
        let commands: Vec<&str> = options.iter().filter_map(|i| if let Kind::Action(Action::Command(c)) = &i.kind { Some(c.as_str()) } else { None }).collect();
        assert_eq!(commands, ["#overlay,off", "#overlay,top-left", "#overlay,top-right", "#overlay,bottom-left", "#overlay,bottom-right"]);

        let shown = default_items(&[], &output, &Info::default(), true, Some(Corner::BottomLeft));
        assert_eq!(items_at(&shown, &[3, 4]).iter().map(|i| i.checked).collect::<Vec<_>>(), [false, false, false, true, false]);
    }

    #[test]
    fn peripherals_have_an_entry_only_when_there_are_some() {
        let output = OutputConfig::parse("window:0").unwrap();
        let without = default_items(&[], &output, &Info::default(), true, None);
        assert!(without.iter().all(|i| i.label != "Peripherals"));
        let with = default_items(&[], &output, &Info { peripherals: true, ..Info::default() }, true, None);
        let labels: Vec<&str> = with.iter().map(|i| i.label.as_str()).collect();
        assert_eq!(labels, ["Pages", "Programs", "Peripherals", "", "Settings", "", "Quit"]);
        assert!(matches!(&with[2].kind, Kind::Action(Action::Command(c)) if c == "#peripherals"));
    }

    #[test]
    fn the_menu_starts_with_the_instance_and_its_pid() {
        let output = OutputConfig::parse("window:0").unwrap();
        let info = Info { instance: "kitchen".into(), pid: 4242, ..Info::default() };
        let items = default_items(&[], &output, &info, true, None);
        assert_eq!(items[0].label, "kitchen - 4242");
        assert!(matches!(items[0].kind, Kind::Text) && !items[0].selectable(), "read only");
        assert!(matches!(items[1].kind, Kind::Separator));
        assert_eq!(items[2].label, "Pages");
        // without an instance (nothing to say) the menu starts with Pages
        assert_eq!(default_items(&[], &output, &Info::default(), true, None)[0].label, "Pages");
    }
}
