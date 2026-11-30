// POSIX — dirname string
//
// Print the directory portion of a pathname.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use bazzulto_system::raw;
use coreutils::{args, die, parse_options, write_stdout};

const USAGE: &str = "usage: dirname string";

fn dirname(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    if trimmed.is_empty() {
        return if path.is_empty() { "." } else { "/" };
    }
    match trimmed.rfind('/') {
        None => ".",
        Some(index) => match trimmed[..index].trim_end_matches('/') {
            "" => "/",
            parent => parent,
        },
    }
}

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (_, operands) = parse_options("dirname", &arguments, "", USAGE, 1);
    if operands.len() != 1 {
        die(USAGE);
    }
    write_stdout(dirname(operands[0]));
    write_stdout("\n");
    raw::raw_exit(0)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
