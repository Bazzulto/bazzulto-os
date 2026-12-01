// ipc/socket.rs — Unix domain sockets (AF_UNIX).
//
// Supports SOCK_STREAM (connection-oriented) and SOCK_DGRAM (connectionless).
// Sockets are identified by a filesystem path (sockaddr_un).  The implementation
// uses a fixed-size global table of UnixSocket structs, following the same
// pattern as the semaphore table in ipc/sem.rs.
//
// Operations:
//   socket    — allocate a new socket, return fd.
//   bind      — attach a socket to a filesystem path.
//   listen    — mark a socket as accepting connections.
//   accept    — accept the next queued connection.
//   connect   — connect to a listening socket.
//   send      — write data into the peer's receive buffer.
//   recv      — read data from this socket's receive buffer.
//   shutdown  — close one or both half-connections.
//   getsockname — return the socket's bound path.
//   getpeername — return the peer's bound path.
//   socketpair  — create two connected sockets without bind/listen.
//
// Access is serialised by IRQ disabling (single-core invariant).
//
// Reference: POSIX.1-2017 §2.10 (Sockets), Linux unix(7).

extern crate alloc;

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::UnsafeCell;

use crate::process::Pid;
use crate::fs::inode::{alloc_inode_number, DirEntry, FsError, Inode, InodeStat, InodeType};
use crate::fs::poll::{POLLIN, POLLOUT};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Maximum number of simultaneously open Unix domain sockets.
pub const SOCKET_TABLE_SIZE: usize = 64;

/// Maximum number of connections waiting in a listening socket's accept queue.
pub const SOCKET_BACKLOG_MAX: usize = 8;

/// Size of each socket's receive buffer in bytes.
pub const SOCKET_BUFFER_SIZE: usize = 65536;

// ---------------------------------------------------------------------------
// Socket type and state
// ---------------------------------------------------------------------------

/// The communication style of the socket.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SocketType {
    /// Reliable ordered byte stream (analogous to TCP).
    Stream,
    /// Unreliable unordered datagrams (analogous to UDP).
    Datagram,
}

/// Lifecycle state of a Unix domain socket.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SocketState {
    /// Newly created; not yet bound to any path.
    Unbound,
    /// Bound to a path; not yet listening.
    Bound,
    /// Listening for incoming connections (SOCK_STREAM only).
    Listening,
    /// Connected to a peer (SOCK_STREAM) or implicitly connected (SOCK_DGRAM).
    Connected,
    /// Socket has been shut down or closed.
    Closed,
}

// ---------------------------------------------------------------------------
// SocketBuffer — ring buffer backed by a Vec
// ---------------------------------------------------------------------------

/// Circular byte buffer used as the socket receive buffer.
///
/// `data` is a Vec allocated to exactly `SOCKET_BUFFER_SIZE` bytes.
/// `read_position` is the index of the first unread byte.
/// `byte_count` is the number of bytes currently buffered.
pub struct SocketBuffer {
    data: Vec<u8>,
    read_position: usize,
    byte_count: usize,
}

impl SocketBuffer {
    fn new(capacity: usize) -> Self {
        let mut backing = Vec::with_capacity(capacity);
        backing.resize(capacity, 0u8);
        Self {
            data: backing,
            read_position: 0,
            byte_count: 0,
        }
    }

    fn capacity(&self) -> usize {
        self.data.len()
    }

    fn available_bytes(&self) -> usize {
        self.byte_count
    }

    fn free_bytes(&self) -> usize {
        self.capacity() - self.byte_count
    }

    /// Write bytes into the ring buffer.  Returns the number of bytes written
    /// (may be less than `source.len()` if the buffer is nearly full).
    fn write(&mut self, source: &[u8]) -> usize {
        let writable = source.len().min(self.free_bytes());
        let capacity = self.capacity();
        let write_start = (self.read_position + self.byte_count) % capacity;
        for (offset, byte) in source[..writable].iter().enumerate() {
            self.data[(write_start + offset) % capacity] = *byte;
        }
        self.byte_count += writable;
        writable
    }

    /// Read bytes from the ring buffer.  Returns the number of bytes read.
    fn read(&mut self, destination: &mut [u8]) -> usize {
        let readable = destination.len().min(self.byte_count);
        let capacity = self.capacity();
        for offset in 0..readable {
            destination[offset] = self.data[(self.read_position + offset) % capacity];
        }
        self.read_position = (self.read_position + readable) % capacity;
        self.byte_count -= readable;
        readable
    }
}

// ---------------------------------------------------------------------------
// UnixSocket
// ---------------------------------------------------------------------------

/// Maximum number of file descriptors that can be passed in a single SCM_RIGHTS
/// control message.  POSIX does not define a limit; Linux uses SCM_MAX_FD = 253.
pub const SCM_MAX_FD: usize = 253;

/// One entry in the global socket table.
pub struct UnixSocket {
    /// Unique inode number assigned at creation.
    pub inode_number: u64,
    /// Whether this is a stream or datagram socket.
    pub socket_type: SocketType,
    /// Current lifecycle state.
    pub state: SocketState,
    /// Filesystem path this socket is bound to (server sockets only).
    pub bound_path: Option<String>,
    /// The on-disk inode `bind` created, when the path is on a disk file
    /// system (`Inode::btrfs_identity`). `connect` finds the socket by it.
    pub bound_identity: Option<(usize, u64)>,
    /// For connected SOCK_STREAM sockets: index of the peer in SOCKET_TABLE.
    pub peer_index: Option<usize>,
    /// Incoming byte buffer (data sent by the peer, consumed by recv).
    pub receive_buffer: SocketBuffer,
    /// Queued SCM_RIGHTS file descriptors awaiting recvmsg.
    ///
    /// Each entry is a batch of open file descriptions (shared with the
    /// sender, as on Linux) that the next recvmsg call will install into the
    /// receiver's FdTable.
    /// Entries are consumed FIFO.
    pub ancillary_fds: VecDeque<Vec<Arc<crate::fs::vfs::FileDescriptor>>>,
    /// Indices of server-side connected sockets waiting to be accepted.
    pub accept_queue: VecDeque<usize>,
    /// PIDs blocked in recv waiting for data.
    pub receive_waiters: VecDeque<Pid>,
    /// PIDs blocked in accept waiting for a connection.
    pub accept_waiters: VecDeque<Pid>,
    /// True once shutdown(SHUT_RD) or shutdown(SHUT_RDWR) has been called.
    pub shutdown_read: bool,
    /// True once shutdown(SHUT_WR) or shutdown(SHUT_RDWR) has been called.
    pub shutdown_write: bool,
}

impl UnixSocket {
    fn new(socket_type: SocketType) -> Self {
        Self {
            inode_number: alloc_inode_number(),
            socket_type,
            state: SocketState::Unbound,
            bound_path: None,
            bound_identity: None,
            peer_index: None,
            receive_buffer: SocketBuffer::new(SOCKET_BUFFER_SIZE),
            ancillary_fds: VecDeque::new(),
            accept_queue: VecDeque::new(),
            receive_waiters: VecDeque::new(),
            accept_waiters: VecDeque::new(),
            shutdown_read: false,
            shutdown_write: false,
        }
    }
}

// ---------------------------------------------------------------------------
// SocketTable — fixed-size global array
// ---------------------------------------------------------------------------

struct SocketTable {
    entries: [Option<UnixSocket>; SOCKET_TABLE_SIZE],
}

impl SocketTable {
    const fn new() -> Self {
        // SAFETY: Option<UnixSocket> is not Copy, so we initialise with a
        // manual array expression.  All 64 None values are written at
        // compile time.
        Self {
            entries: [
                None, None, None, None, None, None, None, None,
                None, None, None, None, None, None, None, None,
                None, None, None, None, None, None, None, None,
                None, None, None, None, None, None, None, None,
                None, None, None, None, None, None, None, None,
                None, None, None, None, None, None, None, None,
                None, None, None, None, None, None, None, None,
                None, None, None, None, None, None, None, None,
            ],
        }
    }

