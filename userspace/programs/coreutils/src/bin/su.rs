// POSIX — su (switch user)
//
// Setuid-root binary (mode 4755). When exec'd by uid=1000, the kernel
// sets euid=0 via the setuid bit, allowing su to change identity.
//
// Usage: su [username]   (default: "system")
//
// The shadow password field is "$5b$<salt>$<hex>": <hex> is the lowercase
// hex of D(PASSWORD_ROUNDS), where D(1) = SHA-256(salt || password) and
// D(n) = SHA-256(D(n-1) || password). "*" or "!" locks the account; any
// other field never matches.

#![no_std]
#![no_main]
extern crate coreutils;

use bazzulto_system::raw;
use bazzulto_system::environment::{Environment, SpecialFile};

#[allow(dead_code)]
#[path = "../../../../../kernel/src/crypto/sha256.rs"]
mod sha256;

const PASSWORD_ROUNDS: usize = 5000;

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

    // Password check: only when escalating to root from non-root.
    if target_uid == 0 && raw::raw_getuid() != 0 {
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

        raw::raw_write(1, b"Password: ".as_ptr(), 10);

        // Switch TTY to raw mode (no ICANON, no ECHO) for char-by-char input.
        // Each keystroke prints '*' in real time.
        let mut saved_termios = [0u8; 48];
        raw::raw_tcgetattr(0, saved_termios.as_mut_ptr());
        let mut raw_termios = [0u8; 48];
        raw_termios.copy_from_slice(&saved_termios);
        // c_lflag at offset 12: clear ICANON (0x02) and ECHO (0x08).
        let c_lflag = u32::from_le_bytes([raw_termios[12], raw_termios[13], raw_termios[14], raw_termios[15]]);
        raw_termios[12..16].copy_from_slice(&(c_lflag & !(0x0002 | 0x0008)).to_le_bytes());
        raw::raw_tcsetattr(0, 0, raw_termios.as_ptr());

        let mut input = [0u8; 256];
        let mut input_len: usize = 0;
        loop {
            let mut ch = [0u8; 1];
            let n = raw::raw_read(0, ch.as_mut_ptr(), 1);
            if n != 1 { break; }
            if ch[0] == b'\n' || ch[0] == b'\r' { break; }
            if ch[0] == 127 || ch[0] == 8 {
                if input_len > 0 {
                    input_len -= 1;
                    raw::raw_write(1, b"\x08 \x08".as_ptr(), 3);
                }
                continue;
            }
            if input_len < 255 {
                input[input_len] = ch[0];
                input_len += 1;
                raw::raw_write(1, b"*".as_ptr(), 1);
            }
        }

        // Restore TTY to cooked mode.
        raw::raw_tcsetattr(0, 0, saved_termios.as_ptr());
        raw::raw_write(1, b"\n".as_ptr(), 1);

        if !password_matches(&expected_hash[..hash_len], &input[..input_len]) {
            raw::raw_write(2, b"\nsu: authentication failure\n".as_ptr(), 28);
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

fn password_matches(field: &[u8], password: &[u8]) -> bool {
    let Some(salt_and_hex) = field.strip_prefix(b"$5b$") else { return false };
    let Some(separator) = salt_and_hex.iter().rposition(|&b| b == b'$') else { return false };
    let (salt, expected_hex) = (&salt_and_hex[..separator], &salt_and_hex[separator + 1..]);
    if expected_hex.len() != 64 { return false; }
    let mut digest = [0u8; 32];
    for round in 0..PASSWORD_ROUNDS {
        let mut hasher = sha256::Sha256::new();
        hasher.update(if round == 0 { salt } else { &digest });
        hasher.update(password);
        digest = hasher.finalize();
    }
    let mut actual_hex = [0u8; 64];
    sha256::hex_digest(&digest, &mut actual_hex);
    // Constant time: the comparison does not stop at the first mismatch.
    actual_hex.iter().zip(expected_hex).fold(0u8, |difference, (a, b)| difference | (a ^ b)) == 0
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
