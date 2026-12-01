//! FramebufferSurface — userspace access to the boot-time framebuffer.
//!
//! Calls `sys_framebuffer_map` (syscall 70) once to map the physical framebuffer
//! pages into this process's address space, then exposes pixel-level drawing
//! primitives on top of that mapping.
//!
//! # Pixel format
//!
//! Nothing about the pixel is assumed: bits per pixel (16, 24 or 32) and
//! the size and position of each channel come from the kernel, which
//! passes on what Limine reported. `PixelFormat` (`pixel_format.rs`)
//! checks them and packs colors; an unsupported layout makes `open` fail
//! with `FramebufferError::UnsupportedFormat` and a reason.
//!
//! # Stride
//!
//! `stride` (bytes per row) may be greater than `width × bytes per pixel`
//! due to hardware alignment requirements.  Always compute row offsets as
//! `y × stride`.

use bazzulto_system::raw;
use crate::pixel_format::{Channel, PixelFormat};

// ---------------------------------------------------------------------------
// FramebufferSurface
// ---------------------------------------------------------------------------

/// Userspace representation of the boot-time framebuffer.
pub struct FramebufferSurface {
    /// First byte of the framebuffer (user virtual address).
    base:   *mut u8,
    pub width:  u32,
    pub height: u32,
    /// Bytes from one row to the next.
    stride_bytes: usize,
    format: PixelFormat,
}

// SAFETY: The framebuffer mapping belongs to this process for its lifetime.
// No other Rust-level owner exists for the raw pointer.
unsafe impl Send for FramebufferSurface {}

/// Errors from `FramebufferSurface::open`.
#[derive(Debug)]
pub enum FramebufferError {
    /// The kernel has no framebuffer (headless or not yet initialised).
    NotAvailable,
    /// The kernel could not map the framebuffer into this process.
    MappingFailed,
    /// The pixel layout is one bzdisplayd cannot draw on; the reason.
    UnsupportedFormat(&'static str),
}

impl FramebufferSurface {
    /// Map the boot-time framebuffer into this process and return a surface.
    ///
    /// Should be called once by the display server at startup.
    pub fn open() -> Result<FramebufferSurface, FramebufferError> {
        // out[0] = mapped_va, [1]=width, [2]=height, [3]=stride_bytes,
        // [4]=bpp, [5]=red_info, [6]=green_info, [7]=blue_info
        // (each *_info: mask size in bits 15:8, shift in bits 7:0).
        let mut descriptor = [0u64; 8];

        let result = raw::raw_framebuffer_map(descriptor.as_mut_ptr());
        if result < 0 {
            return Err(if result == -22 {
                FramebufferError::NotAvailable
            } else {
                FramebufferError::MappingFailed
            });
        }

        let format = PixelFormat::new(
            descriptor[4] as u32,
            Channel::from_descriptor(descriptor[5]),
            Channel::from_descriptor(descriptor[6]),
            Channel::from_descriptor(descriptor[7]),
        ).map_err(FramebufferError::UnsupportedFormat)?;

        Ok(FramebufferSurface {
            base: descriptor[0] as *mut u8,
            width: descriptor[1] as u32,
            height: descriptor[2] as u32,
            stride_bytes: descriptor[3] as usize,
            format,
        })
    }

    // -----------------------------------------------------------------------
    // Pixel primitives
    // -----------------------------------------------------------------------

    /// Byte offset of pixel `(x, y)`.
    #[inline(always)]
    fn offset(&self, x: u32, y: u32) -> usize {
        y as usize * self.stride_bytes + x as usize * self.format.bytes_per_pixel
    }

    /// Store a packed pixel at a byte offset, little-endian, with one
    /// access of the pixel's own width where it has one.
    #[inline(always)]
    fn store(&mut self, offset: usize, pixel: u32) {
        // SAFETY: callers only pass offsets of pixels inside width x height,
        // which lie inside the mapping. The framebuffer is page aligned and
        // the stride is a multiple of the pixel size, so 16- and 32-bit
        // pixels are naturally aligned.
        unsafe {
            let address = self.base.add(offset);
            match self.format.bytes_per_pixel {
                4 => core::ptr::write_volatile(address as *mut u32, pixel),
                2 => core::ptr::write_volatile(address as *mut u16, pixel as u16),
                _ => {
                    for index in 0..self.format.bytes_per_pixel {
                        core::ptr::write_volatile(address.add(index), (pixel >> (8 * index)) as u8);
                    }
                }
            }
        }
    }

