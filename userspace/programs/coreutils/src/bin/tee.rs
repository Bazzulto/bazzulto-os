// POSIX — tee [-a] [file...]
//
// Copy standard input to standard output and to each file; -a appends.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::vec::Vec;
use bazzulto_system::raw;
use coreutils::{args, c_path, parse_options, read_chunks, write_all, write_error, O_APPEND, O_CREAT, O_TRUNC, O_WRONLY};

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (options, operands) = parse_options("tee", &arguments, "a", "usage: tee [-a] [file...]", 1);
    let flags = O_WRONLY | O_CREAT | if options.is_empty() { O_TRUNC } else { O_APPEND };

    let mut exit_code = 0;
    let mut outputs: Vec<(i32, &str)> = alloc::vec![(1, "standard output")];
    for path in operands {
        let fd = raw::raw_open(c_path(path).as_ptr(), flags, 0o666);
        if fd < 0 {
            write_error("tee", path, fd);
            exit_code = 1;
        } else {
            outputs.push((fd as i32, path));
        }
    }
    let read_result = read_chunks(0, |chunk| {
        // An output that fails is reported once and dropped.
        outputs.retain(|&(fd, name)| match write_all(fd, chunk) {
            Ok(()) => true,
            Err(errno) => {
                write_error("tee", name, errno);
                exit_code = 1;
                false
            }
        });
        true
    });
    if let Err(errno) = read_result {
        write_error("tee", "standard input", errno);
        exit_code = 1;
    }
    raw::raw_exit(exit_code)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
