// POSIX — strings
//
// strings [-n length] [-t d|o|x] [file...]
// Print each run of at least `length` (default 4) printable characters.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::raw;
use coreutils::{args, die, read_input, write_error, write_stdout};

const USAGE: &str = "usage: strings [-n length] [-t d|o|x] [file...]";

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let mut minimum_length = 4usize;
    let mut offset_base: Option<char> = None;
    let mut files: Vec<&str> = Vec::new();

    let mut index = 1;
    while index < arguments.len() {
        let argument = arguments[index].as_str();
        index += 1;
        match argument {
            "-n" | "-t" => {
                if index == arguments.len() {
                    die(USAGE);
                }
                let value = arguments[index].as_str();
                index += 1;
                if argument == "-n" {
                    minimum_length = value.parse::<usize>().ok().filter(|length| *length > 0).unwrap_or_else(|| die(USAGE));
                } else {
                    offset_base = match value {
                        "d" => Some('d'),
                        "o" => Some('o'),
                        "x" => Some('x'),
                        _ => die(USAGE),
                    };
                }
            }
            other if other.len() > 1 && other.starts_with('-') => die(USAGE),
            other => files.push(other),
        }
    }
    if files.is_empty() {
        files.push("-");
    }

    let mut exit_code = 0;
    for path in files {
        let data = match read_input(path) {
            Ok(data) => data,
            Err(errno) => {
                write_error("strings", path, errno);
                exit_code = 1;
                continue;
            }
        };
        let mut output = String::new();
        let mut run_start = 0usize;
        // One extra iteration with a non-printable sentinel flushes the last run.
        for position in 0..=data.len() {
            let printable = data.get(position).map_or(false, |&byte| byte == b'\t' || (0x20..=0x7E).contains(&byte));
            if printable {
                continue;
            }
            if position - run_start >= minimum_length {
                match offset_base {
                    Some('d') => output.push_str(&format!("{:7} ", run_start)),
                    Some('o') => output.push_str(&format!("{:7o} ", run_start)),
                    Some(_) => output.push_str(&format!("{:7x} ", run_start)),
                    None => {}
                }
                output.extend(data[run_start..position].iter().map(|&byte| byte as char));
                output.push('\n');
            }
            run_start = position + 1;
            if output.len() > 4096 {
                write_stdout(&output);
                output.clear();
            }
        }
        write_stdout(&output);
    }
    raw::raw_exit(exit_code)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
