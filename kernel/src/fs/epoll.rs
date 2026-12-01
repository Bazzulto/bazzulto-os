// fs/epoll.rs — epoll(7) implementation.
//
// Implements the three Linux epoll syscalls:
//   epoll_create1(flags) -> fd
//   epoll_ctl(epfd, op, fd, *event)
//   epoll_wait(epfd, *events, maxevents, timeout_ms)
//
// An epoll instance is a special inode that carries a list of "interests"
// (fd + event mask + user data). epoll_wait checks each fd for readiness
// and returns ready events.
//
// Design:
//   - EpollInstance implements Inode; installed as a FileDescriptor::InoFile.
//   - Every epoll_wait asks each watched descriptor for its readiness
//     (`fs::poll::descriptor_events`). By default an interest is
//     level-triggered: reported on every call while the file is ready.
//   - EPOLLET (edge-triggered) reports a ready file only when its readiness
//     changed since the last report. The edge is an announcement: the
//     file's `Readiness` counts the changes on its input side (data
//     arrived, the writers left) and on its output side (room freed, the
//     readers left), and the interest remembers both counts at its last
//     report. A new write to a pipe that still holds unread data is a new
//     edge, as on Linux (each write wakes the wait queue); a partial read
//     is not an edge for EPOLLIN. The first epoll_wait after ADD or MOD
//     reports a file that is already ready (Linux `ep_insert` polls it).
//   - EPOLLONESHOT disarms the interest once it was reported: it stays
//     registered but reports nothing, error and hang-up included, until
//     EPOLL_CTL_MOD arms it again (epoll_ctl(2)).
//   - EPOLLEXCLUSIVE is accepted and has no effect: every epoll_wait
//     watching the file wakes, which epoll_ctl(2) allows ("one or more").
//   - epoll_wait sleeps in `fs::poll::wait_for_change` on the keys of the
//     armed interests: woken by a change to one of those files, the
//     deadline or a signal.
//   - An epoll descriptor watched by poll or another epoll is readable
//     while an epoll_wait on it would report something.
//
// ```mermaid
// stateDiagram-v2
//     [*] --> Armed: EPOLL_CTL_ADD / MOD
//     Armed --> Armed: ready, level-triggered: reported every call
//     Armed --> Armed: ready, EPOLLET, new edge: reported, counts kept
//     Armed --> Disarmed: reported with EPOLLONESHOT
//     Disarmed --> Armed: EPOLL_CTL_MOD
// ```
//
// Reference:
//   Linux fs/eventpoll.c.
//   epoll(7) man page.

extern crate alloc;

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::UnsafeCell;

use crate::fs::inode::{alloc_inode_number, DirEntry, FsError, Inode, InodeStat, InodeType};

// ---------------------------------------------------------------------------
// epoll event flag constants (Linux ABI values)
// ---------------------------------------------------------------------------

// EPOLLIN (0x1) and EPOLLOUT (0x4) have the values of POLLIN and POLLOUT,
// so `fs::poll::descriptor_events` answers in epoll's terms too.

/// EPOLLERR — error condition on fd.
pub const EPOLLERR: u32 = 0x0008;

/// EPOLLHUP — hang-up on fd.
pub const EPOLLHUP: u32 = 0x0010;

/// EPOLLONESHOT — report once, then stay silent until EPOLL_CTL_MOD.
pub const EPOLLONESHOT: u32 = 1 << 30;

/// EPOLLET — edge-triggered: report a change, not a state.
pub const EPOLLET: u32 = 1 << 31;

/// How deep an epoll descriptor may be polled through other epoll
/// descriptors (Linux fs/eventpoll.c `EP_MAX_NESTS`); deeper, or an epoll
/// that watches itself, reads as not ready instead of recursing forever.
const MAX_NESTING: usize = 4;
static NESTING: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(0);

// ---------------------------------------------------------------------------
// epoll_ctl operation codes (Linux ABI values)
// ---------------------------------------------------------------------------

/// EPOLL_CTL_ADD — add a new interest to the epoll instance.
pub const EPOLL_CTL_ADD: i32 = 1;

/// EPOLL_CTL_DEL — remove an interest from the epoll instance.
pub const EPOLL_CTL_DEL: i32 = 2;

/// EPOLL_CTL_MOD — modify the events/data for an existing interest.
pub const EPOLL_CTL_MOD: i32 = 3;

// ---------------------------------------------------------------------------
// EpollEvent — kernel-side representation of a user epoll_event struct
// ---------------------------------------------------------------------------

