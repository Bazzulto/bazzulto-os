// scheduler.rs — Scheduler-related syscall implementations.
//
// Syscalls: nice, getpriority, setpriority, getrlimit, setrlimit,
//           getpgrp, setpgid, getsid, setsid, tcgetpgrp, tcsetpgrp
// Public:   terminal_foreground_pgid, terminal_read_check

use super::*;
use core::sync::atomic::{AtomicU32, Ordering};

/// Foreground process group of the terminal, set by `tcsetpgrp()`; 0 until
/// the first call. TTY input and Ctrl-C / Ctrl-Z / Ctrl-\ go to this group.
static TERMINAL_FOREGROUND_PGID: AtomicU32 = AtomicU32::new(0);

/// Session that set the foreground group: the terminal is the controlling
/// terminal of this session only, so other sessions (services such as
/// permissiond) read it without job-control checks.
static TERMINAL_SESSION_ID: AtomicU32 = AtomicU32::new(0);

/// Return the foreground process group ID for the terminal.
pub fn terminal_foreground_pgid() -> u32 {
    TERMINAL_FOREGROUND_PGID.load(Ordering::Relaxed)
}

/// Whether a process of session `session_id` has the terminal as its
/// controlling terminal, so a person may be sitting at it. Background jobs
/// of the shell's session count; services that `spawn` started each lead a
/// session of their own and do not. Nothing has a terminal until the shell
/// first calls `tcsetpgrp`.
pub fn session_has_terminal(session_id: u32) -> bool {
    let terminal_session = TERMINAL_SESSION_ID.load(Ordering::Relaxed);
    terminal_session != 0 && terminal_session == session_id
}

/// Job-control check before a read of the terminal: 0 lets the read go on.
/// A background process of the terminal's session gets SIGTTIN for its group
/// and EINTR (the read runs again once the group is continued), or EIO when
/// it ignores or blocks SIGTTIN.
///
/// Reference: POSIX.1-2017 §11.1.4 "Terminal Access Control".
pub fn terminal_read_check() -> i64 {
    const SIGTTIN: u8 = 21;
    const EIO: i64 = -5;
    let foreground_pgid = terminal_foreground_pgid();
    let session_id = TERMINAL_SESSION_ID.load(Ordering::Relaxed);
    unsafe {
        crate::scheduler::with_scheduler(|scheduler| {
            let (pgid, sid, ignores_sigttin) = match scheduler.current_process() {
                Some(process) => (
                    process.pgid,
                    process.sid,
                    process.signal_mask & (1 << SIGTTIN) != 0
                        || matches!(process.signal_handlers[SIGTTIN as usize],
                                    crate::process::SignalAction::Ignore),
                ),
                None => return 0,
            };
            if foreground_pgid == 0 || sid != session_id || pgid == foreground_pgid {
                0
            } else if ignores_sigttin {
                EIO
            } else {
                scheduler.send_signal_to_group(pgid, SIGTTIN);
                EINTR
            }
        })
    }
}

/// Make `pgid` the terminal's foreground group. It must be a process group
/// of the caller's session.
///
/// Reference: POSIX.1-2017 tcsetpgrp(3).
pub(super) unsafe fn set_terminal_foreground_pgid(pgid: u32) -> i64 {
    let result = crate::scheduler::with_scheduler(|scheduler| {
        let session_id = match scheduler.current_process() {
            Some(process) => process.sid,
            None => return ESRCH,
        };
        if !scheduler.processes().any(|process| process.pgid == pgid && process.sid == session_id) {
            return EPERM;
        }
        TERMINAL_SESSION_ID.store(session_id, Ordering::Relaxed);
        TERMINAL_FOREGROUND_PGID.store(pgid, Ordering::Relaxed);
        0
    });
    // A Ctrl-C typed while the old group had no process goes to this one
    // (drivers/tty.rs, "Signal delivery"). Outside `with_scheduler`: the
    // delivery takes the scheduler lock itself.
    if result == 0 {
        crate::drivers::tty::tty_foreground_changed();
    }
    result
}

