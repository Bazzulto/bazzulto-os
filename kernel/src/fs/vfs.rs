// fs/vfs.rs — Virtual File System layer.
//
// Provides a per-process file descriptor table and abstracts over concrete
// file types (ramfs files, pipes, TTY).
//
// Design:
//   - FileDescriptor enum with variants for each concrete type.
//   - Per-process FD table (MAX_OPEN_FILE_DESCRIPTORS = 1024 slots).
//   - The FD table is owned by the Process and cloned on fork().
//
// Reference:
//   Linux fs/file.c (struct files_struct, fdt).
//   POSIX.1-2017 §2.14 (file descriptor table).

extern crate alloc;

use alloc::sync::Arc;
use alloc::vec::Vec;

use super::pipe::{PipeHandle, PipeEnd, pipe_read_blocking, pipe_write_blocking};
use super::procfs::ProcSnapshot;
use super::inode::Inode;

/// Maximum open file descriptors per process.
///
/// Reference: Linux default RLIMIT_NOFILE soft = 1024.
pub use crate::process::MAX_OPEN_FILE_DESCRIPTORS;

// ---------------------------------------------------------------------------
// FileDescriptor
// ---------------------------------------------------------------------------

/// The offset of an open file. Every descriptor of one open file description
/// (`dup`, `fork`, SCM_RIGHTS) reaches the same `FileDescriptor` through an
/// `Arc`, so they all share it (POSIX "open file description"). It is an
/// atomic so that the I/O path can advance it without any lock held.
#[derive(Clone)]
pub struct FileOffset(alloc::sync::Arc<core::sync::atomic::AtomicU64>);

impl FileOffset {
    pub fn new(offset: u64) -> Self {
        FileOffset(alloc::sync::Arc::new(core::sync::atomic::AtomicU64::new(offset)))
    }

    pub fn get(&self) -> u64 {
        self.0.load(core::sync::atomic::Ordering::Relaxed)
    }

    pub fn set(&self, offset: u64) {
        self.0.store(offset, core::sync::atomic::Ordering::Relaxed)
    }
}

/// The canonical path an open directory remembers for `fchdir` and `*at`
/// calls. Shared by every descriptor of the open directory, and rewritten in
/// place by `rename` (`systemcalls::vfs::follow_renamed_directories`).
pub type DirectoryPath = Arc<crate::sync::SpinLock<alloc::string::String>>;

/// An open file description (Linux `struct file`): what `open`, `pipe` or
/// `socket` creates. The descriptor table holds it through an `Arc`, and so
/// does every system call that works on it: a call takes its own reference
/// under the table lock, lets the lock go, and only then does I/O that may
/// sleep (see `FileDescriptorTable`). Everything here that changes is
/// therefore reached through `&self` (atomics, the pipe buffer, the inode).
pub enum FileDescriptor {
    /// A file in the read-only ramfs.
    RamFsFile {
        /// Static byte slice — the file's data.
        data: &'static [u8],
        /// Current byte position within the file.
        position: FileOffset,
    },
    /// One end of a kernel pipe.
    Pipe(PipeHandle),
    /// The TTY (standard input/output terminal).
    Tty,
    /// A procfs virtual file snapshot.
    ProcFile(ProcSnapshot),

    /// A VFS inode-backed file (tmpfs, devfs, or any Inode implementation).
    ///
    /// `position` is the current byte offset for sequential reads/writes.
    InoFile {
        inode: Arc<dyn Inode>,
        /// Current read/write position.
        position: FileOffset,
        /// For a directory opened by path (`sys_open`): its canonical
        /// absolute path, so `fchdir` can make it the working directory,
        /// which is a path (`Process::cwd_path`). An inode cannot name
        /// itself: it has no parent pointer, and the walk that found it
        /// knew which mounts it crossed. `rename` keeps it up to date when
        /// the directory or one above it moves
        /// (`systemcalls::vfs::follow_renamed_directories`), so it follows
        /// the directory, not its old name. `None` for everything else.
        directory_path: Option<DirectoryPath>,
    },
}

impl FileDescriptor {
    /// The remembered path of an open directory (see `InoFile`).
    pub fn directory_path(&self) -> Option<alloc::string::String> {
        match self {
            FileDescriptor::InoFile { directory_path: Some(path), .. } => Some(path.lock().clone()),
            _ => None,
        }
    }