    fn find_free_slot(&self) -> Option<usize> {
        for (index, slot) in self.entries.iter().enumerate() {
            if slot.is_none() {
                return Some(index);
            }
        }
        None
    }
}

// ---------------------------------------------------------------------------
// Global socket table
// ---------------------------------------------------------------------------

struct SyncSocketTable(UnsafeCell<SocketTable>);

// SAFETY: Bazzulto OS is single-core with IRQs disabled during all kernel
// operations.  There is never concurrent access from multiple hardware threads.
unsafe impl Sync for SyncSocketTable {}

static SOCKET_TABLE: SyncSocketTable =
    SyncSocketTable(UnsafeCell::new(SocketTable::new()));

/// Execute a closure with mutable access to the global socket table.
///
/// # Safety
/// Must be called with IRQs disabled (single-core invariant).
/// What pollers of socket N sleep on (`fs::poll`), one per table slot: the
/// input side is its receive buffer and accept queue, the output side the
/// peer's receive buffer it writes into. Static, so the address (the key)
/// never moves.
static SOCKET_READINESS: [crate::fs::poll::Readiness; SOCKET_TABLE_SIZE] =
    [const { crate::fs::poll::Readiness::new() }; SOCKET_TABLE_SIZE];

/// Announce a change on `sides` (POLLIN, POLLOUT) of socket `index`.
fn socket_changed(index: usize, sides: u32) {
    if let Some(readiness) = SOCKET_READINESS.get(index) {
        readiness.changed(sides);
    }
}

unsafe fn with_socket_table<F, R>(function: F) -> R
where
    F: FnOnce(&mut SocketTable) -> R,
{
    function(&mut *SOCKET_TABLE.0.get())
}

// ---------------------------------------------------------------------------
// SocketInode — VFS inode wrapping a socket table slot
// ---------------------------------------------------------------------------

/// VFS inode representing an open Unix domain socket.
///
/// `read_at` delegates to the socket receive path.
/// `write_at` delegates to the socket send path.
/// The socket table index is stored in `InodeStat::nlinks` so that the
/// syscall layer can retrieve it without a downcast.
pub struct SocketInode {
    inode_number: u64,
    /// Index of the corresponding entry in SOCKET_TABLE.
    pub table_index: usize,
    /// True for the inode behind file descriptors: when the last one is
    /// closed (the Arc dropped) the socket is released. False for the name
    /// `bind` leaves in a tmpfs directory, which only leads to the socket.
    owns_slot: bool,
    /// For a name: `UnixSocket::inode_number` of the socket it was bound to.
    /// Once that socket is closed its slot can be reused, and the name must
    /// not lead to the newcomer.
    bound_socket: u64,
    /// Permission bits, owner and group of a name in a RAM directory
    /// (`/run`, tmpfs), which keeps no inode of its own: `bind` sets them
    /// like any new file's, `chmod` and `chown` change them, and `connect`
    /// checks them (write permission). A name on Btrfs keeps them on disk
    /// (`BoundSocketInode`) instead.
    permissions: core::sync::atomic::AtomicU32,
    uid: core::sync::atomic::AtomicU32,
    gid: core::sync::atomic::AtomicU32,
}

// SAFETY: single-core, IRQs disabled during all accesses.
unsafe impl Send for SocketInode {}
unsafe impl Sync for SocketInode {}

impl SocketInode {
    pub fn new(table_index: usize) -> Arc<Self> {
        Arc::new(Self {
            inode_number: alloc_inode_number(),
            table_index,
            owns_slot: true,
            bound_socket: 0,
            permissions: core::sync::atomic::AtomicU32::new(0o666),
            uid: core::sync::atomic::AtomicU32::new(0),
            gid: core::sync::atomic::AtomicU32::new(0),
        })
    }

    /// The directory entry `bind` creates: it finds the socket, but closing
    /// the socket does not wait for the name to go, nor the other way round.
    unsafe fn name(table_index: usize) -> Arc<Self> {
        let bound_socket = with_socket_table(|table| {
            table.entries[table_index].as_ref().map_or(0, |socket| socket.inode_number)
        });
        Arc::new(Self {
            inode_number: alloc_inode_number(),
            table_index,
            owns_slot: false,
            bound_socket,
            permissions: core::sync::atomic::AtomicU32::new(0o666),
            uid: core::sync::atomic::AtomicU32::new(0),
            gid: core::sync::atomic::AtomicU32::new(0),
        })
    }
}

/// The last descriptor of a socket was closed: free its slot so the table
/// does not fill up, and tell the other end. A connected peer reads end of
/// file and gets EPIPE on write; connections queued on a listening socket
/// but never accepted are closed the same way. A name bound to the socket
/// stays, as on Linux, and `connect` to it now fails with ECONNREFUSED.
impl Drop for SocketInode {
    fn drop(&mut self) {
        if self.owns_slot {
            // SAFETY: descriptors are closed from syscall context with IRQs
            // disabled, like every other socket operation.
            unsafe { release_socket(self.table_index) };
        }
    }
}

unsafe fn release_socket(index: usize) {
    let mut to_wake: Vec<Pid> = Vec::new();
    let mut hung_up: Vec<usize> = Vec::new();
    // Sockets leave the table here but are dropped only after the table is
    // released: their queued SCM_RIGHTS descriptors may hold other sockets,
    // whose own Drop must be free to enter the table.
    let released: Vec<UnixSocket> = with_socket_table(|table| {
        let mut released = Vec::new();
        let Some(socket) = table.entries[index].take() else { return released };
        let mut closing = alloc::vec![socket];
        for pending in closing[0].accept_queue.drain(..).collect::<Vec<_>>() {
            if let Some(pending_socket) = table.entries[pending].take() {
                closing.push(pending_socket);
            }
        }
        for socket in closing {
            if let Some(peer) = socket.peer_index.and_then(|peer| table.entries[peer].as_mut()) {
                hung_up.extend(socket.peer_index);
                peer.peer_index = None;
                peer.shutdown_read = true;
                to_wake.extend(peer.receive_waiters.drain(..));
            }
            to_wake.extend(socket.receive_waiters.iter().chain(socket.accept_waiters.iter()).copied());
            released.push(socket);
        }
        released
    });
    if !to_wake.is_empty() {
        crate::scheduler::with_scheduler(|scheduler| {
            for pid in to_wake {
                scheduler.unblock(pid);
            }
        });
    }
    // The peer now reads end of file (POLLHUP) and writes into nothing.
    for peer in hung_up {
        socket_changed(peer, POLLIN | POLLOUT);
    }
    drop(released);
}

impl Inode for SocketInode {
    fn inode_type(&self) -> InodeType {
        // Sockets are exposed as character devices in this kernel's inode model.
        // InodeType::Socket is not defined; CharDevice is the closest analogue
        // for a non-file, non-directory object.
        InodeType::CharDevice
    }

    fn stat(&self) -> InodeStat {
        use core::sync::atomic::Ordering::Relaxed;
        InodeStat {
            inode_number: self.inode_number,
            size: 0,
            // S_IFSOCK | permissions. The type bits also tell a disk
            // directory's `link_child` to write a socket inode for it.
            // Reference: POSIX.1-2017 <sys/stat.h> S_IFSOCK.
            mode: 0o140000 | self.permissions.load(Relaxed) as u64,
            nlinks: 1,
            uid: self.uid.load(Relaxed),
            gid: self.gid.load(Relaxed),
        }
    }

    fn set_mode(&self, mode: u64) -> Result<(), FsError> {
        self.permissions.store(mode as u32 & 0o7777, core::sync::atomic::Ordering::Relaxed);
        Ok(())
    }

    fn set_owner(&self, uid: u32, gid: u32) -> Result<(), FsError> {
        // u32::MAX leaves a field as it is (chown(2) with -1).
        if uid != u32::MAX { self.uid.store(uid, core::sync::atomic::Ordering::Relaxed); }
        if gid != u32::MAX { self.gid.store(gid, core::sync::atomic::Ordering::Relaxed); }
        Ok(())
    }

