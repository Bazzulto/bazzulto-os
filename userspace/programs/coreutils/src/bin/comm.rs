// POSIX — comm [-123] file1 file2
//
// Compare two sorted files: column 1 holds lines only in file1, column 2
// lines only in file2, column 3 lines in both. -1, -2, -3 suppress columns.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::vec::Vec;
use bazzulto_system::raw;
use coreutils::{args, die, parse_options, read_input, split_lines, write_all, write_error};

const USAGE: &str = "usage: comm [-123] file1 file2";

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (options, operands) = parse_options("comm", &arguments, "123", USAGE, 1);
    if operands.len() != 2 {
        die(USAGE);
    }
    let shown = |column: char| !options.iter().any(|(flag, _)| *flag == column);
    let read = |path: &str| {
        read_input(path).unwrap_or_else(|errno| {
            write_error("comm", path, errno);
            raw::raw_exit(1)
        })
    };
    let (first_data, second_data) = (read(operands[0]), read(operands[1]));
    let (first, second) = (split_lines(&first_data), split_lines(&second_data));

    // Each column is indented by one tab per shown column before it.
    let prefixes: [&[u8]; 3] = [
        b"",
        if shown('1') { b"\t" } else { b"" },
        match (shown('1'), shown('2')) {
            (true, true) => b"\t\t",
            (false, false) => b"",
            _ => b"\t",
        },
    ];
    let mut output: Vec<u8> = Vec::new();
    let mut emit = |column: usize, line: &[u8]| {
        if shown((b'1' + column as u8) as char) {
            output.extend_from_slice(prefixes[column]);
            output.extend_from_slice(line);
            output.push(b'\n');
        }
    };
    let (mut left, mut right) = (0, 0);
    while left < first.len() || right < second.len() {
        let order = match (first.get(left), second.get(right)) {
            (Some(a), Some(b)) => a.cmp(b),
            (Some(_), None) => core::cmp::Ordering::Less,
            _ => core::cmp::Ordering::Greater,
        };
        match order {
            core::cmp::Ordering::Less => {
                emit(0, first[left]);
                left += 1;
            }
            core::cmp::Ordering::Greater => {
                emit(1, second[right]);
                right += 1;
            }
            core::cmp::Ordering::Equal => {
                emit(2, first[left]);
                left += 1;
                right += 1;
            }
        }
    }
    if let Err(errno) = write_all(1, &output) {
        write_error("comm", "standard output", errno);
        raw::raw_exit(1);
    }
    raw::raw_exit(0)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
