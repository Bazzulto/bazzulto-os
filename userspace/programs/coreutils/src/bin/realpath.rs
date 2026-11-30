// realpath [-e] file...
//
// Print the canonical absolute path of each file: symbolic links, "." and
// ".." resolved. Every component but the last must exist; with -e the last
// one must exist too.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use bazzulto_system::raw;
use coreutils::{args, canonical_path, die, parse_options, target_status, write_error, write_stdout};

const USAGE: &str = "usage: realpath [-e] file...";

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (options, operands) = parse_options("realpath", &arguments, "e", USAGE, 1);
    if operands.is_empty() {
        die(USAGE);
    }
    let must_exist = !options.is_empty();
    let mut exit_code = 0;
    for path in operands {
        let result = canonical_path(path).and_then(|resolved| {
            if must_exist {
                target_status(&resolved)?;
            }
            Ok(resolved)
        });
        match result {
            Ok(resolved) => {
                write_stdout(&resolved);
                write_stdout("\n");
            }
            Err(errno) => {
                write_error("realpath", path, errno);
                exit_code = 1;
            }
        }
    }
    raw::raw_exit(exit_code)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