    /// Read up to `destination.len()` bytes.
    ///
    /// May sleep (a pipe, a socket, the disk): call it with no lock held,
    /// on an `Arc` taken out of the descriptor table.
    ///
    /// # Safety
    /// Must be called from system call context (IRQs masked).
    pub unsafe fn read(&self, destination: &mut [u8]) -> i64 {
        match self {
            FileDescriptor::RamFsFile { data, position } => {
                let start = (position.get() as usize).min(data.len());
                let to_read = destination.len().min(data.len() - start);
                destination[..to_read].copy_from_slice(&data[start..start + to_read]);
                position.set((start + to_read) as u64);
                to_read as i64
            }
            FileDescriptor::Pipe(handle) => {
                if handle.end() != PipeEnd::ReadEnd {
                    return -9; // EBADF — writing end used for read
                }
                pipe_read_blocking(handle, destination)
            }
            FileDescriptor::Tty => {
                // Read a line from the TTY.
                crate::drivers::tty::tty_read_bytes(destination)
            }
            FileDescriptor::ProcFile(snapshot) => {
                snapshot.read(destination) as i64
            }
            FileDescriptor::InoFile { inode, position, .. } => {
                match inode.read_at(position.get(), destination) {
                    Ok(n) => {
                        position.set(position.get() + n as u64);
                        n as i64
                    }
                    Err(error) => error.to_errno(),
                }
            }
        }
    }

    /// Write `source` bytes. May sleep, like `read`.
    ///
    /// # Safety
    /// Must be called from system call context (IRQs masked).
    pub unsafe fn write(&self, source: &[u8]) -> i64 {
        match self {
            FileDescriptor::RamFsFile { .. } => {
                -9 // EBADF — read-only file
            }
            FileDescriptor::Pipe(handle) => {
                if handle.end() != PipeEnd::WriteEnd {
                    return -9; // EBADF
                }
                match pipe_write_blocking(handle, source) {
                    crate::fs::pipe::PipeWriteResult::Written(n) => n as i64,
                    // Returning a dedicated sentinel so the syscall layer can
                    // send SIGPIPE before returning EPIPE to userspace.
                    // POSIX.1-2017 write(2): SIGPIPE is generated; errno = EPIPE.
                    crate::fs::pipe::PipeWriteResult::BrokenPipe(_) => i64::MIN,
                    crate::fs::pipe::PipeWriteResult::Interrupted => -4, // EINTR
                }
            }
            FileDescriptor::Tty => {
                for &byte in source {
                    crate::drivers::uart::putc(byte);
                    crate::drivers::console::print_char(byte as char);
                }
                source.len() as i64
            }
            FileDescriptor::ProcFile(_) => {
                -9 // EBADF — read-only
            }
            FileDescriptor::InoFile { inode, position, .. } => {
                match inode.write_at(position.get(), source) {
                    Ok(n) => {
                        position.set(position.get() + n as u64);
                        n as i64
                    }
                    Err(error) => error.to_errno(),
                }
            }
        }
    }

    /// Seek within the file. Returns the new position or a negative errno.
    pub fn seek(&self, offset: i64, whence: i32) -> i64 {
        let (position, file_length) = match self {
            FileDescriptor::RamFsFile { data, position } => (position, data.len() as i64),
            FileDescriptor::ProcFile(snapshot) => (&snapshot.position, snapshot.data.len() as i64),
            FileDescriptor::InoFile { inode, position, .. } => (position, inode.stat().size as i64),
            _ => return -29, // ESPIPE — not seekable
        };
        let new_position: i64 = match whence {
            0 => offset,                          // SEEK_SET
            1 => position.get() as i64 + offset,  // SEEK_CUR
            2 => file_length + offset,            // SEEK_END
            _ => return -22,                      // EINVAL
        };
        if new_position < 0 {
            return -22; // EINVAL
        }
        position.set(new_position as u64);
        new_position
    }
}

// ---------------------------------------------------------------------------
// FileDescriptorTable
// ---------------------------------------------------------------------------

/// Per-process file descriptor table: descriptor numbers to open file
/// descriptions.
///
/// Slot 0 = stdin (TTY), slot 1 = stdout (TTY), slot 2 = stderr (TTY)
/// by convention.  The table is initialised with TTY descriptors in those
/// three slots and None in the rest.
///
/// Shared between all threads in a thread group via `Arc<SpinLock<FileDescriptorTable>>`.
/// POSIX requires all threads in a group to share the same file descriptor table.
///
/// Locking rule: the table's spinlock is held only to look up, install or
/// remove a slot, never across anything that may sleep. A system call that
/// does I/O takes the `Arc<FileDescriptor>` out with `get_shared` (Linux
/// `fdget`), drops the lock and then reads or writes. Holding the spinlock
/// while a pipe or the disk put the task to sleep would leave a sibling
/// thread spinning on it with IRQs masked, and the single CPU would stop
/// (bz-7fk). A descriptor closed meanwhile stays alive until that call
/// drops its reference, as on Linux.
pub struct FileDescriptorTable {
    slots: Vec<Option<Arc<FileDescriptor>>>,
    /// Bitmask of file descriptors with O_CLOEXEC set (bit N = fd N).
    ///
    /// Stored as 16 × u64 words to cover up to 1024 file descriptors without
    /// aliasing.  Word index = fd / 64, bit index within word = fd % 64.
    /// Reference: POSIX.1-2017 fcntl(2) FD_CLOEXEC.
    pub cloexec_mask: [u64; 16],
    /// Bitmask of file descriptors with O_NONBLOCK set (bit N = fd N).
    ///
    /// Same layout as `cloexec_mask`.
    pub nonblock_mask: [u64; 16],
}