// ---------------------------------------------------------------------------
// Phase 7 — Scheduler: nice, rlimits, process groups, sessions
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// sys_nice — add increment to the caller's nice value
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_nice(increment: i32) -> i64 {
    crate::scheduler::with_scheduler(|scheduler| {
        if let Some(process) = scheduler.current_process_mut() {
            let new_nice = (process.nice as i32).saturating_add(increment)
                .max(crate::process::NICE_MIN as i32)
                .min(crate::process::NICE_MAX as i32) as i8;
            process.nice = new_nice;
            new_nice as i64
        } else {
            EINVAL
        }
    })
}

// ---------------------------------------------------------------------------
// sys_getpriority / sys_setpriority — get/set nice value directly
// ---------------------------------------------------------------------------

/// sys_getpriority(which, who) — get process scheduling priority (nice value).
///
/// which=0 (PRIO_PROCESS), who=0 means calling process.
/// Other which/who values are accepted but ignored (no process group support yet).
///
/// Reference: POSIX.1-2017 getpriority(2).
pub(super) unsafe fn sys_getpriority(_which: i32, _who: i32) -> i64 {
    crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process()
            .map(|p| p.nice as i64)
            .unwrap_or(EINVAL)
    })
}

/// sys_setpriority(which, who, prio) — set process scheduling priority (nice value).
///
/// which=0 (PRIO_PROCESS), who=0 means calling process.
/// prio is the new nice value in the range [NICE_MIN, NICE_MAX].
///
/// Reference: POSIX.1-2017 setpriority(2).
pub(super) unsafe fn sys_setpriority(_which: i32, _who: i32, prio: i32) -> i64 {
    if prio < crate::process::NICE_MIN as i32 || prio > crate::process::NICE_MAX as i32 {
        return EINVAL;
    }
    crate::scheduler::with_scheduler(|scheduler| {
        if let Some(process) = scheduler.current_process_mut() {
            process.nice = prio as i8;
            0
        } else {
            EINVAL
        }
    })
}

// ---------------------------------------------------------------------------
// sys_getrlimit / sys_setrlimit — query/change resource limits
//
// ABI: getrlimit(resource, rlim_ptr) where rlim_ptr points to two u64 words:
//   [0] = rlim_cur (soft limit)
//   [1] = rlim_max (hard limit) — we store soft == hard for simplicity
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_getrlimit(resource: u32, rlim_ptr: *mut u64) -> i64 {
    if rlim_ptr.is_null() || (rlim_ptr as u64) >= crate::process::USER_ADDR_LIMIT {
        return EINVAL;
    }

    let limit_value = crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process().map(|p| {
            match resource {
                crate::process::RLIMIT_NOFILE => p.resource_limits.open_files,
                crate::process::RLIMIT_AS     => p.resource_limits.address_space_bytes,
                crate::process::RLIMIT_STACK  => p.resource_limits.stack_bytes,
                _                             => u64::MAX,
            }
        })
    });

    match limit_value {
        // rlim_cur, rlim_max (same as soft).
        Some(val) => match put_user(rlim_ptr as *mut [u64; 2], [val, val]) {
            Ok(()) => 0,
            Err(error) => error,
        },
        None => EINVAL,
    }
}

