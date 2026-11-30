// POSIX — cp [-pRr] source target | cp [-pRr] source... directory
//
// Copy regular files. The copy gets the permission bits of its source.
//   -R, -r  copy directories recursively; symbolic links are copied as links
//   -p      also keep setuid/setgid/sticky bits and, as root, the owner

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use alloc::string::String;
use alloc::vec;
use bazzulto_system::raw;
use coreutils::{args, base_name, c_path, copy_file, die, directory_entries, file_status, join_path, parse_options, same_file, target_status, write_error, write_stderr, FileStatus, FILE_TYPE_SYMLINK};

const USAGE: &str = "usage: cp [-pRr] source... target";
const EEXIST: i64 = -17;

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (options, operands) = parse_options("cp", &arguments, "pRr", USAGE, 1);
    let preserve = options.iter().any(|(flag, _)| *flag == 'p');
    let recursive = options.iter().any(|(flag, _)| *flag != 'p');
    if operands.len() < 2 {
        die(USAGE);
    }
    let (target, sources) = operands.split_last().unwrap_or_else(|| die(USAGE));
    let target_is_directory = target_status(target).map(|status| status.is_directory()).unwrap_or(false);
    if sources.len() > 1 && !target_is_directory {
        write_error("cp", target, -20);
        raw::raw_exit(1);
    }

    let mut exit_code = 0;
    for source in sources {
        let destination = if target_is_directory { join_path(target, base_name(source)) } else { String::from(*target) };
        if !copy_entry(source, &destination, recursive, preserve) {
            exit_code = 1;
        }
    }
    raw::raw_exit(exit_code)
}

// Report each failure and keep going; true when everything was copied.
fn copy_entry(source: &str, destination: &str, recursive: bool, preserve: bool) -> bool {
    let fail = |path: &str, errno: i64| {
        write_error("cp", path, errno);
        false
    };
    if same_file(source, destination) {
        write_stderr(&format!("cp: '{}' and '{}' are the same file\n", source, destination));
        return false;
    }
    let status = match if recursive { file_status(source) } else { target_status(source) } {
        Ok(status) => status,
        Err(errno) => return fail(source, errno),
    };
    if status.file_type() == FILE_TYPE_SYMLINK {
        let mut link_target = vec![0u8; 4096];
        let length = raw::raw_readlink(c_path(source).as_ptr(), link_target.as_mut_ptr(), link_target.len());
        if length < 0 {
            return fail(source, length);
        }
        link_target.truncate(length as usize);
        link_target.push(0);
        let result = raw::raw_symlink(link_target.as_ptr(), c_path(destination).as_ptr());
        return result >= 0 || fail(destination, result);
    }
    if !status.is_directory() {
        if let Err((path, errno)) = copy_file(source, destination) {
            return fail(path, errno);
        }
        return !preserve || set_attributes(destination, &status, true);
    }
    if !recursive {
        write_stderr(&format!("cp: -r not specified; omitting directory '{}'\n", source));
        return false;
    }
    let source_prefix = format!("{}/", source.trim_end_matches('/'));
    if destination.starts_with(&source_prefix) {
        write_stderr(&format!("cp: cannot copy '{}' into itself\n", source));
        return false;
    }
    // Owner write and search bits let the copy be filled; the final mode is set after.
    let created = raw::raw_mkdir(c_path(destination).as_ptr(), status.permissions() | 0o700);
    if created < 0 && !(created == EEXIST && target_status(destination).map_or(false, |existing| existing.is_directory())) {
        return fail(destination, created);
    }
    let names = match directory_entries(source) {
        Ok(names) => names,
        Err(errno) => return fail(source, errno),
    };
    let mut copied_all = true;
    for name in names {
        copied_all &= copy_entry(&join_path(source, &name), &join_path(destination, &name), recursive, preserve);
    }
    copied_all && set_attributes(destination, &status, preserve)
}

// The mode of the source; with `preserve` also its special bits and, as root, its owner.
fn set_attributes(destination: &str, status: &FileStatus, preserve: bool) -> bool {
    let path = c_path(destination);
    let mut result = 0;
    if preserve && raw::raw_geteuid() == 0 {
        result = raw::raw_chown(path.as_ptr(), status.user_id, status.group_id);
    }
    if result >= 0 {
        let mode = if preserve { status.permissions() } else { status.permissions() & 0o777 };
        result = raw::raw_chmod(path.as_ptr(), mode);
    }
    if result < 0 {
        write_error("cp", destination, result);
    }
    result >= 0
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
