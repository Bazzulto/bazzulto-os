// signals.rs — Signal handling syscall implementations.
//
// Syscalls: deliver_pending_signals, kill, sigaction, sigreturn, sigaltstack,
//           sigprocmask, sigpending, sigsuspend

use super::*;
use crate::arch::arm64::exceptions::FP_STATE_BYTES;

// ---------------------------------------------------------------------------
// Signal delivery before returning to user space
// ---------------------------------------------------------------------------

/// Returns true if the process was stopped (and has been continued since).
///
/// `restartable_call` is `Some(x0)` when `frame` returns from a system call
/// that ended with EINTR and may be restarted (`dispatch`), x0 being its
/// first argument. If the handler about to run was installed with
/// SA_RESTART, the interrupted context saved for `sigreturn` is pointed
/// back at the SVC with that argument, so the call runs again once the
/// handler returns (Linux arch/arm64/kernel/signal.c `handle_signal`,
/// -ERESTARTSYS).
pub(super) unsafe fn deliver_pending_signals(frame: *mut ExceptionFrame, restartable_call: Option<u64>) -> bool {
    use crate::process::SignalAction;

    let mut stopped = false;
    let delivery = loop {
        // Step 1 (scheduler lock held): pick the signal and the stack to use.
        let mut fatal_signal: Option<u8> = None;
        let mut stop_signal: Option<u8> = None;
        let delivery = crate::scheduler::with_scheduler(|scheduler| {
            let process = scheduler.current_process_mut()?;
            let signal_number = process.take_pending_signal();
            // After sigsuspend the handler runs under the temporary mask and the
            // pre-sigsuspend mask comes back at sigreturn (POSIX.1-2017 sigsuspend(2)).
            let mask_to_restore = process.sigsuspend_saved_mask.take()
                .unwrap_or(process.signal_mask);
            process.signal_mask = mask_to_restore;
            let signal_number = signal_number?;

            match process.signal_handlers[signal_number as usize] {
                SignalAction::Ignore => None,
                SignalAction::Default => {
                    let bit = 1u64 << signal_number;
                    if crate::process::STOP_SIGNALS_MASK & bit != 0 {
                        stop_signal = Some(signal_number);
                    } else if crate::process::DEFAULT_IGNORED_SIGNALS_MASK & bit == 0 {
                        fatal_signal = Some(signal_number);
                    }
                    None
                }
                SignalAction::Handler { va: handler_va, on_stack, restart } => {
                    // SA_ONSTACK: switch to the alternate stack unless already on it.
                    // Reference: POSIX.1-2017 sigaltstack(2), sigaction(2) SA_ONSTACK.
                    let base_sp = match process.signal_stack {
                        Some(alternate) if on_stack && !process.on_signal_stack => {
                            process.on_signal_stack = true;
                            alternate.base + alternate.size as u64
                        }
                        _ => (*frame).sp,
                    };
                    // POSIX.1-2017 sigaction(2): the delivered signal is blocked
                    // while its handler runs.
                    process.signal_mask = mask_to_restore | (1u64 << signal_number);
                    Some((signal_number, handler_va, base_sp, mask_to_restore, restart))
                }
            }
        });
        if let Some(signal_number) = fatal_signal {
            kill_current_process(signal_number);
            return stopped;
        }
        match stop_signal {
            Some(signal_number) => {
                crate::scheduler::with_scheduler(|scheduler| scheduler.stop_current(signal_number));
                stopped = true;
            }
            None => break delivery,
        }
    };
    let (signal_number, handler_va, base_sp, mask_to_restore, restart) = match delivery {
        Some(delivery) => delivery,
        None => return stopped,
    };
    if let (true, Some(first_argument)) = (restart, restartable_call) {
        // ELR is the instruction after the 4-byte SVC in the vDSO slot.
        (*frame).elr -= 4;
        (*frame).x[0] = first_argument;
    }

    // Step 2 (lock released, so a demand-paging fault on the user stack can be
    // served): save the interrupted context. SIGNAL_FRAME_BYTES / 8 u64 words:
    //   [0..31)  x0–x30   [31] sp   [32] elr   [33] spsr
    //   [34] signal mask to restore   [35] padding
    //   [36..)   v0–v31, FPCR, FPSR, as parked below the frame by vectors.S
    // Everything is saved because a signal can interrupt any instruction and
    // the handler may clobber every caller-saved register, including x30.
    //
    // Reference: ARM AAPCS64 §6.2 (stack must be 16-byte aligned at call).
    let new_sp = (base_sp & !0xF).wrapping_sub(SIGNAL_FRAME_BYTES);
    let mut signal_frame = [0u8; SIGNAL_FRAME_BYTES as usize];
    for index in 0..31 {
        signal_frame[index * 8..index * 8 + 8].copy_from_slice(&(*frame).x[index].to_le_bytes());
    }
    for (index, word) in [(*frame).sp, (*frame).elr, (*frame).spsr, mask_to_restore].iter().enumerate() {
        signal_frame[(31 + index) * 8..(32 + index) * 8].copy_from_slice(&word.to_le_bytes());
    }
    signal_frame[36 * 8..].copy_from_slice(core::slice::from_raw_parts(
        (frame as *const u8).sub(FP_STATE_BYTES), FP_STATE_BYTES,
    ));
    if copy_to_user(new_sp as *mut u8, &signal_frame).is_err() {
        // No usable stack for the handler: same outcome as Linux (SIGSEGV).
        kill_current_process(11);
        return stopped;
    }

    (*frame).sp = new_sp;
    // x0 = signal number (first argument to the handler).
    (*frame).x[0] = signal_number as u64;
    // x30 = the vDSO sigreturn slot, so returning from the handler lands in
    // sys_sigreturn.
    (*frame).x[30] = crate::vdso::SIGRETURN_TRAMPOLINE_VA;
    // ELR = handler entry point — eret resumes here.
    (*frame).elr = handler_va;
    stopped
}

