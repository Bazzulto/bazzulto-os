#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use bazzulto_system::raw;
use coreutils::{die, write_stdout};

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let mut buffer = [0u8; 4096];
    let result = raw::raw_getcwd(buffer.as_mut_ptr(), buffer.len());
    if result <= 0 {
        die("pwd: cannot get current directory");
    }

    // result is the number of bytes written including the null terminator.
    let length = (result as usize).saturating_sub(1); // strip null terminator
    write_stdout(&bazzulto_system::name_bytes::decode_name_bytes(&buffer[..length]));
    write_stdout("\n");

    raw::raw_exit(0)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
