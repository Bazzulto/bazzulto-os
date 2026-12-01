// fs/pipe.rs — Kernel pipe: 64 KiB ring buffer with manual reference counting.
//
// Design choices (no Arc available without alloc feature flags issues):
//   - PipeBuffer is heap-allocated as a Box and its address is wrapped in a
//     RawPipe pointer together with a reference count maintained in the struct.
//   - The scheduler is called to block/unblock readers and writers. A
//     blocked reader or writer gives way to a signal: it returns EINTR (a
//     writer that already moved bytes returns their count), and
//     `systemcalls::dispatch` restarts the call after an SA_RESTART handler.
//   - Pollers of either end sleep on the buffer's `Readiness` (`fs::poll`):
//     a write announces the input side, a read the output side, the last
//     close of an end the other side.
//   - Every write is numbered from one counter shared by all pipes
//     (`WRITE_SEQUENCE`), and the buffer remembers the number and size of
//     the writes it still holds (`WriteRecord`). A reader of two pipes can
//     then take their bytes in the order they were written: bzdisplayd does
//     this for the stdout and stderr display pipes
//     (`oldest_unread_write`, ioctl `BZ_PIPE_OLDEST_WRITE`).
//   - All access must be from a context with IRQs disabled (single-core invariant).
//
// Reference: POSIX.1-2017 §2.7 (pipe semantics).

extern crate alloc;

use alloc::boxed::Box;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

// POSIX mandates at least 512 bytes; Linux uses 64 KiB as the default pipe
// capacity since kernel 2.6.11.  We match Linux's default.
pub const PIPE_BUFFER_CAPACITY: usize = 64 * 1024;

/// How many writes a pipe numbers separately. A write that finds the table
/// full is added to the newest record and takes its number: its bytes look
/// a little older than they are, which only matters to a reader that
/// orders two pipes, and only while it has fallen this many writes behind.
const WRITE_RECORD_CAPACITY: usize = 32;

/// Number of the next write to any pipe. Starts at 1 so 0 never names a
/// write; `u64::MAX` means "no write pending" to `oldest_unread_write`.
static WRITE_SEQUENCE: AtomicU64 = AtomicU64::new(1);

/// One write still (partly) in the buffer: its number and how many of its
/// bytes are unread.
#[derive(Clone, Copy)]
struct WriteRecord {
    sequence: u64,
    unread_bytes: usize,
}

/// Ring buffer at the heart of a pipe.
///
/// The buffer is heap-allocated and addressed through `PipeHandle`.
/// All fields are modified only with IRQs disabled (single-core).
pub struct PipeBuffer {
    data: [u8; PIPE_BUFFER_CAPACITY],
    /// Index of the next byte to read.
    read_head: usize,
    /// Number of bytes currently in the buffer.
    length: usize,
    /// Unread writes, oldest first, as a ring of `write_record_count`
    /// entries starting at `write_record_head`. Their `unread_bytes` add up
    /// to `length`.
    write_records: [WriteRecord; WRITE_RECORD_CAPACITY],
    write_record_head: usize,
    write_record_count: usize,
    /// Number of write-end handles still alive.
    write_end_count: AtomicUsize,
    /// Number of read-end handles still alive.
    read_end_count: AtomicUsize,
    /// PID of a reader blocked waiting for data (None if none).
    blocked_reader: UnsafeCell<Option<crate::process::Pid>>,
    /// PID of a writer blocked waiting for space (None if none).
    blocked_writer: UnsafeCell<Option<crate::process::Pid>>,
    /// What pollers of either end sleep on (`fs::poll`): the input side is
    /// the read end (POLLIN, POLLHUP), the output side the write end
    /// (POLLOUT, POLLERR). It lives in this heap buffer, so its address
    /// does not change while the pipe exists.
    readiness: crate::fs::poll::Readiness,
}

// SAFETY: single-core; access serialised by IRQ disabling.
unsafe impl Sync for PipeBuffer {}
unsafe impl Send for PipeBuffer {}

