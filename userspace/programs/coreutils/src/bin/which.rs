// which [-a] name...
//
// Print the path of each executable found in PATH; -a prints every match.
// Exit 1 when a name is not found.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::vec::Vec;
use bazzulto_system::raw;
use coreutils::{all_in_path, args, die, write_stdout};

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let mut print_all = false;
    let mut names: Vec<&str> = Vec::new();
    for argument in &arguments[1..] {
        match argument.as_str() {
            "-a" => print_all = true,
            other => names.push(other),
        }
    }
    if names.is_empty() {
        die("usage: which [-a] name...");
    }

    let mut exit_code = 0;
    for name in names {
        let matches = all_in_path(name);
        if matches.is_empty() {
            exit_code = 1;
        }
        for path in matches.iter().take(if print_all { usize::MAX } else { 1 }) {
            write_stdout(path);
            write_stdout("\n");
        }
    }
    raw::raw_exit(exit_code)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