    fn ipc_table_index(&self) -> Option<(u8, usize)> {
        if !self.owns_slot {
            // SAFETY: called from syscall context with IRQs disabled.
            let same_socket = unsafe {
                with_socket_table(|table| {
                    table.entries[self.table_index].as_ref()
                        .is_some_and(|socket| socket.inode_number == self.bound_socket)
                })
            };
            if !same_socket {
                return None;
            }
        }
        Some((2, self.table_index))
    }

    fn read_at(&self, _offset: u64, buf: &mut [u8]) -> Result<usize, FsError> {
        // SAFETY: called from syscall context with IRQs disabled.
        unsafe { socket_receive_bytes(self.table_index, buf) }
    }

    fn poll_events(&self) -> u32 {
        // SAFETY: called from syscall context with IRQs disabled.
        unsafe { socket_poll_events(self.table_index) }
    }

    fn readiness(&self) -> Option<&crate::fs::poll::Readiness> {
        SOCKET_READINESS.get(self.table_index)
    }

    fn write_at(&self, _offset: u64, buf: &[u8]) -> Result<usize, FsError> {
        // SAFETY: called from syscall context with IRQs disabled.
        unsafe { socket_send_bytes(self.table_index, buf) }
    }

    fn truncate(&self, _new_size: u64) -> Result<(), FsError> {
        Err(FsError::NotSupported)
    }

    fn lookup(&self, _name: &str) -> Option<Arc<dyn Inode>> { None }
    fn readdir(&self, _index: usize) -> Option<DirEntry> { None }

    fn create(&self, _name: &str) -> Result<Arc<dyn Inode>, FsError> {
        Err(FsError::NotDirectory)
    }

    fn mkdir(&self, _name: &str) -> Result<Arc<dyn Inode>, FsError> {
        Err(FsError::NotDirectory)
    }

    fn unlink(&self, _name: &str) -> Result<(), FsError> {
        Err(FsError::NotDirectory)
    }
}

// ---------------------------------------------------------------------------
// BoundSocketInode — a socket inode on a disk file system
// ---------------------------------------------------------------------------

/// What a lookup of a socket inode on Btrfs returns. The disk keeps only the
/// name and metadata (`bind` writes an `S_IFSOCK` inode); the socket is the
/// one whose `bound_identity` is this inode. When that socket is closed, or
/// after a reboot, no socket matches and `connect` fails with ECONNREFUSED,
/// as on Linux.
pub struct BoundSocketInode {
    backing: Arc<dyn Inode>,
}

impl BoundSocketInode {
    pub fn attached(backing: Arc<dyn Inode>) -> Arc<dyn Inode> {
        Arc::new(Self { backing })
    }
}

impl Inode for BoundSocketInode {
    fn inode_type(&self) -> InodeType { InodeType::CharDevice }
    fn stat(&self) -> InodeStat { self.backing.stat() }

    fn ipc_table_index(&self) -> Option<(u8, usize)> {
        let identity = self.backing.btrfs_identity()?;
        // SAFETY: called from syscall context with IRQs disabled.
        let index = unsafe {
            with_socket_table(|table| {
                table.entries.iter().position(|entry| {
                    entry.as_ref().is_some_and(|socket| socket.bound_identity == Some(identity))
                })
            })
        }?;
        Some((2, index))
    }

    // A socket file is not opened and read like a file (Linux: ENXIO).
    fn read_at(&self, _offset: u64, _buf: &mut [u8]) -> Result<usize, FsError> { Err(FsError::NotSupported) }
    fn write_at(&self, _offset: u64, _buf: &[u8]) -> Result<usize, FsError> { Err(FsError::NotSupported) }
    fn truncate(&self, _new_size: u64) -> Result<(), FsError> { Err(FsError::NotSupported) }
    fn lookup(&self, _name: &str) -> Option<Arc<dyn Inode>> { None }
    fn readdir(&self, _index: usize) -> Option<DirEntry> { None }
    fn create(&self, _name: &str) -> Result<Arc<dyn Inode>, FsError> { Err(FsError::NotDirectory) }
    fn mkdir(&self, _name: &str) -> Result<Arc<dyn Inode>, FsError> { Err(FsError::NotDirectory) }
    fn unlink(&self, _name: &str) -> Result<(), FsError> { Err(FsError::NotDirectory) }
    fn set_mode(&self, mode: u64) -> Result<(), FsError> { self.backing.set_mode(mode) }
    fn set_owner(&self, uid: u32, gid: u32) -> Result<(), FsError> { self.backing.set_owner(uid, gid) }
    fn btrfs_identity(&self) -> Option<(usize, u64)> { self.backing.btrfs_identity() }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Retrieve the socket table index stored in the inode of file descriptor `fd`.
///
/// Returns `None` if `fd` is invalid or does not refer to a SocketInode.
///
/// # Safety
/// Must be called with IRQs disabled.
unsafe fn get_socket_table_index(fd: i32) -> Option<usize> {
    if fd < 0 {
        return None;
    }
    let fd_index = fd as usize;
    let fd_table_arc = crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process()
            .map(|p| alloc::sync::Arc::clone(&p.file_descriptor_table))
    })?;
    let guard = fd_table_arc.lock();
    let descriptor = guard.get(fd_index)?;
    if let crate::fs::vfs::FileDescriptor::InoFile { inode, .. } = descriptor {
        // Use the Inode trait's ipc_table_index() method. Discriminant 2 = socket.
        if let Some((2, candidate_index)) = inode.ipc_table_index() {
            if candidate_index < SOCKET_TABLE_SIZE {
                let slot_occupied = unsafe {
                    with_socket_table(|table| table.entries[candidate_index].is_some())
                };
                if slot_occupied {
                    return Some(candidate_index);
                }
            }
        }
    }
    None
}

/// `poll` events of socket `table_index`, as Linux reports them for an
/// AF_UNIX socket (net/unix/af_unix.c `unix_poll`):
///   - listening: POLLIN while a connection waits in the accept queue;
///   - connected: POLLIN while bytes wait or after the read side was shut
///     down or the peer closed (then also POLLHUP: end of file); POLLOUT
///     while the peer's receive buffer has room;
///   - not connected (just created or bound): POLLOUT and POLLHUP for a
///     stream socket, which has nothing to read and no peer; a datagram
///     socket is writable and readable when bytes wait.
///
/// # Safety
/// Must be called with IRQs disabled.
unsafe fn socket_poll_events(table_index: usize) -> u32 {
    use crate::fs::poll::POLLHUP;
    with_socket_table(|table| {
        let Some(socket) = table.entries[table_index].as_ref() else { return POLLHUP };
        let mut events = 0;
        if socket.receive_buffer.available_bytes() > 0 || socket.shutdown_read {
            events |= POLLIN;
        }
        match socket.state {
            SocketState::Listening => {
                if !socket.accept_queue.is_empty() { events |= POLLIN; }
            }
            SocketState::Connected => match socket.peer_index.and_then(|peer| table.entries[peer].as_ref()) {
                Some(peer) => {
                    if peer.receive_buffer.free_bytes() > 0 && !socket.shutdown_write { events |= POLLOUT; }
                }
                // The peer is gone: reads return end of file, writes EPIPE.
                None => events |= POLLIN | POLLHUP | POLLOUT,
            },
            SocketState::Unbound | SocketState::Bound if socket.socket_type == SocketType::Stream => {
                events |= POLLOUT | POLLHUP;
            }
            SocketState::Unbound | SocketState::Bound => events |= POLLOUT,
            SocketState::Closed => events |= POLLHUP,
        }
        events
    })
}

