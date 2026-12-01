// POSIX — su (switch user)
//
// Setuid-root binary (mode 4755). When exec'd by uid=1000, the kernel
// sets euid=0 via the setuid bit, allowing su to change identity.
//
// Usage: su [username]   (default: "system")
//
// A password is asked unless the caller's real uid is 0 or already the
// target's uid: changing to another identity needs that identity's
// password. It is read from the terminal (/dev/tty) with echo off, by
// the same code as passwd (coreutils::password_prompt), so a password is
// typed by a person, never piped in; standard input is left to the new
// shell (`printf 'id\n' | su` runs `id` as root after the password is typed).
//
// The shadow password field and its hash are defined in
// userspace/programs/accounts/src/password.rs, which `passwd` and `useradd`
// use too; this program includes that file instead of keeping a copy.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use bazzulto_system::raw;
use bazzulto_system::environment::{Environment, SpecialFile};

#[allow(dead_code)]
#[path = "../../../../../kernel/src/crypto/sha256.rs"]
mod sha256;
#[allow(dead_code)]
#[path = "../../../accounts/src/password.rs"]
mod password;

use password::password_matches;
use coreutils::password_prompt::read_passwords;

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, _envp: *const *const u8) -> ! {
    // Parse target username from argv (default: "system").
    let mut target_user = b"system" as &[u8];
    if argc > 1 && !argv.is_null() {
        let arg1 = unsafe { *argv.add(1) };
        if !arg1.is_null() {
            let mut len = 0;
            while unsafe { *arg1.add(len) } != 0 && len < 64 { len += 1; }
            target_user = unsafe { core::slice::from_raw_parts(arg1, len) };
        }
    }

    // Resolve uid/gid/shell from passwd.
    let mut target_uid: u32 = 0;
    let mut target_gid: u32 = 0;
    let mut shell_buf = [0u8; 128];
    let mut shell_len: usize = 0;
    if !resolve_user_from_passwd(target_user, &mut target_uid, &mut target_gid, &mut shell_buf, &mut shell_len) {
        raw::raw_write(2, b"su: unknown user\n".as_ptr(), 17);
        raw::raw_exit(1);
    }

    // Password check: root needs none, nor does a user becoming itself.
    let real_uid = raw::raw_getuid();
    if real_uid != 0 && target_uid != real_uid {
        // Read expected hash from shadow.
        let mut expected_hash = [0u8; 128];
        let mut hash_len: usize = 0;
        if !read_shadow_hash(target_user, &mut expected_hash, &mut hash_len) {
            raw::raw_write(2, b"su: authentication failure\n".as_ptr(), 27);
            raw::raw_exit(1);
        }
        // Locked account (* or !)
        if hash_len == 1 && (expected_hash[0] == b'*' || expected_hash[0] == b'!') {
            raw::raw_write(2, b"su: account locked\n".as_ptr(), 19);
            raw::raw_exit(1);
        }

        // From the terminal with echo off, never from standard input
        // (coreutils::password_prompt; passwd asks the same way).
        let typed = match read_passwords(&["Password: "]) {
            Ok(mut answers) => answers.remove(0),
            Err(reason) => {
                coreutils::write_stderr(&alloc::format!("su: {}\n", reason));
                raw::raw_exit(1);
            }
        };

        if !password_matches(&expected_hash[..hash_len], &typed) {
            raw::raw_write(2, b"su: authentication failure\n".as_ptr(), 27);
            raw::raw_exit(1);
        }
    }

    // Fork + exec pattern (standard Unix su behavior).
    // su stays alive as parent, waits for the child shell to exit,
    // then su itself exits.  This ensures the original shell (grandparent)
    // properly resumes when the user types `exit`.
    let pid = raw::raw_fork();
    if pid < 0 {
        raw::raw_write(2, b"su: fork failed\n".as_ptr(), 16);
        raw::raw_exit(1);
    }
    if pid == 0 {
        // Child: drop privileges and exec the target shell.
        raw::raw_setgid(target_gid);
        raw::raw_setuid(target_uid);
        let argv_exec: [*const u8; 1] = [core::ptr::null()];
        let envp_exec: [*const u8; 1] = [core::ptr::null()];
        raw::raw_exec(shell_buf.as_ptr(), argv_exec.as_ptr(), envp_exec.as_ptr());
        raw::raw_write(2, b"su: exec failed\n".as_ptr(), 16);
        raw::raw_exit(1);
    }
    // Parent (su): wait for the child shell to exit.
    let mut status: i32 = 0;
    raw::raw_wait(pid as i32, &mut status, 0);
    // Child exited — su exits with its status, returning control to the original shell.
    raw::raw_exit((status >> 8) & 0xFF)
}

/// Read /system/config/passwd and find the line matching `username`.
/// Fills uid, gid, and shell path. Returns false if not found.
fn resolve_user_from_passwd(
    username: &[u8],
    uid: &mut u32,
    gid: &mut u32,
    shell: &mut [u8; 128],
    shell_len: &mut usize,
) -> bool {
    let content = match coreutils::read_file(Environment::get_special_file(SpecialFile::Passwd)) {
        Ok(content) => content,
        Err(_) => return false,
    };

    // Parse: name:x:uid:gid:gecos:home:shell
    let mut start = 0;
    while start < content.len() {
        let end = content[start..].iter().position(|&b| b == b'\n')
            .map(|p| start + p).unwrap_or(content.len());
        let line = &content[start..end];
        start = end + 1;

        // Find colons.
        let mut colons = [0usize; 6];
        let mut cc = 0;
        for (i, &b) in line.iter().enumerate() {
            if b == b':' && cc < 6 { colons[cc] = i; cc += 1; }
        }
        if cc < 6 { continue; }

        let name = &line[..colons[0]];
        if name != username { continue; }

        // Parse uid (between colon[1] and colon[2]).
        *uid = parse_u32(&line[colons[1]+1..colons[2]]);
        // Parse gid (between colon[2] and colon[3]).
        *gid = parse_u32(&line[colons[2]+1..colons[3]]);
        // Shell (after colon[5]).
        let sh = &line[colons[5]+1..];
        let slen = sh.len().min(127);
        shell[..slen].copy_from_slice(&sh[..slen]);
        *shell_len = slen;
        return true;
    }
    false
}

/// Read /system/config/shadow and find the hash for `username`.
fn read_shadow_hash(username: &[u8], hash: &mut [u8; 128], hash_len: &mut usize) -> bool {
    let content = match coreutils::read_file(Environment::get_special_file(SpecialFile::Shadow)) {
        Ok(content) => content,
        Err(_) => return false,
    };

    let mut start = 0;
    while start < content.len() {
        let end = content[start..].iter().position(|&b| b == b'\n')
            .map(|p| start + p).unwrap_or(content.len());
        let line = &content[start..end];
        start = end + 1;

        // name:hash:...
        let colon1 = match line.iter().position(|&b| b == b':') {
            Some(p) => p,
            None => continue,
        };
        let name = &line[..colon1];
        if name != username { continue; }

        let rest = &line[colon1+1..];
        let colon2 = rest.iter().position(|&b| b == b':').unwrap_or(rest.len());
        let h = &rest[..colon2];
        let hlen = h.len().min(127);
        hash[..hlen].copy_from_slice(&h[..hlen]);
        *hash_len = hlen;
        return true;
    }
    false
}

fn parse_u32(bytes: &[u8]) -> u32 {
    let mut val: u32 = 0;
    for &b in bytes {
        if b >= b'0' && b <= b'9' { val = val * 10 + (b - b'0') as u32; }
    }
    val
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! { raw::raw_exit(1) }
