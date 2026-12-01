// multiplexing.rs — I/O multiplexing: poll, ppoll, select, pselect6.
//
// All four ask the same question of a set of descriptors ("which of these
// would not block?") and wait the same way until the answer is not empty,
// the timeout passes or a signal arrives. Readiness of one open file and
// the wait itself live in `fs/poll.rs`; this file reads the arguments,
// scans the set and writes the answer back. epoll_wait (`threads.rs`)
// shares `wait_for_ready`.
//
// Reference: POSIX.1-2017 poll(), select(), pselect(); Linux fs/select.c
// (ppoll and pselect6 take a struct timespec and a temporary signal mask).

use super::*;
use crate::fs::poll::{POLLERR, POLLHUP, POLLIN, POLLNVAL, POLLOUT};

/// Scan with `scan` until it reports something ready, `deadline_tick`
/// passes (`None`: never) or a signal the caller must act on arrives.
///
/// `scan` returns (ready count or negative errno, whether a descriptor in
/// the set needs a scan every tick, see `fs::poll::needs_periodic_scan`).
/// Returns the count (0 on timeout), the errno, or EINTR.
///
/// Each round reads the readiness sequence *before* scanning, so a change
/// during the scan makes the wait return at once instead of being missed.
pub(super) unsafe fn wait_for_ready(
    deadline_tick: Option<u64>,
    mut scan: impl FnMut() -> (i64, bool),
) -> i64 {
    loop {
        let seen = crate::fs::poll::sequence();
        let (ready, periodic) = scan();
        if ready != 0 {
            return ready;
        }
        if crate::fs::poll::deadline_passed(deadline_tick) {
            return 0;
        }
        // A blocking call ends with EINTR when a signal must be acted on
        // (CLAUDE.md), so the process can run its handler, die or stop. A
        // signal that turns out to need no action (an ignored SIGCHLD, a
        // SIGCONT to a running job) wakes the task too: it goes back to
        // sleep here, the rest of the timeout still ahead of it.
        let interrupted = crate::scheduler::with_scheduler(|scheduler| {
            scheduler.current_process().is_some_and(|process| process.has_actionable_signal())
        });
        if interrupted {
            return EINTR;
        }
        let wake_tick = if periodic {
            let next_tick = crate::platform::qemu_virt::timer::current_tick() + 1;
            Some(deadline_tick.map_or(next_tick, |deadline| deadline.min(next_tick)))
        } else {
            deadline_tick
        };
        crate::fs::poll::wait_for_change(seen, wake_tick);
    }
}

/// Read a user `struct timespec { tv_sec: i64, tv_nsec: i64 }` timeout into
/// a deadline. NULL means no time limit.
unsafe fn timespec_deadline(timespec_ptr: u64) -> Result<Option<u64>, i64> {
    if timespec_ptr == 0 {
        return Ok(None);
    }
    let [seconds, nanoseconds] = get_user(timespec_ptr as *const [i64; 2])?;
    crate::fs::poll::deadline_after_timespec(seconds, nanoseconds)
}

// ---------------------------------------------------------------------------
// poll / ppoll
// ---------------------------------------------------------------------------

/// Linux `struct pollfd` (8 bytes): i32 fd at 0, u16 events at 4, u16
/// revents at 6 (include/uapi/asm-generic/poll.h).
const POLLFD_SIZE: usize = 8;

/// sys_poll(fds, nfds, timeout_ms) — wait for events on file descriptors.
///
/// A negative timeout waits without limit, 0 only looks. `poll(NULL, 0, -1)`
/// is how musl's `pause()` waits for a signal.
///
/// Reference: POSIX.1-2017 poll().
pub(super) unsafe fn sys_poll(fds_ptr: *mut u8, nfds: usize, timeout_ms: i32) -> i64 {
    poll_descriptors(fds_ptr, nfds, crate::fs::poll::deadline_after_milliseconds(timeout_ms as i64))
}

/// sys_ppoll(fds, nfds, timeout, sigmask, sigsetsize) — poll with a
/// `struct timespec` timeout (NULL: no limit) and, when `sigmask` is not
/// NULL, that signal mask in force while it waits, set and restored
/// atomically with the wait (Linux ppoll(2)).
pub(super) unsafe fn sys_ppoll(fds_ptr: *mut u8, nfds: usize, timeout_ptr: u64, mask_ptr: u64, sigsetsize: usize) -> i64 {
    let deadline_tick = match timespec_deadline(timeout_ptr) {
        Ok(deadline) => deadline,
        Err(error) => return error,
    };
    let old_mask = match signals::begin_temporary_signal_mask(mask_ptr, sigsetsize) {
        Ok(old_mask) => old_mask,
        Err(error) => return error,
    };
    let result = poll_descriptors(fds_ptr, nfds, deadline_tick);
    signals::end_temporary_signal_mask(old_mask, result);
    result
}

