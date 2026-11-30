// permissiond — Bazzulto Binary Permission Model daemon.
//
// Decides whether a binary outside /system/bin may run. A decision recorded
// in /system/config/policies/<sha256 of the binary> is applied silently; otherwise the
// user is asked on the terminal and may make the answer permanent.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use bazzulto_system::raw;

fn out(msg: &[u8]) {
    raw::raw_write(2, msg.as_ptr(), msg.len());
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    // Initialize BSL runtime.
    bazzulto_system::init_with_args_envp(argc, argv, envp);

    // Step 1: Register with the kernel.
    let result = raw::raw_bpm_register();
    if result < 0 {
        out(b"permissiond: register failed\n");
        raw::raw_exit(1);
    }

    // Step 2: Main loop — read requests, respond.
    // Big enough for a typical request; a longer one (paths go up to
    // PATH_MAX) makes the kernel return its size without dequeuing it, and
    // the buffer grows to fit.
    let mut req_buf = alloc::vec![0u8; 512];
    loop {
        let n = raw::raw_bpm_read_request(req_buf.as_mut_ptr(), req_buf.len());
        if n <= 0 {
            raw::raw_yield();
            continue;
        }
        if n as usize > req_buf.len() {
            req_buf.resize(n as usize, 0);
            continue;
        }

        // Request layout: blocked pid (u32), caller uid (u32), has-section
        // (u8), has-tty (u8), hash length (u16) + hash, path length (u16) + path.
        let length = n as usize;
        if length < 12 { continue; }
        let blocked_pid = u32::from_le_bytes([req_buf[0], req_buf[1], req_buf[2], req_buf[3]]);
        let hash_length = u16::from_le_bytes([req_buf[10], req_buf[11]]) as usize;
        let path_length_offset = 12 + hash_length;
        if path_length_offset + 2 > length {
            raw::raw_bpm_respond(blocked_pid, DECISION_DENIED, core::ptr::null(), 0);
            continue;
        }
        let hash = &req_buf[12..path_length_offset];
        let path_length = u16::from_le_bytes(
            [req_buf[path_length_offset], req_buf[path_length_offset + 1]],
        ) as usize;
        let path_offset = path_length_offset + 2;
        let path: &[u8] = if path_offset + path_length <= length {
            &req_buf[path_offset..path_offset + path_length]
        } else {
            b"?"
        };

        // Nobody can answer a prompt for a process with no terminal (a
        // service, or anything started from one): it would wait for ever.
        // Without a stored decision such a binary is denied.
        let has_terminal = req_buf[9] != 0;
        let allowed = match stored_decision(hash) {
            Some(decision) => decision,
            None if has_terminal => ask_user(hash, path),
            None => {
                for part in [&b"permissiond: denied "[..], path, b": no terminal to ask on\n"] {
                    out(part);
                }
                false
            }
        };
        raw::raw_bpm_respond(blocked_pid, if allowed { DECISION_INHERIT } else { DECISION_DENIED }, core::ptr::null(), 0);
    }
}

const DECISION_DENIED: u32 = 0;
/// The program runs with the permissions of the process that started it.
const DECISION_INHERIT: u32 = 2;

const POLICY_DIRECTORY: &[u8] = b"/system/config/policies/";
const SHA256_HEX_LENGTH: usize = 64;

/// NUL-terminated path of the policy record for a binary hash, or `None`
/// when the hash is not a SHA-256 in lowercase hex (it becomes a file name).
fn policy_file(hash: &[u8]) -> Option<[u8; POLICY_DIRECTORY.len() + SHA256_HEX_LENGTH + 1]> {
    let is_hex = |byte: &u8| byte.is_ascii_digit() || (b'a'..=b'f').contains(byte);
    if hash.len() != SHA256_HEX_LENGTH || !hash.iter().all(is_hex) { return None; }
    let mut path = [0u8; POLICY_DIRECTORY.len() + SHA256_HEX_LENGTH + 1];
    path[..POLICY_DIRECTORY.len()].copy_from_slice(POLICY_DIRECTORY);
    path[POLICY_DIRECTORY.len()..POLICY_DIRECTORY.len() + SHA256_HEX_LENGTH].copy_from_slice(hash);
    Some(path)
}

/// A record is a text file: `allow` or `deny` on the first line, then the
/// path the binary had when the decision was made.
fn stored_decision(hash: &[u8]) -> Option<bool> {
    let path = policy_file(hash)?;
    let fd = raw::raw_open(path.as_ptr(), 0, 0);
    if fd < 0 { return None; }
    let mut record = [0u8; 8];
    let read = raw::raw_read(fd as i32, record.as_mut_ptr(), record.len());
    raw::raw_close(fd as i32);
    let record = &record[..read.max(0) as usize];
    if record.starts_with(b"allow") {
        Some(true)
    } else if record.starts_with(b"deny") {
        Some(false)
    } else {
        None
    }
}

fn store_decision(hash: &[u8], allowed: bool, binary_path: &[u8]) {
    let Some(path) = policy_file(hash) else { return };
    let fd = raw::raw_creat(path.as_ptr(), 0o644);
    if fd < 0 {
        out(b"permissiond: cannot write the policy record\n");
        return;
    }
    let decision: &[u8] = if allowed { b"allow\n" } else { b"deny\n" };
    for part in [decision, binary_path, b"\n"] {
        raw::raw_write(fd as i32, part.as_ptr(), part.len());
    }
    raw::raw_close(fd as i32);
}

fn ask_user(hash: &[u8], binary_path: &[u8]) -> bool {
    for part in [
        &b"\n[bazzulto] "[..], binary_path, b" has no permission record.\n",
        b"           Allow execution? [yes/No/always/never]: ",
    ] {
        raw::raw_write(1, part.as_ptr(), part.len());
    }

    let mut input = [0u8; 64];
    let read = raw::raw_read(0, input.as_mut_ptr(), input.len());
    let mut end = read.max(0) as usize;
    while end > 0 && (input[end - 1] == b'\n' || input[end - 1] == b'\r') {
        end -= 1;
    }
    raw::raw_write(1, b"\n".as_ptr(), 1);

    match &input[..end] {
        b"yes" | b"y" => true,
        b"always" => {
            store_decision(hash, true, binary_path);
            true
        }
        b"never" => {
            store_decision(hash, false, binary_path);
            false
        }
        _ => false,
    }
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1);
}
