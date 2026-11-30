// basename — return non-directory portion of a pathname
//
// POSIX.1-2024 specification:
// https://pubs.opengroup.org/onlinepubs/9799919799.2024edition/utilities/basename.html
//
// Synopsis:
//   basename string [suffix]
//   basename -a [-s suffix] string...      (GNU: every operand is a string)
//   basename -s suffix string...
//
// Algorithm (POSIX §steps 1–6):
//   1. Null string → unspecified; we return '.'.
//   2. "//" → implementation-defined; we process normally (steps 3–6).
//   3. All slashes → return "/".
//   4. Strip trailing slashes.
//   5. Strip up to and including the last remaining slash.
//   6. Strip suffix if present, not identical to the whole string, and is a suffix.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::string::String;
use bazzulto_system::raw;
use coreutils::{args, parse_options, write_stderr, write_stdout};

const USAGE: &str = "usage: basename string [suffix] | basename [-a] [-s suffix] string...";

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (options, operands) = parse_options("basename", &arguments, "as:", USAGE, 1);
    let mut suffix: Option<&str> = None;
    let mut every_operand = false;
    for (flag, value) in options {
        if flag == 's' {
            suffix = Some(value);
        }
        every_operand = true;
    }
    if operands.is_empty() || (!every_operand && operands.len() > 2) {
        write_stderr(if operands.is_empty() { "basename: missing operand\n" } else { "basename: extra operand\n" });
        write_stderr(USAGE);
        write_stderr("\n");
        raw::raw_exit(1);
    }
    let strings = if every_operand {
        &operands[..]
    } else {
        suffix = operands.get(1).copied();
        &operands[..1]
    };
    for input in strings {
        write_stdout(&basename(input, suffix));
        write_stdout("\n");
    }
    raw::raw_exit(0)
}

fn basename<'a>(input: &'a str, suffix: Option<&'a str>) -> String {
    // Step 1: null string → return '.' (implementation choice).
    if input.is_empty() {
        return String::from(".");
    }

    // Step 2: "//" → implementation-defined. We process normally (fall through).

    // Step 3: string consists entirely of slashes → return "/".
    if input.bytes().all(|b| b == b'/') {
        return String::from("/");
    }

    // Step 4: remove trailing slashes.
    let trimmed = input.trim_end_matches('/');

    // Step 5: remove everything up to and including the last slash.
    let after_last_slash = match trimmed.rfind('/') {
        Some(pos) => &trimmed[pos + 1..],
        None => trimmed,
    };

    // Step 6: remove suffix if present, not identical to the whole remaining
    // string, and is a suffix of the remaining string.
    let result = match suffix {
        Some(s) if !s.is_empty() && after_last_slash != s && after_last_slash.ends_with(s) => {
            &after_last_slash[..after_last_slash.len() - s.len()]
        }
        _ => after_last_slash,
    };

    String::from(result)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