/// Block the caller on one of a socket's waiter lists until data, a
/// connection or a shutdown wakes it, then let it re-check the socket.
///
/// Returns false without blocking when the caller has a signal to act on,
/// so the call ends with EINTR and the process can be interrupted or
/// stopped (the EINTR contract in CLAUDE.md). After waking, the caller
/// takes its own PID out of the list: a signal wake-up leaves it behind,
/// and a later pop would then "wake" a process blocked somewhere else.
///
/// # Safety
/// Must be called with IRQs disabled.
unsafe fn block_on_socket(table_index: usize, waiters: fn(&mut UnixSocket) -> &mut VecDeque<Pid>) -> bool {
    crate::scheduler::with_scheduler(|scheduler| {
        if scheduler.current_process().map_or(false, |process| process.has_actionable_signal()) {
            return false;
        }
        let current_pid = scheduler.current_pid();
        // SAFETY: the socket table is a separate cell and does not re-enter
        // with_scheduler; IRQs stay disabled.
        unsafe {
            with_socket_table(|table| {
                if let Some(socket) = &mut table.entries[table_index] {
                    waiters(socket).push_back(current_pid);
                }
            });
            scheduler.block_current();
            with_socket_table(|table| {
                if let Some(socket) = &mut table.entries[table_index] {
                    waiters(socket).retain(|pid| *pid != current_pid);
                }
            });
        }
        true
    })
}

/// Low-level receive: copy data from socket's receive buffer into `buf`.
///
/// Blocks if the buffer is empty and the socket is not shut down.
///
/// # Safety
/// Must be called with IRQs disabled.
unsafe fn socket_receive_bytes(table_index: usize, buf: &mut [u8]) -> Result<usize, FsError> {
    loop {
        let result = with_socket_table(|table| {
            let socket = table.entries[table_index].as_mut()?;
            if socket.receive_buffer.available_bytes() > 0 {
                let bytes_read = socket.receive_buffer.read(buf);
                // Room for the peer's writes (POLLOUT on its end).
                if let Some(peer) = socket.peer_index {
                    socket_changed(peer, POLLOUT);
                }
                Some(Ok(bytes_read))
            } else if socket.shutdown_read {
                // EOF — the read side has been shut down.
                Some(Ok(0))
            } else {
                None // buffer empty, not shut down — must block
            }
        });

        match result {
            Some(outcome) => return outcome,
            None => {
                // Buffer is empty.  Block until data arrives or shutdown.
                if !block_on_socket(table_index, |socket| &mut socket.receive_waiters) {
                    return Err(FsError::Interrupted);
                }
                // Re-check after being unblocked.
            }
        }
    }
}

/// Low-level send: write `buf` into the peer socket's receive buffer.
///
/// # Safety
/// Must be called with IRQs disabled.
unsafe fn socket_send_bytes(table_index: usize, buf: &[u8]) -> Result<usize, FsError> {
    // Determine peer index.
    let peer_index = with_socket_table(|table| {
        let socket = table.entries[table_index].as_ref()?;
        if socket.state != SocketState::Connected {
            return None;
        }
        socket.peer_index
    });

    let peer_index = match peer_index {
        Some(index) => index,
        None => return Err(FsError::BrokenPipe),
    };

    let (bytes_written, waiter_to_wake) = with_socket_table(|table| {
        let peer = match table.entries[peer_index].as_mut() {
            Some(socket) => socket,
            None => return (0, None),
        };
        let written = peer.receive_buffer.write(buf);
        let waiter = peer.receive_waiters.pop_front();
        (written, waiter)
    });

    // Wake any process blocked in recv on the peer socket, and pollers.
    if let Some(waiter_pid) = waiter_to_wake {
        crate::scheduler::with_scheduler(|scheduler| {
            scheduler.unblock(waiter_pid);
        });
    }
    socket_changed(peer_index, POLLIN);

    if bytes_written == 0 && !buf.is_empty() {
        Err(FsError::WouldBlock)
    } else {
        Ok(bytes_written)
    }
}

// ---------------------------------------------------------------------------
// sockaddr_un layout
// ---------------------------------------------------------------------------

/// Userspace socket address for AF_UNIX.
///
/// Reference: Linux `<sys/un.h>`, POSIX.1-2017 §2.10.12.
#[repr(C)]
#[derive(Clone, Copy)]
struct SockaddrUn {
    /// Address family — must be AF_UNIX (1).
    sun_family: u16,
    /// NUL-terminated filesystem path.
    sun_path: [u8; 108],
}

const SOCKADDR_UN_SIZE: usize = core::mem::size_of::<SockaddrUn>();

/// Extract the NUL-terminated path string from a `SockaddrUn`.
fn sockaddr_un_path(addr: &SockaddrUn) -> &[u8] {
    let nul_pos = addr.sun_path.iter().position(|&b| b == 0)
        .unwrap_or(addr.sun_path.len());
    &addr.sun_path[..nul_pos]
}

/// Write the AF_UNIX address of `path` (unnamed when `None`) and its length
/// to user space.
unsafe fn copy_sockaddr_un_to_user(addr_ptr: u64, addr_len_ptr: u64, path: Option<&str>) -> Result<(), i64> {
    let mut address = SockaddrUn { sun_family: 1, sun_path: [0u8; 108] }; // AF_UNIX
    let mut address_length = 2u32; // just sun_family
    if let Some(path) = path {
        let copy_len = path.len().min(107);
        address.sun_path[..copy_len].copy_from_slice(&path.as_bytes()[..copy_len]);
        address_length = (2 + copy_len + 1) as u32; // family + path + NUL
    }
    crate::systemcalls::put_user(addr_ptr as *mut SockaddrUn, address)?;
    crate::systemcalls::put_user(addr_len_ptr as *mut u32, address_length)
}

// ---------------------------------------------------------------------------
// Public syscall implementations
// ---------------------------------------------------------------------------

/// Error codes used across socket syscalls (negated POSIX errno).
const EAFNOSUPPORT: i64 = -97;
const EPROTONOSUPPORT: i64 = -93;
const ESOCKTNOSUPPORT: i64 = -94;
const ENOTSOCK: i64 = -88;
const EADDRINUSE: i64 = -98;
const EADDRNOTAVAIL: i64 = -99;
const ECONNREFUSED: i64 = -111;
const ENOTCONN: i64 = -107;
const EINVAL: i64 = -22;
const EBADF: i64 = -9;
const ENOMEM: i64 = -12;
const EMFILE: i64 = -24;
const ESRCH: i64 = -3;
const EFAULT: i64 = -14;
const EINTR: i64 = -4;
const EACCES: i64 = -13;

/// sys_socket — create a Unix domain socket, return an fd.
///
/// Only `AF_UNIX` (domain=1) is supported.
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn sys_socket(domain: i32, socket_type_flags: i32, _protocol: i32) -> i64 {
    // AF_UNIX = 1.
    if domain != 1 {
        return EAFNOSUPPORT;
    }

    // The type, without the SOCK_NONBLOCK and SOCK_CLOEXEC flag bits.
    let base_type = socket_type_flags & !(SOCK_NONBLOCK | SOCK_CLOEXEC);
    let socket_type = match base_type {
        1 => SocketType::Stream,
        2 => SocketType::Datagram,
        _ => return ESOCKTNOSUPPORT,
    };

    let socket = UnixSocket::new(socket_type);

    // Allocate a slot in the global socket table.
    let table_index = match with_socket_table(|table| {
        let index = table.find_free_slot()?;
        table.entries[index] = Some(socket);
        Some(index)
    }) {
        Some(index) => index,
        None => return ENOMEM,
    };

    let socket_inode = SocketInode::new(table_index);
    let descriptor = crate::fs::vfs::FileDescriptor::InoFile {
        inode: socket_inode,
        position: crate::fs::vfs::FileOffset::new(0),
        directory_path: None,
    };

    let fd_table_arc = crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process()
            .map(|p| alloc::sync::Arc::clone(&p.file_descriptor_table))
    });
    match fd_table_arc {
        Some(arc) => {
            let mut guard = arc.lock();
            let fd = guard.install(descriptor);
            if fd < 0 {
                return EMFILE;
            }
            apply_socket_type_flags(&mut guard, fd as usize, socket_type_flags);
            fd as i64
        }
        None => ESRCH,
    }
}

