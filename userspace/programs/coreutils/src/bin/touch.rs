// POSIX — touch file...
//
// Create each file that does not exist and set the access and modification
// times of each existing one to now.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use bazzulto_system::raw;
use coreutils::{args, c_path, die, parse_options, write_error, O_CREAT, O_WRONLY};

const USAGE: &str = "usage: touch file...";

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (_, operands) = parse_options("touch", &arguments, "", USAGE, 1);
    if operands.is_empty() {
        die(USAGE);
    }
    let mut exit_code = 0;
    for path in operands {
        const ENOENT: i64 = -2;
        let result = raw::raw_utimensat(raw::AT_FDCWD, c_path(path).as_ptr(), core::ptr::null(), 0);
        if result != ENOENT {
            if result < 0 {
                write_error("touch", path, result);
                exit_code = 1;
            }
            continue;
        }
        let fd = raw::raw_open(c_path(path).as_ptr(), O_WRONLY | O_CREAT, 0o666);
        if fd < 0 {
            write_error("touch", path, fd);
            exit_code = 1;
        } else {
            raw::raw_close(fd as i32);
        }
    }
    raw::raw_exit(exit_code)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