// ---------------------------------------------------------------------------
// sys_exit
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// sys_kill — send a signal to a process
// ---------------------------------------------------------------------------

/// `kill(pid, sig)`: pid > 0 is one process, 0 the caller's process group,
/// -1 every process but init and the caller, < -1 the group -pid.
///
/// Reference: POSIX.1-2017 kill(2).
pub(super) unsafe fn sys_kill(target_pid: i32, signal_number: i32) -> i64 {
    if signal_number < 0 || signal_number as usize >= crate::process::SIGNAL_COUNT {
        return EINVAL;
    }
    crate::scheduler::with_scheduler(|scheduler| {
        let (sender_pid, sender_uid, sender_euid, sender_pgid) = match scheduler.current_process() {
            Some(sender) => (sender.pid, sender.uid, sender.euid, sender.pgid),
            None => return ESRCH,
        };
        let targets: alloc::vec::Vec<crate::process::Pid> = match target_pid {
            pid if pid > 0 => alloc::vec![crate::process::Pid::new(pid as u16, 1)],
            _ => scheduler.processes()
                .filter(|process| !process.is_thread
                    && !matches!(process.state, crate::process::ProcessState::Zombie { .. }))
                .filter(|process| match target_pid {
                    0 => process.pgid == sender_pgid,
                    -1 => Some(process.pid) != scheduler.init_pid() && process.pid != sender_pid,
                    group => process.pgid == group.unsigned_abs(),
                })
                .map(|process| process.pid)
                .collect(),
        };

        let mut found = false;
        let mut delivered = false;
        for pid in targets {
            let (target_uid, target_euid) = match scheduler.process(pid) {
                Some(target) => (target.uid, target.euid),
                None => continue,
            };
            found = true;
            // POSIX.1-2017 kill(2): the real or effective user ID of the
            // sender must match the real or saved set-user-ID of the target;
            // euid 0 may signal anyone. target.euid stands in for the saved
            // set-user-ID, which processes do not record.
            let allowed = sender_euid == 0
                || sender_uid == target_uid
                || sender_uid == target_euid
                || sender_euid == target_uid
                || sender_euid == target_euid;
            if !allowed {
                continue;
            }
            // Signal 0 only checks that the process exists and may be signalled.
            delivered |= signal_number == 0 || scheduler.send_signal_to(pid, signal_number as u8);
        }
        if delivered { 0 } else if found { EPERM } else { ESRCH }
    })
}

