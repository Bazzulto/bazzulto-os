// fs/poll.rs — readiness of open files, and the wait behind poll(2),
// ppoll, select(2), pselect6, epoll_wait(2) and terminal reads.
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
//      missing the moment it does, and without being woken by files it
//      does not watch? Linux puts the task on a wait queue of every file it
//      polls. This kernel gives every file whose readiness can change a
//      `Readiness`: an identity (its key, the address of the `Readiness`)
//      and two counters. Together with one global counter, the readiness
//      sequence, that is enough:
//
//        - every producer (a pipe write or read, a socket send, a new
//          connection, a close, a key press) calls `Readiness::changed` on
//          the file it affected. That bumps the file's counter and the
//          global sequence, then wakes the sleeping pollers that watch that
//          key, and only those;
//        - a poller reads the sequence, scans its files (noting the key of
//          each), and if none is ready goes to sleep with those keys only
//          if the sequence still has the value it read. The check and the
//          sleep happen under the scheduler lock, so a change that lands
//          after the scan either is seen by that check or finds the poller
//          asleep with its keys in place and wakes it.
//
//      A wake-up says "one of your files changed", not "it is ready": the
//      poller scans again and sleeps again if needed. A change to a file
//      the poller does not watch never wakes it (it can only make a poller
//      that is still scanning look once more).
//
// ```mermaid
// sequenceDiagram
//     participant P as poller (sys_poll on pipe A)
//     participant S as scheduler
//     participant B as producer (write to pipe B)
//     participant W as producer (write to pipe A)
//     P->>P: seen = sequence(); scan: nothing ready, keys = [A]
//     P->>S: wait_for_change(seen, deadline, [A])
//     S->>S: sequence() == seen? sleep (poll_sequence, poll_keys = [A])
//     B->>S: B.changed(POLLIN): sequence += 1, wake_pollers(B)
//     S->>S: nobody waits on B: P sleeps on
//     W->>S: A.changed(POLLIN): sequence += 1, wake_pollers(A)
//     S->>P: Ready
//     P->>P: scan again: POLLIN on pipe A, return 1
// ```
//
// The two counters of a `Readiness` count changes on its input side (data
// arrived, the writers went: POLLIN, POLLHUP) and on its output side (room
// freed, the readers went: POLLOUT, POLLERR). poll and level-triggered
// epoll ignore them; edge-triggered epoll (`fs/epoll.rs`) reports a ready
// file only when the counter of the side it watches moved since its last
// report, which is what "an edge" means here.
//
// The sleep also ends at the deadline (a `Sleeping` task is woken by the
// tick, `Scheduler::schedule_on_core`) and when a signal arrives
// (`Scheduler::send_signal_to` wakes sleeping tasks); the caller then
// returns 0 or EINTR.
//
// Reference: POSIX.1-2017 poll(), select(); Linux fs/select.c,
// include/uapi/asm-generic/poll.h (event values), include/linux/wait.h
// (the wait queues this replaces).

use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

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

/// The events that belong to the input side of a file.
pub const INPUT_EVENTS: u32 = POLLIN | POLLRDNORM | POLLHUP;
/// The events that belong to the output side of a file.
pub const OUTPUT_EVENTS: u32 = POLLOUT | POLLWRNORM | POLLERR;

// ---------------------------------------------------------------------------
// Readiness: one per file whose readiness can change
// ---------------------------------------------------------------------------

/// The key a poller uses for a file that has no `Readiness` (an epoll
/// descriptor, a device that never announces): any change wakes it. No
/// `Readiness` lives at address 0.
pub const ANY_KEY: usize = 0;

/// The readiness state of one file (a pipe, a FIFO, a socket, a PTY side,
/// the terminal). It must not move while the file exists, because its
/// address is its key: it lives in the pipe's heap buffer, in the FIFO's
/// inode, or in a static table.
pub struct Readiness {
    /// Changes on the input side (POLLIN, POLLHUP).
    input: AtomicU64,
    /// Changes on the output side (POLLOUT, POLLERR).
    output: AtomicU64,
}

impl Readiness {
    pub const fn new() -> Self {
        Self { input: AtomicU64::new(0), output: AtomicU64::new(0) }
    }

    /// The identity pollers sleep on.
    pub fn key(&self) -> usize {
        self as *const Self as usize
    }

    /// (input changes, output changes) so far.
    pub fn generations(&self) -> (u64, u64) {
        (self.input.load(Ordering::Acquire), self.output.load(Ordering::Acquire))
    }

    /// Something that may change this file's readiness has happened:
    /// `sides` holds POLLIN for its input side (data arrived, every writer
    /// left) and/or POLLOUT for its output side (room was freed, every
    /// reader left). Wakes the pollers that watch this file.
    ///
    /// Safe from any context, interrupt handlers and code that already
    /// holds the scheduler lock included: when the lock is taken, the
    /// wake-up waits for the next tick (`take_deferred_keys`).
    pub fn changed(&self, sides: u32) {
        if sides & POLLIN != 0 {
            self.input.fetch_add(1, Ordering::AcqRel);
        }
        if sides & POLLOUT != 0 {
            self.output.fetch_add(1, Ordering::AcqRel);
        }
        readiness_changed(self.key());
    }
}

