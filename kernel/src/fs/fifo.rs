// fs/fifo.rs — FIFO (named pipe) inode.
//
// A FIFO inode wraps a shared ring buffer.  Multiple processes can open the
// same FIFO path; reads consume from the buffer, writes produce into it.
// Blocking semantics: read blocks if buffer empty and writers exist,
// write blocks if buffer full and readers exist.
//
// The shared buffer lives inside the FifoInode. In a tmpfs directory the
// FifoInode itself is the directory entry, so every open() that resolves the
// path gets a clone of the same Arc and all openers share one ring buffer.
//
// A disk file system cannot store a ring buffer. On Btrfs, mkfifo writes an
// ordinary S_IFIFO inode (owner, mode, times, no data), and a lookup of that
// inode returns `FifoInode::attached`: the FifoInode registered for that
// on-disk identity, or a new one. The registry holds weak references, so the
// buffer lives exactly as long as someone has the FIFO open or resolved, as
// on Linux; after a reboot the inode is still there and opens a fresh buffer.
//
// Reference: POSIX.1-2017 §10 (Pipes and FIFOs).

extern crate alloc;

use core::cell::UnsafeCell;

use super::inode::{alloc_inode_number, DirEntry, FileTime, FsError, Inode, InodeStat, InodeType};
use alloc::collections::BTreeMap;
use alloc::sync::{Arc, Weak};

// ---------------------------------------------------------------------------
// Ring buffer capacity
// ---------------------------------------------------------------------------

/// Capacity of the FIFO ring buffer in bytes.
///
/// Matches the Linux default pipe capacity (since kernel 2.6.11).
/// POSIX mandates at least PIPE_BUF (512 bytes); we use 4 KiB as a
/// reasonable minimum for a named-pipe implementation.
pub const FIFO_BUFFER_CAPACITY: usize = 4096;

// ---------------------------------------------------------------------------
// FifoBuffer — ring buffer plus open-end counters
// ---------------------------------------------------------------------------

struct FifoBuffer {
    /// Byte storage for the ring buffer.
    data: [u8; FIFO_BUFFER_CAPACITY],
    /// Index of the next byte to read (always < FIFO_BUFFER_CAPACITY).
    read_position: usize,
    /// Number of bytes currently in the buffer.
    byte_count: usize,
    /// Number of file descriptors currently open for writing.
    ///
    /// When this reaches zero the read end sees EOF (no more writers).
    writer_count: usize,
    /// Number of file descriptors currently open for reading.
    ///
    /// When this reaches zero writers receive EPIPE.
    reader_count: usize,
    /// PID of a reader that is blocked waiting for data, if any.
    blocked_reader_pid: Option<crate::process::Pid>,
    /// PID of a writer that is blocked waiting for space, if any.
    blocked_writer_pid: Option<crate::process::Pid>,
}

impl FifoBuffer {
    const fn new() -> Self {
        Self {
            data: [0u8; FIFO_BUFFER_CAPACITY],
            read_position: 0,
            byte_count: 0,
            writer_count: 1,
            reader_count: 1,
            blocked_reader_pid: None,
            blocked_writer_pid: None,
        }
    }

    fn available_to_read(&self) -> usize {
        self.byte_count
    }

    fn available_to_write(&self) -> usize {
        FIFO_BUFFER_CAPACITY - self.byte_count
    }

    /// Copy up to `destination.len()` bytes out of the ring buffer.
    ///
    /// Returns the number of bytes copied.
    fn consume_bytes(&mut self, destination: &mut [u8]) -> usize {
        let to_read = destination.len().min(self.byte_count);
        if to_read == 0 {
            return 0;
        }
        let first_chunk = to_read.min(FIFO_BUFFER_CAPACITY - self.read_position);
        destination[..first_chunk]
            .copy_from_slice(&self.data[self.read_position..self.read_position + first_chunk]);
        if first_chunk < to_read {
            let second_chunk = to_read - first_chunk;
            destination[first_chunk..to_read].copy_from_slice(&self.data[..second_chunk]);
        }
        self.read_position = (self.read_position + to_read) % FIFO_BUFFER_CAPACITY;
        self.byte_count -= to_read;
        to_read
    }

