// tput — terminal capabilities without terminfo
//
// tput clear | cup ROW COL | cols | lines | bold | sgr0 | setaf N | setab N
//      | el | ed | civis | cnorm | smcup | rmcup | cuu1 | cud1 | cuu N
//      | cud N | hpa COL
//
// setaf and setab take a color 0-255: the 16 colors as 30-37/90-97
// (40-47/100-107), and the rest of the 256 as 38;5;N (48;5;N).
//
// Elsewhere tput looks the capability up in the terminfo database entry of
// $TERM. Bazzulto has one terminal, bzdisplayd, so the strings are written
// here directly: each is one of the escape sequences bzdisplayd understands
// (docs/specs/bzdisplayd-escapes.md), and nothing else is emitted. `cols`
// and `lines` print the window size the terminal reports with TIOCGWINSZ,
// the size bzdisplayd published at start (the same as `stty size`).
//
// Exit status, as ncurses tput: 0 done, 2 usage error (missing or bad
// operand), 4 unknown capability.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use alloc::string::String;
use bazzulto_system::raw;
use coreutils::{args, write_stderr, write_stdout};

// Linux include/uapi/asm-generic/ioctls.h; struct winsize is u16 rows, cols, xpixel, ypixel.
const TIOCGWINSZ: u64 = 0x5413;

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let Some(capability) = arguments.get(1) else { usage() };
    let operands = &arguments[2..];
    let output: String = match (capability.as_str(), operands.len()) {
        ("clear", 0) => String::from("\x1b[H\x1b[2J"),
        ("cup", 2) => {
            // terminfo `cup` takes a zero-based row and column; the CSI
            // sequence is one-based.
            let row = number(&operands[0]);
            let column = number(&operands[1]);
            format!("\x1b[{};{}H", row + 1, column + 1)
        }
        ("cols", 0) => format!("{}\n", window_size()[1]),
        ("lines", 0) => format!("{}\n", window_size()[0]),
        ("bold", 0) => String::from("\x1b[1m"),
        ("sgr0", 0) => String::from("\x1b[m"),
        ("setaf", 1) => format!("\x1b[{}m", color(&operands[0], 30, 90, 38)),
        ("setab", 1) => format!("\x1b[{}m", color(&operands[0], 40, 100, 48)),
        ("el", 0) => String::from("\x1b[K"),
        ("ed", 0) => String::from("\x1b[J"),
        // xterm's terminfo has `cud1=^J`, which on bzdisplayd also returns
        // to the left margin; `ESC[B` keeps the column, as terminfo means.
        ("cuu1", 0) => String::from("\x1b[A"),
        ("cud1", 0) => String::from("\x1b[B"),
        ("cuu", 1) => format!("\x1b[{}A", number(&operands[0])),
        ("cud", 1) => format!("\x1b[{}B", number(&operands[0])),
        // terminfo `hpa` takes a zero-based column, as `cup` does.
        ("hpa", 1) => format!("\x1b[{}G", number(&operands[0]) + 1),
        ("civis", 0) => String::from("\x1b[?25l"),
        ("cnorm", 0) => String::from("\x1b[?25h"),
        ("smcup", 0) => String::from("\x1b[?1049h"),
        ("rmcup", 0) => String::from("\x1b[?1049l"),
        ("clear" | "cols" | "lines" | "bold" | "sgr0" | "el" | "ed" | "civis" | "cnorm"
            | "smcup" | "rmcup" | "cuu1" | "cud1" | "cuu" | "cud" | "hpa" | "cup" | "setaf" | "setab", _) => usage(),
        (other, _) => {
            write_stderr(&format!("tput: unknown terminfo capability '{}'\n", other));
            raw::raw_exit(4)
        }
    };
    write_stdout(&output);
    raw::raw_exit(0)
}

/// The SGR parameters of color `operand` (0-255), as xterm-256color's
/// terminfo `setaf`/`setab`: `normal + n` for 0-7, `bright + n - 8` for
/// 8-15, and `extended;5;n` (`38;5;n`, `48;5;n`) for 16-255.
fn color(operand: &str, normal: u32, bright: u32, extended: u32) -> String {
    match number(operand) {
        value @ 0..=7 => format!("{}", normal + value),
        value @ 8..=15 => format!("{}", bright + value - 8),
        value @ 16..=255 => format!("{};5;{}", extended, value),
        _ => {
            write_stderr(&format!("tput: color '{}' is not 0 to 255\n", operand));
            raw::raw_exit(2)
        }
    }
}

fn number(operand: &str) -> u32 {
    operand.parse().unwrap_or_else(|_| {
        write_stderr(&format!("tput: '{}' is not a number\n", operand));
        raw::raw_exit(2)
    })
}

/// [rows, columns] from the first of stdout, stdin and stderr that answers.
fn window_size() -> [u16; 4] {
    let mut size = [0u16; 4];
    for fd in [1, 0, 2] {
        if raw::raw_ioctl(fd, TIOCGWINSZ, size.as_mut_ptr() as u64) == 0 {
            return size;
        }
    }
    write_stderr("tput: no terminal to ask for its size\n");
    raw::raw_exit(1)
}

fn usage() -> ! {
    write_stderr("usage: tput clear | cup ROW COL | cols | lines | bold | sgr0 | setaf N | setab N | el | ed | civis | cnorm | smcup | rmcup | cuu1 | cud1 | cuu N | cud N | hpa COL\n");
    raw::raw_exit(2)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
