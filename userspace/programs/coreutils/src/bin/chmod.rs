// POSIX — chmod
//
// chmod [-R] mode file...
//   mode is octal (755) or symbolic clauses separated by commas:
//   [ugoa...][+-=][rwxXst...]   e.g. u+x  g-w  a=r  o+rw

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use bazzulto_system::raw;
use coreutils::{apply_mode, args, c_path, die, directory_entries, file_status, join_path, target_status, write_error, FILE_TYPE_SYMLINK};

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let usage = "usage: chmod [-R] mode file...";
    let recursive = arguments.len() > 1 && arguments[1] == "-R";
    let mode_index = if recursive { 2 } else { 1 };
    if arguments.len() < mode_index + 2 {
        die(usage);
    }
    let specification = arguments[mode_index].as_str();
    // Reading the mask requires setting it; restore it at once.
    let umask = raw::raw_umask(0);
    raw::raw_umask(umask);
    if apply_mode(specification, 0, false, umask).is_none() {
        coreutils::write_stderr("chmod: invalid mode: '");
        coreutils::write_stderr(specification);
        die("'");
    }

    let mut exit_code = 0;
    for path in &arguments[mode_index + 1..] {
        if !change(path, specification, umask, recursive, true) {
            exit_code = 1;
        }
    }
    raw::raw_exit(exit_code)
}

fn change(path: &str, specification: &str, umask: u32, recursive: bool, is_operand: bool) -> bool {
    // chmod(2) follows symbolic links: an operand is changed through its
    // link, a link met while descending is left alone.
    let status = match if is_operand { target_status(path) } else { file_status(path) } {
        Ok(status) => status,
        Err(errno) => {
            write_error("chmod", path, errno);
            return false;
        }
    };
    if status.file_type() == FILE_TYPE_SYMLINK {
        return true;
    }
    let mode = apply_mode(specification, status.permissions(), status.is_directory(), umask).unwrap_or(status.permissions());
    let result = raw::raw_chmod(c_path(path).as_ptr(), mode);
    let mut succeeded = result >= 0;
    if !succeeded {
        write_error("chmod", path, result);
    }
    if recursive && status.is_directory() {
        match directory_entries(path) {
            Ok(names) => {
                for name in names {
                    succeeded &= change(&join_path(path, &name), specification, umask, recursive, false);
                }
            }
            Err(errno) => {
                write_error("chmod", path, errno);
                succeeded = false;
            }
        }
    }
    succeeded
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