    /// Copy up to `source.len()` bytes into the ring buffer.
    ///
    /// Returns the number of bytes copied (may be less than source.len() if
    /// the buffer is almost full).
    fn produce_bytes(&mut self, source: &[u8]) -> usize {
        let space = self.available_to_write();
        let to_write = source.len().min(space);
        if to_write == 0 {
            return 0;
        }
        let write_position = (self.read_position + self.byte_count) % FIFO_BUFFER_CAPACITY;
        let first_chunk = to_write.min(FIFO_BUFFER_CAPACITY - write_position);
        self.data[write_position..write_position + first_chunk]
            .copy_from_slice(&source[..first_chunk]);
        if first_chunk < to_write {
            let second_chunk = to_write - first_chunk;
            self.data[..second_chunk].copy_from_slice(&source[first_chunk..to_write]);
        }
        self.byte_count += to_write;
        to_write
    }
}

// ---------------------------------------------------------------------------
// FifoInode
// ---------------------------------------------------------------------------

/// Named-pipe inode.
///
/// Lives in the VFS as an `Arc<dyn Inode>`.  All openers share the same
/// `FifoBuffer` through the Arc, so reads and writes across processes
/// communicate through the same ring buffer.
///
/// Interior mutability via `UnsafeCell`.  Safe on single-core with IRQs off.
pub struct FifoInode {
    inode_number: u64,
    inner: UnsafeCell<FifoBuffer>,
    /// The on-disk inode this FIFO stands for (Btrfs), or `None` for a
    /// tmpfs FIFO. Metadata (owner, mode, times) is read from and written
    /// to it, so `ls -l`, `chmod` and `rename` see the real file.
    backing: Option<Arc<dyn Inode>>,
    /// What pollers of this FIFO sleep on (`fs::poll`): input side for
    /// readers, output side for writers.
    readiness: crate::fs::poll::Readiness,
}

/// FIFOs attached to on-disk inodes, by `Inode::btrfs_identity`.
struct AttachedFifos(UnsafeCell<BTreeMap<(usize, u64), Weak<FifoInode>>>);
// SAFETY: single-core; only touched with IRQs disabled.
unsafe impl Sync for AttachedFifos {}
static ATTACHED_FIFOS: AttachedFifos = AttachedFifos(UnsafeCell::new(BTreeMap::new()));

// SAFETY: Bazzulto OS is single-core with IRQs disabled during all kernel
// operations.  There is never concurrent access from multiple hardware threads.
unsafe impl Send for FifoInode {}
unsafe impl Sync for FifoInode {}

impl FifoInode {
    /// Allocate a new FIFO inode with an empty ring buffer.
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            inode_number: alloc_inode_number(),
            inner: UnsafeCell::new(FifoBuffer::new()),
            backing: None,
            readiness: crate::fs::poll::Readiness::new(),
        })
    }

    /// The FIFO for the on-disk FIFO inode `backing`: the one already in use
    /// for that inode, so every opener shares its buffer, or a new one.
    pub fn attached(backing: Arc<dyn Inode>) -> Arc<dyn Inode> {
        let Some(identity) = backing.btrfs_identity() else { return backing };
        // SAFETY: single-core, IRQs disabled during VFS calls.
        let registry = unsafe { &mut *ATTACHED_FIFOS.0.get() };
        if let Some(fifo) = registry.get(&identity).and_then(Weak::upgrade) {
            return fifo;
        }
        registry.retain(|_, fifo| fifo.strong_count() > 0);
        let fifo = Arc::new(Self {
            inode_number: alloc_inode_number(),
            inner: UnsafeCell::new(FifoBuffer::new()),
            backing: Some(backing),
            readiness: crate::fs::poll::Readiness::new(),
        });
        registry.insert(identity, Arc::downgrade(&fifo));
        fifo
    }

    /// Increment the reader open-count.
    ///
    /// Called by the open path when a process opens the FIFO for reading.
    ///
    /// # Safety
    /// Must be called with IRQs disabled.
    pub unsafe fn increment_reader_count(&self) {
        let buffer = &mut *self.inner.get();
        buffer.reader_count += 1;
    }

    /// Increment the writer open-count.
    ///
    /// Called by the open path when a process opens the FIFO for writing.
    ///
    /// # Safety
    /// Must be called with IRQs disabled.
    pub unsafe fn increment_writer_count(&self) {
        let buffer = &mut *self.inner.get();
        buffer.writer_count += 1;
    }

    /// Decrement the reader open-count and wake any blocked writer.
    ///
    /// Called when a read-end file descriptor is closed.
    ///
    /// # Safety
    /// Must be called with IRQs disabled.
    pub unsafe fn decrement_reader_count(&self) {
        let buffer = &mut *self.inner.get();
        if buffer.reader_count > 0 {
            buffer.reader_count -= 1;
        }
        // If the last reader closed, wake a blocked writer so it can observe
        // EPIPE / BrokenPipe on its next write attempt.
        if buffer.reader_count == 0 {
            if let Some(writer_pid) = buffer.blocked_writer_pid.take() {
                crate::scheduler::with_scheduler(|scheduler| {
                    scheduler.unblock(writer_pid);
                });
            }
            self.readiness.changed(crate::fs::poll::POLLOUT);
        }
    }

    /// Decrement the writer open-count and wake any blocked reader.
    ///
    /// Called when a write-end file descriptor is closed.
    ///
    /// # Safety
    /// Must be called with IRQs disabled.
    pub unsafe fn decrement_writer_count(&self) {
        let buffer = &mut *self.inner.get();
        if buffer.writer_count > 0 {
            buffer.writer_count -= 1;
        }
        // If the last writer closed, wake a blocked reader so it can observe
        // EOF on its next read attempt.
        if buffer.writer_count == 0 {
            if let Some(reader_pid) = buffer.blocked_reader_pid.take() {
                crate::scheduler::with_scheduler(|scheduler| {
                    scheduler.unblock(reader_pid);
                });
            }
            self.readiness.changed(crate::fs::poll::POLLIN);
        }
    }
}