    /// Fill a rectangle with a solid colour.
    ///
    /// Coordinates are clamped to the surface bounds.
    pub fn fill_rect(&mut self, x: u32, y: u32, w: u32, h: u32, r: u8, g: u8, b: u8) {
        let x_end = (x + w).min(self.width);
        let y_end = (y + h).min(self.height);
        let pixel = self.format.pack(r, g, b);

        for row in y..y_end {
            for col in x..x_end {
                self.store(self.offset(col, row), pixel);
            }
        }
    }

    /// Draw a glyph coverage bitmap at `(x, y)` with the given foreground colour
    /// blended over the given background colour using the coverage byte as alpha.
    ///
    /// `bitmap` is a row-major array of coverage bytes (0 = transparent, 255 = opaque).
    pub fn draw_bitmap(
        &mut self,
        x:       u32,
        y:       u32,
        bitmap:  &[u8],
        bm_width:  u32,
        bm_height: u32,
        fg_r: u8, fg_g: u8, fg_b: u8,
        bg_r: u8, bg_g: u8, bg_b: u8,
    ) {
        for row in 0..bm_height {
            let dst_y = y + row;
            if dst_y >= self.height {
                break;
            }
            for col in 0..bm_width {
                let dst_x = x + col;
                if dst_x >= self.width {
                    break;
                }
                let coverage = bitmap[(row * bm_width + col) as usize];
                let (r, g, b) = blend(coverage, fg_r, fg_g, fg_b, bg_r, bg_g, bg_b);
                let pixel = self.format.pack(r, g, b);
                self.store(self.offset(dst_x, dst_y), pixel);
            }
        }
    }

    /// Scroll the band of `band_height` pixel rows starting at `top` up by
    /// `pixels` rows, filling the vacated rows at its bottom with black.
    /// Pixels outside the band are left alone.
    ///
    /// Uses a row-by-row copy rather than a flat memmove to respect the stride
    /// (which may differ from width × bytes per pixel due to hardware alignment).
    pub fn scroll_up(&mut self, top: u32, band_height: u32, pixels: u32) {
        let band_height = band_height.min(self.height.saturating_sub(top));
        let kept = band_height.saturating_sub(pixels);
        let row_bytes = self.width as usize * self.format.bytes_per_pixel;
        for dst_row in top..top + kept {
            let src_offset = self.offset(0, dst_row + pixels);
            let dst_offset = self.offset(0, dst_row);
            unsafe {
                // SAFETY: both rows lie inside the band, within the mapping, and
                // never overlap because dst is always above src.
                core::ptr::copy_nonoverlapping(self.base.add(src_offset), self.base.add(dst_offset), row_bytes);
            }
        }
        self.fill_rect(0, top + kept, self.width, band_height - kept, 0, 0, 0);
    }

    /// Clear the entire framebuffer to black.
    pub fn clear(&mut self) {
        self.fill_rect(0, 0, self.width, self.height, 0, 0, 0);
    }
}

// ---------------------------------------------------------------------------
// Alpha blending helper (coverage × foreground + (1−coverage) × background)
// ---------------------------------------------------------------------------

/// Blend: `sharpened_coverage/255 × fg + (1 − sharpened_coverage/255) × bg`.
///
/// fontdue outputs linear greyscale coverage (0=transparent, 255=opaque).
/// On a low-DPI framebuffer the mid-grey anti-alias pixels look blurry, so we
/// apply a "screen"-mode sharpening curve before blending:
///
///   sharpened = 2c − c²/255     (equivalent to 1 − (1−c)²)
///
/// This maps:  0→0, 64→112, 128→192, 192→240, 255→255
/// Mid-grey values are pushed toward white, tightening the glyph edge and
/// reducing the blurry halo without eliminating anti-aliasing entirely.
///
/// Uses integer arithmetic only — no floating-point.
#[inline(always)]
fn blend(
    coverage: u8,
    fg_r: u8, fg_g: u8, fg_b: u8,
    bg_r: u8, bg_g: u8, bg_b: u8,
) -> (u8, u8, u8) {
    // Apply sharpening curve: sharpened = 2c − c²/255.
    let c = coverage as u32;
    let alpha = ((2 * c * 255 - c * c) / 255).min(255);
    let inv_alpha = 255 - alpha;

    let r = ((fg_r as u32 * alpha + bg_r as u32 * inv_alpha) / 255) as u8;
    let g = ((fg_g as u32 * alpha + bg_g as u32 * inv_alpha) / 255) as u8;
    let b = ((fg_b as u32 * alpha + bg_b as u32 * inv_alpha) / 255) as u8;

    (r, g, b)
}
