// POSIX — rm [-fRr] file...
//
//   -f      do not complain about missing files or missing operands
//   -R, -r  remove directories and their contents; symbolic links are
//           removed, never followed. "/", "." and ".." are refused.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use bazzulto_system::raw;
use coreutils::{args, base_name, c_path, die, directory_entries, file_status, join_path, parse_options, same_file, write_error, write_stderr};

const USAGE: &str = "usage: rm [-fRr] file...";
const ENOENT: i64 = -2;
const EISDIR: i64 = -21;

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (options, operands) = parse_options("rm", &arguments, "fRr", USAGE, 1);
    let force = options.iter().any(|(flag, _)| *flag == 'f');
    let recursive = options.iter().any(|(flag, _)| *flag != 'f');
    if operands.is_empty() && !force {
        die(USAGE);
    }
    let mut exit_code = 0;
    for path in operands {
        let name = base_name(path);
        if name == "." || name == ".." {
            write_stderr(&format!("rm: refusing to remove '.' or '..': {}\n", path));
            exit_code = 1;
        } else if recursive && file_status(path).map_or(false, |status| status.is_directory()) && same_file(path, "/") {
            write_stderr("rm: refusing to remove '/'\n");
            exit_code = 1;
        } else if !remove(path, force, recursive) {
            exit_code = 1;
        }
    }
    raw::raw_exit(exit_code)
}

// Report each failure and keep going; true when everything was removed.
fn remove(path: &str, force: bool, recursive: bool) -> bool {
    let result = match file_status(path) {
        Ok(status) if status.is_directory() => {
            if !recursive {
                EISDIR
            } else {
                let mut removed_all = true;
                match directory_entries(path) {
                    Ok(names) => {
                        for name in names {
                            removed_all &= remove(&join_path(path, &name), force, recursive);
                        }
                    }
                    Err(errno) => {
                        write_error("rm", path, errno);
                        return false;
                    }
                }
                if !removed_all {
                    return false;
                }
                raw::raw_rmdir(c_path(path).as_ptr())
            }
        }
        Ok(_) => raw::raw_unlink(c_path(path).as_ptr()),
        Err(errno) => errno,
    };
    if result < 0 && !(force && result == ENOENT) {
        write_error("rm", path, result);
        return false;
    }
    true
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