impl PipeBuffer {
    fn new() -> Box<Self> {
        Box::new(Self {
            data: [0u8; PIPE_BUFFER_CAPACITY],
            read_head: 0,
            length: 0,
            write_records: [WriteRecord { sequence: 0, unread_bytes: 0 }; WRITE_RECORD_CAPACITY],
            write_record_head: 0,
            write_record_count: 0,
            write_end_count: AtomicUsize::new(1),
            read_end_count: AtomicUsize::new(1),
            blocked_reader: UnsafeCell::new(None),
            blocked_writer: UnsafeCell::new(None),
            readiness: crate::fs::poll::Readiness::new(),
        })
    }

    pub fn readiness(&self) -> &crate::fs::poll::Readiness {
        &self.readiness
    }

    pub fn available_to_read(&self) -> usize {
        self.length
    }

    pub fn available_to_write(&self) -> usize {
        PIPE_BUFFER_CAPACITY - self.length
    }

    /// True if all write ends have been closed (EOF on read).
    pub fn is_write_closed(&self) -> bool {
        self.write_end_count.load(Ordering::Acquire) == 0
    }

    /// True if all read ends have been closed (SIGPIPE on write).
    pub fn is_read_closed(&self) -> bool {
        self.read_end_count.load(Ordering::Acquire) == 0
    }

    /// Write up to `buf.len()` bytes into the ring buffer.
    /// Returns the number of bytes written.
    pub fn write_bytes(&mut self, source_buffer: &[u8]) -> usize {
        let space = self.available_to_write();
        let to_write = source_buffer.len().min(space);
        if to_write == 0 {
            return 0;
        }
        let write_head = (self.read_head + self.length) % PIPE_BUFFER_CAPACITY;
        let first_chunk = to_write.min(PIPE_BUFFER_CAPACITY - write_head);
        self.data[write_head..write_head + first_chunk]
            .copy_from_slice(&source_buffer[..first_chunk]);
        if first_chunk < to_write {
            let second_chunk = to_write - first_chunk;
            self.data[..second_chunk].copy_from_slice(&source_buffer[first_chunk..to_write]);
        }
        self.length += to_write;
        self.record_write(to_write);
        to_write
    }

    /// Number the `byte_count` bytes just added (see `WriteRecord`).
    fn record_write(&mut self, byte_count: usize) {
        let sequence = WRITE_SEQUENCE.fetch_add(1, Ordering::Relaxed);
        if self.write_record_count == WRITE_RECORD_CAPACITY {
            let newest = (self.write_record_head + WRITE_RECORD_CAPACITY - 1) % WRITE_RECORD_CAPACITY;
            self.write_records[newest].unread_bytes += byte_count;
            return;
        }
        let slot = (self.write_record_head + self.write_record_count) % WRITE_RECORD_CAPACITY;
        self.write_records[slot] = WriteRecord { sequence, unread_bytes: byte_count };
        self.write_record_count += 1;
    }

    /// Forget `byte_count` bytes just read, oldest write first.
    fn consume_write_records(&mut self, mut byte_count: usize) {
        while byte_count > 0 && self.write_record_count > 0 {
            let oldest = &mut self.write_records[self.write_record_head];
            let taken = byte_count.min(oldest.unread_bytes);
            oldest.unread_bytes -= taken;
            byte_count -= taken;
            if oldest.unread_bytes == 0 {
                self.write_record_head = (self.write_record_head + 1) % WRITE_RECORD_CAPACITY;
                self.write_record_count -= 1;
            }
        }
    }

    /// `(number, unread bytes)` of the oldest write not yet fully read, or
    /// `(u64::MAX, 0)` when the pipe is empty. Reading at most that many
    /// bytes takes only bytes of that one write.
    pub fn oldest_unread_write(&self) -> (u64, usize) {
        if self.write_record_count == 0 {
            return (u64::MAX, 0);
        }
        let oldest = self.write_records[self.write_record_head];
        (oldest.sequence, oldest.unread_bytes)
    }

