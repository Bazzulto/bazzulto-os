// yes [string...]
//
// Write the operands joined by spaces, or "y", on a line, until writing fails.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::string::String;
use bazzulto_system::raw;
use coreutils::{args, write_all};

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let mut line = if arguments.len() > 1 { arguments[1..].join(" ") } else { String::from("y") };
    line.push('\n');
    // Batch the lines so each write moves a few kilobytes.
    let block = line.repeat(4096 / line.len() + 1);
    while write_all(1, block.as_bytes()).is_ok() {}
    raw::raw_exit(1)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