/// One I/O event record.
///
/// Layout matches Linux `struct epoll_event` (packed, events + u64 data).
/// Written into the user buffer by `epoll_wait`.
///
/// Reference: Linux `include/uapi/linux/eventpoll.h`.
#[derive(Clone, Copy)]
#[repr(C, packed)]
pub struct EpollEvent {
    /// Bitmask of event flags (EPOLLIN, EPOLLOUT, …).
    pub events: u32,
    /// Opaque user data returned verbatim in the ready event.
    pub data: u64,
}

// ---------------------------------------------------------------------------
// EpollInterest — one registered fd + events + data
// ---------------------------------------------------------------------------

/// One entry in the epoll instance's interest list.
struct EpollInterest {
    /// The file descriptor to watch.
    watched_fd: i32,
    /// Event mask: combination of EPOLLIN, EPOLLOUT, etc.
    event_mask: u32,
    /// Opaque user data echoed back in `epoll_wait` results.
    user_data: u64,
    /// EPOLLET: the file's (input, output) change counts at the last
    /// report (`fs::poll::Readiness::generations`); `None` until the first.
    reported_generations: Option<(u64, u64)>,
    /// EPOLLONESHOT: reported since the last ADD or MOD.
    disarmed: bool,
}

impl EpollInterest {
    fn new(watched_fd: i32, event_mask: u32, user_data: u64) -> Self {
        Self { watched_fd, event_mask, user_data, reported_generations: None, disarmed: false }
    }

    /// What this interest would report now: the events, and the change
    /// counts to remember for EPOLLET. `None` when it reports nothing (not
    /// ready, disarmed, no new edge, or the descriptor was closed). Pushes
    /// the key to sleep on for an armed interest.
    ///
    /// # Safety
    /// System call context, no lock held.
    unsafe fn pending(&self, keys: &mut Vec<usize>) -> Option<(u32, (u64, u64))> {
        if self.disarmed {
            return None;
        }
        // A descriptor closed since epoll_ctl reports nothing (Linux
        // drops the registration when the file goes).
        let description = crate::systemcalls::current_file(self.watched_fd)?;
        keys.push(crate::fs::poll::watch_key(&description));
        // EPOLLERR and EPOLLHUP are always reported (epoll_ctl(2)).
        let events = crate::fs::poll::descriptor_events(&description)
            & (self.event_mask | EPOLLERR | EPOLLHUP);
        if events == 0 {
            return None;
        }
        let generations = crate::fs::poll::descriptor_readiness(&description)
            .map_or((0, 0), crate::fs::poll::Readiness::generations);
        if self.event_mask & EPOLLET != 0 {
            if let Some((input, output)) = self.reported_generations {
                let new_input = events & crate::fs::poll::INPUT_EVENTS != 0 && generations.0 != input;
                let new_output = events & crate::fs::poll::OUTPUT_EVENTS != 0 && generations.1 != output;
                if !new_input && !new_output {
                    return None;
                }
            }
        }
        Some((events, generations))
    }
}

// ---------------------------------------------------------------------------
// EpollInstanceInner — mutable state behind the UnsafeCell
// ---------------------------------------------------------------------------

struct EpollInstanceInner {
    interests: Vec<EpollInterest>,
}

// ---------------------------------------------------------------------------
// EpollInstance — the inode type installed as an epoll fd
// ---------------------------------------------------------------------------

/// VFS inode representing an open epoll instance.
///
/// Installed as a `FileDescriptor::InoFile` when `epoll_create1` is called.
/// The actual interest list is manipulated via `epoll_ctl` and polled via
/// `epoll_wait`; both reach this struct through the inode reference.
pub struct EpollInstance {
    inode_number: u64,
    inner: UnsafeCell<EpollInstanceInner>,
}

// SAFETY: Bazzulto OS is single-core; IRQs are disabled during all syscall
// execution. There is no concurrent access to EpollInstance.
unsafe impl Send for EpollInstance {}
unsafe impl Sync for EpollInstance {}

