// POSIX — rmdir [-p] directory...
//
//   -p  also remove each parent directory named in the operand

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use bazzulto_system::raw;
use coreutils::{args, c_path, die, parse_options, write_error};

const USAGE: &str = "usage: rmdir [-p] directory...";

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (options, operands) = parse_options("rmdir", &arguments, "p", USAGE, 1);
    let remove_parents = !options.is_empty();
    if operands.is_empty() {
        die(USAGE);
    }

    let mut exit_code = 0;
    for operand in operands {
        let mut path = operand;
        loop {
            let trimmed = path.trim_end_matches('/');
            path = if trimmed.is_empty() { "/" } else { trimmed };
            let result = raw::raw_rmdir(c_path(path).as_ptr());
            if result < 0 {
                write_error("rmdir", path, result);
                exit_code = 1;
                break;
            }
            match path.rfind('/') {
                Some(index) if remove_parents && index > 0 => path = &path[..index],
                _ => break,
            }
        }
    }
    raw::raw_exit(exit_code)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
