// POSIX — xargs
//
// xargs [-0] [-n count] [-I replace] [command [argument...]]
//   Items are separated by blanks and newlines, or by NUL with -0. Without
//   -0, single and double quotes keep blanks in an item (up to the closing
//   quote on the same line) and a backslash takes the next character as is.
//   -n  at most `count` items per command line
//   -I  run the command once per input line, replacing `replace` in its arguments
// The default command is echo. Exit status: 0, 123 when a command failed,
// 126 when the command could not be run, 127 when it was not found.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::raw;
use coreutils::{args, die, read_input, run_command, write_error, write_stderr, MAXIMUM_EXEC_ARGUMENTS};

const USAGE: &str = "usage: xargs [-0] [-n count] [-I replace] [command [argument...]]";

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let mut nul_separated = false;
    let mut items_per_command: Option<usize> = None;
    let mut replace_text: Option<&str> = None;

    let mut index = 1;
    while index < arguments.len() && arguments[index].starts_with('-') {
        let argument = arguments[index].as_str();
        index += 1;
        // The value of -n and -I is attached or the next argument.
        let (option, attached) = if argument.len() > 2 && (argument.starts_with("-n") || argument.starts_with("-I")) {
            argument.split_at(2)
        } else {
            (argument, "")
        };
        match option {
            "-0" => nul_separated = true,
            "-n" | "-I" => {
                let value = if !attached.is_empty() {
                    attached
                } else if index < arguments.len() {
                    index += 1;
                    arguments[index - 1].as_str()
                } else {
                    die(USAGE)
                };
                if option == "-n" {
                    items_per_command = Some(value.parse::<usize>().ok().filter(|count| *count > 0).unwrap_or_else(|| die(USAGE)));
                } else {
                    replace_text = Some(value);
                }
            }
            _ => die(USAGE),
        }
    }
    let mut command: Vec<String> = arguments[index..].to_vec();
    if command.is_empty() {
        command.push(String::from("echo"));
    }

    let input = read_input("-").unwrap_or_else(|errno| {
        write_error("xargs", "standard input", errno);
        raw::raw_exit(1)
    });
    let input = bazzulto_system::name_bytes::decode_name_bytes(&input);
    let items: Vec<String> = if nul_separated {
        input.split('\0').filter(|item| !item.is_empty()).map(String::from).collect()
    } else if replace_text.is_some() {
        input.lines().map(|line| line.trim_start()).filter(|line| !line.is_empty()).map(String::from).collect()
    } else {
        split_quoted(&input).unwrap_or_else(|problem| {
            write_stderr(problem);
            raw::raw_exit(1)
        })
    };

    let mut exit_code = 0;
    let mut run = |command_line: &[String]| {
        let status = run_command(command_line);
        if status == 126 || status == 127 {
            write_stderr("xargs: ");
            write_stderr(&command_line[0]);
            write_stderr(if status == 127 { ": command not found\n" } else { ": cannot run command\n" });
            raw::raw_exit(status);
        }
        if status != 0 {
            exit_code = 123;
        }
    };

    if let Some(replace) = replace_text {
        for item in &items {
            let command_line: Vec<String> = command.iter().map(|argument| argument.replace(replace, item.as_str())).collect();
            run(&command_line);
        }
    } else {
        // The kernel drops arguments past its exec limit, so never exceed it.
        let room = MAXIMUM_EXEC_ARGUMENTS.saturating_sub(command.len()).max(1);
        let batch_size = items_per_command.map_or(room, |count| count.min(room));
        if items.is_empty() {
            run(&command);
        }
        for batch in items.chunks(batch_size) {
            let mut command_line = command.clone();
            command_line.extend_from_slice(batch);
            run(&command_line);
        }
    }
    raw::raw_exit(exit_code)
}

fn split_quoted(input: &str) -> Result<Vec<String>, &'static str> {
    let mut items: Vec<String> = Vec::new();
    let mut item = String::new();
    let mut in_item = false;
    let mut quote: Option<char> = None;
    let mut characters = input.chars();
    while let Some(character) = characters.next() {
        if let Some(open) = quote {
            match character {
                '\n' => return Err("xargs: unmatched quote\n"),
                _ if character == open => quote = None,
                _ => item.push(character),
            }
            continue;
        }
        match character {
            ' ' | '\t' | '\n' => {
                if in_item {
                    items.push(core::mem::take(&mut item));
                }
                in_item = false;
                continue;
            }
            '\'' | '"' => quote = Some(character),
            '\\' => item.extend(characters.next()),
            _ => item.push(character),
        }
        in_item = true;
    }
    if quote.is_some() {
        return Err("xargs: unmatched quote\n");
    }
    if in_item {
        items.push(item);
    }
    Ok(items)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
