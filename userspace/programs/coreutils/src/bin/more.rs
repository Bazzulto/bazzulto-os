// POSIX — more (minimal pager)
//
// more [file...]
//   SPACE  next page      ENTER  next line      q  quit
// Without a reachable keyboard the text is copied through.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::vec::Vec;
use bazzulto_system::raw;
use coreutils::{args, is_terminal, open_file, read_input, read_retrying, write_bytes_stdout, write_error, write_stdout};

// c_lflag bits and offset in struct termios (kernel drivers/tty.rs).
const ICANON: u32 = 0x0002;
const ECHO: u32 = 0x0008;
const LOCAL_FLAGS_OFFSET: usize = 12;
const TIOCGWINSZ: u64 = 0x5413;
const TCSANOW: i32 = 0;

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let mut text: Vec<u8> = Vec::new();
    let mut exit_code = 0;
    let standard_input = [alloc::string::String::from("-")];
    for path in if arguments.len() == 1 { &standard_input[..] } else { &arguments[1..] } {
        match read_input(path) {
            Ok(mut bytes) => text.append(&mut bytes),
            Err(errno) => {
                write_error("more", path, errno);
                exit_code = 1;
            }
        }
    }

    // Standard output of an interactive session is a pipe to the display
    // server, indistinguishable from a pipe to another program, so paging is
    // decided by whether a keyboard is reachable: standard input when it is
    // the terminal, otherwise /dev/tty.
    let keyboard = if arguments.len() > 1 && is_terminal(0) {
        0
    } else {
        open_file("/dev/tty").unwrap_or(-1)
    };
    let mut window_size = [0u16; 4];
    let has_window = keyboard >= 0
        && raw::raw_ioctl(keyboard, TIOCGWINSZ, window_size.as_mut_ptr() as u64) == 0
        && window_size[0] > 1;
    if !has_window {
        write_bytes_stdout(&text);
        raw::raw_exit(exit_code);
    }
    let page_lines = window_size[0] as usize - 1;

    let mut saved_termios = [0u8; 48];
    raw::raw_tcgetattr(keyboard, saved_termios.as_mut_ptr());
    let mut raw_termios = saved_termios;
    let local_flags = u32::from_le_bytes([
        raw_termios[LOCAL_FLAGS_OFFSET],
        raw_termios[LOCAL_FLAGS_OFFSET + 1],
        raw_termios[LOCAL_FLAGS_OFFSET + 2],
        raw_termios[LOCAL_FLAGS_OFFSET + 3],
    ]) & !(ICANON | ECHO);
    raw_termios[LOCAL_FLAGS_OFFSET..LOCAL_FLAGS_OFFSET + 4].copy_from_slice(&local_flags.to_le_bytes());
    raw::raw_tcsetattr(keyboard, TCSANOW, raw_termios.as_ptr());

    let mut lines = text.split_inclusive(|&byte| byte == b'\n').peekable();
    let mut lines_until_prompt = page_lines;
    while let Some(line) = lines.next() {
        write_bytes_stdout(line);
        lines_until_prompt -= 1;
        if lines_until_prompt == 0 && lines.peek().is_some() {
            write_stdout("--More--");
            let key = read_command_key(keyboard);
            write_stdout("\r        \r");
            match key {
                b' ' => lines_until_prompt = page_lines,
                b'q' => break,
                _ => lines_until_prompt = 1,
            }
        }
    }

    raw::raw_tcsetattr(keyboard, TCSANOW, saved_termios.as_ptr());
    raw::raw_exit(exit_code)
}

/// Wait for SPACE, ENTER or q. End of input counts as q.
fn read_command_key(keyboard: i32) -> u8 {
    loop {
        let mut key = [0u8; 1];
        if read_retrying(keyboard, &mut key) <= 0 {
            return b'q';
        }
        match key[0] {
            b' ' | b'q' => return key[0],
            b'\n' | b'\r' => return b'\n',
            _ => {}
        }
    }
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
