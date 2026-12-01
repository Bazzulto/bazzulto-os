# Inter-process communication (IPC)

Three POSIX IPC mechanisms: named semaphores (`sem.rs`), Unix domain sockets (`socket.rs`) and message queues (`mqueue.rs`).
Each keeps its objects in a fixed-size global table and hands the process a file descriptor whose inode (`SemaphoreInode`, `SocketInode`, `MqueueInode`) carries the table index.
Each file also contains its own `sys_*` handlers, called straight from the syscall dispatcher.
Pipes, FIFOs and epoll are not here; they are file-system objects in [`../fs/`](../fs/README.md).
The kernel-to-`permissiond` channel is not here either; it is in [`../permission/`](../permission/README.md).

Background: [`ARCHITECTURE.md`](../../../ARCHITECTURE.md) and [`docs/glossary.md`](../../../docs/glossary.md) (file descriptor, SCM_RIGHTS, ref-count).

## Start reading here

1. `kernel/src/ipc/sem.rs` `sys_sem_open` and `sys_sem_wait`: the smallest of the three and the pattern the others copy: look up or create a table slot, install an `InoFile` descriptor, block with `Scheduler::block_current`, wake with `Scheduler::unblock`.
2. `kernel/src/ipc/socket.rs` struct `UnixSocket` and `sys_connect`: the socket state machine and how a client finds a listener through the VFS.
3. `kernel/src/ipc/socket.rs` `sys_sendmsg` / `sys_recvmsg`: passing file descriptors (`SCM_RIGHTS`).
4. `kernel/src/ipc/mqueue.rs` `sys_mq_send` / `sys_mq_receive`: priority-ordered messages.

## How a descriptor finds its object

```mermaid
flowchart LR
    FD["fd in FileDescriptorTable"] --> INO["FileDescriptor::InoFile"]
    INO --> IDX["Inode::ipc_table_index()<br/>(kind, index)"]
    IDX -->|"kind 1"| SEM["SemaphoreTable"]
    IDX -->|"kind 2"| SOCK["SocketTable"]
    IDX -->|"kind 3"| MQ["MessageQueueTable"]
```

`Inode::ipc_table_index` returns `(1, i)` for a semaphore, `(2, i)` for a socket and `(3, i)` for a message queue.
Each handler checks the kind before it uses the index.

Names:
- Every blocking wait (`sys_sem_wait`, `sys_mq_send`, `sys_mq_receive`, `sys_accept`, socket receive) first checks `Process::has_actionable_signal()` and returns `EINTR` instead of blocking (the "Blocking calls return EINTR" contract in CLAUDE.md). A signal wakes a blocked process too, so after waking each one takes its PID out of the waiter queue: a stale PID would let a later post or send wake a process blocked somewhere else. `sys_sem_wait` tells the two wake-ups apart by whether `sem_post` already dequeued it (and so handed it the token).
- A socket's slot is freed when its last descriptor is closed (`impl Drop for SocketInode`): the peer reads end of file, queued but unaccepted connections are closed too, and a name bound to it then refuses connections. The name `bind` leaves in a tmpfs directory (`/run`) is a separate, non-owning `SocketInode` that also checks the slot still holds the same socket, so a reused slot is never reached through an old name; it keeps the mode and owner `bind`, `chmod` and `chown` give it, which `connect` checks.
- Semaphores and message queues are named by a string such as `/mysem`, matched inside their own table. They are not files in the VFS.
- Sockets answer `poll` (`SocketInode::poll_events`, after Linux `unix_poll`): a listener is readable while a connection waits to be accepted; a connected socket is readable while bytes wait or once the peer is gone (then also `POLLHUP`), and writable while the peer's buffer has room. Every send, receive, connect, shutdown and close announces the change on the `Readiness` of the socket it affects (`SOCKET_READINESS`, one per table slot, see `fs/poll.rs`): a send on the peer's input side, a receive on the peer's output side, a connect on the listener's input side, a close on both sides of the peer. Only the pollers of that socket wake. `socket` and `socketpair` honour `SOCK_CLOEXEC` and `SOCK_NONBLOCK`.
- Descriptors passed with `SCM_RIGHTS` are the sender's open file descriptions (shared, as `dup` shares them), not copies.
- A socket is named by a path, taken relative to the working directory. `sys_bind` creates the name with `systemcalls::make_special_node` (permission check, owner, umask), which links its `SocketInode` into the parent directory; `sys_connect` resolves the path, requires write permission on the socket file (`EACCES` otherwise, as Linux unix(7); this is what makes bzinit's 0600 control socket root-only) and reads the index back with `ipc_table_index`. On Btrfs the disk keeps an `S_IFSOCK` inode and the socket remembers it (`bound_identity`); a lookup returns `BoundSocketInode`, which finds the socket by that inode, or none once it is closed (`ECONNREFUSED`).

## Who calls it, and what it calls

- Callers: the dispatcher in `kernel/src/systemcalls/mod.rs` (`SEM_OPEN` ... `SEM_GETVALUE`, `SOCKET` ... `SOCKETPAIR`, `MQ_OPEN` ... `MQ_GETATTR`, `SENDMSG`, `RECVMSG`), and `read`/`write` on a socket fd through `SocketInode::read_at` / `write_at`.
- Callees: the scheduler (`current_process`, `current_pid`, `block_current`, `unblock`), the VFS (`vfs_resolve`, `vfs_resolve_parent`, `link_child`), and the current process's `FileDescriptorTable`.

## Contracts

- **Single core, IRQs masked.** Every table is a global `UnsafeCell` reached through `with_semaphore_table`, `with_socket_table` or the message queue equivalent; callers must keep IRQs masked.
- **Hand-off wake-up.** `sem_post` gives the token directly to the first waiter instead of incrementing the value, so a woken `sem_wait` returns 0 without re-checking.
- **Object lifetime.** For semaphores and message queues, `close` drops a reference and `unlink` marks the object for destruction, which happens when the last reference goes.
- **User pointers** are only read and written through `crate::systemcalls::copy_from_user`, `copy_to_user`, `get_user`, `put_user` and the string helpers, so a bad pointer gives `EFAULT` (see the [arch README](../arch/README.md)). Do not touch user memory inside `with_scheduler`.

## Files

| File | Role |
|---|---|
| `mod.rs` | Module list. |
| `sem.rs` | Named semaphores: table of 32 (`SEMAPHORE_TABLE_SIZE`), FIFO waiter queue, `sys_sem_*`. |
| `socket.rs` | `AF_UNIX` `SOCK_STREAM` and `SOCK_DGRAM`: table of 64 (`SOCKET_TABLE_SIZE`), 64 KiB receive buffers, backlog of 8, `SCM_RIGHTS` (up to `SCM_MAX_FD` = 253 fds per message). |
| `mqueue.rs` | Message queues: table of 16, 16 messages of up to 1024 bytes by default, highest priority first, FIFO within a priority. |

## Limitations

- Limitation: all limits are compile-time constants; there is no `sysconf` or `/proc` tunable.
- Not implemented: `AF_INET` and any network stack; System V IPC.