// ---------------------------------------------------------------------------
// sys_sigaction — register a signal handler
// ---------------------------------------------------------------------------

/// Linux struct sigaction layout (AArch64):
///   offset  0: u64 sa_handler  (SIG_DFL=0, SIG_IGN=1, or function pointer)
///   offset  8: u64 sa_flags
///   offset 16: u64 sa_restorer (ignored — kernel uses its own trampoline)
///   offset 24: u64[16] sa_mask (128 bytes of blocked signal set during handler)
/// Total: 152 bytes.  We only read/write the first 24 bytes (handler + flags).
///
/// Reference: Linux include/uapi/asm-generic/signal.h, sigaction(2).
pub(super) unsafe fn sys_sigaction(
    signal_number: i32,
    new_act_ptr: u64,
    old_act_ptr: u64,
    _sigsetsize: usize,
) -> i64 {
    if signal_number <= 0 || signal_number as usize >= crate::process::SIGNAL_COUNT {
        return EINVAL;
    }

    // User memory is read before and written after the scheduler lock.
    // Only sa_handler (offset 0) and sa_flags (offset 8) are read.
    let new_action = if new_act_ptr != 0 {
        match get_user(new_act_ptr as *const [u64; 2]) {
            Ok([handler_va, sa_flags]) => {
                let on_stack = (sa_flags & crate::process::SA_ONSTACK as u64) != 0;
                let restart = (sa_flags & crate::process::SA_RESTART as u64) != 0;
                // SIG_DFL = 0, SIG_IGN = 1 per Linux ABI.
                Some(match handler_va {
                    0 => crate::process::SignalAction::Default,
                    1 => crate::process::SignalAction::Ignore,
                    va => crate::process::SignalAction::Handler { va, on_stack, restart },
                })
            }
            Err(error) => return error,
        }
    } else {
        None
    };
    // SIGKILL and SIGSTOP cannot be caught or ignored: that is what makes
    // them a reliable way to stop any process. POSIX asks for EINVAL when
    // a program tries; setting them back to SIG_DFL is harmless and allowed.
    // Reference: POSIX.1-2017 sigaction(), ERRORS.
    let unblockable = UNBLOCKABLE_SIGNALS_MASK & (1u64 << signal_number) != 0;
    if unblockable && !matches!(new_action, None | Some(crate::process::SignalAction::Default)) {
        return EINVAL;
    }

    let old_action = crate::scheduler::with_scheduler(|scheduler| {
        let process = scheduler.current_process_mut().ok_or(ESRCH)?;
        let (handler_va, sa_flags_out) = match process.signal_handlers[signal_number as usize] {
            crate::process::SignalAction::Handler { va, on_stack, restart } => {
                let mut flags = 0u64;
                if on_stack { flags |= crate::process::SA_ONSTACK as u64; }
                if restart { flags |= crate::process::SA_RESTART as u64; }
                (va, flags)
            }
            // SIG_IGN = 1 per Linux ABI.
            crate::process::SignalAction::Ignore  => (1u64, 0u64),
            // SIG_DFL = 0 per Linux ABI.
            crate::process::SignalAction::Default => (0u64, 0u64),
        };
        if let Some(action) = new_action {
            process.set_signal_handler(signal_number as u8, action).map_err(|_| EINVAL)?;
        }
        Ok((handler_va, sa_flags_out))
    });
    let (handler_va, sa_flags_out) = match old_action {
        Ok(old) => old,
        Err(error) => return error,
    };
    // sa_handler, sa_flags and sa_restorer (24 bytes).
    if old_act_ptr != 0 {
        if let Err(error) = put_user(old_act_ptr as *mut [u64; 3], [handler_va, sa_flags_out, 0]) {
            return error;
        }
    }
    0
}

// ---------------------------------------------------------------------------
// sys_getppid

