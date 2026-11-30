// permission/ipc_channel.rs — Dedicated kernel ↔ permissiond IPC channel.
//
// This module provides a secure, one-way communication channel from the kernel
// to the permissiond daemon, plus a response syscall for permissiond to reply.
//
// Architecture:
//   1. permissiond calls sys_register_permissiond() at boot.
//      → The kernel records its PID and creates a ring buffer.
//      → permissiond receives an fd for reading permission requests.
//
//   2. When exec() needs a permission decision:
//      → The kernel writes a PermRequest to the ring buffer.
//      → The kernel blocks the exec'ing process.
//      → permissiond reads the request from its fd.
//
//   3. permissiond evaluates the request (policy lookup, user prompt).
//      → permissiond calls sys_perm_respond(pid, decision).
//      → The kernel unblocks the exec'ing process with the decision.
//
// Security:
//   - Only the kernel writes to the ring buffer (no userspace write path).
//   - Only one process can register as permissiond (first-come, enforced).
//   - sys_perm_respond only accepts calls from the registered permissiond PID.
//   - The ring buffer fd is a special kernel-internal descriptor; it cannot be
//     dup'd, forked, or passed via SCM_RIGHTS.

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use core::cell::UnsafeCell;

use crate::process::Pid;

/// Maximum pending permission requests.
const MAX_PENDING_REQUESTS: usize = 16;

/// A permission request from the kernel to permissiond.
#[derive(Clone)]
pub struct PermRequest {
    /// PID of the blocked process (waiting for a decision).
    pub blocked_pid: Pid,
    /// Binary path being exec'd.
    pub binary_path: String,
    /// SHA-256 hex digest of the binary identity (`crypto::binary_hash`).
    pub hash_hex: String,
    /// Whether the binary has a .bazzulto_permissions ELF section.
    pub has_elf_section: bool,
    /// UID of the calling process.
    pub caller_uid: u32,
    /// Whether the calling process's session controls the terminal, so a
    /// person can be asked (`systemcalls::session_has_terminal`).
    pub has_tty: bool,
}

/// The decision from permissiond back to the kernel.
#[derive(Clone, Debug)]
pub enum PermDecision {
    /// Grant the declared/inherited permissions.  Process may proceed.
    Granted(Vec<super::PathPattern>),
    /// Grant inherited permissions (Tier 4 user approval).
    GrantedInherited,
    /// Deny execution.  Return EPERM to the caller.
    Denied,
}

/// Global singleton for the permissiond IPC channel.
struct PermissiondChannel {
    /// PID of the registered permissiond process, or None if not yet registered.
    registered_pid: Option<Pid>,
    /// Ring buffer of pending requests.
    pending: [Option<PermRequest>; MAX_PENDING_REQUESTS],
    /// Number of pending requests.
    pending_count: usize,
    /// Every process blocked in exec for a decision, with the decision once
    /// permissiond has given it. Keyed by the full PID, generation included:
    /// a slot index alone would let two waiters (or a waiter and a process
    /// that later reuses its slot) receive each other's answer.
    awaiting: Vec<(Pid, Option<PermDecision>)>,
}

impl PermissiondChannel {
    const fn new() -> Self {
        const NONE_REQ: Option<PermRequest> = None;
        PermissiondChannel {
            registered_pid: None,
            pending: [NONE_REQ; MAX_PENDING_REQUESTS],
            pending_count: 0,
            awaiting: Vec::new(),
        }
    }
}

struct ChannelWrapper(UnsafeCell<PermissiondChannel>);
unsafe impl Sync for ChannelWrapper {}

static CHANNEL: ChannelWrapper = ChannelWrapper(UnsafeCell::new(PermissiondChannel::new()));

fn channel() -> &'static mut PermissiondChannel {
    unsafe { &mut *CHANNEL.0.get() }
}

// ---------------------------------------------------------------------------
// Public API — called from syscall handlers
// ---------------------------------------------------------------------------

/// Register the calling process as permissiond.
///
/// Returns `Ok(())` on success, `Err(errno)` if already registered or
/// the caller lacks the RegisterPermissiond action permission.
pub fn register_permissiond(pid: Pid) -> Result<(), i64> {
    let ch = channel();
    if ch.registered_pid.is_some() {
        return Err(-1); // EPERM — already registered
    }
    ch.registered_pid = Some(pid);
    crate::drivers::uart::puts("[bpm] permissiond registered as PID ");
    crate::drivers::uart::put_hex(pid.index as u64);
    crate::drivers::uart::puts("\r\n");
    Ok(())
}

