// fs/poll.rs — readiness of open files, and the wait behind poll(2),
// ppoll, select(2), pselect6 and epoll_wait(2).
//
// Two questions make up I/O multiplexing:
//
//   1. Is this open file ready? `descriptor_events` answers with POLLIN
//      ("a read will not block"), POLLOUT ("a write will not block"),
//      POLLHUP and POLLERR. Each kind of file knows its own answer: a pipe
//      looks at its buffer and at its other end, a socket at its receive
//      buffer, its peer and its accept queue (`Inode::poll_events`), the
//      terminal at its line buffer. A regular file is always ready.
//
//   2. How does a task sleep until one of its files becomes ready, without
//      missing the moment it does? Linux puts the task on a wait queue of
//      every file it polls. This kernel keeps one global counter instead,
//      the readiness sequence:
//
//        - every producer (a pipe write or read, a socket send, a new
//          connection, a close, a key press) calls `readiness_changed`,
//          which bumps the counter and wakes every sleeping poller;
//        - a poller reads the counter, scans its files, and if none is
//          ready goes to sleep only if the counter still has the value it
//          read. The check and the sleep happen under the scheduler lock,
//          so a change that lands after the scan either is seen by that
//          check or finds the poller asleep and wakes it.
//
//      A wake-up says "something changed", not "your file is ready": the
//      poller scans again and sleeps again if needed. That costs a scan per
//      change, which is cheap at this scale, and keeps every producer down
//      to one call with no knowledge of who polls what.
//
// ```mermaid
// sequenceDiagram
//     participant P as poller (sys_poll)
//     participant S as scheduler
//     participant W as producer (pipe write)
//     P->>P: seen = sequence(); scan: nothing ready
//     P->>S: wait_for_change(seen, deadline)
//     S->>S: sequence() == seen? sleep (poll_sequence = seen)
//     W->>W: bytes into the pipe buffer
//     W->>S: readiness_changed(): sequence += 1, wake_pollers
//     S->>P: Ready (its poll_sequence != sequence)
//     P->>P: scan again: POLLIN on the pipe, return 1
// ```
//
// The sleep also ends at the deadline (a `Sleeping` task is woken by the
// tick, `Scheduler::schedule_on_core`) and when a signal arrives
// (`Scheduler::send_signal_to` wakes sleeping tasks); the caller then
// returns 0 or EINTR.
//
// Reference: POSIX.1-2017 poll(), select(); Linux fs/select.c,
// include/uapi/asm-generic/poll.h (event values).

use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

use crate::fs::vfs::FileDescriptor;

// ---------------------------------------------------------------------------
// Event bits (Linux values, include/uapi/asm-generic/poll.h)
// ---------------------------------------------------------------------------

/// Data may be read without blocking (or end of file was reached).
pub const POLLIN: u32 = 0x0001;
/// Data may be written without blocking.
pub const POLLOUT: u32 = 0x0004;
/// An error: the reading end of a pipe is gone. Always reported.
pub const POLLERR: u32 = 0x0008;
/// Hang-up: the other end is closed. Always reported.
pub const POLLHUP: u32 = 0x0010;
/// The descriptor is not open. poll() only; always reported.
pub const POLLNVAL: u32 = 0x0020;
/// Same as POLLIN for every file here (XSI "normal data").
pub const POLLRDNORM: u32 = 0x0040;
/// Same as POLLOUT for every file here.
pub const POLLWRNORM: u32 = 0x0100;

// ---------------------------------------------------------------------------
// The readiness sequence
// ---------------------------------------------------------------------------

/// Bumped by every `readiness_changed`. A poller compares it before it
/// sleeps (see the header).
static READINESS_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// How many tasks are asleep in `wait_for_change`. Lets the common case,
/// a pipe write nobody polls, skip the scan of the process table.
static POLLERS_WAITING: AtomicUsize = AtomicUsize::new(0);

/// The current readiness sequence. A poller reads it *before* it scans.
pub fn sequence() -> u64 {
    READINESS_SEQUENCE.load(Ordering::Acquire)
}

/// True while some task sleeps in `wait_for_change`.
pub fn pollers_waiting() -> bool {
    POLLERS_WAITING.load(Ordering::Acquire) != 0
}

/// Something that a poller may be waiting for has happened: data arrived,
/// space was freed, an end or a connection was closed or opened. Wakes
/// every sleeping poller so it scans again.
///
/// Safe from any context, interrupt handlers and code that already holds
/// the scheduler lock included: when the lock is taken (on this single CPU,
/// by the caller itself), the wake-up waits for the next tick, where
/// `schedule_on_core` calls `wake_pollers`.
pub fn readiness_changed() {
    READINESS_SEQUENCE.fetch_add(1, Ordering::AcqRel);
    if pollers_waiting() {
        // SAFETY: the scheduler is initialised before any file exists.
        unsafe { crate::scheduler::try_with_scheduler(|scheduler| scheduler.wake_pollers()) };
    }
}

