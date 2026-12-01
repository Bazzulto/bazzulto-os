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

    /// The layout of one pixel (`pixel_format.rs`): what `fill_rect` and
    /// `blit` expect their pixels in.
    pub fn format(&self) -> &PixelFormat {
        &self.format
    }

    // -----------------------------------------------------------------------
    // Pixel primitives
    //
    // They take pixels already packed into the framebuffer's layout
    // (`PixelFormat::pack`, `PixelFormat::store`): packing scales each
    // channel with a division, so the callers pack a color once and reuse
    // it, and nothing here converts a color per pixel.
    // -----------------------------------------------------------------------

    /// Byte offset of pixel `(x, y)`.
    #[inline(always)]
    fn offset(&self, x: u32, y: u32) -> usize {
        y as usize * self.stride_bytes + x as usize * self.format.bytes_per_pixel
    }

    /// Fill a rectangle with one packed pixel, clamped to the surface.
    pub fn fill_rect(&mut self, x: u32, y: u32, w: u32, h: u32, pixel: u32) {
        let x_end = (x + w).min(self.width);
        let y_end = (y + h).min(self.height);
        if x >= x_end {
            return;
        }
        let count = (x_end - x) as usize;
        for row in y..y_end {
            let start = self.offset(x, row);
            // SAFETY: the row segment lies inside width x height, inside
            // the mapping. The framebuffer is page aligned and the stride a
            // multiple of the pixel size, so a 32-bit pixel is aligned.
            unsafe {
                let address = self.base.add(start);
                if self.format.bytes_per_pixel == 4 {
                    core::slice::from_raw_parts_mut(address as *mut u32, count).fill(pixel);
                } else {
                    let row_bytes = core::slice::from_raw_parts_mut(address, count * self.format.bytes_per_pixel);
                    for pixel_bytes in row_bytes.chunks_exact_mut(self.format.bytes_per_pixel) {
                        self.format.store(pixel_bytes, pixel);
                    }
                }
            }
        }
    }

    /// Copy an image of `w x h` packed pixels (`h` rows of
    /// `w x bytes per pixel` bytes, as `PixelFormat::store` lays them out)
    /// to `(x, y)`, one row at a time. The caller keeps the image inside the
    /// surface.
    pub fn blit(&mut self, x: u32, y: u32, w: u32, h: u32, image: &[u8]) {
        let row_bytes = w as usize * self.format.bytes_per_pixel;
        debug_assert!(x + w <= self.width && y + h <= self.height && image.len() >= row_bytes * h as usize);
        for row in 0..h {
            let source = &image[row as usize * row_bytes..][..row_bytes];
            // SAFETY: the destination row lies inside the mapping (asserted
            // above) and cannot overlap the heap image.
            unsafe {
                core::ptr::copy_nonoverlapping(source.as_ptr(), self.base.add(self.offset(x, y + row)), row_bytes);
            }
        }
    }

    /// Scroll the band of `band_height` pixel rows starting at `top` up by
    /// `pixels` rows. The vacated rows at its bottom keep their old pixels:
    /// the caller paints them. Pixels outside the band are left alone.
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
    }

    /// Fill the entire framebuffer with one packed pixel.
    pub fn clear(&mut self, pixel: u32) {
        self.fill_rect(0, 0, self.width, self.height, pixel);
    }
}
