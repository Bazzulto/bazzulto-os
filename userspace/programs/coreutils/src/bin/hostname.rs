// hostname [name]
//
// Without an operand print the host name; with one operand set it (root
// only) and store it in the hostname file, which bzinit loads at boot.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use bazzulto_system::environment::{Environment, SpecialFile};
use bazzulto_system::raw;
use coreutils::{args, c_path, die, write_all, write_bytes_stdout, write_error};

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    match arguments.len() {
        1 => {
            // struct utsname: six 65-byte fields, nodename second.
            let mut utsname = [0u8; 6 * 65];
            raw::raw_uname(utsname.as_mut_ptr());
            let nodename = &utsname[65..130];
            let length = nodename.iter().position(|&byte| byte == 0).unwrap_or(nodename.len());
            let mut name = alloc::vec::Vec::from(&nodename[..length]);
            name.push(b'\n');
            write_bytes_stdout(&name);
        }
        2 if !arguments[1].starts_with('-') => {
            let name = arguments[1].as_bytes();
            let result = raw::raw_sethostname(name.as_ptr(), name.len());
            if result < 0 {
                write_error("hostname", &arguments[1], result);
                raw::raw_exit(1);
            }
            let hostname_file = Environment::get_special_file(SpecialFile::Hostname);
            let fd = raw::raw_creat(c_path(hostname_file).as_ptr(), 0o644);
            if fd < 0 {
                write_error("hostname", hostname_file, fd);
                raw::raw_exit(1);
            }
            let mut line = alloc::vec::Vec::from(name);
            line.push(b'\n');
            let written = write_all(fd as i32, &line);
            raw::raw_close(fd as i32);
            if let Err(errno) = written {
                write_error("hostname", hostname_file, errno);
                raw::raw_exit(1);
            }
        }
        _ => die("usage: hostname [name]"),
    }
    raw::raw_exit(0)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
