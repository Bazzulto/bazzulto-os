// POSIX — sleep time
//
// `time` is a decimal number of seconds, optionally with a fraction and an
// s, m, h or d suffix (sleep 0.5, sleep 2m).

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use bazzulto_system::raw;
use coreutils::{args, die, write_stderr};

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    if arguments.len() != 2 {
        die("usage: sleep time");
    }
    let nanoseconds = parse_interval(&arguments[1]).unwrap_or_else(|| {
        write_stderr(&format!("sleep: invalid time interval '{}'\n", arguments[1]));
        raw::raw_exit(1)
    });
    // nanosleep takes a pointer to two u64s: seconds, nanoseconds.
    let timespec = [(nanoseconds / 1_000_000_000) as u64, (nanoseconds % 1_000_000_000) as u64];
    raw::raw_nanosleep(timespec.as_ptr());
    raw::raw_exit(0)
}

fn parse_interval(text: &str) -> Option<u128> {
    let (number, unit) = match text.as_bytes().last()? {
        b's' => (&text[..text.len() - 1], 1),
        b'm' => (&text[..text.len() - 1], 60),
        b'h' => (&text[..text.len() - 1], 3600),
        b'd' => (&text[..text.len() - 1], 86400),
        _ => (text, 1),
    };
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    if whole.is_empty() && fraction.is_empty() || !(whole.bytes().chain(fraction.bytes())).all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let mut nanoseconds = if whole.is_empty() { 0 } else { whole.parse::<u128>().ok()? * 1_000_000_000 };
    let mut scale = 100_000_000u128;
    for digit in fraction.bytes().take(9) {
        nanoseconds += (digit - b'0') as u128 * scale;
        scale /= 10;
    }
    nanoseconds.checked_mul(unit)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
