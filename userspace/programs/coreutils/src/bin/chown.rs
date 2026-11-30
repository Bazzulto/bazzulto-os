// POSIX — chown
//
// chown [-R] owner[:group] file...
// chown [-R] :group file...
// Names come from the passwd and group files; decimal ids are accepted.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use bazzulto_system::raw;
use coreutils::{args, c_path, die, directory_entries, file_status, join_path, write_error, write_stderr, IdentityDatabase, FILE_TYPE_SYMLINK};

// chown(2) leaves an id unchanged when it is passed as -1.
const UNCHANGED: u32 = u32::MAX;

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let recursive = arguments.len() > 1 && arguments[1] == "-R";
    let owner_index = if recursive { 2 } else { 1 };
    if arguments.len() < owner_index + 2 {
        die("usage: chown [-R] owner[:group] file...");
    }

    let identities = IdentityDatabase::load();
    let specification = arguments[owner_index].as_str();
    let (owner_name, group_name) = match specification.split_once(':') {
        Some((owner, group)) => (owner, group),
        None => (specification, ""),
    };
    let user_id = if owner_name.is_empty() {
        UNCHANGED
    } else {
        identities.user_id(owner_name).unwrap_or_else(|| {
            write_stderr("chown: invalid user: '");
            write_stderr(owner_name);
            die("'")
        })
    };
    let group_id = if group_name.is_empty() {
        UNCHANGED
    } else {
        identities.group_id(group_name).unwrap_or_else(|| {
            write_stderr("chown: invalid group: '");
            write_stderr(group_name);
            die("'")
        })
    };

    let mut exit_code = 0;
    for path in &arguments[owner_index + 1..] {
        if !change(path, user_id, group_id, recursive, true) {
            exit_code = 1;
        }
    }
    raw::raw_exit(exit_code)
}

fn change(path: &str, user_id: u32, group_id: u32, recursive: bool, is_operand: bool) -> bool {
    // chown(2) follows symbolic links and there is no lchown: a link met
    // while descending is left alone so its target outside the tree is not changed.
    let status = file_status(path);
    if !is_operand && status.as_ref().map_or(false, |status| status.file_type() == FILE_TYPE_SYMLINK) {
        return true;
    }
    let result = raw::raw_chown(c_path(path).as_ptr(), user_id, group_id);
    let mut succeeded = result >= 0;
    if !succeeded {
        write_error("chown", path, result);
    }
    if recursive && status.map_or(false, |status| status.is_directory()) {
        match directory_entries(path) {
            Ok(names) => {
                for name in names {
                    succeeded &= change(&join_path(path, &name), user_id, group_id, recursive, false);
                }
            }
            Err(errno) => {
                write_error("chown", path, errno);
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