impl FileDescriptorTable {
    /// Create a new table with stdin/stdout/stderr wired to the TTY.
    pub fn new_with_tty() -> Self {
        let mut slots = Vec::with_capacity(8);
        for _ in 0..3 {
            slots.push(Some(Arc::new(FileDescriptor::Tty))); // fd 0, 1, 2
        }
        Self { slots, cloexec_mask: [0u64; 16], nonblock_mask: [0u64; 16] }
    }

    /// Create an empty table (all None).
    pub fn empty() -> Self {
        Self { slots: Vec::new(), cloexec_mask: [0u64; 16], nonblock_mask: [0u64; 16] }
    }

    /// The child's table for fork() and spawn: the same open file
    /// descriptions under the same numbers (POSIX fork: "the child's file
    /// descriptors refer to the same open file descriptions").
    pub fn clone_for_fork(&self) -> Self {
        Self { slots: self.slots.clone(), cloexec_mask: self.cloexec_mask, nonblock_mask: self.nonblock_mask }
    }

    /// Close every descriptor marked FD_CLOEXEC, as exec (and spawn, which
    /// is fork + exec in one call) does. Returns the descriptions taken
    /// out, for the caller to drop once the table is unlocked.
    pub fn close_on_exec(&mut self) -> Vec<Arc<FileDescriptor>> {
        let mut closed = Vec::new();
        for fd in 0..self.slots.len() {
            if Self::mask_test(&self.cloexec_mask, fd) {
                if let Some(description) = self.slots[fd].take() {
                    closed.push(description);
                }
            }
        }
        self.cloexec_mask = [0u64; 16];
        closed
    }

    /// Allocate the lowest free file descriptor and install `descriptor`.
    ///
    /// Returns the new file descriptor number or -1 if the table is full.
    pub fn install(&mut self, descriptor: FileDescriptor) -> i32 {
        self.install_shared(Arc::new(descriptor))
    }

    /// `install` for an open file description that is already shared
    /// (SCM_RIGHTS hands one over from another process).
    pub fn install_shared(&mut self, description: Arc<FileDescriptor>) -> i32 {
        match self.slots.iter().position(Option::is_none) {
            Some(index) => self.install_at(index, description),
            None => self.install_at(self.slots.len(), description),
        }
    }

    /// Install `description` at a specific file descriptor number, replacing
    /// (closing) what was there. Returns `fd`, or -1 if `fd` is out of range.
    /// The flags of `fd` are cleared: a new descriptor has neither
    /// FD_CLOEXEC nor O_NONBLOCK until its caller sets them.
    pub fn install_at(&mut self, fd: usize, description: Arc<FileDescriptor>) -> i32 {
        if fd >= MAX_OPEN_FILE_DESCRIPTORS {
            return -1;
        }
        while self.slots.len() <= fd {
            self.slots.push(None);
        }
        self.slots[fd] = Some(description);
        Self::mask_clear(&mut self.cloexec_mask, fd);
        Self::mask_clear(&mut self.nonblock_mask, fd);
        fd as i32
    }

    /// Get a shared reference to the descriptor at `fd`, or `None` if closed/out of range.
    /// The reference lives only as long as the lock: for I/O use `get_shared`.
    pub fn get(&self, fd: usize) -> Option<&FileDescriptor> {
        self.slots.get(fd)?.as_deref()
    }

    /// Take a reference to the open file description at `fd`, to use after
    /// the table lock is released (Linux `fdget`).
    pub fn get_shared(&self, fd: usize) -> Option<Arc<FileDescriptor>> {
        self.slots.get(fd)?.clone()
    }

    /// Call `update` on the remembered path of every open directory
    /// (`InoFile::directory_path`); `rename` uses it to keep them current.
    /// A description reached through several descriptors is passed once per
    /// descriptor: the caller skips the ones it has seen.
    pub fn for_each_directory_path(&self, mut update: impl FnMut(&DirectoryPath)) {
        for slot in self.slots.iter().flatten() {
            if let FileDescriptor::InoFile { directory_path: Some(path), .. } = &**slot {
                update(path);
            }
        }
    }

