//! Bazzulto.Display — drawing API for applications.
//!
//! Apps draw into a [`surface::Surface`], an RGBA canvas in their own
//! memory, with [`color::Color`] and the [`geometry`] types;
//! [`font_manager::FontManager`] loads and rasterizes TrueType fonts.
//!
//! The framebuffer belongs to `bzdisplayd` (`FramebufferSurface` and
//! `TextRenderer` live there). There is no protocol yet for an app to hand a
//! surface to the display server (bz-3ef), so `Surface` is provisional.
//!
//! Every public item is stable unless its documentation says provisional.
//! Thread safety: all types are plain values.

#![no_std]
#![warn(missing_docs)]

extern crate alloc;

pub mod color;
pub mod font_manager;
pub mod geometry;
pub mod surface;