/// SOCK_NONBLOCK and SOCK_CLOEXEC, which socket(2) and socketpair(2) take
/// in the type argument (Linux values: O_NONBLOCK and O_CLOEXEC).
const SOCK_NONBLOCK: i32 = 0x800;
const SOCK_CLOEXEC: i32 = 0x80000;

/// Set the descriptor flags that `socket_type_flags` asks for on `fd`.
fn apply_socket_type_flags(table: &mut crate::fs::vfs::FileDescriptorTable, fd: usize, socket_type_flags: i32) {
    use crate::fs::vfs::FileDescriptorTable;
    if socket_type_flags & SOCK_CLOEXEC != 0 {
        FileDescriptorTable::mask_set(&mut table.cloexec_mask, fd);
    }
    if socket_type_flags & SOCK_NONBLOCK != 0 {
        FileDescriptorTable::mask_set(&mut table.nonblock_mask, fd);
    }
}

/// sys_bind — bind a socket to a filesystem path.
///
/// Creates a SocketInode in the VFS at `path` so that `connect()` can find it.
///
/// # Safety
/// Must be called with IRQs disabled.  `addr_ptr` must point to a valid
/// `SockaddrUn` in user address space.
pub unsafe fn sys_bind(sockfd: i32, addr_ptr: u64, addr_len: usize) -> i64 {
    if addr_len < 3 || addr_len > SOCKADDR_UN_SIZE {
        return EINVAL;
    }
    if !crate::systemcalls::validate_user_pointer(addr_ptr, addr_len) {
        return EFAULT;
    }

    let table_index = match get_socket_table_index(sockfd) {
        Some(i) => i,
        None => return EBADF,
    };

    let mut addr_buffer = [0u8; SOCKADDR_UN_SIZE];
    let addr_bytes = &mut addr_buffer[..addr_len];
    if let Err(error) = crate::systemcalls::copy_from_user(addr_ptr as *const u8, addr_bytes) {
        return error;
    }
    if addr_bytes[0] != 1 || addr_bytes[1] != 0 {
        // sun_family must be AF_UNIX = 1 (little-endian u16).
        return EINVAL;
    }

    // Extract the path bytes (sun_path starts at offset 2).
    let path_bytes = &addr_bytes[2..];
    let nul_pos = path_bytes.iter().position(|&b| b == 0).unwrap_or(path_bytes.len());
    let path_slice = &path_bytes[..nul_pos];
    let path_str = match core::str::from_utf8(path_slice) {
        Ok(s) => s,
        Err(_) => return EINVAL,
    };

    let path_owned: String = {
        let mut s = String::new();
        s.push_str(path_str);
        s
    };

    // Create the name like any other new file (relative to the working
    // directory, checked against the parent, owned by the caller). On a disk
    // file system the socket is found again through the inode created.
    let created = match crate::systemcalls::make_special_node(path_str, SocketInode::name(table_index), 0o777) {
        Ok(created) => created,
        Err(-17) => return EADDRINUSE, // EEXIST
        Err(error) => return error,
    };
    let bound_identity = created.btrfs_identity();

    // Update the socket's state.
    with_socket_table(|table| {
        if let Some(socket) = &mut table.entries[table_index] {
            socket.state = SocketState::Bound;
            socket.bound_path = Some(path_owned);
            socket.bound_identity = bound_identity;
        }
    });

    0
}

/// sys_listen — mark the socket as accepting connections.
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn sys_listen(sockfd: i32, _backlog: i32) -> i64 {
    let table_index = match get_socket_table_index(sockfd) {
        Some(i) => i,
        None => return EBADF,
    };

    let result = with_socket_table(|table| {
        let socket = match table.entries[table_index].as_mut() {
            Some(s) => s,
            None => return EINVAL,
        };
        if socket.state != SocketState::Bound {
            return EINVAL;
        }
        socket.state = SocketState::Listening;
        0
    });

    result
}

/// sys_accept — accept the next incoming connection.
///
/// Blocks if the accept queue is empty.
/// Returns a new fd for the server-side end of the connection.
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn sys_accept(
    sockfd: i32,
    addr_ptr: u64,
    addr_len_ptr: u64,
) -> i64 {
    let listening_index = match get_socket_table_index(sockfd) {
        Some(i) => i,
        None => return EBADF,
    };

    // Validate state.
    let is_listening = with_socket_table(|table| {
        table.entries[listening_index].as_ref()
            .map(|s| s.state == SocketState::Listening)
            .unwrap_or(false)
    });
    if !is_listening {
        return EINVAL;
    }

    // Block until a connection arrives.
    loop {
        let connected_socket_index = with_socket_table(|table| {
            table.entries[listening_index].as_mut()?.accept_queue.pop_front()
        });

        if let Some(server_side_index) = connected_socket_index {
            // Optionally write peer address to user space.
            if addr_ptr != 0 && addr_len_ptr != 0 {
                let peer_path: Option<String> = with_socket_table(|table| {
                    let server_socket = table.entries[server_side_index].as_ref()?;
                    let peer_index = server_socket.peer_index?;
                    let peer_socket = table.entries[peer_index].as_ref()?;
                    peer_socket.bound_path.clone()
                });

                if let Some(path) = peer_path {
                    // Best effort: a bad address pointer must not lose the dequeued connection.
                    let _ = copy_sockaddr_un_to_user(addr_ptr, addr_len_ptr, Some(&path));
                }
            }

            // Wrap the server-side socket as a new fd.
            let new_inode = SocketInode::new(server_side_index);
            let descriptor = crate::fs::vfs::FileDescriptor::InoFile {
                inode: new_inode,
                position: crate::fs::vfs::FileOffset::new(0),
                directory_path: None,
            };

            let fd_table_arc = crate::scheduler::with_scheduler(|scheduler| {
                scheduler.current_process()
                    .map(|p| alloc::sync::Arc::clone(&p.file_descriptor_table))
            });
            return match fd_table_arc {
                Some(arc) => {
                    let mut guard = arc.lock();
                    let fd = guard.install(descriptor);
                    if fd < 0 { EMFILE } else { fd as i64 }
                }
                None => ESRCH,
            };
        }

        // No connection in queue — block.
        if !block_on_socket(listening_index, |socket| &mut socket.accept_waiters) {
            return EINTR;
        }
    }
}

