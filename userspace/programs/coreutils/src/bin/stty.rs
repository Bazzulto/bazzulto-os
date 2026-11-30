// POSIX — stty
//
// stty                    print the terminal modes
// stty -a                 also print the window size
// stty size               print "rows columns"
// stty [-]icanon [-]echo  raw  -raw  cooked  sane  rows N  cols N  columns N
//
// The kernel terminal acts on ICANON (canonical line editing, which also
// brings the Ctrl-C/Z/\ signals) and ECHO (typed characters shown, in
// either mode). isig, icrnl, onlcr and the control characters have no
// kernel support and are not offered.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use bazzulto_system::raw;
use coreutils::{args, write_error, write_stderr, write_stdout};

// c_lflag bits, Linux values (kernel drivers/tty.rs).
const ICANON: u32 = 0x0002;
const ECHO: u32 = 0x0008;
// struct termios: c_iflag, c_oflag, c_cflag, c_lflag (u32 each), c_cc[32].
const LOCAL_FLAGS_OFFSET: usize = 12;
// Linux include/uapi/asm-generic/ioctls.h; struct winsize is u16 rows, cols, xpixel, ypixel.
const TIOCGWINSZ: u64 = 0x5413;
const TIOCSWINSZ: u64 = 0x5414;
const TCSANOW: i32 = 0;

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let mut termios = [0u8; 48];
    let result = raw::raw_tcgetattr(0, termios.as_mut_ptr());
    if result < 0 {
        fail_on_terminal(result);
    }
    let mut local_flags = u32::from_le_bytes(termios[LOCAL_FLAGS_OFFSET..LOCAL_FLAGS_OFFSET + 4].try_into().unwrap_or([0; 4]));
    let mut window_size = [0u16; 4];
    let has_window = raw::raw_ioctl(0, TIOCGWINSZ, window_size.as_mut_ptr() as u64) == 0;

    let operands = &arguments[1..];
    if operands.is_empty() || operands == ["-a"] || operands == ["size"] {
        if operands.first().map_or(false, |operand| operand == "size") {
            if !has_window {
                write_stderr("stty: standard input: no window size\n");
                raw::raw_exit(1);
            }
            write_stdout(&format!("{} {}\n", window_size[0], window_size[1]));
            raw::raw_exit(0);
        }
        if !operands.is_empty() && has_window {
            write_stdout(&format!("rows {}; columns {};\n", window_size[0], window_size[1]));
        }
        write_stdout(&format!(
            "{}icanon {}echo\n",
            if local_flags & ICANON != 0 { "" } else { "-" },
            if local_flags & ECHO != 0 { "" } else { "-" },
        ));
        raw::raw_exit(0);
    }

    let mut window_changed = false;
    let mut index = 0;
    while index < operands.len() {
        let operand = operands[index].as_str();
        index += 1;
        match operand {
            "icanon" => local_flags |= ICANON,
            "-icanon" => local_flags &= !ICANON,
            "echo" => local_flags |= ECHO,
            "-echo" => local_flags &= !ECHO,
            "raw" => local_flags &= !(ICANON | ECHO),
            "-raw" | "cooked" | "sane" => local_flags |= ICANON | ECHO,
            "rows" | "cols" | "columns" => {
                let value = operands.get(index).and_then(|text| text.parse::<u16>().ok());
                let value = value.unwrap_or_else(|| invalid(operand));
                index += 1;
                window_size[if operand == "rows" { 0 } else { 1 }] = value;
                window_changed = true;
            }
            other => invalid(other),
        }
    }
    termios[LOCAL_FLAGS_OFFSET..LOCAL_FLAGS_OFFSET + 4].copy_from_slice(&local_flags.to_le_bytes());
    let result = raw::raw_tcsetattr(0, TCSANOW, termios.as_ptr());
    if result < 0 {
        fail_on_terminal(result);
    }
    if window_changed {
        let result = raw::raw_ioctl(0, TIOCSWINSZ, window_size.as_ptr() as u64);
        if result < 0 {
            fail_on_terminal(result);
        }
    }
    raw::raw_exit(0)
}

fn fail_on_terminal(errno: i64) -> ! {
    write_error("stty", "standard input", errno);
    raw::raw_exit(1)
}

fn invalid(argument: &str) -> ! {
    write_stderr(&format!("stty: invalid argument '{}'\n", argument));
    raw::raw_exit(1)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
