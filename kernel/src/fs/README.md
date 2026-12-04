# File systems (VFS)

This folder holds the Virtual File System (VFS) and every file system the kernel can mount.
The VFS is the layer that turns a path such as `/system/bin/sh` into an object the kernel can read and write, without the caller knowing which file system holds it.
It owns the `Inode` trait, the mount table, path resolution and the per-process table of open files.
It does not decide who may open what: POSIX permission checks live in `kernel/src/systemcalls/mod.rs` (`current_process_may`), and the Binary Permission Model lives in [`../permission/`](../permission/README.md).
It does not talk to hardware: disks are reached through the `BlockDevice` trait in [`../hal/`](../hal/README.md).

New here? Read the root [`ARCHITECTURE.md`](../../../ARCHITECTURE.md) first.
Terms such as *inode* and *mount point* are defined in [`docs/glossary.md`](../../../docs/glossary.md).
The boot order that creates the mounts below is told step by step in [`boot-to-shell.md`](../../../docs/explanation/walkthroughs/boot-to-shell.md).

## Start reading here

1. `kernel/src/fs/inode.rs` trait `Inode`: every file, directory, device, pipe and socket is an `Arc<dyn Inode>`. Read the method list once; the rest of the folder implements it.
2. `kernel/src/fs/mount.rs` `vfs_init`, then `MountTable::mount` and `MountTable::walk_components`: how the tree of mounts is built at boot and how a path is walked to an inode.
3. `kernel/src/fs/vfs.rs` enum `FileDescriptor` and struct `FileDescriptorTable`: what an open file description is, how descriptors share it through an `Arc`, and how `read`/`write` are routed to an inode, a pipe or the terminal.
4. `kernel/src/fs/poll.rs`: when an open file is ready (`descriptor_events`, `Inode::poll_events`) and how `poll`, `select` and `epoll_wait` sleep until it is.
5. `kernel/src/fs/tmpfs.rs` `TmpfsDir`: the simplest complete `Inode` implementation (about 300 lines). Read it before [`btrfs/`](btrfs/README.md).

## What a path lookup looks like

```mermaid
flowchart LR
    A["sys_open (systemcalls/io.rs)"] --> B["vfs_resolve (mount.rs)"]
    B --> C["MountTable::walk_components<br/>from the root of /"]
    C --> D["per component: a mount on the path so far?<br/>then its root"]
    D --> E["otherwise Inode::lookup; .. pops the stack"]
    E --> F["symlink target pushed in its place<br/>(at most 40 per path)"]
    F --> G["FileDescriptor::InoFile<br/>installed in FileDescriptorTable"]
```

Concrete example: opening `/home/user/notes.txt` after boot.
The mount table holds `/home/user` (Btrfs, `disk2.img`), `/proc`, `/dev`, `/run`, `/tmp` and `/` (Btrfs, `disk.img`).
The walk starts at the root of `/`, looks up `home` there, then finds that `/home/user` is a mount point and continues in the root of that Btrfs volume instead of the `user` directory of `disk.img`.
`notes.txt` is looked up with `Inode::lookup` on that root. `/home/user/../user/notes.txt` reaches the same file: `..` pops back to `/home` of the root volume.

## Mount table at boot

`vfs_init` (`mount.rs`) runs once from `kernel_main` (`kernel/src/main.rs`) and creates:

| Mount point | File system | Created by |
|---|---|---|
| `/` | tmpfs, with `tmp`, `mnt`, `bin`, `etc` | `vfs_init` |
| `/dev` | devfs (a `TmpfsDir` holding `null`, `zero`, `urandom`, `tty`) | `vfs_init` via `devfs_create` |
| `/proc` | procfs (`ProcfsRootInode`) | `vfs_init` |
| `/run` | tmpfs, mode 0755, owned by root: runtime sockets and state (`/run/bzinit.sock`), empty at every boot (FHS 3.0 §3.15) | `vfs_init` |
| `/tmp` | tmpfs, mode 1777, owned by root: temporary files any user may create, empty at every boot (FHS 3.0 §3.18); `sh` sets `TMPDIR` to it | `vfs_init` |

Then `kernel_main` scans every disk with `fs::partition::enumerate_partitions` and mounts:

