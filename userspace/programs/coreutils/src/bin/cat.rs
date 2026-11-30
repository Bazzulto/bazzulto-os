// POSIX — cat [-u] [file...]
//
// Copy each file, or standard input for "-" or no operand, to standard
// output. -u is accepted: output is never buffered.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use bazzulto_system::raw;
use coreutils::{args, close_input, copy_descriptor, open_input, parse_options, write_error, CopyError};

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (_, mut operands) = parse_options("cat", &arguments, "u", "usage: cat [-u] [file...]", 1);
    if operands.is_empty() {
        operands.push("-");
    }
    let mut exit_code = 0;
    for path in operands {
        let fd = match open_input(path) {
            Ok(fd) => fd,
            Err(errno) => {
                write_error("cat", path, errno);
                exit_code = 1;
                continue;
            }
        };
        let result = copy_descriptor(fd, 1);
        close_input(fd);
        match result {
            Ok(()) => {}
            Err(CopyError::Read(errno)) => {
                write_error("cat", path, errno);
                exit_code = 1;
            }
            Err(CopyError::Write(errno)) => {
                write_error("cat", "standard output", errno);
                raw::raw_exit(1);
            }
        }
    }
    raw::raw_exit(exit_code)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
