//! Text on top of the output window, drawn with nodem's own renderer: its system font, 4 pixels
//! high, drawn into a small image that the window then shows at `SCALE`. Used for the frame rate
//! ("overlay" in the configuration).

use nodem_rs::media::{Identifier, SYS_FONT};
use nodem_rs::runtime::PKG_SYS;
use nodem_rs::surface::Surface;
use nodem_rs::{Area, Color, Point, Size};
use sdl2::pixels::PixelFormatEnum;

/// Window pixels per pixel of the text.
pub const SCALE: i32 = 2;
/// Window pixels between the text and the edge of the window.
pub const MARGIN: i32 = 4;

const FONT: Identifier = Identifier::Index(SYS_FONT);
/// Pixels around the text, inside its background.
const PAD: i32 = 1;
const BACKGROUND: [u8; 3] = [0, 0, 0];
const TEXT: [u8; 3] = [120, 255, 120];

pub struct TextOverlay {
    surface: Surface,
    fb: Vec<u8>,
    /// Images already made, by text and colors: the window of the peripherals draws the same few
    /// texts again and again, and making one is slow.
    cache: std::collections::HashMap<(String, [u8; 3], [u8; 3]), std::rc::Rc<sdl2::surface::Surface<'static>>>,
}

/// The cache is emptied when it holds this many images (a counter that runs up fills it).
const CACHE_LIMIT: usize = 512;

impl TextOverlay {
    pub fn new() -> Self {
        let mut surface = Surface::new(std::ptr::slice_from_raw_parts_mut(std::ptr::NonNull::<u8>::dangling().as_ptr(), 0), 0, 0);
        // the built-in package has the font
        surface.media.load_pkg(PKG_SYS.as_ptr(), PKG_SYS.len(), 0);
        Self { surface, fb: Vec::new(), cache: Default::default() }
    }

    /// `text` as RGB24 on a dark background, with its width and height in pixels.
    #[allow(dead_code)] // the tests use it
    pub fn render(&mut self, text: &str) -> (Vec<u8>, u16, u16) {
        self.render_with(text, BACKGROUND, TEXT)
    }

    /// `text` as RGB24 in the given colors.
    pub fn render_with(&mut self, text: &str, background: [u8; 3], foreground: [u8; 3]) -> (Vec<u8>, u16, u16) {
        let size = self.surface.get_text_size(FONT, text);
        let (w, h) = (size.width as i32 + 2 * PAD, size.height as i32 + 2 * PAD);
        self.fb.clear();
        self.fb.resize(crate::device::framebuffer_size(w as u16, h as u16), 0);
        self.surface.resize(std::ptr::slice_from_raw_parts_mut(self.fb.as_mut_ptr(), self.fb.len()), w as u16, h as u16);

        let color = |rgb: [u8; 3]| Color::from_rgb(rgb[0], rgb[1], rgb[2]);
        self.surface.fill_rect(Area { point: Point { x: 0, y: 0 }, size: Size { width: w as _, height: h as _ } }, color(background));
        self.surface.palette = [color(background), color(foreground)];
        self.surface.draw_text(FONT, text, Point { x: PAD as _, y: PAD as _ });

        let stencil = Surface::pixel_buffer_size(w as u16, h as u16);
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for i in 0..(w * h) as usize {
            rgb.extend_from_slice(&crate::display::pixel_rgb(&self.fb, stencil, i).unwrap_or(background));
        }
        (rgb, w as u16, h as u16)
    }

    /// `text` as an SDL image.
    #[allow(dead_code)]
    pub fn image(&mut self, text: &str) -> Option<std::rc::Rc<sdl2::surface::Surface<'static>>> {
        self.image_with(text, BACKGROUND, TEXT)
    }

    /// `text` as an SDL image in the given colors.
    pub fn image_with(&mut self, text: &str, background: [u8; 3], foreground: [u8; 3]) -> Option<std::rc::Rc<sdl2::surface::Surface<'static>>> {
        let key = (text.to_string(), background, foreground);
        if let Some(image) = self.cache.get(&key) {
            return Some(image.clone());
        }
        let (mut rgb, w, h) = self.render_with(text, background, foreground);
        let image = sdl2::surface::Surface::from_data(&mut rgb, w as u32, h as u32, w as u32 * 3, PixelFormatEnum::RGB24).ok()?;
        // a copy that owns its pixels
        let image = std::rc::Rc::new(image.convert_format(PixelFormatEnum::RGB24).ok()?);
        if self.cache.len() >= CACHE_LIMIT {
            self.cache.clear();
        }
        self.cache.insert(key, image.clone());
        Some(image)
    }
}

#[cfg(all(test, nodem_mode = "rgb24"))]
mod tests {
    use super::*;

    #[test]
    fn text_is_drawn_in_the_system_font() {
        let mut overlay = TextOverlay::new();
        let (rgb, w, h) = overlay.render("60");
        assert_eq!(rgb.len(), w as usize * h as usize * 3);
        assert_eq!(h as i32, 4 + 2 * PAD, "the system font is 4 pixels high");
        assert_eq!(rgb[..3], BACKGROUND, "the background");
        assert!(rgb.chunks(3).any(|p| p == TEXT), "some pixels are text");
        // more text, wider image
        assert!(overlay.render("100.5").1 > w);
    }
}