| Mount point | File system | Rule |
|---|---|---|
| `/` | Btrfs | label matches `root=` on the Limine command line, or `BAZZULTO` when `root=` is absent or is a `UUID=` |
| `/` | FAT32 | fallback when no Btrfs root was found |
| `/home/user` | Btrfs | first Btrfs volume whose label is not `BAZZULTO` |
| `/mnt/disk<letter><n>` | BAFS | any partition that passes `bafs_probe` |

Mounting a new `/` replaces the boot tmpfs entry (`MountTable::mount` drops an entry with the same prefix).
`/dev`, `/proc`, `/run` and `/tmp` survive because they are separate mounts.
Later mounts come from userspace: `bzinit` calls `sys_mount` (`kernel/src/systemcalls/vfs.rs`), which accepts only `fat32` and `bafs`.

## File systems in this folder

| Name | Where | Backing store | State |
|---|---|---|---|
| Btrfs | [`btrfs/`](btrfs/README.md) | disk, copy-on-write B-trees | Read-write. Root `/` and `/home/user`. |
| FAT32 | `fat32.rs` | disk | Read-write, long file names. Fallback root; extra partitions via `sys_mount`. |
| tmpfs | `tmpfs.rs` | kernel heap | Read-write. Boot root, the `/dev` directory, `/run` and `/tmp`. A FIFO or socket in it is the in-memory object itself (`FifoInode`, `SocketInode`), which keeps a socket's mode and owner. |
| ramfs | `ramfs.rs` | static byte slices in the kernel image | Read-only flat table. `ramfs_find` is still consulted by `sys_open` and `sys_exec`, but nothing calls `ramfs_register_file`, so it is always empty. |
| devfs | `devfs.rs` | none | `/dev/null`, `/dev/zero`, `/dev/urandom`, `/dev/tty`. `/dev/ptmx` and `/dev/pts/N` are special-cased by name in `sys_open`, not entries here. |
| procfs | `procfs.rs` | none, text built on open | `/proc/self`, `/proc/<pid>/{comm,status,maps}` (`status` also has `PollWakeups`, how often the task came back from a sleep in `poll`, `select`, `epoll_wait` or a terminal read), `/proc/meminfo`, `/proc/cpuinfo`, `/proc/uptime`, `/proc/btrfs` (per Btrfs volume: `commit=`, commits since mount, `dirty`). A second entry point, `procfs_open`, serves `//proc:` scheme paths as a `FileDescriptor::ProcFile`. |
| pipe | `pipe.rs` | 64 KiB ring buffer | Anonymous pipes from `sys_pipe` / `sys_pipe2`. Not an `Inode`: a `FileDescriptor::Pipe(PipeHandle)`. Every write is numbered from one counter shared by all pipes (`WriteRecord`), so a reader of two pipes can take their bytes in write order (`oldest_unread_write`, ioctl `BZ_PIPE_OLDEST_WRITE`; bzdisplayd's stdout and stderr pipes). |
| FIFO | `fifo.rs` | 4 KiB ring buffer | Named pipes from `sys_mkfifo`. In tmpfs the `FifoInode` is the directory entry, so every opener shares one buffer. On Btrfs the disk keeps an `S_IFIFO` inode, and a lookup returns `FifoInode::attached`, the buffer registered for that inode. |
| epoll | `epoll.rs` | none | `EpollInstance` from `sys_epoll_create1`. Level-triggered; its readiness and its wait are those of `poll.rs`. |
| BAFS | `bafs_driver.rs`, `bafs/` (git submodule) | disk | Compiled in and probed at boot, but no shipped disk image uses it. `bafs_driver.rs` adapts the kernel `BlockDevice` to the crate's own trait. |
| exFAT | `exFAT/` | none | Stub: an empty directory with a `.gitkeep`. No code. |
| ext4 | `ext4/` | none | Stub: an empty directory with a `.gitkeep`. No code. |

IPC objects (semaphores, sockets, message queues) are also `Inode`s; they live in [`../ipc/`](../ipc/README.md).

Named FIFOs and sockets are made by `systemcalls::make_special_node`, which links the in-memory object with `Inode::link_child`. A tmpfs directory stores the object itself. A Btrfs directory cannot store memory, so `BtrfsInode::link_child` writes an inode of the object's type (`S_IFIFO`, `S_IFSOCK`, owned by the caller) and `BtrfsInode::lookup` turns it back into the object: the FIFO buffer registered for that inode, or `ipc::socket::BoundSocketInode`, which finds the socket bound to it. The name outlives the object, as on Linux: after a reboot a FIFO opens a fresh buffer and a socket refuses connections.
Terminal devices (`PtyMasterInode`, `PtySlaveInode`) live in [`../drivers/`](../drivers/README.md).

## Who calls it, and what it calls

```mermaid
flowchart TB
    SC["systemcalls/io.rs, vfs.rs, posix_abi.rs"] --> VFS["fs: mount.rs, vfs.rs, inode.rs"]
    LD["loader::spawn_from_vfs"] --> VFS
    MAIN["kernel_main (main.rs)"] -->|"vfs_init, vfs_mount"| VFS
    VFS --> FS["btrfs, fat32, tmpfs, devfs, procfs, ..."]
    FS -->|"BlockDevice::read_sectors / write_sectors"| HAL["hal/disk.rs"]
    VFS -->|"tty_read_bytes"| TTY["drivers/tty.rs"]
    VFS -->|"block_current, has_actionable_signal"| SCHED["scheduler"]
```

- Callers: the syscall layer (`sys_open`, `sys_read`, `sys_write`, `sys_mkdir`, `sys_rename`, `sys_mount`, `sys_getmounts`), the ELF loader (`loader::spawn_from_vfs`), and `kernel_main` at boot.
- Callees: `hal::disk::BlockDevice` for disk I/O, `drivers::tty` for the terminal, and the scheduler to block a reader or writer of a pipe.

## Contracts

- **The descriptor table lock is never held across I/O.** `FileDescriptorTable` is a spinlock shared by a process's threads; a slot holds an `Arc<FileDescriptor>`, the open file description (Linux `struct file`), shared by `dup`, `fork` and SCM_RIGHTS. A system call takes its own reference with `get_shared` (`systemcalls::current_file`), releases the lock and only then reads, writes, stats or waits, any of which may sleep (bz-7fk). A description closed by another thread meanwhile lives until that call drops it; `close` drops it after unlocking, because a last close wakes the other end of a pipe or socket.
- **Producers announce readiness.** Every file whose reads or writes can block has a `poll::Readiness` that does not move (in the pipe buffer, the FIFO inode, or a static table for sockets, PTYs and the terminal), returns it from `Inode::readiness` and answers `Inode::poll_events`. Code that makes such a file readable or writable, or closes an end, calls `Readiness::changed(POLLIN)` for its input side or `changed(POLLOUT)` for its output side. Only the pollers that watch that file wake (`poll`, `select`, `epoll_wait`, terminal reads); a file that announces nothing must return `None`, and its pollers then wake on any announcement. See `poll.rs` for the wait itself and `epoll.rs` for the edge-triggered reports built on the two counts.
- **Blocking pipe and FIFO calls give way to signals.** A read or write that waits on a pipe or a FIFO checks `has_actionable_signal` under the scheduler lock before it blocks and after every wake-up, and returns EINTR (or the bytes it already moved). `dispatch` runs it again after a handler installed with `SA_RESTART`, or after a stop and continue.
- **Single core, IRQs off.** Most structures here (`MountTable`, `TmpfsDir`, `PipeBuffer`) use `UnsafeCell` and are marked `Sync` on the promise that the caller runs with interrupts masked on one core. The `vfs_*` functions are `unsafe` for this reason. Btrfs, FAT32 and BAFS volumes are the exception: they sit behind a sleeping `sync::Mutex`, because their operations hold the volume across disk I/O, and disk I/O sleeps. So never call an inode method inside `with_scheduler`: take `stat()` and the rest before it.
- **New files belong to their creator.** After `Inode::create` or `Inode::mkdir`, the syscall must call `give_to_current_process` (`kernel/src/systemcalls/mod.rs`). Before creating, check the parent directory with `current_process_may`.
- **Only absolute paths are resolved.** `vfs_resolve`, `vfs_resolve_no_follow` and `vfs_resolve_parent` walk an absolute path one component at a time from the root of `/` (`MountTable::walk_components`), and at each step switch to the root of a volume mounted on the path walked so far. The working directory is the string `Process::cwd_path`; a system call puts a relative path after it with `resolve_to_absolute` (`kernel/src/systemcalls/vfs.rs`), which also makes every component but the last canonical. There is no working-directory inode on purpose: a walk from an inode does not know which mount it is in, so `cd user` from `/home` used to land in the root volume's empty directory under the `/home/user` mount, where `mkdir a` (resolved by path) and `cd a` (resolved from the inode) disagreed.
- **`..` is physical and checked.** Every component before a `..` must exist and be a directory (`ENOENT`, `ENOTDIR`), and `..` goes to the parent of the directory really reached: the walk keeps the stack of directories it entered and pops it. After a symbolic link to a directory that is the parent of the target; at the root of a mounted volume it is the directory that holds the mount point. A symbolic link's target is pushed in place of the link, so `..` in a relative target works too. Nothing folds `..` as text.
- **Paths of directories.** `chdir` stores the canonical path the walk produced (so `cd link; pwd` shows the target's path). `open` of a directory records its canonical path in the descriptor (`FileDescriptor::InoFile::directory_path`) for `fchdir` and for the `*at` system calls, which put a relative path after it (`systemcalls::vfs::resolve_to_absolute_at`). `rename` of a directory rewrites both, in every process (`follow_renamed_directories`, which also handles the two directories of a `RENAME_EXCHANGE`), so they follow the directory as POSIX requires. Before any of that, `sys_rename` refuses (EINVAL) to move a directory below itself or to exchange it with something inside it, by comparing the canonical paths, whatever the filesystem; tmpfs has no check of its own.
- **Path resolution follows a final symlink.** Use `vfs_resolve_no_follow` for `lstat`, `readlink` and `rename`.
- **`FsError` becomes errno only at the syscall boundary**, through `FsError::to_errno`.
- **Kernel-exec-only paths.** `vfs_mark_kernel_exec_only` records a path that `sys_exec` must refuse; boot marks `/system/bin/bzinit`. See [`docs/specs/binary-permission-model.md`](../../../docs/specs/binary-permission-model.md).
- **Names are bytes.** `name_bytes.rs` maps bytes that are not UTF-8 into private-use code points, so a `&str` name round-trips to the exact bytes on disk (`decode_name_bytes`, `encode_name_text`).

## Files

| File | Role |
|---|---|
| `mod.rs` | Module list and re-exports (`vfs_resolve`, `Inode`, `FsError`, ...). |
| `inode.rs` | `Inode` trait, `InodeType`, `InodeStat`, `FsError`, `vfs_check_access`, and the wrappers `SymlinkInode`, `KernelExecOnlyInode`, `AppendInode`. |
| `mount.rs` | `MountTable`, `vfs_init`, `vfs_mount`, `vfs_resolve`, `vfs_resolve_no_follow`, `vfs_resolve_parent`, symlink following. |
| `vfs.rs` | `FileDescriptor` (an open file description), `FileOffset`, `FileDescriptorTable` (descriptor numbers to shared descriptions). |
| `poll.rs` | Readiness of an open file, the readiness sequence and the sleep of `poll`, `select`, `epoll_wait`. |
| `partition.rs` | MBR and GPT parsing (their LBAs are in the device's logical blocks and are scaled to 512-byte sectors); `Partition::mount_path` and `Partition::device_path` naming. |
| `name_bytes.rs` | Lossless byte-string names. Also compiled into the BSL. |
| `tmpfs.rs`, `ramfs.rs`, `devfs.rs`, `procfs.rs` | In-memory and virtual file systems. |
| `pipe.rs`, `fifo.rs`, `epoll.rs` | Pipes, named pipes, epoll. |
| `fat32.rs` | FAT32 driver. |
| `bafs_driver.rs` | Adapter from the kernel VFS to the BAFS crate in `bafs/`. |
| `btrfs/` | Btrfs driver. See [`btrfs/README.md`](btrfs/README.md). |

## Limitations

- Limitation: a mount point is matched by its canonical path, so a volume mounted on a path that goes through a symbolic link is not entered.
- Limitation: `fchdir` to a directory removed after it was opened sets the working directory to its last path; relative paths then fail with `ENOENT`.
- Limitation: a read of `/dev/tty` interrupted by a signal returns 0 bytes instead of `EINTR`, because `FsError` has no "interrupted" variant (`DevTty::read_at`).
- Limitation: ramfs is dead weight: nothing registers files in it.
- Not implemented: exFAT and ext4 (empty directories).