// ---------------------------------------------------------------------------
// The readiness sequence and the wake-up
// ---------------------------------------------------------------------------

/// Bumped by every announcement. A poller compares it before it sleeps
/// (see the header).
static READINESS_SEQUENCE: AtomicU64 = AtomicU64::new(0);

/// How many tasks are asleep in `wait_for_change`. Lets the common case,
/// a pipe write nobody polls, skip the scan of the process table.
static POLLERS_WAITING: AtomicUsize = AtomicUsize::new(0);

/// Keys announced while the scheduler lock was taken, for the next tick.
/// A handful is enough: the lock is held only for short stretches, and an
/// overflow falls back to waking every poller.
static DEFERRED_KEYS: [AtomicUsize; 8] = [const { AtomicUsize::new(ANY_KEY) }; 8];
static DEFERRED_OVERFLOW: AtomicBool = AtomicBool::new(false);

/// The current readiness sequence. A poller reads it *before* it scans.
pub fn sequence() -> u64 {
    READINESS_SEQUENCE.load(Ordering::SeqCst)
}

/// True while some task sleeps in `wait_for_change`.
pub fn pollers_waiting() -> bool {
    POLLERS_WAITING.load(Ordering::SeqCst) != 0
}

/// Bump the sequence and wake the pollers of `key` (see `Readiness::changed`).
fn readiness_changed(key: usize) {
    READINESS_SEQUENCE.fetch_add(1, Ordering::SeqCst);
    if !pollers_waiting() {
        return;
    }
    // SAFETY: the scheduler is initialised before any file exists.
    let woken = unsafe { crate::scheduler::try_with_scheduler(|scheduler| scheduler.wake_pollers(key)) };
    if woken.is_none() {
        let queued = DEFERRED_KEYS.iter().any(|slot| {
            slot.load(Ordering::Acquire) == key
                || slot.compare_exchange(ANY_KEY, key, Ordering::AcqRel, Ordering::Acquire).is_ok()
        });
        if !queued {
            DEFERRED_OVERFLOW.store(true, Ordering::Release);
        }
    }
}

/// Hand every deferred key to `wake` and forget it (called by the tick,
/// `Scheduler::schedule_on_core`). An overflow comes out as `ANY_KEY`,
/// which wakes every poller.
pub fn take_deferred_keys(mut wake: impl FnMut(usize)) {
    for slot in &DEFERRED_KEYS {
        let key = slot.swap(ANY_KEY, Ordering::AcqRel);
        if key != ANY_KEY {
            wake(key);
        }
    }
    if DEFERRED_OVERFLOW.swap(false, Ordering::AcqRel) {
        wake(ANY_KEY);
    }
}

/// Put the current task to sleep until an announcement on one of `keys`
/// after `seen` (the `sequence()` it read before its scan), until
/// `deadline_tick` (none: no time limit) or until a signal arrives.
/// Returns at once when anything was announced since `seen` or a signal is
/// already pending. The caller scans again, then checks the deadline and
/// `has_actionable_signal`.
///
/// # Safety
/// System call context, no lock held.
pub unsafe fn wait_for_change(seen: u64, deadline_tick: Option<u64>, keys: &[usize]) {
    crate::scheduler::with_scheduler(|scheduler| {
        let Some(process) = scheduler.current_process_mut() else { return };
        if process.has_actionable_signal() {
            return;
        }
        // The keys go in place before the check, so a producer that runs
        // after it (on another CPU) finds them.
        process.poll_keys.clear();
        process.poll_keys.extend_from_slice(keys);
        POLLERS_WAITING.fetch_add(1, Ordering::SeqCst);
        if sequence() != seen {
            POLLERS_WAITING.fetch_sub(1, Ordering::SeqCst);
            return;
        }
        process.poll_sequence = Some(seen);
        process.state = match deadline_tick {
            Some(wake_at_tick) => crate::process::ProcessState::Sleeping { wake_at_tick },
            None => crate::process::ProcessState::Blocked,
        };
        scheduler.schedule_no_requeue();
        POLLERS_WAITING.fetch_sub(1, Ordering::SeqCst);
        if let Some(process) = scheduler.current_process_mut() {
            process.poll_sequence = None;
            process.poll_wakeups += 1;
        }
    });
}

/// The key a poller of `description` sleeps on: its file's `Readiness`,
/// or `ANY_KEY` for a file that has none.
pub fn watch_key(description: &FileDescriptor) -> usize {
    descriptor_readiness(description).map_or(ANY_KEY, Readiness::key)
}

/// The `Readiness` of an open file, if its readiness can change.
pub fn descriptor_readiness(description: &FileDescriptor) -> Option<&Readiness> {
    match description {
        FileDescriptor::Pipe(handle) => Some(handle.buffer_mut().readiness()),
        FileDescriptor::Tty => Some(crate::drivers::tty::tty_readiness()),
        FileDescriptor::InoFile { inode, .. } => inode.readiness(),
        FileDescriptor::RamFsFile { .. } | FileDescriptor::ProcFile(_) => None,
    }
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