/// The common part of poll and ppoll.
unsafe fn poll_descriptors(fds_ptr: *mut u8, nfds: usize, deadline_tick: Option<u64>) -> i64 {
    // Linux: EINVAL when nfds exceeds RLIMIT_NOFILE.
    if nfds > crate::fs::vfs::MAX_OPEN_FILE_DESCRIPTORS {
        return EINVAL;
    }
    let table_bytes = nfds * POLLFD_SIZE;
    // The pollfd array is read into the kernel, updated there and copied back.
    let mut poll_table = if nfds == 0 {
        alloc::vec::Vec::new()
    } else {
        match copy_bytes_from_user(fds_ptr, table_bytes) {
            Ok(table) => table,
            Err(error) => return error,
        }
    };

    let result = wait_for_ready(deadline_tick, || {
        let mut ready_count = 0i64;
        let mut periodic = false;
        for entry in poll_table.chunks_exact_mut(POLLFD_SIZE) {
            let fd = i32::from_le_bytes([entry[0], entry[1], entry[2], entry[3]]);
            let events = u16::from_le_bytes([entry[4], entry[5]]) as u32;
            // A negative fd is skipped (POSIX: revents 0). POLLERR, POLLHUP
            // and POLLNVAL are reported whether asked for or not.
            let revents = if fd < 0 {
                0
            } else {
                match current_file(fd) {
                    None => POLLNVAL,
                    Some(description) => {
                        periodic |= crate::fs::poll::needs_periodic_scan(&description);
                        crate::fs::poll::descriptor_events(&description) & (events | POLLERR | POLLHUP)
                    }
                }
            };
            entry[6..8].copy_from_slice(&(revents as u16).to_le_bytes());
            if revents != 0 {
                ready_count += 1;
            }
        }
        (ready_count, periodic)
    });
    if result < 0 {
        return result;
    }
    // Every revents is written back, all zero on a timeout.
    match copy_to_user(fds_ptr, &poll_table) {
        Ok(()) => result,
        Err(error) => error,
    }
}

// ---------------------------------------------------------------------------
// select / pselect6
// ---------------------------------------------------------------------------

/// `fd_set` as musl lays it out: 1024 bits (FD_SETSIZE) in 16 words.
#[repr(C)]
#[derive(Clone, Copy)]
struct FdSet {
    fds_bits: [u64; 16],
}

impl FdSet {
    const EMPTY: FdSet = FdSet { fds_bits: [0u64; 16] };

    fn is_set(&self, fd: usize) -> bool {
        fd < 1024 && (self.fds_bits[fd / 64] >> (fd % 64)) & 1 != 0
    }

    fn set(&mut self, fd: usize) {
        if fd < 1024 {
            self.fds_bits[fd / 64] |= 1u64 << (fd % 64);
        }
    }
}

/// Read the fd_set at `set_ptr` (NULL: an empty set nobody asked about).
unsafe fn read_fd_set(set_ptr: u64) -> Result<FdSet, i64> {
    if set_ptr == 0 {
        return Ok(FdSet::EMPTY);
    }
    get_user(set_ptr as *const FdSet)
}

/// `select(nfds, readfds, writefds, exceptfds, timeout) → nready | -errno`
///
/// `timeout` is a `struct timeval { tv_sec, tv_usec }` (NULL: no limit,
/// zero: only look). A descriptor is readable when poll would report
/// POLLIN, POLLHUP or POLLERR, writable for POLLOUT or POLLERR (Linux
/// fs/select.c POLLIN_SET, POLLOUT_SET); no file here has exceptional
/// conditions (out-of-band data), so `exceptfds` comes back empty.
///
/// Reference: POSIX.1-2017 select().
pub(super) unsafe fn sys_select(
    nfds: i32,
    readfds_ptr: u64,
    writefds_ptr: u64,
    exceptfds_ptr: u64,
    timeout_ptr: u64,
) -> i64 {
    let deadline_tick = if timeout_ptr == 0 {
        None
    } else {
        let [seconds, microseconds] = match get_user(timeout_ptr as *const [i64; 2]) {
            Ok(timeval) => timeval,
            Err(error) => return error,
        };
        if seconds < 0 || !(0..1_000_000).contains(&microseconds) {
            return EINVAL;
        }
        crate::fs::poll::deadline_after_milliseconds(
            seconds.saturating_mul(1000).saturating_add((microseconds + 999) / 1000))
    };
    select_descriptors(nfds, readfds_ptr, writefds_ptr, exceptfds_ptr, deadline_tick)
}

