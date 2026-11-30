//! Console text I/O on the standard descriptors, with ANSI escape helpers.
//!
//! Output goes to fd 1 (or fd 2 for the `_err` variants). Text is written
//! with [`crate::name_bytes::encode_name_text`], so bytes decoded from
//! non-UTF-8 input come back out unchanged. Write errors are ignored, like
//! `print!`; use `bazzulto_io::Stream` to see them.
//!
//! `bzdisplayd` understands only some escape sequences (see CLAUDE.md,
//! "Display escape sequences"); it drops the color ones.
//!
//! Thread safety: every function is safe from any thread; output of
//! concurrent calls may interleave.

use alloc::string::String;
use alloc::vec::Vec;
use crate::name_bytes::{decode_name_bytes, encode_name_text};
use crate::raw;

/// ANSI terminal colors. Stability: stable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Color {
    /// Black.
    Black,
    /// Red.
    Red,
    /// Green.
    Green,
    /// Yellow.
    Yellow,
    /// Blue.
    Blue,
    /// Magenta.
    Magenta,
    /// Cyan.
    Cyan,
    /// White.
    White,
    /// Bright black.
    BrightBlack,
    /// Bright red.
    BrightRed,
    /// Bright green.
    BrightGreen,
    /// Bright yellow.
    BrightYellow,
    /// Bright blue.
    BrightBlue,
    /// Bright magenta.
    BrightMagenta,
    /// Bright cyan.
    BrightCyan,
    /// Bright white.
    BrightWhite,
}

impl Color {
    fn foreground_code(self) -> u16 {
        match self {
            Color::Black => 30,
            Color::Red => 31,
            Color::Green => 32,
            Color::Yellow => 33,
            Color::Blue => 34,
            Color::Magenta => 35,
            Color::Cyan => 36,
            Color::White => 37,
            Color::BrightBlack => 90,
            Color::BrightRed => 91,
            Color::BrightGreen => 92,
            Color::BrightYellow => 93,
            Color::BrightBlue => 94,
            Color::BrightMagenta => 95,
            Color::BrightCyan => 96,
            Color::BrightWhite => 97,
        }
    }
}

fn write_all(fd: i32, mut data: &[u8]) {
    while !data.is_empty() {
        let written = raw::raw_write(fd, data.as_ptr(), data.len());
        if written <= 0 {
            return;
        }
        data = &data[written as usize..];
    }
}

fn write_text(fd: i32, text: &str) {
    write_all(fd, &encode_name_text(text));
}

fn write_csi(parameters: &[u16], final_byte: u8) {
    let mut sequence = Vec::from(&b"\x1b["[..]);
    for (index, value) in parameters.iter().enumerate() {
        if index > 0 {
            sequence.push(b';');
        }
        sequence.extend_from_slice(alloc::format!("{}", value).as_bytes());
    }
    sequence.push(final_byte);
    write_all(1, &sequence);
}

/// TIOCGWINSZ (Linux `asm-generic/ioctls.h`).
const TIOCGWINSZ: u64 = 0x5413;

/// Console operations.
///
/// Stability: stable.
pub struct Console;

impl Console {
    /// Write `text` to standard output. Stability: stable.
    pub fn write(text: &str) {
        write_text(1, text);
    }

    /// Write `text` and a newline to standard output. Stability: stable.
    pub fn writeln(text: &str) {
        write_text(1, text);
        write_all(1, b"\n");
    }

    /// Write `text` to standard error. Stability: stable.
    pub fn write_err(text: &str) {
        write_text(2, text);
    }

    /// Write `text` and a newline to standard error. Stability: stable.
    pub fn writeln_err(text: &str) {
        write_text(2, text);
        write_all(2, b"\n");
    }

