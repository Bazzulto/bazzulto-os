//! Surface: an RGBA canvas in the app's own memory.
//!
//! Pixels are `u32` in RGBA byte order (R in bits 31:24, A in 7:0),
//! row-major. Stability: **provisional** — there is no way yet to hand a
//! surface to `bzdisplayd`, so its sharing model may change.

use alloc::vec::Vec;
use crate::color::Color;
use crate::geometry::Rect;

/// An RGBA pixel buffer.
///
/// Thread safety: plain value. Stability: provisional.
pub struct Surface {
    pixels: Vec<u32>,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl Surface {
    /// A `width` x `height` surface of transparent black.
    ///
    /// Aborts the program (allocation failure) if the buffer cannot be
    /// allocated. Stability: provisional.
    pub fn new(width: u32, height: u32) -> Surface {
        let pixel_count = (width as usize).saturating_mul(height as usize);
        Surface { pixels: alloc::vec![0u32; pixel_count], width, height }
    }

    /// The pixels, row-major. Stability: provisional.
    pub fn pixels(&self) -> &[u32] {
        &self.pixels
    }

    /// The pixel at `(x, y)`, or `None` outside the surface.
    ///
    /// Stability: provisional.
    pub fn pixel(&self, x: u32, y: u32) -> Option<u32> {
        self.index(x, y).map(|index| self.pixels[index])
    }

    /// Set the pixel at `(x, y)`; ignored outside the surface.
    ///
    /// Stability: provisional.
    pub fn set_pixel(&mut self, x: u32, y: u32, color: Color) {
        if let Some(index) = self.index(x, y) {
            self.pixels[index] = pack_rgba(color);
        }
    }

    /// Fill the part of `rect` inside the surface with `color`.
    ///
    /// Stability: provisional.
    pub fn fill_rect(&mut self, rect: Rect, color: Color) {
        let bounds = Rect::new(0, 0, self.width, self.height);
        let Some(area) = rect.intersection(bounds) else { return };
        let word = pack_rgba(color);
        let (left, width) = (area.x() as usize, area.width() as usize);
        for row in area.y() as usize..area.bottom() as usize {
            let start = row * self.width as usize + left;
            self.pixels[start..start + width].fill(word);
        }
    }

    /// Set every pixel to transparent black. Stability: provisional.
    pub fn clear(&mut self) {
        self.pixels.fill(0);
    }

    /// Set every pixel to `color`. Stability: provisional.
    pub fn clear_color(&mut self, color: Color) {
        self.pixels.fill(pack_rgba(color));
    }

    fn index(&self, x: u32, y: u32) -> Option<usize> {
        (x < self.width && y < self.height).then(|| y as usize * self.width as usize + x as usize)
    }
}

/// Pack `color` into the surface pixel format. Stability: provisional.
pub fn pack_rgba(color: Color) -> u32 {
    (color.r as u32) << 24 | (color.g as u32) << 16 | (color.b as u32) << 8 | color.a as u32
}
