// POSIX — ln
//
// ln [-fns] source... target
//   -s  create symbolic links
//   -f  remove an existing destination first
//   -n  a target that is a symbolic link to a directory is replaced, not entered

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::string::String;
use bazzulto_system::raw;
use coreutils::{args, base_name, c_path, die, file_status, join_path, parse_options, target_status, write_error};

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let usage = "usage: ln [-fns] source... target";
    let (options, operands) = parse_options("ln", &arguments, "fns", usage, 1);
    let symbolic = options.contains(&('s', ""));
    let force = options.contains(&('f', ""));
    let status_of_target = if options.contains(&('n', "")) { file_status } else { target_status };
    if operands.len() < 2 {
        die(usage);
    }
    let target = operands[operands.len() - 1];
    let target_is_directory = status_of_target(target).map(|status| status.is_directory()).unwrap_or(false);
    if operands.len() > 2 && !target_is_directory {
        die("ln: target is not a directory");
    }

    let mut exit_code = 0;
    for source in &operands[..operands.len() - 1] {
        let destination = if target_is_directory {
            join_path(target, base_name(source))
        } else {
            String::from(target)
        };
        let source_buffer = c_path(source);
        let destination_buffer = c_path(&destination);
        if force {
            raw::raw_unlink(destination_buffer.as_ptr());
        }
        let result = if symbolic {
            raw::raw_symlink(source_buffer.as_ptr(), destination_buffer.as_ptr())
        } else {
            raw::raw_link(source_buffer.as_ptr(), destination_buffer.as_ptr())
        };
        if result < 0 {
            write_error("ln", &destination, result);
            exit_code = 1;
        }
    }
    raw::raw_exit(exit_code)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