/// sys_connect — connect to a listening Unix domain socket.
///
/// # Safety
/// Must be called with IRQs disabled.  `addr_ptr` must be a valid
/// `SockaddrUn` in user address space.
pub unsafe fn sys_connect(sockfd: i32, addr_ptr: u64, addr_len: usize) -> i64 {
    if addr_len < 3 || addr_len > SOCKADDR_UN_SIZE {
        return EINVAL;
    }
    if !crate::systemcalls::validate_user_pointer(addr_ptr, addr_len) {
        return EFAULT;
    }

    let client_index = match get_socket_table_index(sockfd) {
        Some(i) => i,
        None => return EBADF,
    };

    let mut addr_buffer = [0u8; SOCKADDR_UN_SIZE];
    let addr_bytes = &mut addr_buffer[..addr_len];
    if let Err(error) = crate::systemcalls::copy_from_user(addr_ptr as *const u8, addr_bytes) {
        return error;
    }
    let path_bytes = &addr_bytes[2..]; // skip sun_family
    let nul_pos = path_bytes.iter().position(|&b| b == 0).unwrap_or(path_bytes.len());
    let path_str = match core::str::from_utf8(&path_bytes[..nul_pos]) {
        Ok(s) => s,
        Err(_) => return EINVAL,
    };

    // Resolve path in VFS to find the listening socket's inode.
    // SAFETY: called from syscall context with IRQs disabled.
    let server_path = crate::systemcalls::resolve_to_absolute(path_str);
    let server_inode = match unsafe { crate::fs::vfs_resolve(&server_path) } {
        Ok(inode) => inode,
        Err(_) => return ECONNREFUSED,
    };

    // Connecting needs write permission on the socket file, as on Linux
    // (unix(7): "the calling process must have write permission"). A socket
    // made 0600 by its root owner is therefore reachable only by root, which
    // is how bzinit keeps its control socket private.
    if !crate::systemcalls::current_process_may(&server_inode.stat(), crate::fs::ACCESS_WRITE) {
        return EACCES;
    }

    // Use ipc_table_index() to get the socket table index (discriminant 2 = socket).
    let listening_index = match server_inode.ipc_table_index() {
        Some((2, idx)) if idx < SOCKET_TABLE_SIZE => idx,
        _ => return ECONNREFUSED,
    };

    // Validate that the target is actually listening.
    let is_listening = with_socket_table(|table| {
        table.entries[listening_index].as_ref()
            .map(|s| s.state == SocketState::Listening)
            .unwrap_or(false)
    });
    if !is_listening {
        return ECONNREFUSED;
    }

    // Allocate a new server-side socket for this specific connection.
    let server_side_index = match with_socket_table(|table| {
        let index = table.find_free_slot()?;
        table.entries[index] = Some(UnixSocket::new(SocketType::Stream));
        Some(index)
    }) {
        Some(i) => i,
        None => return ENOMEM,
    };

    // Wire up the two sockets.
    with_socket_table(|table| {
        if let Some(server_side) = &mut table.entries[server_side_index] {
            server_side.state = SocketState::Connected;
            server_side.peer_index = Some(client_index);
        }
        if let Some(client) = &mut table.entries[client_index] {
            client.state = SocketState::Connected;
            client.peer_index = Some(server_side_index);
        }
    });

    // Enqueue the server-side socket in the listening socket's accept queue.
    let accept_waiter: Option<Pid> = with_socket_table(|table| {
        let listening = table.entries[listening_index].as_mut()?;
        if listening.accept_queue.len() >= SOCKET_BACKLOG_MAX {
            return None; // backlog full — still enqueue but truncate
        }
        listening.accept_queue.push_back(server_side_index);
        listening.accept_waiters.pop_front()
    });

    // Wake an accept waiter if any, and pollers: the listening socket is
    // now readable (POSIX: a pending connection makes it ready for reading).
    if let Some(waiter_pid) = accept_waiter {
        crate::scheduler::with_scheduler(|scheduler| {
            scheduler.unblock(waiter_pid);
        });
    }
    socket_changed(listening_index, POLLIN);
    // The client is connected now: it may write.
    socket_changed(client_index, POLLOUT);

    0
}

/// sys_send — send data over a connected socket.
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn sys_send(sockfd: i32, buf_ptr: u64, length: usize, _flags: i32) -> i64 {
    if !crate::systemcalls::validate_user_pointer(buf_ptr, length) {
        return EFAULT;
    }

    let table_index = match get_socket_table_index(sockfd) {
        Some(i) => i,
        None => return EBADF,
    };

    // The peer buffer never takes more than SOCKET_BUFFER_SIZE bytes per call.
    let data = match crate::systemcalls::copy_bytes_from_user(buf_ptr as *const u8, length.min(SOCKET_BUFFER_SIZE)) {
        Ok(data) => data,
        Err(error) => return error,
    };

    match socket_send_bytes(table_index, &data) {
        Ok(n) => n as i64,
        Err(error) => error.to_errno(),
    }
}

/// sys_recv — receive data from a connected socket.
///
/// Blocks if the receive buffer is empty and the socket is not shut down.
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn sys_recv(sockfd: i32, buf_ptr: u64, length: usize, _flags: i32) -> i64 {
    if !crate::systemcalls::validate_user_pointer(buf_ptr, length) {
        return EFAULT;
    }

    let table_index = match get_socket_table_index(sockfd) {
        Some(i) => i,
        None => return EBADF,
    };

    // A read never returns more than SOCKET_BUFFER_SIZE bytes.
    let mut buf = match crate::systemcalls::bounce_buffer_for_user(buf_ptr as *mut u8, length.min(SOCKET_BUFFER_SIZE)) {
        Ok(buf) => buf,
        Err(error) => return error,
    };

    match socket_receive_bytes(table_index, &mut buf) {
        Ok(n) => match crate::systemcalls::copy_to_user(buf_ptr as *mut u8, &buf[..n]) {
            Ok(()) => n as i64,
            Err(error) => error,
        },
        Err(error) => error.to_errno(),
    }
}

/// sys_shutdown — shut down part or all of a socket connection.
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn sys_shutdown(sockfd: i32, how: i32) -> i64 {
    let table_index = match get_socket_table_index(sockfd) {
        Some(i) => i,
        None => return EBADF,
    };

    let mut peer_index = None;
    let receive_waiters: VecDeque<Pid> = with_socket_table(|table| {
        let socket = match table.entries[table_index].as_mut() {
            Some(s) => s,
            None => return VecDeque::new(),
        };
        peer_index = socket.peer_index;
        // SHUT_RD = 0, SHUT_WR = 1, SHUT_RDWR = 2
        if how == 0 || how == 2 {
            socket.shutdown_read = true;
        }
        if how == 1 || how == 2 {
            socket.shutdown_write = true;
        }
        // Drain receive waiters so they can see EOF.
        core::mem::take(&mut socket.receive_waiters)
    });

    // Wake all recv-blocked processes so they see EOF.
    crate::scheduler::with_scheduler(|scheduler| {
        for waiter_pid in &receive_waiters {
            scheduler.unblock(*waiter_pid);
        }
    });
    socket_changed(table_index, POLLIN | POLLOUT);
    if let Some(peer) = peer_index {
        socket_changed(peer, POLLIN | POLLOUT);
    }

    0
}

/// sys_getsockname — write the socket's bound address into user space.
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn sys_getsockname(sockfd: i32, addr_ptr: u64, addr_len_ptr: u64) -> i64 {
    if !crate::systemcalls::validate_user_pointer(addr_ptr, SOCKADDR_UN_SIZE) {
        return EFAULT;
    }
    if !crate::systemcalls::validate_user_pointer(addr_len_ptr, 4) {
        return EFAULT;
    }

    let table_index = match get_socket_table_index(sockfd) {
        Some(i) => i,
        None => return EBADF,
    };

    let bound_path: Option<String> = with_socket_table(|table| {
        table.entries[table_index].as_ref()?.bound_path.clone()
    });

    match copy_sockaddr_un_to_user(addr_ptr, addr_len_ptr, bound_path.as_deref()) {
        Ok(()) => 0,
        Err(error) => error,
    }
}

/// sys_getpeername — write the peer socket's bound address into user space.
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn sys_getpeername(sockfd: i32, addr_ptr: u64, addr_len_ptr: u64) -> i64 {
    if !crate::systemcalls::validate_user_pointer(addr_ptr, SOCKADDR_UN_SIZE) {
        return EFAULT;
    }
    if !crate::systemcalls::validate_user_pointer(addr_len_ptr, 4) {
        return EFAULT;
    }

    let table_index = match get_socket_table_index(sockfd) {
        Some(i) => i,
        None => return EBADF,
    };

    let peer_path: Option<String> = with_socket_table(|table| {
        let socket = table.entries[table_index].as_ref()?;
        let peer_index = socket.peer_index?;
        let peer_socket = table.entries[peer_index].as_ref()?;
        peer_socket.bound_path.clone()
    });

    match peer_path {
        Some(path) => match copy_sockaddr_un_to_user(addr_ptr, addr_len_ptr, Some(&path)) {
            Ok(()) => 0,
            Err(error) => error,
        },
        None => ENOTCONN, // not connected
    }
}

