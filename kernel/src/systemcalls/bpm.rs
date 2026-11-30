// systemcalls/bpm.rs — Binary Permission Model syscall implementations.
//
// Syscalls:
//   BPM_REGISTER (167):     permissiond registers itself with the kernel.
//   BPM_READ_REQUEST (168): permissiond reads next pending PermRequest.
//   BPM_RESPOND (169):      permissiond submits a decision for a blocked process.

use super::*;

/// sys_register_permissiond() → register the calling process as permissiond.
///
/// Only one process may register.  The caller must have the
/// `RegisterPermissiond` action permission (granted by bzinit at spawn time).
///
/// Returns 0 on success, negative errno on failure.
pub(super) unsafe fn sys_register_permissiond() -> i64 {
    let (pid, has_perm) = crate::scheduler::with_scheduler(|s| {
        let has_perm = s.current_process().map(|p| {
            p.granted_actions.contains(&crate::permission::ActionPermission::RegisterPermissiond)
        }).unwrap_or(false);
        (s.current_pid(), has_perm)
    });

    if !has_perm {
        return EPERM;
    }

    match crate::permission::ipc_channel::register_permissiond(pid) {
        Ok(()) => 0,
        Err(e) => e,
    }
}

/// sys_bpm_read_request(buf_ptr, buf_len) → read the next pending PermRequest.
///
/// Only callable by the registered permissiond.
/// Writes a serialized PermRequest to the user buffer.
///
/// Format (binary, little-endian):
///   u32: blocked process token (`ipc_channel::pid_token`: slot index,
///        generation << 16), echoed back by `sys_bpm_respond`
///   u32: caller_uid
///   u8:  has_elf_section (0 or 1)
///   u8:  has_tty (0 or 1)
///   u16: hash_hex_len
///   [u8; hash_hex_len]: hash_hex bytes
///   u16: binary_path_len
///   [u8; binary_path_len]: binary_path bytes
///
/// Returns the size of the request, 0 if none is pending, or a negative
/// errno. A size larger than `buf_len` means nothing was copied and the
/// request is still queued (like `snprintf`): call again with a buffer at
/// least that big. The request leaves the queue only once it has been
/// copied, so a small buffer or a bad pointer never loses it; a lost
/// request would leave its process blocked in `exec` for ever.
pub(super) unsafe fn sys_bpm_read_request(buf_ptr: *mut u8, buf_len: usize) -> i64 {
    let caller_pid = crate::scheduler::with_scheduler(|s| s.current_pid());
    let (slot, message) = match crate::permission::ipc_channel::peek_next_request(caller_pid) {
        Some((slot, request)) => (slot, serialize_request(request)),
        None => return 0, // No pending requests.
    };
    if buf_len < message.len() {
        return message.len() as i64;
    }
    if let Err(error) = copy_to_user(buf_ptr, &message) {
        return error;
    }
    crate::permission::ipc_channel::take_request(slot);
    message.len() as i64
}

fn serialize_request(request: &crate::permission::ipc_channel::PermRequest) -> alloc::vec::Vec<u8> {
    let hash_bytes = request.hash_hex.as_bytes();
    let path_bytes = request.binary_path.as_bytes();
    let mut message = alloc::vec::Vec::with_capacity(4 + 4 + 1 + 1 + 2 + hash_bytes.len() + 2 + path_bytes.len());
    message.extend_from_slice(&crate::permission::ipc_channel::pid_token(request.blocked_pid).to_le_bytes());
    message.extend_from_slice(&request.caller_uid.to_le_bytes());
    message.push(request.has_elf_section as u8);
    message.push(request.has_tty as u8);
    message.extend_from_slice(&(hash_bytes.len() as u16).to_le_bytes());
    message.extend_from_slice(hash_bytes);
    // A path is at most PATH_MAX bytes from the user, at most 4 bytes per
    // byte once decoded (`fs::decode_name_bytes`), so it fits in a u16.
    message.extend_from_slice(&(path_bytes.len() as u16).to_le_bytes());
    message.extend_from_slice(path_bytes);
    message
}

/// sys_bpm_respond(blocked_pid_token, decision, patterns_ptr, patterns_len)
///
/// Only callable by the registered permissiond.
///
/// decision:
///   0 = Denied
///   1 = Granted (patterns_ptr contains comma-separated path patterns)
///   2 = GrantedInherited (use parent's permissions)
///
/// Returns 0 on success, negative errno on failure.
pub(super) unsafe fn sys_bpm_respond(
    blocked_pid_token: u32,
    decision: u32,
    patterns_ptr: *const u8,
    patterns_len: usize,
) -> i64 {
    let caller_pid = crate::scheduler::with_scheduler(|s| s.current_pid());

    let perm_decision = match decision {
        0 => crate::permission::ipc_channel::PermDecision::Denied,
        1 => {
            // Parse granted patterns from userspace buffer.
            if patterns_len > 0 {
                let data = match copy_bytes_from_user(patterns_ptr, patterns_len) {
                    Ok(data) => data,
                    Err(error) => return error,
                };
                let text = match core::str::from_utf8(&data) {
                    Ok(s) => s,
                    Err(_) => return EINVAL,
                };
                let patterns: alloc::vec::Vec<crate::permission::PathPattern> = text
                    .split(',')
                    .map(|s| s.trim())
                    .filter(|s| !s.is_empty())
                    .map(|s| crate::permission::PathPattern::new(alloc::string::String::from(s)))
                    .collect();
                crate::permission::ipc_channel::PermDecision::Granted(patterns)
            } else {
                crate::permission::ipc_channel::PermDecision::Granted(alloc::vec::Vec::new())
            }
        }
        2 => crate::permission::ipc_channel::PermDecision::GrantedInherited,
        _ => return EINVAL,
    };

    match crate::permission::ipc_channel::submit_response(caller_pid, blocked_pid_token, perm_decision) {
        Ok(blocked_pid) => {
            // Unblock the waiting process.
            crate::scheduler::with_scheduler(|scheduler| {
                scheduler.unblock(blocked_pid);
            });
            0
        }
        Err(e) => e,
    }
}