/// `pselect6(nfds, readfds, writefds, exceptfds, timeout, data)` — select
/// with a `struct timespec` timeout and a temporary signal mask. Linux
/// passes the mask indirectly: `data` points to `{ const sigset_t *ss;
/// size_t ss_len; }` (fs/select.c), which is what musl's pselect builds.
pub(super) unsafe fn sys_pselect6(
    nfds: i32,
    readfds_ptr: u64,
    writefds_ptr: u64,
    exceptfds_ptr: u64,
    timeout_ptr: u64,
    data_ptr: u64,
) -> i64 {
    let deadline_tick = match timespec_deadline(timeout_ptr) {
        Ok(deadline) => deadline,
        Err(error) => return error,
    };
    let [mask_ptr, sigsetsize] = if data_ptr == 0 {
        [0, 0]
    } else {
        match get_user(data_ptr as *const [u64; 2]) {
            Ok(data) => data,
            Err(error) => return error,
        }
    };
    let old_mask = match signals::begin_temporary_signal_mask(mask_ptr, sigsetsize as usize) {
        Ok(old_mask) => old_mask,
        Err(error) => return error,
    };
    let result = select_descriptors(nfds, readfds_ptr, writefds_ptr, exceptfds_ptr, deadline_tick);
    signals::end_temporary_signal_mask(old_mask, result);
    result
}

/// The common part of select and pselect6.
unsafe fn select_descriptors(
    nfds: i32,
    readfds_ptr: u64,
    writefds_ptr: u64,
    exceptfds_ptr: u64,
    deadline_tick: Option<u64>,
) -> i64 {
    if !(0..=1024).contains(&nfds) {
        return EINVAL;
    }
    let (in_read, in_write, in_except) = match (read_fd_set(readfds_ptr), read_fd_set(writefds_ptr), read_fd_set(exceptfds_ptr)) {
        (Ok(read), Ok(write), Ok(except)) => (read, write, except),
        (Err(error), _, _) | (_, Err(error), _) | (_, _, Err(error)) => return error,
    };
    // Linux: EBADF when a set names a descriptor that is not open.
    for fd in 0..nfds as usize {
        let asked = in_read.is_set(fd) || in_write.is_set(fd) || in_except.is_set(fd);
        if asked && current_file(fd as i32).is_none() {
            return EBADF;
        }
    }

    let mut out_read = FdSet::EMPTY;
    let mut out_write = FdSet::EMPTY;
    let result = wait_for_ready(deadline_tick, || {
        out_read = FdSet::EMPTY;
        out_write = FdSet::EMPTY;
        let mut ready_count = 0i64;
        let mut periodic = false;
        for fd in 0..nfds as usize {
            if !in_read.is_set(fd) && !in_write.is_set(fd) {
                continue;
            }
            // Closed by another thread since the check above: Linux
            // reports EBADF then too.
            let Some(description) = current_file(fd as i32) else { return (EBADF, false) };
            periodic |= crate::fs::poll::needs_periodic_scan(&description);
            let events = crate::fs::poll::descriptor_events(&description);
            if in_read.is_set(fd) && events & (POLLIN | POLLHUP | POLLERR) != 0 {
                out_read.set(fd);
                ready_count += 1;
            }
            if in_write.is_set(fd) && events & (POLLOUT | POLLERR) != 0 {
                out_write.set(fd);
                ready_count += 1;
            }
        }
        (ready_count, periodic)
    });
    if result < 0 {
        return result;
    }
    // The sets come back holding only the ready descriptors (all empty on
    // a timeout).
    for (set_ptr, set) in [(readfds_ptr, out_read), (writefds_ptr, out_write), (exceptfds_ptr, FdSet::EMPTY)] {
        if set_ptr != 0 {
            if let Err(error) = put_user(set_ptr as *mut FdSet, set) {
                return error;
            }
        }
    }
    result
}