/// sys_socketpair — create two connected sockets without bind/listen/accept.
///
/// `sv_ptr` must point to two contiguous `i32` file descriptor slots in user
/// address space.  On success, the two fds are written there.
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn sys_socketpair(
    domain: i32,
    socket_type_flags: i32,
    _protocol: i32,
    sv_ptr: u64,
) -> i64 {
    if domain != 1 {
        return EAFNOSUPPORT;
    }
    if !crate::systemcalls::validate_user_pointer(sv_ptr, 8) {
        return EFAULT;
    }

    let base_type = socket_type_flags & !(SOCK_NONBLOCK | SOCK_CLOEXEC);
    let socket_type = match base_type {
        1 => SocketType::Stream,
        2 => SocketType::Datagram,
        _ => return ESOCKTNOSUPPORT,
    };

    // Allocate two sockets.
    let (index_a, index_b) = match with_socket_table(|table| {
        let index_a = table.find_free_slot()?;
        table.entries[index_a] = Some(UnixSocket::new(socket_type));
        let index_b = {
            let mut found = None;
            for i in 0..SOCKET_TABLE_SIZE {
                if i != index_a && table.entries[i].is_none() {
                    found = Some(i);
                    break;
                }
            }
            found?
        };
        table.entries[index_b] = Some(UnixSocket::new(socket_type));
        Some((index_a, index_b))
    }) {
        Some(pair) => pair,
        None => return ENOMEM,
    };

    // Wire them up as a connected pair.
    with_socket_table(|table| {
        if let Some(socket_a) = &mut table.entries[index_a] {
            socket_a.state = SocketState::Connected;
            socket_a.peer_index = Some(index_b);
        }
        if let Some(socket_b) = &mut table.entries[index_b] {
            socket_b.state = SocketState::Connected;
            socket_b.peer_index = Some(index_a);
        }
    });

    // Install both as file descriptors.
    let inode_a = SocketInode::new(index_a);
    let inode_b = SocketInode::new(index_b);

    let fd_table_arc = crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process()
            .map(|p| alloc::sync::Arc::clone(&p.file_descriptor_table))
    });
    let (fd_a, fd_b) = match fd_table_arc {
        Some(arc) => {
            let mut guard = arc.lock();
            let fd_a = guard.install(
                crate::fs::vfs::FileDescriptor::InoFile { inode: inode_a, position: crate::fs::vfs::FileOffset::new(0), directory_path: None }
            );
            let fd_b = guard.install(
                crate::fs::vfs::FileDescriptor::InoFile { inode: inode_b, position: crate::fs::vfs::FileOffset::new(0), directory_path: None }
            );
            for fd in [fd_a, fd_b] {
                if fd >= 0 {
                    apply_socket_type_flags(&mut guard, fd as usize, socket_type_flags);
                }
            }
            (fd_a, fd_b)
        }
        None => return ESRCH,
    };

    if fd_a < 0 || fd_b < 0 {
        return EMFILE;
    }

    match crate::systemcalls::put_user(sv_ptr as *mut [i32; 2], [fd_a, fd_b]) {
        Ok(()) => 0,
        Err(error) => error,
    }
}

// ---------------------------------------------------------------------------
// SCM_RIGHTS — file descriptor passing over Unix domain sockets
//
// sendmsg(2): sender specifies fds in ancillary data (cmsg with
// SOL_SOCKET / SCM_RIGHTS). The kernel duplicates each fd into an
// in-kernel transfer buffer attached to the peer socket.
//
// recvmsg(2): receiver retrieves the fds — the kernel installs them
// into the receiver's FdTable and writes the new fd numbers into the
// ancillary data output buffer.
//
// Reference: POSIX.1-2017 §2.10.11, Linux unix(7), cmsg(3).
// ---------------------------------------------------------------------------

/// Linux ABI constants for ancillary data.
const SOL_SOCKET: i32 = 1;
const SCM_RIGHTS: i32 = 1;

/// AArch64 ABI: `sizeof(struct cmsghdr)` = 16 bytes (cmsg_len: u64, cmsg_level: i32, cmsg_type: i32).
const CMSGHDR_SIZE: usize = 16;

/// sys_sendmsg(fd, msg_ptr, flags)
///
/// Sends data and optionally passes file descriptors via SCM_RIGHTS.
///
/// The user-space `struct msghdr` layout (AArch64 / Linux ABI):
///   offset  0: *mut sockaddr  msg_name       (8 bytes, ignored for connected sockets)
///   offset  8: u32            msg_namelen     (4 bytes)
///   offset 12: [padding]                      (4 bytes)
///   offset 16: *mut iovec     msg_iov         (8 bytes)
///   offset 24: u64            msg_iovlen      (8 bytes)
///   offset 32: *mut u8        msg_control     (8 bytes — ancillary data)
///   offset 40: u64            msg_controllen  (8 bytes)
///   offset 48: i32            msg_flags       (4 bytes, output-only on recv)
///
/// Total: 56 bytes.
pub unsafe fn sys_sendmsg(fd: i32, msg_ptr: u64, _flags: i32) -> i64 {
    use crate::systemcalls::{copy_from_user, validate_user_pointer};
    const EBADF: i64 = -9;
    const EFAULT: i64 = -14;
    const EINVAL: i64 = -22;

    let mut message_header = [0u8; MSGHDR_SIZE];
    if let Err(error) = copy_from_user(msg_ptr as *const u8, &mut message_header) {
        return error;
    }

    // Parse msg_iov and msg_iovlen to get the data payload.
    let iov_ptr = read_u64_at(&message_header, 16);
    let iov_len = read_u64_at(&message_header, 24) as usize;

    // Gather the data from the iov array into a single buffer. The peer
    // buffer takes at most SOCKET_BUFFER_SIZE bytes, so copy no more.
    let mut data_buf: Vec<u8> = Vec::new();
    if iov_len > 0 && iov_ptr != 0 {
        let iov_array = match copy_iovec_array_from_user(iov_ptr, iov_len) {
            Ok(array) => array,
            Err(error) => return error,
        };
        for i in 0..iov_len {
            let base = read_u64_at(&iov_array, i * IOVEC_SIZE);
            let len = read_u64_at(&iov_array, i * IOVEC_SIZE + 8) as usize;
            if len > 0 && base != 0 {
                if !validate_user_pointer(base, len) {
                    return EFAULT;
                }
                let copy_length = len.min(SOCKET_BUFFER_SIZE - data_buf.len());
                let old_length = data_buf.len();
                data_buf.resize(old_length + copy_length, 0);
                if let Err(error) = copy_from_user(base as *const u8, &mut data_buf[old_length..]) {
                    return error;
                }
            }
        }
    }

    // Parse ancillary data (msg_control / msg_controllen) for SCM_RIGHTS.
    let control_ptr = read_u64_at(&message_header, 32);
    let control_len = read_u64_at(&message_header, 40) as usize;

    let mut fds_to_pass: Vec<Arc<crate::fs::vfs::FileDescriptor>> = Vec::new();

    if control_len >= CMSGHDR_SIZE && control_ptr != 0 {
        if !validate_user_pointer(control_ptr, control_len) {
            return EFAULT;
        }
        // Walk the cmsg chain.  For v1.0 we only support a single cmsg.
        let mut control_header = [0u8; CMSGHDR_SIZE];
        if let Err(error) = copy_from_user(control_ptr as *const u8, &mut control_header) {
            return error;
        }
        let cmsg_len = read_u64_at(&control_header, 0) as usize;
        let cmsg_level = read_i32_at(&control_header, 8);
        let cmsg_type = read_i32_at(&control_header, 12);

        // SECURITY: clamp cmsg_len to control_len to prevent out-of-bounds reads.
        // A malicious user could set cmsg_len > control_len in the msghdr.
        let cmsg_len = cmsg_len.min(control_len);

        if cmsg_level == SOL_SOCKET && cmsg_type == SCM_RIGHTS && cmsg_len > CMSGHDR_SIZE {
            let fd_data_len = cmsg_len - CMSGHDR_SIZE;
            let fd_count = fd_data_len / 4; // each fd is an i32
            if fd_count > SCM_MAX_FD {
                return EINVAL;
            }

            // Copied before the fd table lock is taken.
            let mut passed_fd_bytes = [0u8; SCM_MAX_FD * 4];
            if let Err(error) = copy_from_user(
                (control_ptr as usize + CMSGHDR_SIZE) as *const u8,
                &mut passed_fd_bytes[..fd_count * 4],
            ) {
                return error;
            }

            // Take a reference to each open file description: the receiver
            // gets the same description (offset and all), as with dup.
            for i in 0..fd_count {
                let passed_fd = read_i32_at(&passed_fd_bytes, i * 4);
                match crate::systemcalls::current_file(passed_fd) {
                    Some(description) => fds_to_pass.push(description),
                    None => return EBADF,
                }
            }
        }
    }

    // Look up the socket and send data + ancillary fds to the peer.
    let socket_index = match get_socket_table_index(fd) {
        Some(idx) => idx,
        None => return EBADF,
    };

    with_socket_table(|table| {
        let peer_index = {
            let socket = match &table.entries[socket_index] {
                Some(s) => s,
                None => return EBADF,
            };
            match socket.peer_index {
                Some(pi) => pi,
                None => return EINVAL, // not connected
            }
        };

        let peer = match &mut table.entries[peer_index] {
            Some(p) => p,
            None => return EBADF,
        };

        // Write data into peer's receive buffer.
        let written = if !data_buf.is_empty() {
            peer.receive_buffer.write(&data_buf)
        } else {
            0
        };

        // Attach SCM_RIGHTS fds to the peer's ancillary queue.
        if !fds_to_pass.is_empty() {
            peer.ancillary_fds.push_back(fds_to_pass);
        }

        // Wake any blocked receivers, and pollers.
        if let Some(waiter_pid) = peer.receive_waiters.pop_front() {
            crate::scheduler::with_scheduler(|scheduler| {
                scheduler.unblock(waiter_pid);
            });
        }
        socket_changed(peer_index, POLLIN);

        written as i64
    })
}

