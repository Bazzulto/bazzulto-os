// stat [-c format] file...
//
// Print file metadata. Format sequences:
//   %n name   %s size   %b blocks   %B block size   %i inode   %h links
//   %a octal permissions   %A symbolic mode   %F file type
//   %u %g numeric owner and group   %U %G owner and group names
//   %x %y %z access, modify and change time (ISO 8601, UTC)
//   %X %Y %Z the same as seconds since the Epoch
// A symbolic link is described itself, not the file it points to.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use alloc::string::String;
use bazzulto_system::raw;
use bazzulto_system::time::DateTime;
use coreutils::{args, die, file_status, mode_string, write_error, write_stdout, FileStatus, IdentityDatabase};
use coreutils::{FILE_TYPE_BLOCK, FILE_TYPE_CHARACTER, FILE_TYPE_DIRECTORY, FILE_TYPE_FIFO, FILE_TYPE_SOCKET, FILE_TYPE_SYMLINK};

const DEFAULT_FORMAT: &str = "  File: %n\n  Size: %s\tBlocks: %b\tIO Block: %B\t%F\n Inode: %i\tLinks: %h\nAccess: (%a/%A)\tUid: (%u/%U)\tGid: (%g/%G)\nAccess: %x\nModify: %y\nChange: %z";

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let usage = "usage: stat [-c format] file...";
    let (format, first_file) = if arguments.len() > 2 && arguments[1] == "-c" {
        (arguments[2].as_str(), 3)
    } else {
        (DEFAULT_FORMAT, 1)
    };
    if first_file >= arguments.len() || arguments[first_file].starts_with('-') {
        die(usage);
    }

    let identities = IdentityDatabase::load();
    let mut exit_code = 0;
    for path in &arguments[first_file..] {
        match file_status(path) {
            Ok(status) => {
                let mut text = render(format, path, &status, &identities);
                text.push('\n');
                write_stdout(&text);
            }
            Err(errno) => {
                write_error("stat", path, errno);
                exit_code = 1;
            }
        }
    }
    raw::raw_exit(exit_code)
}

fn render(format: &str, path: &str, status: &FileStatus, identities: &IdentityDatabase) -> String {
    let iso_time = |seconds: u64| DateTime::from_unix(seconds as i64, 0).to_rfc3339();
    let mut output = String::new();
    let mut characters = format.chars();
    while let Some(character) = characters.next() {
        if character != '%' {
            output.push(character);
            continue;
        }
        match characters.next() {
            Some('n') => output.push_str(path),
            Some('s') => output.push_str(&format!("{}", status.size)),
            Some('b') => output.push_str(&format!("{}", status.blocks)),
            Some('B') => output.push_str(&format!("{}", status.block_size)),
            Some('i') => output.push_str(&format!("{}", status.inode)),
            Some('h') => output.push_str(&format!("{}", status.link_count)),
            Some('a') => output.push_str(&format!("{:o}", status.permissions())),
            Some('A') => output.push_str(&mode_string(status.mode)),
            Some('F') => output.push_str(match status.file_type() {
                FILE_TYPE_DIRECTORY => "directory",
                FILE_TYPE_SYMLINK => "symbolic link",
                FILE_TYPE_FIFO => "fifo",
                FILE_TYPE_CHARACTER => "character special file",
                FILE_TYPE_BLOCK => "block special file",
                FILE_TYPE_SOCKET => "socket",
                _ => "regular file",
            }),
            Some('u') => output.push_str(&format!("{}", status.user_id)),
            Some('g') => output.push_str(&format!("{}", status.group_id)),
            Some('U') => output.push_str(&identities.user_name(status.user_id).unwrap_or_else(|| String::from("UNKNOWN"))),
            Some('G') => output.push_str(&identities.group_name(status.group_id).unwrap_or_else(|| String::from("UNKNOWN"))),
            Some('x') => output.push_str(&iso_time(status.access_time)),
            Some('y') => output.push_str(&iso_time(status.modify_time)),
            Some('z') => output.push_str(&iso_time(status.change_time)),
            Some('X') => output.push_str(&format!("{}", status.access_time)),
            Some('Y') => output.push_str(&format!("{}", status.modify_time)),
            Some('Z') => output.push_str(&format!("{}", status.change_time)),
            Some('%') => output.push('%'),
            Some(other) => {
                output.push('%');
                output.push(other);
            }
            None => output.push('%'),
        }
    }
    output
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