// ---------------------------------------------------------------------------
// sys_sigreturn — restore context after signal handler
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_sigreturn(frame: *mut ExceptionFrame) -> i64 {
    // Restore the full pre-signal context from the frame written by
    // deliver_pending_signals() (layout documented there).
    let sp = (*frame).sp;
    let mut signal_frame = [0u8; SIGNAL_FRAME_BYTES as usize];
    if copy_from_user(sp as *const u8, &mut signal_frame).is_err() {
        return kill_current_process(11);
    }
    let word = |index: usize| {
        u64::from_le_bytes(signal_frame[index * 8..index * 8 + 8].try_into().unwrap_or([0; 8]))
    };
    for index in 0..31 {
        (*frame).x[index] = word(index);
    }
    (*frame).sp  = word(31);
    (*frame).elr = word(32);
    // Only the condition flags come from user memory: the mode bits must stay
    // EL0t, otherwise a forged frame would eret into EL1.
    (*frame).spsr = word(33) & SPSR_NZCV_MASK;
    let saved_mask = word(34) & !UNBLOCKABLE_SIGNALS_MASK;
    core::slice::from_raw_parts_mut((frame as *mut u8).sub(FP_STATE_BYTES), FP_STATE_BYTES)
        .copy_from_slice(&signal_frame[36 * 8..]);

    // If the process was executing on the alternate signal stack, mark that
    // we have returned from it so the next signal can use it again.
    crate::scheduler::with_scheduler(|scheduler| {
        if let Some(process) = scheduler.current_process_mut() {
            process.on_signal_stack = false;
            process.signal_mask = saved_mask;
        }
    });

    // dispatch() stores the return value in x0, so hand back the saved x0.
    (*frame).x[0] as i64
}

/// Signal frame size in bytes: 36 u64 words of general context followed by
/// the FP/SIMD state. Keeps sp 16-byte aligned.
const SIGNAL_FRAME_BYTES: u64 = 36 * 8 + FP_STATE_BYTES as u64;

/// SPSR_EL1 bits [31:28] — N, Z, C, V. ARM ARM DDI 0487 §C5.2.18.
const SPSR_NZCV_MASK: u64 = 0xF000_0000;

// ---------------------------------------------------------------------------
// sys_sigaltstack — set / query per-process alternate signal stack
// ---------------------------------------------------------------------------

/// Kernel-visible layout of the `stack_t` / `sigaltstack` struct.
///
/// Matches the layout expected by POSIX `sigaltstack(2)`:
///   Offset 0: ss_sp   (u64) — base pointer of the alternate stack region
///   Offset 8: ss_flags (u32) — SS_DISABLE (4) = disabled, SS_ONSTACK (1) = in use
///   Offset 16: ss_size (u64) — size of the region in bytes
///
/// Reference: POSIX.1-2017 `sys/signal.h`, Linux `asm/signal.h`.
#[repr(C)]
#[derive(Clone, Copy)]
struct UserSignalStack {
    ss_sp:    u64,
    ss_flags: u32,
    _pad:     u32,
    ss_size:  u64,
}