/// sys_recvmsg(fd, msg_ptr, flags)
///
/// Receives data and optionally retrieves passed file descriptors.
pub unsafe fn sys_recvmsg(fd: i32, msg_ptr: u64, _flags: i32) -> i64 {
    use crate::systemcalls::{copy_from_user, copy_to_user, put_user, validate_user_pointer};
    const EBADF: i64 = -9;
    const EFAULT: i64 = -14;
    const ENOMEM: i64 = -12;

    let mut message_header = [0u8; MSGHDR_SIZE];
    if let Err(error) = copy_from_user(msg_ptr as *const u8, &mut message_header) {
        return error;
    }
    let controllen_ptr = (msg_ptr + 40) as *mut u64;

    // Parse msg_iov.
    let iov_ptr = read_u64_at(&message_header, 16);
    let iov_len = read_u64_at(&message_header, 24) as usize;

    let socket_index = match get_socket_table_index(fd) {
        Some(idx) => idx,
        None => return EBADF,
    };

    // Collect the user destinations before any data is consumed.
    let mut destinations: Vec<(u64, usize)> = Vec::new();
    let mut total_destination_length: usize = 0;
    if iov_len > 0 && iov_ptr != 0 {
        let iov_array = match copy_iovec_array_from_user(iov_ptr, iov_len) {
            Ok(array) => array,
            Err(error) => return error,
        };
        for i in 0..iov_len {
            let base = read_u64_at(&iov_array, i * IOVEC_SIZE);
            let len = read_u64_at(&iov_array, i * IOVEC_SIZE + 8) as usize;
            if len > 0 && base != 0 {
                if !validate_user_pointer(base, len) {
                    return EFAULT;
                }
                if destinations.try_reserve(1).is_err() {
                    return ENOMEM;
                }
                destinations.push((base, len));
                total_destination_length = total_destination_length.saturating_add(len);
            }
        }
    }

    // A read never returns more than SOCKET_BUFFER_SIZE bytes.
    let mut received = alloc::vec![0u8; total_destination_length.min(SOCKET_BUFFER_SIZE)];

    // Read data from socket's receive buffer into the kernel buffer.
    let mut peer_index = None;
    let bytes_read = with_socket_table(|table| -> i64 {
        let socket = match &mut table.entries[socket_index] {
            Some(s) => s,
            None => return EBADF,
        };
        peer_index = socket.peer_index;
        socket.receive_buffer.read(&mut received) as i64
    });
    if bytes_read > 0 {
        if let Some(peer) = peer_index {
            socket_changed(peer, POLLOUT);
        }
    }

    if bytes_read < 0 {
        return bytes_read; // error from inner closure
    }

    // Scatter the data over the iov entries in order.
    let mut remaining = &received[..bytes_read as usize];
    for &(base, len) in &destinations {
        if remaining.is_empty() {
            break;
        }
        let chunk_length = len.min(remaining.len());
        if let Err(error) = copy_to_user(base as *mut u8, &remaining[..chunk_length]) {
            return error;
        }
        remaining = &remaining[chunk_length..];
    }

    // Install any SCM_RIGHTS fds from the ancillary queue into the receiver's FdTable
    // and write them into msg_control.
    let control_ptr = read_u64_at(&message_header, 32);
    let control_len = read_u64_at(&message_header, 40) as usize;

    let ancillary_fds = with_socket_table(|table| -> Option<Vec<Arc<crate::fs::vfs::FileDescriptor>>> {
        let socket = table.entries[socket_index].as_mut()?;
        socket.ancillary_fds.pop_front()
    });

    if let Some(fds) = ancillary_fds {
        // Install fds into receiver's FdTable.
        let fd_table_arc = crate::scheduler::with_scheduler(|scheduler| {
            scheduler.current_process()
                .map(|p| alloc::sync::Arc::clone(&p.file_descriptor_table))
        });

        if let Some(arc) = fd_table_arc {
            let mut new_fds: Vec<i32> = Vec::with_capacity(fds.len());
            {
                let mut guard = arc.lock();
                for description in fds {
                    new_fds.push(guard.install_shared(description));
                }
            }

            // Write the cmsg header + fd array into msg_control if there's space.
            let needed = CMSGHDR_SIZE + new_fds.len() * 4;
            if control_ptr != 0 && control_len >= needed {
                if validate_user_pointer(control_ptr, needed) {
                    let mut control_message: Vec<u8> = Vec::with_capacity(needed);
                    control_message.extend_from_slice(&(needed as u64).to_ne_bytes()); // cmsg_len
                    control_message.extend_from_slice(&SOL_SOCKET.to_ne_bytes());      // cmsg_level
                    control_message.extend_from_slice(&SCM_RIGHTS.to_ne_bytes());      // cmsg_type
                    for new_fd in &new_fds {
                        control_message.extend_from_slice(&new_fd.to_ne_bytes());
                    }
                    if let Err(error) = copy_to_user(control_ptr as *mut u8, &control_message) {
                        return error;
                    }
                    // Update msg_controllen to actual bytes written.
                    if let Err(error) = put_user(controllen_ptr, needed as u64) {
                        return error;
                    }
                }
            } else if let Err(error) = put_user(controllen_ptr, 0u64) {
                // No space for ancillary data — controllen is set to 0.
                return error;
            }
        }
    } else if let Err(error) = put_user(controllen_ptr, 0u64) {
        // No ancillary data — controllen is cleared.
        return error;
    }

    bytes_read
}

/// `sizeof(struct msghdr)` on AArch64 Linux (layout above `sys_sendmsg`).
const MSGHDR_SIZE: usize = 56;
/// `sizeof(struct iovec)` = 16: `void *iov_base; size_t iov_len;`.
const IOVEC_SIZE: usize = 16;

fn read_u64_at(bytes: &[u8], offset: usize) -> u64 {
    u64::from_ne_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

fn read_i32_at(bytes: &[u8], offset: usize) -> i32 {
    i32::from_ne_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

/// Copy a user `struct iovec` array of `count` entries into a kernel buffer.
unsafe fn copy_iovec_array_from_user(iov_ptr: u64, count: usize) -> Result<Vec<u8>, i64> {
    const EFAULT: i64 = -14;
    let length = count.checked_mul(IOVEC_SIZE).ok_or(EFAULT)?;
    if !crate::systemcalls::validate_user_pointer(iov_ptr, length) {
        return Err(EFAULT);
    }
    crate::systemcalls::copy_bytes_from_user(iov_ptr as *const u8, length)
}