/// Put the current task to sleep until a readiness change after `seen`
/// (the `sequence()` it read before its scan), until `deadline_tick` (none:
/// no time limit) or until a signal arrives. Returns at once when the
/// change already happened or a signal is already pending. The caller
/// scans again, then checks the deadline and `has_actionable_signal`.
///
/// # Safety
/// System call context, no lock held.
pub unsafe fn wait_for_change(seen: u64, deadline_tick: Option<u64>) {
    crate::scheduler::with_scheduler(|scheduler| {
        if sequence() != seen {
            return;
        }
        let Some(process) = scheduler.current_process_mut() else { return };
        if process.has_actionable_signal() {
            return;
        }
        process.poll_sequence = Some(seen);
        process.state = match deadline_tick {
            Some(wake_at_tick) => crate::process::ProcessState::Sleeping { wake_at_tick },
            None => crate::process::ProcessState::Blocked,
        };
        POLLERS_WAITING.fetch_add(1, Ordering::AcqRel);
        scheduler.schedule_no_requeue();
        POLLERS_WAITING.fetch_sub(1, Ordering::AcqRel);
        if let Some(process) = scheduler.current_process_mut() {
            process.poll_sequence = None;
        }
    });
}

// ---------------------------------------------------------------------------
// Deadlines
// ---------------------------------------------------------------------------

/// The tick at which a wait of `milliseconds` ends, rounded up to whole
/// ticks so it never ends early (POSIX: the timeout is a minimum). `None`
/// for a negative value, which means "no time limit".
pub fn deadline_after_milliseconds(milliseconds: i64) -> Option<u64> {
    if milliseconds < 0 {
        return None;
    }
    let tick_milliseconds = crate::platform::qemu_virt::timer::TICK_INTERVAL_MS;
    let ticks = (milliseconds as u64).div_ceil(tick_milliseconds);
    Some(crate::platform::qemu_virt::timer::current_tick().saturating_add(ticks))
}

/// `deadline_after_milliseconds` for a `struct timespec` (seconds and
/// nanoseconds, as ppoll and pselect6 take it). EINVAL for a negative or
/// out-of-range value.
pub fn deadline_after_timespec(seconds: i64, nanoseconds: i64) -> Result<Option<u64>, i64> {
    const EINVAL: i64 = -22;
    if seconds < 0 || !(0..1_000_000_000).contains(&nanoseconds) {
        return Err(EINVAL);
    }
    let milliseconds = seconds.saturating_mul(1000)
        .saturating_add((nanoseconds + 999_999) / 1_000_000);
    Ok(deadline_after_milliseconds(milliseconds))
}

/// True once `deadline_tick` (if any) has come.
pub fn deadline_passed(deadline_tick: Option<u64>) -> bool {
    deadline_tick.is_some_and(|tick| crate::platform::qemu_virt::timer::current_tick() >= tick)
}

// ---------------------------------------------------------------------------
// Readiness of one open file
// ---------------------------------------------------------------------------

/// Which events hold for `description` right now (POLLIN, POLLOUT, POLLERR,
/// POLLHUP; POLLRDNORM and POLLWRNORM mirror the first two). The caller
/// keeps those the program asked for, plus POLLERR and POLLHUP, which are
/// always reported (POSIX poll()).
///
/// # Safety
/// System call context, no lock held (the terminal may run its input
/// processing, which can send a signal).
pub unsafe fn descriptor_events(description: &FileDescriptor) -> u32 {
    let events = match description {
        FileDescriptor::Pipe(handle) => crate::fs::pipe::poll_events(handle),
        FileDescriptor::Tty => crate::drivers::tty::tty_poll_events(),
        FileDescriptor::InoFile { inode, .. } => inode.poll_events(),
        // Read-only snapshots in memory: never wait.
        FileDescriptor::RamFsFile { .. } | FileDescriptor::ProcFile(_) => POLLIN | POLLOUT,
    };
    let mut events = events;
    if events & POLLIN != 0 { events |= POLLRDNORM; }
    if events & POLLOUT != 0 { events |= POLLWRNORM; }
    events
}

/// True for a descriptor whose readiness nobody announces: the terminal
/// takes serial (PL011) input by polling the UART, not by interrupt, so a
/// poller that watches it must look again every tick instead of sleeping
/// until a `readiness_changed`. Keyboard input does announce itself.
pub fn needs_periodic_scan(description: &FileDescriptor) -> bool {
    match description {
        FileDescriptor::Tty => true,
        FileDescriptor::InoFile { inode, .. } => inode.is_terminal(),
        _ => false,
    }
}
