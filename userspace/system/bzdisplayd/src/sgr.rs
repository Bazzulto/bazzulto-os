//! SGR (Select Graphic Rendition, `ESC [ <n> ; ... m`) — text colors and
//! attributes.
//!
//! A program changes how the next characters look by writing `ESC[` and a
//! list of numbers separated by `;`, ending in `m`. Each number is one
//! instruction (ECMA-48 §8.3.117; the color numbers are the ones every
//! xterm-compatible terminal uses):
//!
//! | Number | Effect |
//! |---|---|
//! | none, `0` | back to the defaults of the stream (see below) |
//! | `1` / `22` | bold on / off |
//! | `7` / `27` | inverse video on / off |
//! | `30`-`37` | foreground: palette color 0-7 |
//! | `90`-`97` | foreground: palette color 8-15 (the bright ones) |
//! | `39` | foreground: the terminal's default (white) |
//! | `40`-`47` | background: palette color 0-7 |
//! | `100`-`107` | background: palette color 8-15 |
//! | `49` | background: the terminal's default (black) |
//! | `38;5;n` / `48;5;n` | foreground / background: color `n` of the 256 (`indexed_color`) |
//! | `38;2;r;g;b` / `48;2;r;g;b` | foreground / background: that exact RGB color ("true color") |
//!
//! Any other number is ignored. `38` and `48` take the fields after them
//! as their arguments, as xterm does: `5` and one number, or `2` and three.
//! Arguments missing or out of range (above 255) make the color
//! instruction do nothing, and an unknown kind after `38`/`48` is dropped
//! with it. Only the `;` form is understood; in the `:` form of ITU T.416
//! (`38:2::r:g:b`) the whole field is not a number and is skipped.
//!
//! # The stream default: stderr is red
//!
//! bzdisplayd reads two pipes, the stdout and the stderr of the programs
//! on screen, and keeps one `Attributes` for each. They differ in one
//! thing: text on the stderr pipe whose program chose no foreground is red.
//! `Ink::StreamDefault` is that "no choice": white on stdout, red on
//! stderr. Any explicit foreground (`30`-`37`, `90`-`97`, `38;...`, or
//! `39`, the terminal's white) wins until the next `0`, which brings the
//! stream default back.
//!
//! This file is pure (no system calls), so the host tests in
//! `bzdisplayd-tests` include it directly.

/// 24-bit RGB colour.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
}

impl Color {
    pub const BLACK: Color = Color { r: 0, g: 0, b: 0 };
    pub const WHITE: Color = Color { r: 255, g: 255, b: 255 };
}

/// The 16-color palette, indexed by the SGR color number minus 30 (or 40;
/// minus 90 or 100 plus 8 for the bright half). The values are xterm's
/// defaults (xterm `charproc.c`, `XtNcolor0`..`XtNcolor15`).
pub const PALETTE: [Color; 16] = [
    Color { r: 0, g: 0, b: 0 },       // 0 black
    Color { r: 205, g: 0, b: 0 },     // 1 red
    Color { r: 0, g: 205, b: 0 },     // 2 green
    Color { r: 205, g: 205, b: 0 },   // 3 yellow
    Color { r: 0, g: 0, b: 238 },     // 4 blue
    Color { r: 205, g: 0, b: 205 },   // 5 magenta
    Color { r: 0, g: 205, b: 205 },   // 6 cyan
    Color { r: 229, g: 229, b: 229 }, // 7 white
    Color { r: 127, g: 127, b: 127 }, // 8 bright black (gray)
    Color { r: 255, g: 0, b: 0 },     // 9 bright red
    Color { r: 0, g: 255, b: 0 },     // 10 bright green
    Color { r: 255, g: 255, b: 0 },   // 11 bright yellow
    Color { r: 92, g: 92, b: 255 },   // 12 bright blue
    Color { r: 255, g: 0, b: 255 },   // 13 bright magenta
    Color { r: 0, g: 255, b: 255 },   // 14 bright cyan
    Color { r: 255, g: 255, b: 255 }, // 15 bright white
];

/// Color `index` of xterm's 256 (xterm `256colres.h`): 0-15 are `PALETTE`;
/// 16-231 a 6 x 6 x 6 cube, `16 + 36 r + 6 g + b`, each step one of the
/// levels 0, 95, 135, 175, 215, 255; 232-255 a gray ramp from 8 to 238 in
/// steps of 10.
pub fn indexed_color(index: u8) -> Color {
    const CUBE_LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    match index {
        0..=15 => PALETTE[index as usize],
        16..=231 => {
            let cube = index - 16;
            Color {
                r: CUBE_LEVELS[(cube / 36) as usize],
                g: CUBE_LEVELS[(cube / 6 % 6) as usize],
                b: CUBE_LEVELS[(cube % 6) as usize],
            }
        }
        _ => {
            let level = 8 + 10 * (index - 232);
            Color { r: level, g: level, b: level }
        }
    }
}