/// Check if permissiond is registered and available.
pub fn is_permissiond_available() -> bool {
    channel().registered_pid.is_some()
}

/// Submit a permission request from the kernel.
///
/// Returns the slot index for later response matching, or `None` if the
/// queue is full.  The calling process should be blocked after this.
pub fn submit_request(request: PermRequest) -> Option<usize> {
    let ch = channel();
    if ch.pending_count >= MAX_PENDING_REQUESTS {
        return None; // Queue full — fall back to Tier 4 inheritance.
    }
    // Find an empty slot.
    for (i, slot) in ch.pending.iter_mut().enumerate() {
        if slot.is_none() {
            ch.awaiting.push((request.blocked_pid, None));
            *slot = Some(request);
            ch.pending_count += 1;
            return Some(i);
        }
    }
    None
}

/// The next pending request and its slot, without removing it (called by
/// permissiond via `sys_bpm_read_request`, which removes it with
/// `take_request` only once the request has reached permissiond's buffer).
///
/// Returns `None` if no requests are pending or the caller is not the
/// registered permissiond.
pub fn peek_next_request(caller_pid: Pid) -> Option<(usize, &'static PermRequest)> {
    let ch = channel();
    // Only the registered permissiond may read.
    if ch.registered_pid != Some(caller_pid) {
        return None;
    }
    ch.pending.iter().enumerate().find_map(|(slot, request)| request.as_ref().map(|request| (slot, request)))
}

/// Remove the request in `slot`, found by `peek_next_request`.
pub fn take_request(slot: usize) {
    let ch = channel();
    if ch.pending[slot].take().is_some() {
        ch.pending_count -= 1;
    }
}

/// The number that names a blocked process on the wire to permissiond:
/// slot index in the low 16 bits, generation above. permissiond echoes it
/// back unchanged in `sys_bpm_respond`, so the answer reaches exactly the
/// process that asked, never a later process in the same slot.
pub fn pid_token(pid: Pid) -> u32 {
    pid.index as u32 | (pid.generation as u32) << 16
}

fn pid_from_token(token: u32) -> Pid {
    Pid::new(token as u16, (token >> 16) as u8)
}

/// Record permissiond's decision for the process named by `token`.
///
/// Only the registered permissiond may answer, and only a process that is
/// still waiting: an answer for a process that gave up (a signal ended its
/// exec) or never asked is refused with ESRCH. Returns the PID to wake.
pub fn submit_response(caller_pid: Pid, token: u32, decision: PermDecision) -> Result<Pid, i64> {
    let ch = channel();
    if ch.registered_pid != Some(caller_pid) {
        return Err(-1); // EPERM — not permissiond
    }
    let blocked_pid = pid_from_token(token);
    match ch.awaiting.iter_mut().find(|(pid, answer)| *pid == blocked_pid && answer.is_none()) {
        Some((_, answer)) => {
            *answer = Some(decision);
            Ok(blocked_pid)
        }
        None => Err(-3), // ESRCH — nobody is waiting under that token
    }
}

/// The decision for `blocked_pid`, if permissiond has given it. Removes it.
pub fn take_response(blocked_pid: Pid) -> Option<PermDecision> {
    let ch = channel();
    let position = ch.awaiting.iter().position(|(pid, answer)| *pid == blocked_pid && answer.is_some())?;
    ch.awaiting.swap_remove(position).1
}

/// Give up waiting: forget `blocked_pid`'s request, read or not, so a late
/// answer is refused instead of being kept for a process that left.
pub fn withdraw_request(blocked_pid: Pid) {
    let ch = channel();
    ch.awaiting.retain(|(pid, _)| *pid != blocked_pid);
    for slot in ch.pending.iter_mut() {
        if slot.as_ref().map_or(false, |request| request.blocked_pid == blocked_pid) {
            *slot = None;
            ch.pending_count -= 1;
        }
    }
}

/// Return the registered permissiond PID, if any.
pub fn permissiond_pid() -> Option<Pid> {
    channel().registered_pid
}

/// Clear the permissiond registration.
///
/// Called from sys_exit when the permissiond process dies.
/// Allows a new permissiond to register on restart.
pub fn unregister_permissiond(pid: Pid) {
    let ch = channel();
    if ch.registered_pid == Some(pid) {
        ch.registered_pid = None;
        crate::drivers::uart::puts("[bpm] permissiond unregistered (process exited)\r\n");
    }
}
