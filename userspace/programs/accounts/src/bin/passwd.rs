// passwd [user] — change a password.
//
// Installed setuid root (mode 4755, tools/mkfs_btrfs): whoever runs it, the
// kernel starts it with effective uid 0 (exec honours S_ISUID), which it
// needs to read and replace /system/config/shadow (0600 root). Because it
// runs with that power for anyone, the rules are decided by the *real* uid,
// the one of the person who typed the command:
//
//   real uid 0     may change any user's password, without the old one;
//   any other uid  may change only its own, and must type the current one.
//
// Exit status (as Linux passwd(1)): 0 changed, 1 permission denied or wrong
// current password, 2 usage, 3 other failure (nothing changed), 5 the
// account files are busy, 6 unknown user.

#![no_std]
#![no_main]
extern crate alloc;

use accounts::password::{hash_password, password_matches};
use accounts::records::{find_user, find_user_by_id, replace_shadow_field, shadow_field};
use accounts::{account_file_path, fail, new_salt, read_account_file, read_passwords, replace_file, AccountLock};
use alloc::format;
use alloc::string::String;
use bazzulto_system::environment::SpecialFile;
use bazzulto_system::raw;
use coreutils::{args, parse_options, strerror, write_stdout};

const TOOL: &str = "passwd";
const USAGE: &str = "usage: passwd [user]";

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (_, operands) = parse_options(TOOL, &arguments, "", USAGE, 2);
    if operands.len() > 1 {
        fail(TOOL, USAGE, 2);
    }

    let passwd = read_account_file(SpecialFile::Passwd)
        .unwrap_or_else(|error| fail(TOOL, &format!("{}: {}", account_file_path(SpecialFile::Passwd), strerror(error)), 3));
    let real_user_id = raw::raw_getuid();
    let target = match operands.first() {
        Some(name) => match find_user(&passwd, name) {
            Some(entry) => entry,
            None => fail(TOOL, &format!("user '{}' does not exist", name), 6),
        },
        None => match find_user_by_id(&passwd, real_user_id) {
            Some(entry) => entry,
            None => fail(TOOL, &format!("uid {} has no passwd entry", real_user_id), 6),
        },
    };
    if real_user_id != 0 && target.user_id != real_user_id {
        fail(TOOL, &format!("you may not change the password of {}", target.name), 1);
    }

    write_stdout(&format!("Changing password for {}\n", target.name));
    if real_user_id != 0 {
        let current = read_passwords(&["Current password: "]).unwrap_or_else(|reason| fail(TOOL, reason, 3));
        let shadow = read_account_file(SpecialFile::Shadow).unwrap_or_else(|error| fail(TOOL, strerror(error), 3));
        let field = shadow_field(&shadow, target.name).unwrap_or("");
        if !password_matches(field.as_bytes(), &current[0]) {
            fail(TOOL, "authentication failure; password unchanged", 1);
        }
    }
    let typed = read_passwords(&["New password: ", "Retype new password: "])
        .unwrap_or_else(|reason| fail(TOOL, reason, 3));
    if typed[0] != typed[1] {
        fail(TOOL, "the passwords do not match; password unchanged", 3);
    }
    if typed[0].is_empty() {
        fail(TOOL, "empty password refused; password unchanged", 3);
    }
    let salt = new_salt().unwrap_or_else(|error| fail(TOOL, &format!("no random salt: {}", strerror(error)), 3));
    let field: String = hash_password(&salt, &typed[0]);

    // Read shadow again under the lock: another tool may have changed it
    // while this one waited at the prompt.
    let lock = AccountLock::acquire().unwrap_or_else(|reason| fail(TOOL, &reason, 5));
    let shadow_path = account_file_path(SpecialFile::Shadow);
    let shadow = match read_account_file(SpecialFile::Shadow) {
        Ok(shadow) => shadow,
        Err(error) => lock.fail(TOOL, &format!("{}: {}", shadow_path, strerror(error)), 3),
    };
    let Some(edited) = replace_shadow_field(&shadow, target.name, &field) else {
        lock.fail(TOOL, &format!("{} has no shadow entry", target.name), 3)
    };
    if let Err(error) = replace_file(&lock, shadow_path, &edited) {
        lock.fail(TOOL, &format!("{}: {}; password unchanged", shadow_path, strerror(error)), 3);
    }
    lock.release();
    write_stdout("passwd: password updated\n");
    raw::raw_exit(0)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(3)
}