    /// Read up to `destination_buffer.len()` bytes from the ring buffer.
    /// Returns the number of bytes read.
    pub fn read_bytes(&mut self, destination_buffer: &mut [u8]) -> usize {
        let available = self.available_to_read();
        let to_read = destination_buffer.len().min(available);
        if to_read == 0 {
            return 0;
        }
        let first_chunk = to_read.min(PIPE_BUFFER_CAPACITY - self.read_head);
        destination_buffer[..first_chunk]
            .copy_from_slice(&self.data[self.read_head..self.read_head + first_chunk]);
        if first_chunk < to_read {
            let second_chunk = to_read - first_chunk;
            destination_buffer[first_chunk..to_read].copy_from_slice(&self.data[..second_chunk]);
        }
        self.read_head = (self.read_head + to_read) % PIPE_BUFFER_CAPACITY;
        self.length -= to_read;
        self.consume_write_records(to_read);
        to_read
    }

    pub fn set_blocked_reader(&self, pid: Option<crate::process::Pid>) {
        unsafe { *self.blocked_reader.get() = pid };
    }

    pub fn blocked_reader(&self) -> Option<crate::process::Pid> {
        unsafe { *self.blocked_reader.get() }
    }

    /// Wake the blocked reader (if any) and the pollers of the read end
    /// after data has been written to the buffer.
    ///
    /// Used by the TTY echo path to unblock bzdisplayd without going through
    /// the full `pipe_write_blocking` helper.  Safe to call with IRQs disabled.
    pub fn wake_blocked_reader(&self) {
        if let Some(reader_pid) = self.blocked_reader() {
            self.set_blocked_reader(None);
            unsafe {
                crate::scheduler::with_scheduler(|scheduler| {
                    scheduler.unblock(reader_pid);
                });
            }
        }
        self.readiness.changed(crate::fs::poll::POLLIN);
    }

    pub fn set_blocked_writer(&self, pid: Option<crate::process::Pid>) {
        unsafe { *self.blocked_writer.get() = pid };
    }

    pub fn blocked_writer(&self) -> Option<crate::process::Pid> {
        unsafe { *self.blocked_writer.get() }
    }
}

// ---------------------------------------------------------------------------
// PipeHandle — a reference to one end (read or write) of a pipe.
// ---------------------------------------------------------------------------

/// Which end of a pipe this handle refers to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PipeEnd {
    ReadEnd,
    WriteEnd,
}

/// A handle to one end of a kernel pipe. Each end exists once, inside the
/// open file description `pipe` creates; descriptors share it through its
/// `Arc` (`fs::vfs::FileDescriptor`), so an end is closed when its last
/// descriptor goes.
///
/// Dropping a handle decrements the appropriate reference count on the buffer.
/// When both read-end count and write-end count reach zero the buffer is freed.
pub struct PipeHandle {
    /// Raw pointer to the heap-allocated PipeBuffer.
    ///
    /// SAFETY: valid as long as either end count > 0.
    raw: *mut PipeBuffer,
    end: PipeEnd,
}

// SAFETY: single-core; send/sync enforced by IRQ disabling.
unsafe impl Send for PipeHandle {}
unsafe impl Sync for PipeHandle {}

impl PipeHandle {
    pub fn end(&self) -> PipeEnd {
        self.end
    }

    pub fn buffer_mut(&self) -> &mut PipeBuffer {
        unsafe { &mut *self.raw }
    }
}

impl Drop for PipeHandle {
    fn drop(&mut self) {
        let buf = unsafe { &*self.raw };
        match self.end {
            PipeEnd::ReadEnd => {
                let previous = buf.read_end_count.fetch_sub(1, Ordering::AcqRel);
                // If a writer is blocked on a full buffer, wake it so it can
                // get EPIPE / detect the closed read end.
                if previous == 1 {
                    if let Some(writer_pid) = buf.blocked_writer() {
                        unsafe {
                            crate::scheduler::with_scheduler(|scheduler| {
                                scheduler.unblock(writer_pid);
                            });
                        }
                    }
                    // The write end now reports a broken pipe (POLLERR).
                    buf.readiness.changed(crate::fs::poll::POLLOUT);
                }
            }
            PipeEnd::WriteEnd => {
                let previous = buf.write_end_count.fetch_sub(1, Ordering::AcqRel);
                // If a reader is blocked waiting for data, wake it to get EOF.
                if previous == 1 {
                    if let Some(reader_pid) = buf.blocked_reader() {
                        unsafe {
                            crate::scheduler::with_scheduler(|scheduler| {
                                scheduler.unblock(reader_pid);
                            });
                        }
                    }
                    // The read end now sees end of file (POLLHUP).
                    buf.readiness.changed(crate::fs::poll::POLLIN);
                }
            }
        }

        // Free the buffer only when BOTH ends are fully closed.
        let write_count = buf.write_end_count.load(Ordering::Acquire);
        let read_count = buf.read_end_count.load(Ordering::Acquire);
        if write_count == 0 && read_count == 0 {
            // Reconstruct the Box so Rust drops it properly.
            unsafe { drop(Box::from_raw(self.raw)) };
        }
    }
}