    /// Close the file descriptor `fd`. Returns the description it named, or
    /// `None` if `fd` was not open. The caller drops it after unlocking the
    /// table: dropping the last reference closes the file, which may wake
    /// other tasks (a pipe's reader sees end of file).
    pub fn close(&mut self, fd: usize) -> Option<Arc<FileDescriptor>> {
        let description = self.slots.get_mut(fd)?.take()?;
        Self::mask_clear(&mut self.cloexec_mask, fd);
        Self::mask_clear(&mut self.nonblock_mask, fd);
        Some(description)
    }

    /// Return the word index and bit mask for `fd` within a 1024-bit mask array.
    ///
    /// `fd` must be < MAX_OPEN_FILE_DESCRIPTORS (1024).
    /// Returns `(word_index, bit_mask)` where `mask[word_index] & bit_mask` tests the fd.
    #[inline]
    fn fd_mask_pos(fd: usize) -> (usize, u64) {
        let word = fd / 64;
        let bit  = 1u64 << (fd % 64);
        (word, bit)
    }

    /// Set a flag bit for `fd` in `mask`.
    #[inline]
    pub fn mask_set(mask: &mut [u64; 16], fd: usize) {
        let (word, bit) = Self::fd_mask_pos(fd);
        mask[word] |= bit;
    }

    /// Clear a flag bit for `fd` in `mask`.
    #[inline]
    pub fn mask_clear(mask: &mut [u64; 16], fd: usize) {
        let (word, bit) = Self::fd_mask_pos(fd);
        mask[word] &= !bit;
    }

    /// Test a flag bit for `fd` in `mask`.
    #[inline]
    pub fn mask_test(mask: &[u64; 16], fd: usize) -> bool {
        if fd >= MAX_OPEN_FILE_DESCRIPTORS {
            return false;
        }
        let (word, bit) = Self::fd_mask_pos(fd);
        mask[word] & bit != 0
    }

    /// Close all open file descriptors (process exit). Returns them for the
    /// caller to drop once the table is unlocked, as `close` does.
    pub fn close_all(&mut self) -> Vec<Option<Arc<FileDescriptor>>> {
        self.cloexec_mask = [0u64; 16];
        self.nonblock_mask = [0u64; 16];
        core::mem::take(&mut self.slots)
    }

    /// Duplicate `source_fd` into `destination_fd` (dup2 semantics).
    ///
    /// If `source_fd == destination_fd` and source is open, returns success
    /// without doing anything. The old description at `destination_fd`, if
    /// any, is dropped here, under the lock: dup2 is not a sleeping path in
    /// practice, but see `close` for the general rule.
    ///
    /// Returns `destination_fd` on success, negative errno on failure.
    pub fn dup2(&mut self, source_fd: usize, destination_fd: usize) -> i32 {
        let Some(description) = self.get_shared(source_fd) else { return -9 }; // EBADF
        if source_fd == destination_fd {
            return destination_fd as i32;
        }
        // POSIX.1-2017 dup2(2): "The FD_CLOEXEC flag associated with the new
        // file descriptor shall be cleared" (install_at clears it).
        let nonblocking = Self::mask_test(&self.nonblock_mask, source_fd);
        let result = self.install_at(destination_fd, description);
        if result >= 0 && nonblocking {
            Self::mask_set(&mut self.nonblock_mask, destination_fd);
        }
        result
    }

    /// Duplicate `source_fd` into the lowest available slot (dup semantics).
    ///
    /// Returns the new file descriptor number or negative errno on failure.
    pub fn dup(&mut self, source_fd: usize) -> i32 {
        self.dup_at_or_above(source_fd, 0)
    }

    /// Duplicate `source_fd` into the lowest available fd that is >= `min_fd`.
    ///
    /// This implements the F_DUPFD semantics from fcntl(2):
    ///   "Find the lowest numbered available file descriptor >= arg and make it
    ///    be a copy of fd."
    /// The new descriptor shares the open file description, so it keeps its
    /// O_NONBLOCK (a file status flag), but not FD_CLOEXEC.
    ///
    /// Returns the new fd number, -9 (EBADF) when `source_fd` is not open, or
    /// -1 when the table is full.
    ///
    /// Reference: POSIX.1-2017 fcntl(2) F_DUPFD.
    pub fn dup_at_or_above(&mut self, source_fd: usize, min_fd: usize) -> i32 {
        let Some(description) = self.get_shared(source_fd) else { return -9 };
        let target_slot = (min_fd..self.slots.len())
            .find(|&slot_index| self.slots[slot_index].is_none())
            .unwrap_or(self.slots.len().max(min_fd));
        let nonblocking = Self::mask_test(&self.nonblock_mask, source_fd);
        let result = self.install_at(target_slot, description);
        if result >= 0 && nonblocking {
            Self::mask_set(&mut self.nonblock_mask, target_slot);
        }
        result
    }
}
