// POSIX — tty
//
// Print the path of the terminal on standard input; exit 1 when standard
// input is not a terminal.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use bazzulto_system::raw;
use coreutils::{args, die, is_terminal, write_stdout};

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    if args().len() > 1 {
        die("usage: tty");
    }
    if !is_terminal(0) {
        write_stdout("not a tty\n");
        raw::raw_exit(1);
    }
    // The kernel has a single terminal device, exposed as /dev/tty.
    write_stdout("/dev/tty\n");
    raw::raw_exit(0)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
