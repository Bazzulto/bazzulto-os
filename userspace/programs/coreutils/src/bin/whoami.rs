// whoami
//
// Print the user name of the effective user ID, or the number when the
// passwd file does not know it.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use bazzulto_system::raw;
use coreutils::{args, die, write_stdout, IdentityDatabase};

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    if args().len() > 1 {
        die("usage: whoami");
    }
    let user_id = raw::raw_geteuid();
    let name = IdentityDatabase::load().user_name(user_id).unwrap_or_else(|| format!("{}", user_id));
    write_stdout(&format!("{}\n", name));
    raw::raw_exit(0)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