/// `sigaltstack(new_stack_ptr, old_stack_ptr) → 0 | -errno`
///
/// If `new_stack_ptr` is non-null: install the described alternate stack.
/// If `old_stack_ptr` is non-null: write the current alternate stack state.
/// Either pointer may be null (query-only or set-only).
///
/// Returns `EPERM` if called while executing on the alternate stack (`SS_ONSTACK`).
/// Returns `EINVAL` if the new stack size is smaller than the POSIX minimum (2048 bytes).
///
/// Reference: POSIX.1-2017 `sigaltstack(2)`.
pub(super) unsafe fn sys_sigaltstack(new_stack_ptr: u64, old_stack_ptr: u64) -> i64 {
    use crate::process::{SignalStack, SS_DISABLE, SS_ONSTACK};

    // User memory is read before and written after the scheduler lock.
    let new_stack = if new_stack_ptr != 0 {
        match get_user(new_stack_ptr as *const UserSignalStack) {
            Ok(stack) => Some(stack),
            Err(error) => return error,
        }
    } else {
        None
    };
    let new_ptr_valid = new_stack.is_some();
    let old_ptr_valid = old_stack_ptr != 0;
    let mut old_stack = UserSignalStack { ss_sp: 0, ss_flags: 0, _pad: 0, ss_size: 0 };

    let result = crate::scheduler::with_scheduler(|scheduler| {
        let process = match scheduler.current_process_mut() {
            Some(p) => p,
            None => return ESRCH,
        };

        // Cannot change the alternate stack while executing on it.
        if new_ptr_valid && process.on_signal_stack {
            return -(crate::process::SS_ONSTACK as i64); // EPERM-like; conventionally EINVAL on Linux
        }

        // Write the old stack state if requested.
        if old_ptr_valid {
            let out = &mut old_stack;
            match process.signal_stack {
                Some(ss) => {
                    out.ss_sp    = ss.base;
                    out.ss_flags = if process.on_signal_stack { SS_ONSTACK } else { 0 };
                    out.ss_size  = ss.size as u64;
                }
                None => {
                    out.ss_sp    = 0;
                    out.ss_flags = SS_DISABLE;
                    out.ss_size  = 0;
                }
            }
        }

        // Install the new stack if requested.
        if let Some(input) = new_stack.as_ref() {
            if input.ss_flags & SS_DISABLE != 0 {
                process.signal_stack = None;
            } else {
                // POSIX minimum alternate stack size: MINSIGSTKSZ = 2048 bytes.
                // Reference: POSIX.1-2017 `<signal.h>`.
                const MINSIGSTKSZ: usize = 2048;
                if (input.ss_size as usize) < MINSIGSTKSZ {
                    return EINVAL;
                }
                process.signal_stack = Some(SignalStack {
                    base:  input.ss_sp,
                    size:  input.ss_size as usize,
                    flags: 0,
                });
            }
        }

        0
    });
    if result == 0 && old_ptr_valid {
        if let Err(error) = put_user(old_stack_ptr as *mut UserSignalStack, old_stack) {
            return error;
        }
    }
    result
}

// ---------------------------------------------------------------------------
// Phase 7 — Scheduler: nice, rlimits, process groups, sessions


// sigprocmask `how` values — POSIX.1-2017 <signal.h>; numbering matches Linux/musl.
const SIG_BLOCK: i32 = 0;
const SIG_UNBLOCK: i32 = 1;
const SIG_SETMASK: i32 = 2;

// User sigset_t (musl/Linux) keeps signal n in bit n-1; the kernel keeps it in
// bit n (same as pending_signals). Masks are shifted at the syscall boundary.

/// Bits for signals that can never be blocked (SIGKILL=9, SIGSTOP=19).
const UNBLOCKABLE_SIGNALS_MASK: u64 = (1u64 << 9) | (1u64 << 19);

pub(super) unsafe fn sys_sigprocmask(how: i32, set_ptr: *const u64, old_set_ptr: *mut u64, _sigsetsize: usize) -> i64 {
    // User memory is read before and written after the scheduler lock.
    let new_set = if set_ptr.is_null() {
        None
    } else {
        match get_user(set_ptr) {
            Ok(set) => Some((set << 1) & !UNBLOCKABLE_SIGNALS_MASK),
            Err(error) => return error,
        }
    };
    let old_mask = crate::scheduler::with_scheduler(|scheduler| {
        let process = scheduler.current_process_mut().ok_or(ESRCH)?;
        let old_mask = process.signal_mask;
        if let Some(new_set) = new_set {
            process.signal_mask = match how {
                SIG_BLOCK   => process.signal_mask | new_set,
                SIG_UNBLOCK => process.signal_mask & !new_set,
                SIG_SETMASK => new_set,
                _           => return Err(EINVAL),
            };
        }
        Ok(old_mask)
    });
    let old_mask = match old_mask {
        Ok(mask) => mask,
        Err(error) => return error,
    };
    if !old_set_ptr.is_null() {
        if let Err(error) = put_user(old_set_ptr, old_mask >> 1) {
            return error;
        }
    }
    0
}

