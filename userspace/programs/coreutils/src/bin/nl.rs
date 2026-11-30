// POSIX — nl [-b type] [-n format] [-w width] [-s sep] [-v start] [-i incr] [file]
//
// Number lines. -b a numbers every line, t (default) non-empty lines, n
// none, pBRE lines matching the regex. -n ln, rn (default) or rz places the
// number left, right or zero-padded in -w columns (default 6), followed by
// -s (default tab). Logical page sections (\: delimiters) are not handled.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use alloc::vec::Vec;
use bazzulto_system::raw;
use coreutils::regex::Regex;
use coreutils::{args, die, parse_options, read_input, split_lines, write_all, write_error};

const USAGE: &str = "usage: nl [-b a|t|n|pBRE] [-n ln|rn|rz] [-w width] [-s sep] [-v start] [-i incr] [file]";

enum Selection {
    All,
    NonEmpty,
    None,
    Matching(Regex),
}

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (options, operands) = parse_options("nl", &arguments, "b:n:w:s:v:i:", USAGE, 1);
    let mut selection = Selection::NonEmpty;
    let mut format = "rn";
    let mut width = 6usize;
    let mut separator = "\t";
    let mut number: i64 = 1;
    let mut increment: i64 = 1;
    let integer = |value: &str| value.parse::<i64>().unwrap_or_else(|_| die(&format!("nl: invalid number: '{}'\n{}", value, USAGE)));
    for (flag, value) in options {
        match flag {
            'b' => {
                selection = match value {
                    "a" => Selection::All,
                    "t" => Selection::NonEmpty,
                    "n" => Selection::None,
                    _ if value.starts_with('p') => Selection::Matching(
                        Regex::compile(value[1..].as_bytes(), false).unwrap_or_else(|message| die(&format!("nl: {}", message))),
                    ),
                    _ => die(USAGE),
                }
            }
            'n' if ["ln", "rn", "rz"].contains(&value) => format = value,
            'w' => width = integer(value).max(1) as usize,
            's' => separator = value,
            'v' => number = integer(value),
            'i' => increment = integer(value),
            _ => die(USAGE),
        }
    }
    if operands.len() > 1 {
        die(USAGE);
    }
    let path = operands.first().copied().unwrap_or("-");
    let data = read_input(path).unwrap_or_else(|errno| {
        write_error("nl", path, errno);
        raw::raw_exit(1)
    });

    let mut output: Vec<u8> = Vec::new();
    for line in split_lines(&data) {
        let numbered = match &selection {
            Selection::All => true,
            Selection::NonEmpty => !line.is_empty(),
            Selection::None => false,
            Selection::Matching(regex) => regex.find_at(line, 0).is_some(),
        };
        if numbered {
            let text = match format {
                "ln" => format!("{:<width$}{}", number, separator, width = width),
                "rz" => format!("{:0width$}{}", number, separator, width = width),
                _ => format!("{:>width$}{}", number, separator, width = width),
            };
            output.extend_from_slice(text.as_bytes());
            number += increment;
        } else {
            output.extend(core::iter::repeat(b' ').take(width + separator.len()));
        }
        output.extend_from_slice(line);
        output.push(b'\n');
    }
    if let Err(errno) = write_all(1, &output) {
        write_error("nl", "standard output", errno);
        raw::raw_exit(1);
    }
    raw::raw_exit(0)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
