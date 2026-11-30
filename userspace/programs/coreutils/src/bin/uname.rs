// POSIX — uname
//
// uname [-amnrsv]   (no option is the same as -s)

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::raw;
use coreutils::{args, die, write_stdout};

// utsname is six NUL-terminated fields of 65 bytes: sysname, nodename,
// release, version, machine, domainname.
const FIELD_LENGTH: usize = 65;

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    // One flag per utsname field, in output order: s n r v m.
    let mut selected = [false; 5];
    for argument in &arguments[1..] {
        if !argument.starts_with('-') || argument.len() < 2 {
            die("usage: uname [-amnrsv]");
        }
        for flag in argument[1..].chars() {
            match flag {
                'a' => selected = [true; 5],
                's' => selected[0] = true,
                'n' => selected[1] = true,
                'r' => selected[2] = true,
                'v' => selected[3] = true,
                'm' => selected[4] = true,
                _ => die("usage: uname [-amnrsv]"),
            }
        }
    }
    if !selected.contains(&true) {
        selected[0] = true;
    }

    let mut utsname = [0u8; 6 * FIELD_LENGTH];
    let result = raw::raw_uname(utsname.as_mut_ptr());
    if result < 0 {
        coreutils::write_error("uname", "cannot get system name", result);
        raw::raw_exit(1);
    }
    let mut fields: Vec<&str> = Vec::new();
    for index in 0..5 {
        if selected[index] {
            let field = &utsname[index * FIELD_LENGTH..(index + 1) * FIELD_LENGTH];
            let length = field.iter().position(|&byte| byte == 0).unwrap_or(FIELD_LENGTH);
            fields.push(core::str::from_utf8(&field[..length]).unwrap_or("?"));
        }
    }
    let mut line: String = fields.join(" ");
    line.push('\n');
    write_stdout(&line);
    raw::raw_exit(0)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
