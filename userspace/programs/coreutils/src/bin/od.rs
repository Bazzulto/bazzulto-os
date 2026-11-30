// POSIX — od
//
// od [-A x|d|o|n] [-N count] [-cdox] [file...]
//   -o  two-byte octal words (default)     -x  two-byte hexadecimal words
//   -d  two-byte unsigned decimal words    -c  characters
// Repeated lines are replaced by a single "*".

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::raw;
use coreutils::{args, close_input, die, open_input, read_chunks, write_error, write_stderr, write_stdout};

const USAGE: &str = "usage: od [-A x|d|o|n] [-N count] [-cdox] [file...]";
const BYTES_PER_LINE: usize = 16;

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let mut address_base = 'o';
    let mut byte_limit: Option<usize> = None;
    let mut formats: Vec<char> = Vec::new();
    let mut files: Vec<&str> = Vec::new();

    let mut index = 1;
    while index < arguments.len() {
        let argument = arguments[index].as_str();
        index += 1;
        if argument.starts_with("-A") || argument.starts_with("-N") {
            // The value is either attached ("-Ax") or the next argument.
            let value = if argument.len() > 2 {
                &argument[2..]
            } else if index < arguments.len() {
                index += 1;
                arguments[index - 1].as_str()
            } else {
                die(USAGE)
            };
            if argument.starts_with("-A") {
                address_base = match value {
                    "x" => 'x',
                    "d" => 'd',
                    "o" => 'o',
                    "n" => 'n',
                    _ => die(USAGE),
                };
            } else {
                byte_limit = Some(value.parse::<usize>().unwrap_or_else(|_| die(USAGE)));
            }
        } else if argument.len() > 1 && argument.starts_with('-') {
            for flag in argument[1..].chars() {
                if !"cdox".contains(flag) {
                    write_stderr(&format!("od: invalid option -- '{}'\n", flag));
                    die(USAGE);
                }
                formats.push(flag);
            }
        } else {
            files.push(argument);
        }
    }
    if formats.is_empty() {
        formats.push('o');
    }

    let mut data: Vec<u8> = Vec::new();
    let mut exit_code = 0;
    if files.is_empty() {
        files.push("-");
    }
    let limit = byte_limit.unwrap_or(usize::MAX);
    for path in files {
        if data.len() == limit {
            break;
        }
        // Stop reading at the limit: the input may be endless.
        let result = open_input(path).and_then(|fd| {
            let result = read_chunks(fd, |chunk| {
                data.extend_from_slice(&chunk[..chunk.len().min(limit - data.len())]);
                data.len() < limit
            });
            close_input(fd);
            result
        });
        if let Err(errno) = result {
            write_error("od", path, errno);
            exit_code = 1;
        }
    }

    let mut output = String::new();
    let mut previous_chunk: Option<&[u8]> = None;
    let mut collapsing = false;
    for (line_index, chunk) in data.chunks(BYTES_PER_LINE).enumerate() {
        if chunk.len() == BYTES_PER_LINE && previous_chunk == Some(chunk) {
            if !collapsing {
                output.push_str("*\n");
                collapsing = true;
            }
            continue;
        }
        collapsing = false;
        previous_chunk = Some(chunk);
        let address = format_address(address_base, line_index * BYTES_PER_LINE);
        for (row, format) in formats.iter().enumerate() {
            if row == 0 {
                output.push_str(&address);
            } else {
                output.extend(core::iter::repeat(' ').take(address.len()));
            }
            if *format == 'c' {
                for &byte in chunk {
                    output.push_str(&character_cell(byte));
                }
            } else {
                for pair in chunk.chunks(2) {
                    let word = pair[0] as u16 | (*pair.get(1).unwrap_or(&0) as u16) << 8;
                    output.push_str(&match format {
                        'x' => format!(" {:04x}", word),
                        'd' => format!(" {:5}", word),
                        _ => format!(" {:06o}", word),
                    });
                }
            }
            output.push('\n');
        }
        if output.len() > 4096 {
            write_stdout(&output);
            output.clear();
        }
    }
    if address_base != 'n' {
        output.push_str(&format_address(address_base, data.len()));
        output.push('\n');
    }
    write_stdout(&output);
    raw::raw_exit(exit_code)
}

fn format_address(base: char, offset: usize) -> String {
    match base {
        'x' => format!("{:06x}", offset),
        'd' => format!("{:07}", offset),
        'o' => format!("{:07o}", offset),
        _ => String::new(),
    }
}

/// One four-column cell of -c output.
fn character_cell(byte: u8) -> String {
    match byte {
        0 => String::from("  \\0"),
        7 => String::from("  \\a"),
        8 => String::from("  \\b"),
        9 => String::from("  \\t"),
        10 => String::from("  \\n"),
        11 => String::from("  \\v"),
        12 => String::from("  \\f"),
        13 => String::from("  \\r"),
        0x20..=0x7E => format!("   {}", byte as char),
        _ => format!(" {:03o}", byte),
    }
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