/// sys_setrlimit(resource, rlim_ptr) — set resource limit for the calling process.
///
/// `rlim_ptr` points to a struct rlimit: `{rlim_cur: u64, rlim_max: u64}`.
/// We apply only the soft limit (rlim_cur); the hard limit is accepted but ignored.
///
/// Reference: POSIX.1-2017 setrlimit(2), Linux include/uapi/sys/resource.h.
pub(super) unsafe fn sys_setrlimit(resource: u32, rlim_ptr: *const u64) -> i64 {
    if rlim_ptr.is_null()
        || !validate_user_pointer(rlim_ptr as u64, 2 * core::mem::size_of::<u64>())
    {
        return EINVAL;
    }
    // Read soft limit (rlim_cur) at offset 0; hard limit (rlim_max) at offset 8.
    // The hard limit (rlim_max) is accepted but ignored for now.
    let [rlim_cur, _rlim_max] = match get_user(rlim_ptr as *const [u64; 2]) {
        Ok(limits) => limits,
        Err(error) => return error,
    };

    crate::scheduler::with_scheduler(|scheduler| {
        if let Some(process) = scheduler.current_process_mut() {
            match resource {
                crate::process::RLIMIT_NOFILE => {
                    process.resource_limits.open_files = rlim_cur;
                    0
                }
                crate::process::RLIMIT_AS => {
                    process.resource_limits.address_space_bytes = rlim_cur;
                    0
                }
                crate::process::RLIMIT_STACK => {
                    process.resource_limits.stack_bytes = rlim_cur;
                    0
                }
                _ => EINVAL,
            }
        } else {
            EINVAL
        }
    })
}

// ---------------------------------------------------------------------------
// sys_getpgrp / sys_setpgid — process group management
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_getpgrp() -> i64 {
    crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process()
            .map(|p| p.pgid as i64)
            .unwrap_or(ESRCH)
    })
}

/// `setpgid(pid, pgid)` — set the process group of `pid` to `pgid`.
///
/// If `pid` is 0, the caller's own PID is used.
/// If `pgid` is 0, the target's PID is used (makes it a group leader).
///
/// Reference: POSIX.1-2017 `setpgid(2)`.
pub(super) unsafe fn sys_setpgid(pid: i32, pgid: i32) -> i64 {
    crate::scheduler::with_scheduler(|scheduler| {
        let target_pid = if pid == 0 {
            scheduler.current_pid()
        } else {
            crate::process::Pid::new(pid as u16, 1)
        };

        let new_pgid = if pgid == 0 {
            target_pid.index as u32
        } else {
            pgid as u32
        };

        if let Some(process) = scheduler.process_mut(target_pid) {
            process.pgid = new_pgid;
            0
        } else {
            ESRCH
        }
    })
}

// ---------------------------------------------------------------------------
// sys_getsid / sys_setsid — session management
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_getsid(pid: i32) -> i64 {
    crate::scheduler::with_scheduler(|scheduler| {
        let target_pid = if pid == 0 {
            scheduler.current_pid()
        } else {
            crate::process::Pid::new(pid as u16, 1)
        };
        scheduler.process(target_pid)
            .map(|p| p.sid as i64)
            .unwrap_or(ESRCH)
    })
}

/// `setsid()` — create a new session with the calling process as session leader.
///
/// The process becomes the leader of a new session and a new process group.
/// Returns the new session ID (= caller's PID) on success.
///
/// Fails with EPERM if the caller is already a process group leader.
///
/// Reference: POSIX.1-2017 `setsid(2)`.
pub(super) unsafe fn sys_setsid() -> i64 {
    crate::scheduler::with_scheduler(|scheduler| {
        let current_pid = scheduler.current_pid();
        let pid_u32 = current_pid.index as u32;

        if let Some(process) = scheduler.current_process_mut() {
            // Cannot call setsid() if already a process group leader.
            if process.pgid == pid_u32 {
                return EPERM;
            }
            process.sid  = pid_u32;
            process.pgid = pid_u32;
            pid_u32 as i64
        } else {
            ESRCH
        }
    })
}

// ---------------------------------------------------------------------------
// sys_tcgetpgrp / sys_tcsetpgrp — terminal foreground process group
//
// There is a single terminal, so the `fd` argument is not consulted.
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_tcgetpgrp(_fd: i32) -> i64 {
    terminal_foreground_pgid() as i64
}

pub(super) unsafe fn sys_tcsetpgrp(_fd: i32, pgid: i32) -> i64 {
    if pgid <= 0 {
        return EINVAL;
    }
    set_terminal_foreground_pgid(pgid as u32)
}

// ---------------------------------------------------------------------------
// Phase 8 — POSIX syscalls: uname, sysinfo, sigprocmask, sigpending,
//           sigsuspend, getrusage, prctl, gettimeofday, poll
