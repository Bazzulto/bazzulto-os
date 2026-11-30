// POSIX — head [-c bytes | -n count] [file...]
//
// Copy the first `count` lines (default 10), or with -c the first `bytes`
// bytes, of each file. "-N" is "-n N".

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use bazzulto_system::raw;
use coreutils::{args, close_input, expand_count_shorthand, open_input, parse_options, read_chunks, write_bytes_stdout, write_error, write_stderr, write_stdout};

const SEEK_CUR: i32 = 1;

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let mut arguments = args();
    expand_count_shorthand(&mut arguments);
    let (options, mut operands) = parse_options("head", &arguments, "c:n:", "usage: head [-c bytes | -n count] [file...]", 1);
    let mut line_count = 10usize;
    let mut count_bytes = false;
    for (flag, value) in options {
        count_bytes = flag == 'c';
        line_count = value.parse::<usize>().unwrap_or_else(|_| {
            let unit = if count_bytes { "bytes" } else { "lines" };
            write_stderr(&format!("head: invalid number of {}: '{}'\n", unit, value));
            raw::raw_exit(1)
        });
    }
    if operands.is_empty() {
        operands.push("-");
    }

    let mut exit_code = 0;
    let mut printed_any = false;
    for path in &operands {
        let fd = match open_input(path) {
            Ok(fd) => fd,
            Err(errno) => {
                write_error("head", path, errno);
                exit_code = 1;
                continue;
            }
        };
        if operands.len() > 1 {
            write_stdout(&format!("{}==> {} <==\n", if printed_any { "\n" } else { "" }, path));
        }
        printed_any = true;
        let mut remaining = line_count;
        let mut unread = 0;
        let result = read_chunks(fd, |chunk| {
            let wanted = if count_bytes {
                let wanted = remaining.min(chunk.len());
                remaining -= wanted;
                wanted
            } else {
                let mut wanted = 0;
                for (index, &byte) in chunk.iter().enumerate() {
                    if remaining == 0 {
                        break;
                    }
                    wanted = index + 1;
                    if byte == b'\n' {
                        remaining -= 1;
                    }
                }
                wanted
            };
            write_bytes_stdout(&chunk[..wanted]);
            unread = chunk.len() - wanted;
            remaining > 0
        });
        // POSIX: leave a seekable input just past the last line printed, for
        // whoever shares the descriptor. A pipe refuses and that is fine.
        raw::raw_seek(fd, -(unread as i64), SEEK_CUR);
        close_input(fd);
        if let Err(errno) = result {
            write_error("head", path, errno);
            exit_code = 1;
        }
    }
    raw::raw_exit(exit_code)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
