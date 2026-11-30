// POSIX — tr [-c|-C] [-s] string1 string2 | tr [-c|-C] [-s|-d] string1 | tr [-c|-C] -ds string1 string2
//
// Translate, delete or squeeze bytes of standard input. A string may contain
// ranges (a-z), the classes [:alpha:] [:alnum:] [:digit:] [:lower:] [:upper:]
// [:space:], and the escapes \\ \a \b \f \n \r \t \v \ooo. A short string2 is
// extended with its last byte.
//   -c, -C  use the bytes not in string1, in ascending order
//   -d      delete the bytes of string1
//   -s      squeeze runs of a byte of the last string given into one

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use alloc::vec::Vec;
use bazzulto_system::raw;
use coreutils::{args, die, parse_options, read_chunks, write_all, write_error, write_stderr};

const USAGE: &str = "usage: tr [-cCs] string1 string2 | tr [-cC] [-d|-s] string1 | tr [-cC] -ds string1 string2";

/// Expand a tr string into the bytes it stands for.
fn expand_set(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut set: Vec<u8> = Vec::new();
    let mut index = 0;
    // One byte, resolving a backslash escape; returns the byte and its length.
    let unit = |index: usize| -> (u8, usize) {
        if bytes[index] != b'\\' || index + 1 == bytes.len() {
            return (bytes[index], 1);
        }
        let octal_length = bytes[index + 1..].iter().take(3).take_while(|byte| (b'0'..=b'7').contains(byte)).count();
        if octal_length > 0 {
            let value = bytes[index + 1..index + 1 + octal_length].iter().fold(0u32, |value, byte| value * 8 + (byte - b'0') as u32);
            return (value as u8, 1 + octal_length);
        }
        let byte = match bytes[index + 1] {
            b'a' => 7,
            b'b' => 8,
            b't' => 9,
            b'n' => 10,
            b'v' => 11,
            b'f' => 12,
            b'r' => 13,
            other => other,
        };
        (byte, 2)
    };
    while index < bytes.len() {
        if bytes[index..].starts_with(b"[:") {
            if let Some(length) = bytes[index + 2..].windows(2).position(|window| window == b":]") {
                let class: fn(&u8) -> bool = match &bytes[index + 2..index + 2 + length] {
                    b"alpha" => u8::is_ascii_alphabetic,
                    b"alnum" => u8::is_ascii_alphanumeric,
                    b"digit" => u8::is_ascii_digit,
                    b"lower" => u8::is_ascii_lowercase,
                    b"upper" => u8::is_ascii_uppercase,
                    b"space" => |byte| *byte == b' ' || (9..=13).contains(byte),
                    _ => {
                        write_stderr(&format!("tr: unsupported character class in '{}'\n", text));
                        raw::raw_exit(1)
                    }
                };
                set.extend((0..=255u8).filter(class));
                index += length + 4;
                continue;
            }
        }
        let (low, low_length) = unit(index);
        index += low_length;
        if index + 1 < bytes.len() && bytes[index] == b'-' {
            let (high, high_length) = unit(index + 1);
            if high < low {
                write_stderr(&format!("tr: range out of order in '{}'\n", text));
                raw::raw_exit(1);
            }
            set.extend(low..=high);
            index += 1 + high_length;
        } else {
            set.push(low);
        }
    }
    set
}

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (options, operands) = parse_options("tr", &arguments, "cCds", USAGE, 1);
    let has = |flag: char| options.iter().any(|(option, _)| *option == flag);
    let (complement, delete, squeeze) = (has('c') || has('C'), has('d'), has('s'));
    let expected_operands = if delete && !squeeze || squeeze && !delete && operands.len() == 1 { 1 } else { 2 };
    if operands.len() != expected_operands {
        die(USAGE);
    }
    let mut source = expand_set(operands[0]);
    if complement {
        source = (0..=255u8).filter(|byte| !source.contains(byte)).collect();
    }
    // The translation of each byte; None deletes it.
    let mut table: [Option<u8>; 256] = core::array::from_fn(|byte| Some(byte as u8));
    let mut squeezed = [false; 256];
    if delete {
        for &byte in &source {
            table[byte as usize] = None;
        }
    }
    let squeeze_set = match operands.get(1) {
        Some(operand) => {
            let destination = expand_set(operand);
            if !delete {
                let last = *destination.last().unwrap_or_else(|| die("tr: string2 must not be empty"));
                for (index, &byte) in source.iter().enumerate() {
                    table[byte as usize] = Some(*destination.get(index).unwrap_or(&last));
                }
            }
            destination
        }
        None => source,
    };
    if squeeze {
        for &byte in &squeeze_set {
            squeezed[byte as usize] = true;
        }
    }

    let mut previous: Option<u8> = None;
    let mut write_result = Ok(());
    let read_result = read_chunks(0, |chunk| {
        let mut translated: Vec<u8> = Vec::with_capacity(chunk.len());
        for byte in chunk.iter().filter_map(|&byte| table[byte as usize]) {
            if !(squeezed[byte as usize] && previous == Some(byte)) {
                translated.push(byte);
            }
            previous = Some(byte);
        }
        write_result = write_all(1, &translated);
        write_result.is_ok()
    });
    if let Err(errno) = read_result {
        write_error("tr", "standard input", errno);
        raw::raw_exit(1);
    }
    if let Err(errno) = write_result {
        write_error("tr", "standard output", errno);
        raw::raw_exit(1);
    }
    raw::raw_exit(0)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
