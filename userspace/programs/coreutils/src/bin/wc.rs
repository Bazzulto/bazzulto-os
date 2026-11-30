// POSIX — wc [-clw] [file...]
//
// Print the line, word and byte counts of each file, and a total when there
// are several.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::raw;
use coreutils::{args, close_input, open_input, parse_options, read_chunks, write_error, write_stdout};

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (options, operands) = parse_options("wc", &arguments, "clw", "usage: wc [-clw] [file...]", 1);
    // Lines, words, bytes; all three when no option selects one.
    let mut selected = [false; 3];
    for (flag, _) in &options {
        selected[match flag { 'l' => 0, 'w' => 1, _ => 2 }] = true;
    }
    if !selected.contains(&true) {
        selected = [true; 3];
    }
    let print = |counts: &[u64; 3], name: Option<&str>| {
        let mut fields: Vec<String> = (0..3).filter(|&index| selected[index]).map(|index| format!("{}", counts[index])).collect();
        fields.extend(name.map(String::from));
        write_stdout(&format!("{}\n", fields.join(" ")));
    };

    let mut exit_code = 0;
    let mut total = [0u64; 3];
    let inputs: Vec<Option<&str>> = if operands.is_empty() { alloc::vec![None] } else { operands.iter().map(|path| Some(*path)).collect() };
    for name in &inputs {
        let path = name.unwrap_or("-");
        let fd = match open_input(path) {
            Ok(fd) => fd,
            Err(errno) => {
                write_error("wc", path, errno);
                exit_code = 1;
                continue;
            }
        };
        let mut counts = [0u64; 3];
        let mut in_word = false;
        let result = read_chunks(fd, |chunk| {
            for &byte in chunk {
                if byte == b'\n' {
                    counts[0] += 1;
                }
                // The POSIX locale white space: space, \t, \n, \v, \f, \r.
                let is_space = byte == b' ' || (9..=13).contains(&byte);
                if !is_space && !in_word {
                    counts[1] += 1;
                }
                in_word = !is_space;
            }
            counts[2] += chunk.len() as u64;
            true
        });
        close_input(fd);
        if let Err(errno) = result {
            write_error("wc", path, errno);
            exit_code = 1;
            continue;
        }
        print(&counts, *name);
        for index in 0..3 {
            total[index] += counts[index];
        }
    }
    if inputs.len() > 1 {
        print(&total, Some("total"));
    }
    raw::raw_exit(exit_code)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