// ---------------------------------------------------------------------------
// Public constructor
// ---------------------------------------------------------------------------

/// Create a new pipe and return (read_handle, write_handle).
pub fn pipe_create() -> (PipeHandle, PipeHandle) {
    let buffer = Box::into_raw(PipeBuffer::new());
    // Both ends start with ref-count = 1 (set in PipeBuffer::new).
    let read_handle = PipeHandle { raw: buffer, end: PipeEnd::ReadEnd };
    let write_handle = PipeHandle { raw: buffer, end: PipeEnd::WriteEnd };
    (read_handle, write_handle)
}

// ---------------------------------------------------------------------------
// Blocking I/O helpers — called from syscall layer with IRQs disabled.
// ---------------------------------------------------------------------------

/// Read up to `destination.len()` bytes from the pipe, blocking if empty.
///
/// Returns the number of bytes read, 0 on EOF (all write ends closed), or
/// EINTR when a signal arrives while the pipe is empty.
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn pipe_read_blocking(
    handle: &PipeHandle,
    destination: &mut [u8],
) -> i64 {
    const EINTR: i64 = -4;
    loop {
        let buf = handle.buffer_mut();
        let avail = buf.available_to_read();
        if avail > 0 {
            let bytes_read = buf.read_bytes(destination);
            space_freed(buf);
            return bytes_read as i64;
        }
        // Fast-path EOF: safe here because the TOCTOU-safe check below covers
        // the race window between this point and set_blocked_reader.
        if buf.is_write_closed() {
            return 0; // Buffer empty and all write ends closed → EOF.
        }
        // TOCTOU fix: set blocked_reader BEFORE the final is_write_closed()
        // check so that a concurrent close will always see blocked_reader set
        // and will wake us.  If the close already happened between the fast-path
        // check above and set_blocked_reader, we detect it here and skip
        // blocking; the loop then re-checks available_to_read() (to drain any
        // data the writer deposited in that window) and the fast-path EOF check.
        let interrupted = crate::scheduler::with_scheduler(|scheduler| {
            if scheduler.current_process().map_or(false, |process| process.has_actionable_signal()) {
                handle.buffer_mut().set_blocked_reader(None);
                return true;
            }
            let current_pid = scheduler.current_pid();
            handle.buffer_mut().set_blocked_reader(Some(current_pid));
            if handle.buffer_mut().is_write_closed() {
                // Write end closed in the race window.  Clear blocked_reader and
                // let the loop continue rather than blocking.
                handle.buffer_mut().set_blocked_reader(None);
            } else {
                // Safe to block: any future close will see blocked_reader set.
                scheduler.block_current();
            }
            // After unblocking: IRQs are disabled again by the scheduler.
            false
        });
        if interrupted {
            return EINTR;
        }
    }
}

/// Result of `pipe_write_blocking`.
///
/// Distinguishes a successful write from a broken-pipe condition so that
/// the syscall layer can send `SIGPIPE` and return `EPIPE` as POSIX requires.
pub enum PipeWriteResult {
    /// Bytes were written successfully.  Payload is the total byte count.
    Written(usize),
    /// The read end of the pipe is closed.  POSIX requires SIGPIPE + EPIPE.
    /// Payload is the number of bytes written *before* the broken-pipe was
    /// detected (may be > 0 for partial writes on large buffers).
    BrokenPipe(usize),
    /// A signal the process must act on arrived while the pipe was full
    /// and nothing had been written yet: the call ends with EINTR (and
    /// `dispatch` may restart it, SA_RESTART). Once some bytes went in, the
    /// write returns their count instead (POSIX.1-2017 write(2): "If
    /// write() is interrupted by a signal after it successfully writes
    /// some data, it shall return the number of bytes written").
    Interrupted,
}

