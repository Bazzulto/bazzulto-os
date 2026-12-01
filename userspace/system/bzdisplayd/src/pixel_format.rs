//! PixelFormat — how one pixel of the framebuffer is laid out in memory.
//!
//! The kernel passes on what Limine reported (Limine protocol,
//! "Framebuffer Feature", `struct limine_framebuffer`): bits per pixel,
//! and for each of red, green and blue a mask size (how many bits the
//! channel has) and a mask shift (where its lowest bit is). A pixel is the
//! little-endian integer of `bpp / 8` bytes made of the three channels:
//!
//! ```text
//! 32 bpp, 8:8:8 at 16/8/0 (QEMU ramfb, most UEFI GOP modes)
//!   byte:    0        1        2        3
//!          blue     green     red    (unused)
//! 16 bpp, 5:6:5 at 11/5/0
//!   bit:  15....11 10.....5 4.....0
//!            red     green    blue
//! ```
//!
//! Colors inside bzdisplayd are 8 bits per channel. `pack` scales each
//! channel to its mask size (255 becomes the channel's all-ones value), so
//! white is white and black is black in every format.
//!
//! Supported: 16, 24 and 32 bpp, each channel 1 to 16 bits, all inside the
//! pixel and not overlapping. Anything else is refused by `new` with a
//! reason, which bzdisplayd prints before it exits: drawing with a wrong
//! layout would only put garbage on the screen.
//!
//! This file is pure (no system calls), so the host tests in
//! `bzdisplayd-tests` include it directly.

/// One color channel: `size` bits starting at bit `shift`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Channel {
    pub size: u32,
    pub shift: u32,
}

impl Channel {
    /// Decode the kernel's `sys_framebuffer_map` word for a channel:
    /// bits 15:8 are the mask size, bits 7:0 the shift.
    pub fn from_descriptor(word: u64) -> Channel {
        Channel { size: ((word >> 8) & 0xFF) as u32, shift: (word & 0xFF) as u32 }
    }

    fn mask(self) -> u32 {
        ((1u64 << self.size) - 1) as u32
    }

    /// An 8-bit value scaled to this channel, rounded to nearest, in place.
    fn place(self, value: u8) -> u32 {
        let maximum = self.mask();
        ((value as u32 * maximum + 127) / 255) << self.shift
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct PixelFormat {
    pub bytes_per_pixel: usize,
    pub red: Channel,
    pub green: Channel,
    pub blue: Channel,
}

impl PixelFormat {
    /// Check a layout and accept it, or say why it cannot be drawn on.
    pub fn new(bits_per_pixel: u32, red: Channel, green: Channel, blue: Channel)
        -> Result<PixelFormat, &'static str>
    {
        if !matches!(bits_per_pixel, 16 | 24 | 32) {
            return Err("only 16, 24 and 32 bits per pixel are supported");
        }
        let mut used: u32 = 0;
        for channel in [red, green, blue] {
            if channel.size == 0 || channel.size > 16 {
                return Err("a color channel is not 1 to 16 bits wide");
            }
            if channel.shift + channel.size > bits_per_pixel {
                return Err("a color channel lies outside the pixel");
            }
            let bits = channel.mask() << channel.shift;
            if used & bits != 0 {
                return Err("two color channels overlap");
            }
            used |= bits;
        }
        Ok(PixelFormat { bytes_per_pixel: (bits_per_pixel / 8) as usize, red, green, blue })
    }

    /// The pixel value for an 8-bit-per-channel color. Its low
    /// `bytes_per_pixel` bytes, little-endian, are what goes in memory.
    pub fn pack(&self, r: u8, g: u8, b: u8) -> u32 {
        self.red.place(r) | self.green.place(g) | self.blue.place(b)
    }

    /// Write a packed pixel into `bytes` (exactly `bytes_per_pixel` long),
    /// little-endian: the bytes as they go in memory.
    pub fn store(&self, bytes: &mut [u8], pixel: u32) {
        bytes.copy_from_slice(&pixel.to_le_bytes()[..self.bytes_per_pixel]);
    }
}
