// POSIX — test expression, [ expression ]
//
// The same evaluator as the sh built-in (sh/src/test_expression.rs); this
// binary answers the file operators. Installed as /system/bin/test and,
// through the Makefile, as /system/bin/[.
// Exit status: 0 true, 1 false, 2 error.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

#[path = "../../../sh/src/test_expression.rs"]
mod test_expression;

use alloc::format;
use alloc::string::String;
use bazzulto_system::raw;
use coreutils::{args, base_name, file_status, target_status, write_stderr, FILE_TYPE_DIRECTORY, FILE_TYPE_FIFO, FILE_TYPE_REGULAR, FILE_TYPE_SYMLINK};

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let name = base_name(&arguments[0]);
    let operands = if name == "[" {
        if arguments.last().map(String::as_str) != Some("]") {
            write_stderr("[: missing ']'\n");
            raw::raw_exit(2);
        }
        &arguments[1..arguments.len() - 1]
    } else {
        &arguments[1..]
    };
    match test_expression::evaluate(operands, &file_test) {
        Ok(true) => raw::raw_exit(0),
        Ok(false) => raw::raw_exit(1),
        Err(message) => {
            write_stderr(&format!("{}: {}\n", name, message));
            raw::raw_exit(2)
        }
    }
}

fn file_test(operator: u8, path: &str) -> bool {
    let status = match if operator == b'L' { file_status(path) } else { target_status(path) } {
        Ok(status) => status,
        Err(_) => return false,
    };
    let permitted = |bit: u32| {
        let user = raw::raw_geteuid();
        if user == 0 {
            // The superuser passes every check but executing a file nobody may execute.
            bit != 0o1 || status.mode & 0o111 != 0 || status.is_directory()
        } else if user == status.user_id {
            status.mode & (bit << 6) != 0
        } else if raw::raw_getegid() == status.group_id {
            status.mode & (bit << 3) != 0
        } else {
            status.mode & bit != 0
        }
    };
    match operator {
        b'e' => true,
        b'f' => status.file_type() == FILE_TYPE_REGULAR,
        b'd' => status.file_type() == FILE_TYPE_DIRECTORY,
        b'p' => status.file_type() == FILE_TYPE_FIFO,
        b'L' => status.file_type() == FILE_TYPE_SYMLINK,
        b's' => status.size > 0,
        b'r' => permitted(0o4),
        b'w' => permitted(0o2),
        b'x' => permitted(0o1),
        _ => false,
    }
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(2)
}