    /// Read one line from standard input, without the `\n`.
    ///
    /// Returns `None` at end of input (or on a read error) before any byte
    /// of the line; a last line without `\n` is returned. Bytes that are not
    /// UTF-8 are decoded with `name_bytes`. Stability: stable.
    pub fn read_line() -> Option<String> {
        let mut line = Vec::new();
        let mut byte = 0u8;
        loop {
            if raw::raw_read(0, &mut byte, 1) <= 0 {
                if line.is_empty() {
                    return None;
                }
                break;
            }
            if byte == b'\n' {
                break;
            }
            line.push(byte);
        }
        Some(decode_name_bytes(&line))
    }

    /// Read one character from standard input, blocking.
    ///
    /// A UTF-8 sequence is read whole; a byte that does not start or finish
    /// one comes back as its `name_bytes` code point (U+10FF00 + byte).
    /// Returns `None` at end of input or on a read error. Stability: stable.
    pub fn read_char() -> Option<char> {
        let mut bytes = [0u8; 4];
        if raw::raw_read(0, bytes.as_mut_ptr(), 1) <= 0 {
            return None;
        }
        let length = match bytes[0] {
            0xC2..=0xDF => 2,
            0xE0..=0xEF => 3,
            0xF0..=0xF4 => 4,
            _ => 1,
        };
        let mut filled = 1;
        while filled < length {
            if raw::raw_read(0, bytes[filled..].as_mut_ptr(), 1) <= 0 {
                break;
            }
            filled += 1;
        }
        // ponytail: a malformed sequence yields only its first character;
        // the bytes read after it are dropped.
        decode_name_bytes(&bytes[..filled]).chars().next()
    }

    /// Set the foreground color. Stability: stable.
    pub fn set_foreground(color: Color) {
        write_csi(&[color.foreground_code()], b'm');
    }

    /// Set the background color. Stability: stable.
    pub fn set_background(color: Color) {
        write_csi(&[color.foreground_code() + 10], b'm');
    }

    /// Reset colors and attributes. Stability: stable.
    pub fn reset_color() {
        write_all(1, b"\x1b[0m");
    }

    /// Clear the screen and move the cursor home. Stability: stable.
    pub fn clear() {
        write_all(1, b"\x1b[2J\x1b[H");
    }

    /// Move the cursor to column `x`, row `y` (both 1-based).
    ///
    /// Stability: stable.
    pub fn set_cursor(x: u16, y: u16) {
        write_csi(&[y, x], b'H');
    }

    /// Hide the cursor. Stability: stable.
    pub fn hide_cursor() {
        write_all(1, b"\x1b[?25l");
    }

    /// Show the cursor. Stability: stable.
    pub fn show_cursor() {
        write_all(1, b"\x1b[?25h");
    }

    /// Move the cursor to the start of the line. Stability: stable.
    pub fn carriage_return() {
        write_all(1, b"\r");
    }

    /// Text size of the terminal behind standard output, `(columns, rows)`.
    ///
    /// `None` when the kernel reports no size. Stability: stable.
    pub fn size() -> Option<(u16, u16)> {
        let mut window = [0u16; 4];
        if raw::raw_ioctl(1, TIOCGWINSZ, window.as_mut_ptr() as u64) < 0 || window[1] == 0 {
            return None;
        }
        Some((window[1], window[0]))
    }

    /// Columns of the terminal; see [`Console::size`]. Stability: stable.
    pub fn width() -> Option<u16> {
        Self::size().map(|(columns, _)| columns)
    }

    /// Rows of the terminal; see [`Console::size`]. Stability: stable.
    pub fn height() -> Option<u16> {
        Self::size().map(|(_, rows)| rows)
    }

    /// Whether `fd` is the kernel terminal (`tcgetattr` succeeds on it).
    ///
    /// The pipes that connect programs to `bzdisplayd` are not terminals,
    /// so this is false for an interactive program's fd 1.
    /// Stability: stable.
    pub fn is_tty(fd: i32) -> bool {
        let mut termios = [0u8; 48];
        raw::raw_tcgetattr(fd, termios.as_mut_ptr()) >= 0
    }
}