impl FifoInode {
    /// Record the caller's PID as a waiter (`register`) and block it, unless a
    /// signal the process must act on is pending: then return true at once
    /// without blocking.
    ///
    /// # Safety
    /// System call context, no lock held.
    unsafe fn block_unless_signalled(&self, register: impl FnOnce(&mut FifoBuffer, crate::process::Pid)) -> bool {
        crate::scheduler::with_scheduler(|scheduler| {
            if scheduler.current_process().is_some_and(|process| process.has_actionable_signal()) {
                return true;
            }
            register(&mut *self.inner.get(), scheduler.current_pid());
            scheduler.block_current();
            false
        })
    }
}

impl Inode for FifoInode {
    /// Readable while bytes wait, writable while there is room (the whole
    /// ring is only `PIPE_BUF` bytes, so waiting for a `PIPE_BUF` of room as
    /// a pipe does would mean waiting for it to be empty). The open counts
    /// never drop to zero here, so there is no POLLHUP or POLLERR.
    fn readiness(&self) -> Option<&crate::fs::poll::Readiness> {
        Some(&self.readiness)
    }

    fn poll_events(&self) -> u32 {
        // SAFETY: single-core, IRQs disabled.
        let buffer = unsafe { &*self.inner.get() };
        let mut events = 0;
        if buffer.available_to_read() > 0 { events |= crate::fs::poll::POLLIN; }
        if buffer.available_to_write() > 0 { events |= crate::fs::poll::POLLOUT; }
        events
    }

    fn inode_type(&self) -> InodeType {
        InodeType::Fifo
    }

    fn stat(&self) -> InodeStat {
        // SAFETY: single-core, IRQs disabled at callsite.
        let buffer = unsafe { &*self.inner.get() };
        if let Some(backing) = &self.backing {
            return InodeStat { size: buffer.byte_count as u64, ..backing.stat() };
        }
        InodeStat {
            inode_number: self.inode_number,
            size: buffer.byte_count as u64,
            // st_mode for FIFO: 0o010666 (S_IFIFO = 0o010000 | 0o666).
            // Reference: POSIX.1-2017 sys/stat.h S_IFIFO.
            mode: 0o010666,
            nlinks: 1,
            uid: 0,
            gid: 0,
        }
    }

    /// Read up to `destination.len()` bytes from the FIFO ring buffer.
    ///
    /// The `offset` parameter is ignored; FIFOs are sequential.
    ///
    /// Blocking behaviour:
    ///   - If the buffer is empty and writers are still open: block the calling
    ///     process (set state to Blocked, store PID, let the scheduler run the
    ///     next ready process).
    ///   - If the buffer is empty and `writer_count == 0`: return Ok(0) (EOF).
    ///   - If data is available: consume up to buf.len() bytes and return Ok(n).
    ///   - If a signal must be acted on while it waits: `Interrupted` (EINTR).
    ///
    /// # Safety
    /// Must be called with IRQs disabled (single-core invariant).
    fn read_at(&self, _offset: u64, destination: &mut [u8]) -> Result<usize, FsError> {
        loop {
            // SAFETY: single-core, IRQs disabled.
            let buffer = unsafe { &mut *self.inner.get() };

            if buffer.available_to_read() > 0 {
                let bytes_read = buffer.consume_bytes(destination);
                // Space was freed: a poller waiting for POLLOUT scans again.
                self.readiness.changed(crate::fs::poll::POLLOUT);
                // Wake a writer that was blocked on a full buffer.
                if let Some(writer_pid) = buffer.blocked_writer_pid.take() {
                    unsafe {
                        crate::scheduler::with_scheduler(|scheduler| {
                            scheduler.unblock(writer_pid);
                        });
                    }
                }
                return Ok(bytes_read);
            }

            // Buffer is empty.
            if buffer.writer_count == 0 {
                return Ok(0); // EOF — all writers have closed.
            }

            // Block until a writer produces data or a signal comes. The
            // signal check and the block share the scheduler lock with
            // `send_signal_to`, so no signal slips in between them.
            if unsafe { self.block_unless_signalled(|buffer, pid| buffer.blocked_reader_pid = Some(pid)) } {
                buffer.blocked_reader_pid = None;
                return Err(FsError::Interrupted);
            }
            // Loop: after unblocking, check the buffer again.
        }
    }