/// The terminal's own colors, `39` and `49`.
pub const DEFAULT_FOREGROUND: Color = Color::WHITE;
pub const DEFAULT_BACKGROUND: Color = Color::BLACK;

/// The foreground of text on the stderr pipe whose program chose none:
/// palette red.
pub const STDERR_FOREGROUND: Color = PALETTE[1];

/// Where a foreground or background color comes from.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ink {
    /// Nothing chosen since the last reset: the stream's default.
    StreamDefault,
    /// `39` / `49`: the terminal's default, whatever the stream.
    TerminalDefault,
    /// One of the 256 indexed colors (`indexed_color`); `30`-`37` and the
    /// other 16-color forms give 0-15.
    Palette(u8),
    /// `38;2;r;g;b` / `48;2;r;g;b`: an exact color.
    Rgb(Color),
}

impl Ink {
    fn resolve(self, stream_default: Color, terminal_default: Color) -> Color {
        match self {
            Ink::StreamDefault => stream_default,
            Ink::TerminalDefault => terminal_default,
            Ink::Palette(index) => indexed_color(index),
            Ink::Rgb(color) => color,
        }
    }
}

/// What the next characters of one stream look like.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Attributes {
    pub foreground: Ink,
    pub background: Ink,
    pub bold: bool,
    pub inverse: bool,
}

impl Attributes {
    /// The state after `ESC[0m`, and at start.
    pub const RESET: Attributes = Attributes {
        foreground: Ink::StreamDefault,
        background: Ink::StreamDefault,
        bold: false,
        inverse: false,
    };

    /// Apply the parameters of one `ESC[...m` (the bytes between `[` and
    /// `m`), left to right.
    pub fn apply(&mut self, parameters: &[u8]) {
        let mut fields = parameters.split(|&byte| byte == b';');
        while let Some(field) = fields.next() {
            // An empty field is 0 (ECMA-48 §5.4.2: a missing parameter has
            // its default value). A field that is not a number is skipped.
            let Some(number) = parse_field(field) else { continue };
            match number {
                38 | 48 => {
                    let Some(ink) = extended_color(&mut fields) else { continue };
                    if number == 38 { self.foreground = ink } else { self.background = ink }
                }
                0 => *self = Attributes::RESET,
                1 => self.bold = true,
                22 => self.bold = false,
                7 => self.inverse = true,
                27 => self.inverse = false,
                30..=37 => self.foreground = Ink::Palette((number - 30) as u8),
                90..=97 => self.foreground = Ink::Palette((number - 90 + 8) as u8),
                39 => self.foreground = Ink::TerminalDefault,
                40..=47 => self.background = Ink::Palette((number - 40) as u8),
                100..=107 => self.background = Ink::Palette((number - 100 + 8) as u8),
                49 => self.background = Ink::TerminalDefault,
                _ => {}
            }
        }
    }

    /// The `(foreground, background)` to draw with, on a stream whose
    /// default foreground is `stream_foreground`. Inverse video swaps them.
    pub fn colors(&self, stream_foreground: Color) -> (Color, Color) {
        let foreground = self.foreground.resolve(stream_foreground, DEFAULT_FOREGROUND);
        let background = self.erase_background();
        if self.inverse { (background, foreground) } else { (foreground, background) }
    }

    /// The color erased cells take (`ESC[K`, `ESC[2J`, a line scrolled in):
    /// the background chosen with SGR, as xterm's background color erase
    /// (BCE) does. Inverse video does not swap it: an erased cell has no
    /// character for a foreground to belong to.
    pub fn erase_background(&self) -> Color {
        self.background.resolve(DEFAULT_BACKGROUND, DEFAULT_BACKGROUND)
    }
}

/// The arguments of `38` or `48`, taken from `fields`: `5;n` or `2;r;g;b`.
/// All the arguments of the kind are taken even when one is bad, so none
/// is read as an instruction of its own; the result is then `None`.
fn extended_color<'a>(fields: &mut impl Iterator<Item = &'a [u8]>) -> Option<Ink> {
    let mut next = || fields.next().and_then(parse_field).filter(|&value| value <= 255).map(|value| value as u8);
    match next() {
        Some(5) => next().map(Ink::Palette),
        Some(2) => {
            let (r, g, b) = (next(), next(), next());
            Some(Ink::Rgb(Color { r: r?, g: g?, b: b? }))
        }
        _ => None,
    }
}

/// A decimal field; empty is 0, anything else that is not all digits is
/// `None`. Saturates instead of overflowing.
fn parse_field(field: &[u8]) -> Option<u32> {
    let mut value: u32 = 0;
    for &byte in field {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.saturating_mul(10).saturating_add((byte - b'0') as u32);
    }
    Some(value)
}
