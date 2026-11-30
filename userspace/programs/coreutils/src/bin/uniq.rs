// POSIX — uniq [-c|-d|-u] [-i] [-f fields] [-s chars] [input [output]]
//
// Collapse adjacent equal lines.
//   -c  prefix each line with its count   -d  only repeated lines
//   -u  only lines that are not repeated  -i  ignore case
//   -f  skip this many blank-separated fields before comparing
//   -s  then skip this many characters

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use alloc::vec::Vec;
use bazzulto_system::raw;
use coreutils::{args, c_path, die, parse_options, read_input, split_lines, write_all, write_error, O_CREAT, O_TRUNC, O_WRONLY};

const USAGE: &str = "usage: uniq [-c|-d|-u] [-i] [-f fields] [-s chars] [input [output]]";

/// The part of `line` that is compared.
fn comparison_key(line: &[u8], skip_fields: usize, skip_characters: usize) -> &[u8] {
    let is_blank = |byte: &u8| *byte == b' ' || *byte == b'\t';
    let mut offset = 0;
    for _ in 0..skip_fields {
        offset += line[offset..].iter().take_while(|byte| is_blank(byte)).count();
        offset += line[offset..].iter().take_while(|byte| !is_blank(byte)).count();
    }
    &line[(offset + skip_characters).min(line.len())..]
}

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (options, operands) = parse_options("uniq", &arguments, "cduif:s:", USAGE, 1);
    let has = |flag: char| options.iter().any(|(option, _)| *option == flag);
    let number = |flag: char| {
        options.iter().rev().find(|(option, _)| *option == flag).map_or(0, |(_, value)| value.parse::<usize>().unwrap_or_else(|_| die(USAGE)))
    };
    let (show_count, repeated_only, unique_only, ignore_case) = (has('c'), has('d'), has('u'), has('i'));
    let (skip_fields, skip_characters) = (number('f'), number('s'));
    if operands.len() > 2 {
        die(USAGE);
    }
    let input_path = operands.first().copied().unwrap_or("-");
    let data = read_input(input_path).unwrap_or_else(|errno| {
        write_error("uniq", input_path, errno);
        raw::raw_exit(1)
    });

    let equal = |first: &[u8], second: &[u8]| {
        let (first, second) = (comparison_key(first, skip_fields, skip_characters), comparison_key(second, skip_fields, skip_characters));
        if ignore_case { first.eq_ignore_ascii_case(second) } else { first == second }
    };
    let mut output: Vec<u8> = Vec::new();
    let lines = split_lines(&data);
    let mut index = 0;
    while index < lines.len() {
        let run_length = lines[index..].iter().take_while(|line| equal(line, lines[index])).count();
        let wanted = if run_length > 1 { !unique_only } else { !repeated_only };
        if wanted {
            if show_count {
                output.extend_from_slice(format!("{} ", run_length).as_bytes());
            }
            output.extend_from_slice(lines[index]);
            output.push(b'\n');
        }
        index += run_length;
    }

    let (output_fd, output_name) = match operands.get(1) {
        Some(path) => {
            let fd = raw::raw_open(c_path(path).as_ptr(), O_WRONLY | O_CREAT | O_TRUNC, 0o666);
            if fd < 0 {
                write_error("uniq", path, fd);
                raw::raw_exit(1);
            }
            (fd as i32, *path)
        }
        None => (1, "standard output"),
    };
    if let Err(errno) = write_all(output_fd, &output) {
        write_error("uniq", output_name, errno);
        raw::raw_exit(1);
    }
    raw::raw_exit(0)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
