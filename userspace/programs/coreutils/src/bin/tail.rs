// POSIX — tail [-n [+]count] [file]
//
// Copy the last `count` lines (default 10) of the file, or the lines from
// line `count` on with "+count". "-N" is "-n N".

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use bazzulto_system::raw;
use coreutils::{args, die, expand_count_shorthand, parse_options, read_input, split_lines, write_bytes_stdout, write_error, write_stderr};

const USAGE: &str = "usage: tail [-n [+]count] [file]";

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let mut arguments = args();
    expand_count_shorthand(&mut arguments);
    let (options, operands) = parse_options("tail", &arguments, "n:", USAGE, 1);
    let mut line_count = 10usize;
    let mut from_start = false;
    for (_, value) in options {
        from_start = value.starts_with('+');
        line_count = value.trim_start_matches(|sign| sign == '+' || sign == '-').parse::<usize>().unwrap_or_else(|_| {
            write_stderr(&format!("tail: invalid number of lines: '{}'\n", value));
            raw::raw_exit(1)
        });
    }
    if operands.len() > 1 {
        die(USAGE);
    }
    let path = operands.first().copied().unwrap_or("-");
    let data = read_input(path).unwrap_or_else(|errno| {
        write_error("tail", path, errno);
        raw::raw_exit(1)
    });
    let lines = split_lines(&data);
    let skipped = if from_start { line_count.saturating_sub(1).min(lines.len()) } else { lines.len().saturating_sub(line_count) };
    // Each skipped line is followed by its newline.
    let offset: usize = lines[..skipped].iter().map(|line| line.len() + 1).sum();
    write_bytes_stdout(&data[offset.min(data.len())..]);
    raw::raw_exit(0)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
