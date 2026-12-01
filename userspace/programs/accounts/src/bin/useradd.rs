// useradd [-d home] [-s shell] [-g group] [-G group,...] name — add a user.
//
// Root only. Adds one line to each account file and creates the home
// directory:
//
//   passwd  name:x:<id>:<gid>:name:<home>:<shell>
//   shadow  name:!:0:0:99999:7:::      "!" locks it until `passwd name`
//   group   name:x:<id>:               a group of its own, unless -g
//
// <id> is the lowest number >= 1000 that is neither a uid nor a gid
// (records::next_free_id). The home is /home/<name> on the root volume
// (-d chooses another path), owned by the new user, mode 0700. -s sets the
// shell (default /system/bin/sh), -g names an existing primary group
// instead of a new one, -G adds the user to existing groups.
//
// All or nothing. Everything is checked first; then the home directory is
// created (an existing path is refused, nothing written yet); then group,
// shadow and passwd are replaced, each with replace_file, which leaves a
// file either wholly old or wholly new. If a step fails, the steps already
// done are undone in reverse order: the files already replaced get their
// text from before back (through replace_file again), and the new home is
// removed. So a failed useradd leaves the system as it found it, and says
// so ("user 'x' not added"); if an undo step fails too, the message names
// what is left.
//
// passwd is replaced last, because a user exists for `su` and `id` only
// once its passwd line does: a crash (no undo runs) between two steps
// leaves at most a group, a shadow line and a home that no user owns, never
// a user without a shadow entry.
//
// Exit status (as Linux useradd(8)): 0 added, 1 not root or a file could
// not be written (nothing added), 2 usage, 3 invalid name, shell or home, 5 the account
// files are busy, 6 unknown group, 9 name already in use, 12 the home
// directory could not be created.

#![no_std]
#![no_main]
extern crate alloc;

use accounts::records::{
    add_group_member, append_line, find_group, find_user, next_free_id, valid_field, valid_user_name,
};
use accounts::{account_file_path, fail, read_account_file, replace_file, AccountLock};
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::environment::SpecialFile;
use bazzulto_system::raw;
use coreutils::{args, c_path, parse_options, strerror};

const TOOL: &str = "useradd";
const USAGE: &str = "usage: useradd [-d home] [-s shell] [-g group] [-G group,...] name";

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (options, operands) = parse_options(TOOL, &arguments, "d:s:g:G:", USAGE, 2);
    if operands.len() != 1 {
        fail(TOOL, USAGE, 2);
    }
    if raw::raw_getuid() != 0 {
        fail(TOOL, "only root may add users", 1);
    }
    let option = |flag: char| options.iter().rev().find(|(option, _)| *option == flag).map(|(_, value)| *value);
    let name = operands[0];
    let home = option('d').map(String::from).unwrap_or_else(|| format!("/home/{}", name));
    let shell = option('s').unwrap_or("/system/bin/sh");
    let extra_groups: Vec<&str> = option('G').map(|list| list.split(',').filter(|g| !g.is_empty()).collect()).unwrap_or_default();

    if !valid_user_name(name) {
        fail(TOOL, &format!("invalid user name '{}'", name), 3);
    }
    for (what, path) in [("home directory", home.as_str()), ("shell", shell)] {
        if !path.starts_with('/') || !valid_field(path) {
            fail(TOOL, &format!("invalid {} '{}'", what, path), 3);
        }
    }

    let lock = AccountLock::acquire().unwrap_or_else(|reason| fail(TOOL, &reason, 5));
    let read = |file: SpecialFile| match read_account_file(file) {
        Ok(text) => text,
        Err(error) => lock.fail(TOOL, &format!("{}: {}", account_file_path(file), strerror(error)), 1),
    };
    let passwd = read(SpecialFile::Passwd);
    let shadow = read(SpecialFile::Shadow);
    let original_group = read(SpecialFile::Group);
    let mut group = original_group.clone();

    if find_user(&passwd, name).is_some() {
        lock.fail(TOOL, &format!("user '{}' already exists", name), 9);
    }
    let id = next_free_id(&passwd, &group);
    let primary_group_id = match option('g') {
        Some(wanted) => match find_group(&group, wanted) {
            Some(entry) => entry.group_id,
            None => lock.fail(TOOL, &format!("group '{}' does not exist", wanted), 6),
        },
        None => {
            if find_group(&group, name).is_some() {
                lock.fail(TOOL, &format!("group '{}' already exists; use -g", name), 9);
            }
            group = append_line(&group, &format!("{}:x:{}:", name, id));
            id
        }
    };
    for wanted in &extra_groups {
        group = match add_group_member(&group, wanted, name) {
            Some(edited) => edited,
            None => lock.fail(TOOL, &format!("group '{}' does not exist", wanted), 6),
        };
    }

    // The home directory: created by root, then given to the new user. An
    // existing path is refused so that useradd never takes over a directory
    // that holds someone else's files.
    let home_c = c_path(&home);
    let made = raw::raw_mkdir(home_c.as_ptr(), 0o700);
    if made < 0 {
        lock.fail(TOOL, &format!("cannot create {}: {}", home, strerror(made)), 12);
    }
    // mkdir's mode passed through the umask; chmod sets 0700 exactly.
    if raw::raw_chown(home_c.as_ptr(), id, primary_group_id) < 0 || raw::raw_chmod(home_c.as_ptr(), 0o700) < 0 {
        raw::raw_rmdir(home_c.as_ptr());
        lock.fail(TOOL, &format!("cannot give {} to {}", home, name), 12);
    }

    let updates = [
        (SpecialFile::Group, group, original_group),
        (SpecialFile::Shadow, append_line(&shadow, &format!("{}:!:0:0:99999:7:::", name)), shadow.clone()),
        (SpecialFile::Passwd, append_line(&passwd, &format!("{}:x:{}:{}:{}:{}:{}", name, id, primary_group_id, name, home, shell)), passwd.clone()),
    ];
    for (done, (file, text, _)) in updates.iter().enumerate() {
        let path = account_file_path(*file);
        let Err(error) = replace_file(&lock, path, text) else { continue };
        // Undo, newest first: the files already replaced, then the home.
        let mut message = format!("{}: {}", path, strerror(error));
        for (file, _, original) in updates[..done].iter().rev() {
            let path = account_file_path(*file);
            if let Err(error) = replace_file(&lock, path, original) {
                message.push_str(&format!("; could not restore {}: {}", path, strerror(error)));
            }
        }
        let removed = raw::raw_rmdir(home_c.as_ptr());
        if removed < 0 {
            message.push_str(&format!("; could not remove {}: {}", home, strerror(removed)));
        }
        lock.fail(TOOL, &format!("{}; user '{}' not added", message, name), 1);
    }
    lock.release();
    raw::raw_exit(0)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
