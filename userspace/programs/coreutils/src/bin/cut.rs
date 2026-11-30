// POSIX — cut -f list [-d delimiter] [file...]
//
// Print the selected delimiter-separated fields of each line (the delimiter
// is a tab by default). `list` is comma-separated numbers and ranges:
// N, N-M, N-, -M. A line without the delimiter is printed whole.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use alloc::vec::Vec;
use bazzulto_system::raw;
use coreutils::{args, die, parse_options, read_input, split_lines, write_bytes_stdout, write_error, write_stderr};

const USAGE: &str = "usage: cut -f list [-d delimiter] [file...]";

fn invalid_list(list: &str) -> ! {
    write_stderr(&format!("cut: invalid field list '{}'\n", list));
    raw::raw_exit(1)
}

/// Inclusive 1-based field ranges.
fn parse_list(list: &str) -> Vec<(usize, usize)> {
    let number = |text: &str, default: Option<usize>| match (text, default) {
        ("", Some(default)) => default,
        _ => text.parse::<usize>().ok().filter(|value| *value > 0).unwrap_or_else(|| invalid_list(list)),
    };
    list.split(|separator| separator == ',' || separator == ' ')
        .map(|item| match item.split_once('-') {
            Some(("", "")) => invalid_list(list),
            Some((first, last)) => {
                let range = (number(first, Some(1)), number(last, Some(usize::MAX)));
                if range.0 > range.1 {
                    invalid_list(list);
                }
                range
            }
            None => (number(item, None), number(item, None)),
        })
        .collect()
}

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (options, mut operands) = parse_options("cut", &arguments, "d:f:", USAGE, 1);
    let mut delimiter = b'\t';
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for (flag, value) in options {
        if flag == 'f' {
            ranges = parse_list(value);
        } else if value.len() == 1 {
            delimiter = value.as_bytes()[0];
        } else {
            die("cut: the delimiter must be a single byte");
        }
    }
    if ranges.is_empty() {
        die(USAGE);
    }
    if operands.is_empty() {
        operands.push("-");
    }

    let mut exit_code = 0;
    for path in operands {
        let data = match read_input(path) {
            Ok(data) => data,
            Err(errno) => {
                write_error("cut", path, errno);
                exit_code = 1;
                continue;
            }
        };
        let mut output: Vec<u8> = Vec::new();
        for line in split_lines(&data) {
            if !line.contains(&delimiter) {
                output.extend_from_slice(line);
            } else {
                let selected = line
                    .split(|&byte| byte == delimiter)
                    .enumerate()
                    .filter(|(index, _)| ranges.iter().any(|&(first, last)| (first..=last).contains(&(index + 1))))
                    .map(|(_, field)| field);
                for (position, field) in selected.enumerate() {
                    if position > 0 {
                        output.push(delimiter);
                    }
                    output.extend_from_slice(field);
                }
            }
            output.push(b'\n');
        }
        write_bytes_stdout(&output);
    }
    raw::raw_exit(exit_code)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
