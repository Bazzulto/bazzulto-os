// groups [user...] — print the groups a user belongs to.
//
// The groups come from the account files, not from the running process:
// the primary group (the gid of the passwd line) first, then every group
// whose member list in /system/config/group names the user
// (records::group_names_of). Without an operand the user is the one of the
// real uid. With operands, each line is "user : group group ...", as GNU
// groups prints them.
//
// Exit status: 0, or 1 when a user does not exist.

#![no_std]
#![no_main]
extern crate alloc;

use accounts::records::{find_user, find_user_by_id, group_names_of};
use accounts::{account_file_path, fail, read_account_file};
use alloc::format;
use bazzulto_system::environment::SpecialFile;
use bazzulto_system::raw;
use coreutils::{args, parse_options, strerror, write_stderr, write_stdout};

const TOOL: &str = "groups";

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (_, operands) = parse_options(TOOL, &arguments, "", "usage: groups [user...]", 2);
    let read = |file: SpecialFile| {
        read_account_file(file)
            .unwrap_or_else(|error| fail(TOOL, &format!("{}: {}", account_file_path(file), strerror(error)), 1))
    };
    let passwd = read(SpecialFile::Passwd);
    let group = read(SpecialFile::Group);

    if operands.is_empty() {
        let user_id = raw::raw_getuid();
        let Some(entry) = find_user_by_id(&passwd, user_id) else {
            fail(TOOL, &format!("uid {} has no passwd entry", user_id), 1)
        };
        write_stdout(&format!("{}\n", group_names_of(&group, entry.name, entry.group_id).join(" ")));
        raw::raw_exit(0);
    }
    let mut status = 0;
    for name in operands {
        match find_user(&passwd, name) {
            Some(entry) => write_stdout(&format!(
                "{} : {}\n",
                name,
                group_names_of(&group, entry.name, entry.group_id).join(" ")
            )),
            None => {
                write_stderr(&format!("{}: '{}': no such user\n", TOOL, name));
                status = 1;
            }
        }
    }
    raw::raw_exit(status)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
