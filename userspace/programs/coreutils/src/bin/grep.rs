// POSIX — grep [-EFcHhilnqsvwx] [-e pattern]... [pattern] [file...]
//
// Print the lines that match any of the patterns (basic regular expressions
// unless -E or -F; a pattern with newlines is one pattern per line).
//   -E  extended regex    -F  fixed strings     -i  ignore case
//   -v  non-matching      -w  whole words       -x  whole lines
//   -c  count lines       -l  file names only   -n  line numbers
//   -q  no output         -s  no file errors    -H/-h  force/omit file names
// Exit status: 0 a line was selected, 1 none was, 2 an error occurred.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use alloc::vec::Vec;
use bazzulto_system::raw;
use coreutils::regex::{Options, Regex};
use coreutils::{args, parse_options, read_input, split_lines, write_bytes_stdout, write_error, write_stderr};

const USAGE: &str = "usage: grep [-EFcHhilnqsvwx] [-e pattern]... [pattern] [file...]";

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (options, mut operands) = parse_options("grep", &arguments, "EFcHhilnqsvwxe:", USAGE, 2);
    let has = |flag: char| options.iter().any(|(option, _)| *option == flag);
    let mut patterns: Vec<&[u8]> = options.iter().filter(|(flag, _)| *flag == 'e').map(|(_, value)| value.as_bytes()).collect();
    if patterns.is_empty() {
        if operands.is_empty() {
            write_stderr(&format!("{}\n", USAGE));
            raw::raw_exit(2);
        }
        patterns.push(operands.remove(0).as_bytes());
    }
    let patterns: Vec<&[u8]> = patterns.iter().flat_map(|pattern| pattern.split(|&byte| byte == b'\n')).collect();
    let regex_options = Options {
        extended: has('E'),
        fixed: has('F'),
        ignore_case: has('i'),
        whole_word: has('w'),
        whole_line: has('x'),
    };
    let regex = Regex::compile_with(&patterns, regex_options).unwrap_or_else(|message| {
        write_stderr(&format!("grep: {}\n", message));
        raw::raw_exit(2)
    });
    let (invert, count_only, names_only, quiet, numbered) = (has('v'), has('c'), has('l'), has('q'), has('n'));
    if operands.is_empty() {
        operands.push("-");
    }
    // The last of -H and -h wins; by default only several files get a prefix.
    let show_names = match options.iter().rev().find(|(flag, _)| *flag == 'H' || *flag == 'h') {
        Some(('H', _)) => true,
        Some(_) => false,
        None => operands.len() > 1,
    };

    let mut selected_any = false;
    let mut failed = false;
    for path in &operands {
        let data = match read_input(path) {
            Ok(data) => data,
            Err(errno) => {
                if !has('s') {
                    write_error("grep", path, errno);
                }
                failed = true;
                continue;
            }
        };
        let name = if *path == "-" { "(standard input)" } else { path };
        let mut output: Vec<u8> = Vec::new();
        let mut count = 0;
        for (index, line) in split_lines(&data).iter().enumerate() {
            if regex.find_at(line, 0).is_some() == invert {
                continue;
            }
            count += 1;
            if quiet {
                raw::raw_exit(0);
            }
            if names_only {
                break;
            }
            if count_only {
                continue;
            }
            if show_names {
                output.extend_from_slice(format!("{}:", name).as_bytes());
            }
            if numbered {
                output.extend_from_slice(format!("{}:", index + 1).as_bytes());
            }
            output.extend_from_slice(line);
            output.push(b'\n');
        }
        if names_only && count > 0 {
            output.extend_from_slice(format!("{}\n", name).as_bytes());
        } else if count_only {
            output.extend_from_slice(if show_names { format!("{}:{}\n", name, count) } else { format!("{}\n", count) }.as_bytes());
        }
        selected_any |= count > 0;
        write_bytes_stdout(&output);
    }
    raw::raw_exit(if failed { 2 } else if selected_any { 0 } else { 1 })
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(2)
}
