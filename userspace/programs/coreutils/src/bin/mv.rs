// POSIX — mv source target | mv source... directory
//
// Rename files and directories. A regular file is copied and removed when
// the target is on another filesystem.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::string::String;
use bazzulto_system::raw;
use coreutils::{args, base_name, c_path, copy_file, die, join_path, parse_options, target_status, write_error};

const USAGE: &str = "usage: mv source... target";
const EXDEV: i64 = -18;

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (_, operands) = parse_options("mv", &arguments, "", USAGE, 1);
    if operands.len() < 2 {
        die(USAGE);
    }
    let (target, sources) = operands.split_last().unwrap_or_else(|| die(USAGE));
    let target_is_directory = target_status(target).map(|status| status.is_directory()).unwrap_or(false);
    if sources.len() > 1 && !target_is_directory {
        write_error("mv", target, -20);
        raw::raw_exit(1);
    }

    let mut exit_code = 0;
    for source in sources {
        let destination = if target_is_directory { join_path(target, base_name(source)) } else { String::from(*target) };
        let mut failure = match raw::raw_rename(c_path(source).as_ptr(), c_path(&destination).as_ptr()) {
            0 => None,
            errno => Some((*source, errno)),
        };
        if matches!(failure, Some((_, EXDEV))) {
            failure = match copy_file(source, &destination) {
                Ok(()) => match raw::raw_unlink(c_path(source).as_ptr()) {
                    0 => None,
                    errno => Some((*source, errno)),
                },
                Err(failure) => Some(failure),
            };
        }
        if let Some((path, errno)) = failure {
            write_error("mv", path, errno);
            exit_code = 1;
        }
    }
    raw::raw_exit(exit_code)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