/// Write all of `source` into the pipe, blocking if the buffer is full.
///
/// Returns `PipeWriteResult::Written(n)` on success,
/// `PipeWriteResult::BrokenPipe(n)` if all read ends are closed, and
/// `Interrupted` (or the partial count) when a signal arrives while it
/// waits for room, like every blocking call (the EINTR contract, CLAUDE.md).
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn pipe_write_blocking(
    handle: &PipeHandle,
    source: &[u8],
) -> PipeWriteResult {
    let mut total_written = 0usize;
    let mut remaining = source;

    loop {
        if remaining.is_empty() {
            return PipeWriteResult::Written(total_written);
        }
        let buf = handle.buffer_mut();
        if buf.is_read_closed() {
            // POSIX.1-2017 write(2): if all read ends are closed, the write
            // shall fail with EPIPE and SIGPIPE shall be generated.
            return PipeWriteResult::BrokenPipe(total_written);
        }
        let written = buf.write_bytes(remaining);
        if written > 0 {
            total_written += written;
            remaining = &remaining[written..];
            // Wake a blocked reader, and any poller waiting for POLLIN.
            buf.wake_blocked_reader();
        } else {
            // Buffer full: block until a reader drains some data, unless a
            // signal must be acted on first. The check runs under the
            // scheduler lock, where `send_signal_to` also runs, so a signal
            // either is seen here or finds the writer blocked and wakes it.
            let interrupted = crate::scheduler::with_scheduler(|scheduler| {
                if scheduler.current_process().is_some_and(|process| process.has_actionable_signal()) {
                    handle.buffer_mut().set_blocked_writer(None);
                    return true;
                }
                let current_pid = scheduler.current_pid();
                handle.buffer_mut().set_blocked_writer(Some(current_pid));
                scheduler.block_current();
                false
            });
            if interrupted {
                return if total_written > 0 {
                    PipeWriteResult::Written(total_written)
                } else {
                    PipeWriteResult::Interrupted
                };
            }
        }
    }
}

/// Bytes left `buf`: wake a writer blocked on the full pipe, and any poller
/// waiting for POLLOUT. Key echo waiting for room in the terminal's display
/// pipe goes in first (`drivers::tty`, "Echo when the display falls
/// behind"), so a woken writer does not pass it.
pub fn space_freed(buf: &PipeBuffer) {
    unsafe { crate::drivers::tty::tty_flush_pending_echo() };
    if let Some(writer_pid) = buf.blocked_writer() {
        buf.set_blocked_writer(None);
        unsafe {
            crate::scheduler::with_scheduler(|scheduler| {
                scheduler.unblock(writer_pid);
            });
        }
    }
    buf.readiness.changed(crate::fs::poll::POLLOUT);
}

/// `poll` events of one end of a pipe (Linux fs/pipe.c `pipe_poll`):
/// the read end is readable while bytes wait, and hangs up (POLLHUP) once
/// every write end is closed; the write end is writable while a write of
/// `PIPE_BUF` bytes fits without blocking, and reports POLLERR once every
/// read end is closed.
pub fn poll_events(handle: &PipeHandle) -> u32 {
    use crate::fs::poll::{POLLERR, POLLHUP, POLLIN, POLLOUT};
    /// POSIX PIPE_BUF on Linux: writes up to this size are atomic.
    const PIPE_BUF: usize = 4096;
    let buf = handle.buffer_mut();
    match handle.end() {
        PipeEnd::ReadEnd => {
            let mut events = 0;
            if buf.available_to_read() > 0 { events |= POLLIN; }
            if buf.is_write_closed() { events |= POLLHUP; }
            events
        }
        PipeEnd::WriteEnd => {
            if buf.is_read_closed() {
                POLLERR
            } else if buf.available_to_write() >= PIPE_BUF {
                POLLOUT
            } else {
                0
            }
        }
    }
}