// ---------------------------------------------------------------------------
// sys_sigpending — return set of pending signals
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_sigpending(set_ptr: *mut u64, _sigsetsize: usize) -> i64 {
    if set_ptr.is_null() || (set_ptr as u64) >= crate::process::USER_ADDR_LIMIT {
        return EINVAL;
    }

    let pending = crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process().map(|process| {
            (process.pending_signals.load(core::sync::atomic::Ordering::Acquire)
                & process.signal_mask) >> 1
        })
    });
    match pending {
        Some(pending) => match put_user(set_ptr, pending) {
            Ok(()) => 0,
            Err(error) => error,
        },
        None => ESRCH,
    }
}

// ---------------------------------------------------------------------------
// sys_sigsuspend — replace signal mask and suspend until signal arrives
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_sigsuspend(_frame: *mut ExceptionFrame, mask_ptr: *const u64, _sigsetsize: usize) -> i64 {
    // Dereference the user pointer to get the signal mask.
    // Reference: POSIX.1-2017 sigsuspend(2) — mask is a pointer to sigset_t.
    let mask = if mask_ptr.is_null() || (mask_ptr as u64) >= crate::process::USER_ADDR_LIMIT {
        return EINVAL;
    } else {
        match get_user(mask_ptr) {
            Ok(mask) => mask,
            Err(error) => return error,
        }
    };

    // Install the new mask (clearing unblockable bits).
    let applied_mask = (mask << 1) & !UNBLOCKABLE_SIGNALS_MASK;
    let old_mask = crate::scheduler::with_scheduler(|scheduler| {
        if let Some(process) = scheduler.current_process_mut() {
            let old = process.signal_mask;
            process.signal_mask = applied_mask;
            old
        } else {
            0
        }
    });

    block_until_signal();

    // dispatch() delivers the signal on the way out, under the temporary mask.
    crate::scheduler::with_scheduler(|scheduler| {
        if let Some(process) = scheduler.current_process_mut() {
            process.sigsuspend_saved_mask = Some(old_mask);
        }
    });

    // sigsuspend always returns -EINTR.
    EINTR
}


/// Install the user `sigset_t` at `mask_ptr` as the signal mask for the
/// length of one call (ppoll, pselect6), as sigsuspend does. Returns the
/// mask to put back (`None` when `mask_ptr` is NULL: the mask stays).
/// `sigsetsize` must be 8, the kernel's sigset_t (Linux: EINVAL otherwise).
pub(super) unsafe fn begin_temporary_signal_mask(mask_ptr: u64, sigsetsize: usize) -> Result<Option<u64>, i64> {
    if mask_ptr == 0 {
        return Ok(None);
    }
    if sigsetsize != core::mem::size_of::<u64>() {
        return Err(EINVAL);
    }
    let mask = get_user(mask_ptr as *const u64)?;
    let applied_mask = (mask << 1) & !UNBLOCKABLE_SIGNALS_MASK;
    Ok(crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process_mut().map(|process| {
            core::mem::replace(&mut process.signal_mask, applied_mask)
        })
    }))
}

/// End a temporary mask from `begin_temporary_signal_mask`. When the call
/// was interrupted (`result` is EINTR), the handler of the signal that
/// interrupted it must run under the temporary mask, so the old one comes
/// back after delivery (`sigsuspend_saved_mask`), as Linux does for ppoll
/// and pselect; otherwise it comes back now.
pub(super) unsafe fn end_temporary_signal_mask(old_mask: Option<u64>, result: i64) {
    let Some(old_mask) = old_mask else { return };
    crate::scheduler::with_scheduler(|scheduler| {
        if let Some(process) = scheduler.current_process_mut() {
            if result == EINTR {
                process.sigsuspend_saved_mask = Some(old_mask);
            } else {
                process.signal_mask = old_mask;
            }
        }
    });
}

/// Block the current process until it has a signal to act on; the check and
/// the block happen under one lock, so a signal sent in between still wakes it.
pub(super) unsafe fn block_until_signal() {
    while !crate::scheduler::with_scheduler(|scheduler| {
        let actionable = scheduler.current_process().map_or(true, |process| process.has_actionable_signal());
        if !actionable {
            scheduler.block_current();
        }
        actionable
    }) {}
}