    /// Write `source` bytes into the FIFO ring buffer.
    ///
    /// The `offset` parameter is ignored; FIFOs are sequential.
    ///
    /// Blocking behaviour:
    ///   - If `reader_count == 0`: return Err(FsError::BrokenPipe) (EPIPE).
    ///   - If the buffer is full: block until a reader drains space.
    ///   - Otherwise: write as many bytes as fit and return Ok(n).
    ///   - If a signal must be acted on while it waits: the count written so
    ///     far, or `Interrupted` (EINTR) when nothing was.
    ///
    /// # Safety
    /// Must be called with IRQs disabled (single-core invariant).
    fn write_at(&self, _offset: u64, source: &[u8]) -> Result<usize, FsError> {
        let mut total_written = 0usize;
        let mut remaining = source;

        loop {
            if remaining.is_empty() {
                return Ok(total_written);
            }

            // SAFETY: single-core, IRQs disabled.
            let buffer = unsafe { &mut *self.inner.get() };

            if buffer.reader_count == 0 {
                return Err(FsError::BrokenPipe);
            }

            let written = buffer.produce_bytes(remaining);
            if written > 0 {
                total_written += written;
                remaining = &remaining[written..];
                self.readiness.changed(crate::fs::poll::POLLIN);
                // Wake a reader that was blocked waiting for data.
                if let Some(reader_pid) = buffer.blocked_reader_pid.take() {
                    unsafe {
                        crate::scheduler::with_scheduler(|scheduler| {
                            scheduler.unblock(reader_pid);
                        });
                    }
                }
            } else {
                // Buffer full — block until a reader drains some space.
                if unsafe { self.block_unless_signalled(|buffer, pid| buffer.blocked_writer_pid = Some(pid)) } {
                    buffer.blocked_writer_pid = None;
                    return if total_written > 0 { Ok(total_written) } else { Err(FsError::Interrupted) };
                }
            }
        }
    }

    fn truncate(&self, _new_size: u64) -> Result<(), FsError> {
        Err(FsError::NotSupported)
    }

    fn lookup(&self, _name: &str) -> Option<Arc<dyn Inode>> {
        None
    }

    fn readdir(&self, _index: usize) -> Option<DirEntry> {
        None
    }

    fn create(&self, _name: &str) -> Result<Arc<dyn Inode>, FsError> {
        Err(FsError::NotDirectory)
    }

    fn mkdir(&self, _name: &str) -> Result<Arc<dyn Inode>, FsError> {
        Err(FsError::NotDirectory)
    }

    fn unlink(&self, _name: &str) -> Result<(), FsError> {
        Err(FsError::NotDirectory)
    }

    fn set_mode(&self, mode: u64) -> Result<(), FsError> {
        self.backing.as_ref().map_or(Ok(()), |backing| backing.set_mode(mode))
    }

    fn set_owner(&self, uid: u32, gid: u32) -> Result<(), FsError> {
        self.backing.as_ref().map_or(Ok(()), |backing| backing.set_owner(uid, gid))
    }

    fn times(&self) -> [FileTime; 3] {
        self.backing.as_ref().map_or([(0, 0); 3], |backing| backing.times())
    }

    fn set_times(&self, access: Option<FileTime>, modify: Option<FileTime>) -> Result<(), FsError> {
        self.backing.as_ref().map_or(Ok(()), |backing| backing.set_times(access, modify))
    }

    fn btrfs_identity(&self) -> Option<(usize, u64)> {
        self.backing.as_ref().and_then(|backing| backing.btrfs_identity())
    }
}
