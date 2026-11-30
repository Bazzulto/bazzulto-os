// readlink [-f] file...
//
// Print the target of each symbolic link; with -f, print the canonical
// path instead (every component but the last must exist). A file that is
// not a link makes the exit status 1 without a message, as in GNU.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use bazzulto_system::raw;
use coreutils::{args, c_path, canonical_path, die, parse_options, write_bytes_stdout, write_error, write_stdout};

const USAGE: &str = "usage: readlink [-f] file...";

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (options, operands) = parse_options("readlink", &arguments, "f", USAGE, 1);
    if operands.is_empty() {
        die(USAGE);
    }
    let canonicalize = !options.is_empty();
    let mut exit_code = 0;
    for path in operands {
        if canonicalize {
            match canonical_path(path) {
                Ok(resolved) => {
                    write_stdout(&resolved);
                    write_stdout("\n");
                }
                Err(errno) => {
                    write_error("readlink", path, errno);
                    exit_code = 1;
                }
            }
            continue;
        }
        let mut target = [0u8; 4096];
        let length = raw::raw_readlink(c_path(path).as_ptr(), target.as_mut_ptr(), target.len());
        if length < 0 {
            exit_code = 1;
            continue;
        }
        write_bytes_stdout(&target[..length as usize]);
        write_stdout("\n");
    }
    raw::raw_exit(exit_code)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