impl EpollInstance {
    /// Create a new, empty epoll instance.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inode_number: alloc_inode_number(),
            inner: UnsafeCell::new(EpollInstanceInner {
                interests: Vec::new(),
            }),
        })
    }

    /// Add an interest for `watched_fd`.
    ///
    /// Returns `Ok(())` on success or `-EEXIST` (-17) if `watched_fd` is
    /// already registered.
    ///
    /// # Safety
    /// Must be called with IRQs disabled.
    pub unsafe fn ctl_add(&self, watched_fd: i32, event_mask: u32, user_data: u64) -> i64 {
        let inner = &mut *self.inner.get();
        // Check for duplicate.
        for interest in &inner.interests {
            if interest.watched_fd == watched_fd {
                return -17; // EEXIST
            }
        }
        inner.interests.push(EpollInterest::new(watched_fd, event_mask, user_data));
        0
    }

    /// Remove the interest for `watched_fd`.
    ///
    /// Returns `Ok(())` on success or `-ENOENT` (-2) if the fd is not registered.
    ///
    /// # Safety
    /// Must be called with IRQs disabled.
    pub unsafe fn ctl_del(&self, watched_fd: i32) -> i64 {
        let inner = &mut *self.inner.get();
        let original_len = inner.interests.len();
        inner.interests.retain(|interest| interest.watched_fd != watched_fd);
        if inner.interests.len() == original_len {
            return -2; // ENOENT
        }
        0
    }

    /// Modify the event mask and user data for an already-registered fd.
    /// This also re-arms an EPOLLONESHOT interest and forgets the last
    /// EPOLLET report, so a file that is ready now is reported again.
    ///
    /// Returns `Ok(())` on success or `-ENOENT` (-2) if the fd is not found.
    ///
    /// # Safety
    /// Must be called with IRQs disabled.
    pub unsafe fn ctl_mod(&self, watched_fd: i32, event_mask: u32, user_data: u64) -> i64 {
        let inner = &mut *self.inner.get();
        for interest in &mut inner.interests {
            if interest.watched_fd == watched_fd {
                *interest = EpollInterest::new(watched_fd, event_mask, user_data);
                return 0;
            }
        }
        -2 // ENOENT
    }

    /// Fill `output_events` with ready events, up to `max_events` entries,
    /// and push the readiness key of every armed interest to `keys` (what
    /// epoll_wait sleeps on). Records the EPOLLET counts and disarms the
    /// EPOLLONESHOT interests it reports. Returns the number of events.
    /// The caller must pass a slice of at least `max_events` `EpollEvent`s.
    ///
    /// # Safety
    /// Must be called with IRQs disabled.
    pub unsafe fn collect_ready_events(
        &self,
        output_events: &mut [EpollEvent],
        max_events: usize,
        keys: &mut Vec<usize>,
    ) -> usize {
        let inner = &mut *self.inner.get();
        let mut count = 0usize;

        for interest in &mut inner.interests {
            if count >= max_events {
                break;
            }
            let Some((events, generations)) = interest.pending(keys) else { continue };
            interest.reported_generations = Some(generations);
            interest.disarmed = interest.event_mask & EPOLLONESHOT != 0;
            // Use core::ptr::write to work around the packed struct field
            // alignment restriction (Rust rejects direct assignment via reference).
            let event_ptr: *mut EpollEvent = &mut output_events[count];
            // SAFETY: output_events[count] is a valid, writable EpollEvent.
            core::ptr::write_unaligned(event_ptr, EpollEvent { events, data: interest.user_data });
            count += 1;
        }
        count
    }
}

impl Inode for EpollInstance {
    fn inode_type(&self) -> InodeType { InodeType::CharDevice }
    fn stat(&self) -> InodeStat { InodeStat::char_device(self.inode_number) }

    /// Readable while an epoll_wait would report an event (Linux
    /// `ep_eventpoll_poll`); nothing is recorded or disarmed. It has no
    /// `Readiness` of its own, so a poller of it wakes on any change.
    fn poll_events(&self) -> u32 {
        use core::sync::atomic::Ordering;
        if NESTING.fetch_add(1, Ordering::AcqRel) >= MAX_NESTING {
            NESTING.fetch_sub(1, Ordering::AcqRel);
            return 0;
        }
        let mut keys = Vec::new();
        // SAFETY: called from system call context with IRQs masked.
        let ready = unsafe { (*self.inner.get()).interests.iter().any(|interest| interest.pending(&mut keys).is_some()) };
        NESTING.fetch_sub(1, Ordering::AcqRel);
        if ready { crate::fs::poll::POLLIN } else { 0 }
    }

    fn read_at(&self, _offset: u64, _buf: &mut [u8]) -> Result<usize, FsError> {
        Err(FsError::NotSupported) // use epoll_wait, not read()
    }
    fn write_at(&self, _offset: u64, _buf: &[u8]) -> Result<usize, FsError> {
        Err(FsError::NotSupported) // use epoll_ctl, not write()
    }
    fn truncate(&self, _new_size: u64) -> Result<(), FsError> { Err(FsError::NotSupported) }

    fn lookup(&self, _name: &str) -> Option<Arc<dyn Inode>> { None }
    fn readdir(&self, _index: usize) -> Option<DirEntry> { None }
    fn create(&self, _name: &str) -> Result<Arc<dyn Inode>, FsError> { Err(FsError::NotDirectory) }
    fn mkdir(&self, _name: &str) -> Result<Arc<dyn Inode>, FsError> { Err(FsError::NotDirectory) }
    fn unlink(&self, _name: &str) -> Result<(), FsError> { Err(FsError::NotDirectory) }
}
