//! Colors.

/// An 8-bit-per-channel RGBA color; `a` 255 is opaque. Stability: stable.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Color {
    /// Red.
    pub r: u8,
    /// Green.
    pub g: u8,
    /// Blue.
    pub b: u8,
    /// Alpha (opacity).
    pub a: u8,
}

impl Color {
    /// An opaque color. Stability: stable.
    pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
        Color { r, g, b, a: 255 }
    }

    /// A color with alpha. Stability: stable.
    pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> Color {
        Color { r, g, b, a }
    }

    /// Black.
    pub const BLACK: Color = Color::rgb(0, 0, 0);
    /// White.
    pub const WHITE: Color = Color::rgb(255, 255, 255);
    /// Fully transparent black.
    pub const TRANSPARENT: Color = Color::rgba(0, 0, 0, 0);
    /// Red.
    pub const RED: Color = Color::rgb(255, 0, 0);
    /// Green.
    pub const GREEN: Color = Color::rgb(0, 255, 0);
    /// Blue.
    pub const BLUE: Color = Color::rgb(0, 0, 255);
    /// Mid gray.
    pub const GRAY: Color = Color::rgb(128, 128, 128);
    /// Light gray.
    pub const LIGHT_GRAY: Color = Color::rgb(200, 200, 200);
    /// Dark gray.
    pub const DARK_GRAY: Color = Color::rgb(64, 64, 64);
    /// Cyan.
    pub const CYAN: Color = Color::rgb(0, 255, 255);
    /// Yellow.
    pub const YELLOW: Color = Color::rgb(255, 255, 0);
    /// Magenta.
    pub const MAGENTA: Color = Color::rgb(255, 0, 255);
}

/// A floating-point RGBA color, channels in 0.0..=1.0, for blending.
///
/// Stability: stable.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ColorF {
    /// Red.
    pub r: f32,
    /// Green.
    pub g: f32,
    /// Blue.
    pub b: f32,
    /// Alpha.
    pub a: f32,
}

impl ColorF {
    /// A color from its channels. Stability: stable.
    pub const fn new(r: f32, g: f32, b: f32, a: f32) -> ColorF {
        ColorF { r, g, b, a }
    }
}

impl From<Color> for ColorF {
    fn from(color: Color) -> ColorF {
        ColorF {
            r: color.r as f32 / 255.0,
            g: color.g as f32 / 255.0,
            b: color.b as f32 / 255.0,
            a: color.a as f32 / 255.0,
        }
    }
}
