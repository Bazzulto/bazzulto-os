// POSIX — env [-i] [-u name]... [name=value]... [command [argument...]]
//
// Without a command, print the environment after the changes. With one,
// run it in that environment: 126 when it cannot run, 127 when not found.
//   -i, -  start from an empty environment
//   -u     remove `name`

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use alloc::vec::Vec;
use bazzulto_system::environment::Environment;
use bazzulto_system::raw;
use coreutils::{c_path, die, find_in_path, write_stderr, write_stdout};

const USAGE: &str = "usage: env [-i] [-u name]... [name=value]... [command [argument...]]";

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = Environment::args();
    let mut index = 1;
    while index < arguments.len() {
        match arguments[index].as_str() {
            "-i" | "-" => Environment::clearenv(),
            "-u" => {
                index += 1;
                Environment::delete(arguments.get(index).unwrap_or_else(|| die(USAGE)));
            }
            "--" => {
                index += 1;
                break;
            }
            option if option.starts_with("-u") => Environment::delete(&option[2..]),
            option if option.starts_with('-') => die(USAGE),
            _ => break,
        }
        index += 1;
    }
    while let Some((name, value)) = arguments.get(index).and_then(|argument| argument.split_once('=')) {
        Environment::set(name, value);
        index += 1;
    }

    let environment = Environment::all();
    if index == arguments.len() {
        for (name, value) in &environment {
            write_stdout(&format!("{}={}\n", name, value));
        }
        raw::raw_exit(0);
    }

    let command = &arguments[index];
    let program = find_in_path(command).unwrap_or_else(|| {
        write_stderr(&format!("env: {}: not found\n", command));
        raw::raw_exit(127)
    });
    let argument_bytes: Vec<Vec<u8>> = arguments[index..].iter().map(|argument| c_path(argument)).collect();
    let environment_bytes: Vec<Vec<u8>> = environment.iter().map(|(name, value)| c_path(&format!("{}={}", name, value))).collect();
    let pointers = |strings: &Vec<Vec<u8>>| -> Vec<*const u8> {
        strings.iter().map(|bytes| bytes.as_ptr()).chain(core::iter::once(core::ptr::null())).collect()
    };
    raw::raw_exec(c_path(&program).as_ptr(), pointers(&argument_bytes).as_ptr(), pointers(&environment_bytes).as_ptr());
    write_stderr(&format!("env: {}: cannot execute\n", command));
    raw::raw_exit(126)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
