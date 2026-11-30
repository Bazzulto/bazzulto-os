// POSIX — paste [-s] [-d list] file...
//
// Join corresponding lines of the files with tabs, or with the characters
// of -d used in turn (escapes \n \t \\ and \0 for no delimiter). -s joins
// the lines of each file into one line instead. Every "-" operand reads
// the next line of standard input, so "paste - -" pairs its lines.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::vec::Vec;
use bazzulto_system::raw;
use coreutils::{args, die, parse_options, read_input, split_lines, write_all, write_error};

const USAGE: &str = "usage: paste [-s] [-d list] file...";

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (options, operands) = parse_options("paste", &arguments, "sd:", USAGE, 1);
    if operands.is_empty() {
        die(USAGE);
    }
    let serial = options.iter().any(|(flag, _)| *flag == 's');
    let delimiters = options.iter().rev().find(|(flag, _)| *flag == 'd').map_or(alloc::vec![Some(b'\t')], |(_, list)| parse_delimiters(list));

    // Standard input is read once and shared by every "-" operand.
    let mut contents: Vec<Vec<u8>> = Vec::new();
    let mut standard_input: Option<usize> = None;
    let mut sources: Vec<usize> = Vec::new();
    for path in &operands {
        if *path == "-" {
            if let Some(index) = standard_input {
                sources.push(index);
                continue;
            }
            standard_input = Some(contents.len());
        }
        sources.push(contents.len());
        contents.push(read_input(path).unwrap_or_else(|errno| {
            write_error("paste", path, errno);
            raw::raw_exit(1)
        }));
    }
    let lines: Vec<Vec<&[u8]>> = contents.iter().map(|data| split_lines(data)).collect();
    let mut cursors: Vec<usize> = alloc::vec![0; lines.len()];

    let mut output: Vec<u8> = Vec::new();
    let push_delimiter = |output: &mut Vec<u8>, index: usize| {
        if let Some(byte) = delimiters[index % delimiters.len()] {
            output.push(byte);
        }
    };
    if serial {
        for source in &sources {
            for (index, line) in lines[*source].iter().enumerate() {
                if index > 0 {
                    push_delimiter(&mut output, index - 1);
                }
                output.extend_from_slice(line);
            }
            output.push(b'\n');
        }
    } else {
        while cursors.iter().zip(&lines).any(|(cursor, file)| *cursor < file.len()) {
            for (column, source) in sources.iter().enumerate() {
                if column > 0 {
                    push_delimiter(&mut output, column - 1);
                }
                if let Some(line) = lines[*source].get(cursors[*source]) {
                    output.extend_from_slice(line);
                    cursors[*source] += 1;
                }
            }
            output.push(b'\n');
        }
    }
    if let Err(errno) = write_all(1, &output) {
        write_error("paste", "standard output", errno);
        raw::raw_exit(1);
    }
    raw::raw_exit(0)
}

/// The -d list; `None` stands for "\0", an empty delimiter.
fn parse_delimiters(list: &str) -> Vec<Option<u8>> {
    let mut delimiters = Vec::new();
    let mut bytes = list.bytes();
    while let Some(byte) = bytes.next() {
        if byte != b'\\' {
            delimiters.push(Some(byte));
            continue;
        }
        delimiters.push(match bytes.next() {
            Some(b'n') => Some(b'\n'),
            Some(b't') => Some(b'\t'),
            Some(b'0') => None,
            Some(other) => Some(other),
            None => Some(b'\\'),
        });
    }
    if delimiters.is_empty() {
        delimiters.push(None);
    }
    delimiters
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
