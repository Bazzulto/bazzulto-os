# System calls

This folder is the kernel's front door for user programs. It turns a system call number and up to six register arguments into a call to one `sys_*` function, writes the result back into the caller's `x0`, and delivers pending signals before the return to user mode. The handlers check user pointers and translate between the Linux ABI that musl expects and the kernel's own subsystems. They do not implement files, sockets or memory themselves: those live in `fs`, `ipc`, [`memory`](../memory/README.md), [`scheduler`](../scheduler/README.md) and `permission`.

Read [ARCHITECTURE.md](../../../ARCHITECTURE.md) for the big picture and the [glossary](../../../docs/glossary.md) for terms such as vDSO, EL0 and errno. The first user program to make system calls is `bzinit`; see [What happens from power-on to the shell prompt](../../../docs/explanation/walkthroughs/boot-to-shell.md).

## Start reading here

1. `mod.rs` `dispatch`: the `match` from system call number to handler. Every call passes through it.
2. `mod.rs` `numbers`: the frozen system call numbers.
3. `mod.rs` `copy_from_user`, `copy_to_user`, `get_user`, `put_user`, `copy_path_from_user`: the only way a handler reads and writes user memory (paths go onto the heap, up to `PATH_MAX`). A fault in them returns `EFAULT` (`arch/arm64/user_access.rs`).
4. `io.rs` `sys_write`: a typical handler, and the place where the kernel mirrors fd 1 and fd 2 to the serial log as `[stdout]` and `[stderr]` lines (the regression suite reads them).

## How a system call enters the kernel

A C program calls `write(1, "hi", 2)`. musl does not execute `svc` itself: its patched `syscall_arch.h` (`userspace/libraries/libc/patches/musl/arch/aarch64/syscall_arch.h`) branches with `blr` to slot N of the vDSO page at `0x1000 + N * 8`. Each slot holds exactly `svc #N; ret`, so the system call number travels in the SVC immediate, not in a register.

```mermaid
sequenceDiagram
    participant musl as musl write()
    participant vdso as vDSO slot 1 (0x1008)
    participant vec as vectors.S __exception_sync_el0
    participant h as exception_handler_sync_el0
    participant d as dispatch
    participant s as sys_write
    musl->>vdso: blr x16 (x0..x5 = arguments)
    vdso->>vec: svc #1 (CPU enters EL1)
    vec->>vec: save ExceptionFrame + FP/SIMD state
    vec->>h: bl, x0 = frame
    h->>h: ESR class = SVC, svc_is_from_vdso(ELR)?
    h->>d: dispatch(frame, ESR & 0xFFFF)
    d->>s: sys_write(arg0, arg1, arg2)
    s-->>d: bytes written or -errno
    d->>d: frame.x[0] = result, deliver_pending_signals
    d-->>vec: return
    vec-->>vdso: restore, eret (to the ret after svc)
    vdso-->>musl: ret
```

Step by step:

1. **vDSO slot.** `vdso::generate_vdso_page` builds the page at compile time; `vdso_map_into_process` maps it into every process. See [vdso](../vdso/README.md).
2. **SVC.** The CPU switches to EL1 and jumps to `VBAR_EL1 + 0x400`. `ELR_EL1` holds the address after the `svc` (ARM ARM §D1.10.1, preferred return address), so `dispatch` never advances it.
3. **`vectors.S`.** `__exception_sync_el0` saves the `ExceptionFrame` and the FP/SIMD block on the process's kernel stack. See [arch](../arch/README.md).
4. **`exception_handler_sync_el0`** (`arch/arm64/exceptions/mod.rs`) checks that the `svc` lies inside the vDSO page (`vdso::svc_is_from_vdso`). A `svc` anywhere else kills the process with SIGSYS. Then it reads the number from `ESR_EL1.ISS[15:0]`.
5. **`dispatch`** reads `x0`-`x5` from the frame, calls the handler, stores the `i64` result in `frame.x[0]`, and calls `signals::deliver_pending_signals`. If the call returned `EINTR` only because the process was stopped and then continued, `dispatch` moves `ELR` back 4 bytes onto the `svc` and restores `x0`, so the call runs again (like Linux `ERESTARTSYS`). The same happens when a handler installed with `SA_RESTART` runs and the call is one Linux restarts (`restartable_with_sa_restart`: read, write, ioctl, open, wait, socket and message-queue calls; never poll, select, epoll_wait, nanosleep or futex): `deliver_pending_signals` points the context saved for `sigreturn` back at the `svc`, so the call runs again once the handler returns.
6. **Return.** `restore_exception_frame_el0` reloads the registers and executes `eret`; the `ret` in the vDSO slot returns to musl.

Return values follow Linux: a non-negative result, or a negated errno (`EINVAL` is `-22`). The constants are at the top of `mod.rs`.

## System call groups

| File | Numbers (examples) | What it covers |
|---|---|---|
| `process.rs` | `EXIT`, `SPAWN`, `WAIT`, `FORK`, `EXEC`, `GETPID`, `CLONE`, `GETTID` | Process lifecycle. Calls `Scheduler::fork`, `Scheduler::clone_thread` and `loader::load_elf`. Also `kill_current_process`. |
| `io.rs` | `WRITE`, `READ`, `OPEN`, `OPENAT`, `CLOSE`, `SEEK`, `PIPE`, `DUP`, `DUP2`, `CREAT`, `UNLINK`, `FSTAT`, `YIELD` | File descriptors and basic I/O through the VFS (`fs`). |
| `vfs.rs` | `CHDIR`, `GETCWD`, `MKDIR`, `MKDIRAT`, `RMDIR`, `RENAME`, `RENAMEAT`, `RENAMEAT2` (178: `RENAME_NOREPLACE`, `RENAME_EXCHANGE`), `GETDENTS64`, `TRUNCATE`, `FSYNC`, `SYNC`, `MKFIFO`, `MOUNT`, `UMASK` | Path and directory operations, and `copy_user_path_at` / `resolve_to_absolute_at`, which every path-taking call uses. |
| `memory.rs` | `MMAP`, `MUNMAP`, `MPROTECT` | User memory regions; see [memory](../memory/README.md). |
| `signals.rs` | `SIGACTION`, `KILL`, `SIGRETURN`, `SIGPROCMASK`, `SIGPENDING`, `SIGSUSPEND`, `SIGALTSTACK` | Signal state, plus `deliver_pending_signals`, which builds the user signal frame. |
| `time.rs` | `CLOCK_GETTIME`, `NANOSLEEP`, `GETTIMEOFDAY` | Clocks and sleeping. |
| `scheduler.rs` | `NICE`, `GETPRIORITY`, `SETRLIMIT`, `SETPGID`, `SETSID`, `TCGETPGRP`, `TCSETPGRP` | Priorities, limits, process groups, sessions and the terminal's foreground group (`terminal_foreground_pgid`, `terminal_read_check`). |
| `terminal.rs` | `IOCTL`, `TCGETATTR`, `TCSETATTR` | Terminal control. |
| `threads.rs` | `FUTEX`, `EPOLL_CREATE1`, `EPOLL_CTL`, `EPOLL_WAIT`, `EPOLL_PWAIT` (179), `SET_TLS`, `FRAMEBUFFER_MAP` | Futexes, epoll, thread pointer, framebuffer mapping. |
| `multiplexing.rs` | `POLL`, `SELECT`, `PPOLL`, `PSELECT6` (176-177) | Waiting on several descriptors: scan with `fs::poll::descriptor_events`, sleep with `fs::poll::wait_for_change` (`wait_for_ready`, shared with `EPOLL_WAIT`). `ppoll` and `pselect6` take a `timespec` and a temporary signal mask. |
| `identity.rs` | `GETUID`, `SETUID`, `SETREUID`, `SETGROUPS`, `CHMOD`, `CHOWN`, `UTIMENSAT` | User and group IDs, ownership, permissions. |
| `system.rs` | `UNAME`, `SYSINFO`, `GETRUSAGE`, `PRCTL`, `ALARM`, `GETRANDOM`, `SETHOSTNAME`, `MACHINE_REBOOT` | System information and machine control. |
| `bpm.rs` | `BPM_REGISTER`, `BPM_READ_REQUEST`, `BPM_RESPOND` | The channel between the kernel and `permissiond` for the Binary Permission Model. |
| `posix_abi.rs` | `SET_TID_ADDRESS` (115) to `GETITIMER` (161), `FACCESSAT`, `LINKAT`, `SYMLINKAT` (173-175) | Linux-compatible calls musl needs: `fstatat`, `unlinkat`, `faccessat`, `readlinkat`, `brk`, `fcntl`, `readv`, `statx`, `waitid`, POSIX timers, and more. |
| `crate::ipc` (outside this folder) | `SEM_*`, `SOCKET`..`SOCKETPAIR`, `MQ_*`, `SENDMSG`, `RECVMSG` | Semaphores, Unix domain sockets and message queues; `dispatch` calls `ipc::sem`, `ipc::socket` and `ipc::mqueue` directly. |

Any number without an arm returns `ENOSYS`. The last vDSO slot (447) is never assigned: musl sends the Linux calls Bazzulto lacks there (see `vdso::VDSO_SLOT_COUNT`).

## Paths and directory descriptors

Every call that takes a path starts with `vfs::copy_user_path_at(dirfd, path)`: copy the string from user memory, decode it (`decode_name_bytes`), and make it absolute with `resolve_to_absolute_at`. The `*at` calls pass their `dirfd`; the older calls (`open`, `mkdir`, `unlink`, `rename`, `chmod`, `access`, `readlink`, `symlink`, `link`, ...) share the same handler and pass `AT_FDCWD`. The mount table then walks the absolute path from `/` (`fs/mount.rs`).

```mermaid
flowchart TD
    A["path from user memory"] --> B{"empty?"}
    B -- yes --> E1["ENOENT (fstatat/statx with AT_EMPTY_PATH: the fd itself)"]
    B -- no --> C{"starts with / ?"}
    C -- yes --> F["path as written; dirfd ignored"]
    C -- no --> D{"dirfd"}
    D -- AT_FDCWD --> G["Process::cwd_path + / + path"]
    D -- "open directory" --> H["InoFile::directory_path + / + path"]
    D -- "not open" --> E2["EBADF"]
    D -- "file, pipe, socket" --> E3["ENOTDIR"]
    F --> R["every component but the last made canonical, then vfs_resolve* from /"]
    G --> R
    H --> R
```

A directory descriptor is named by the canonical path `open` recorded in it, which `rename` keeps current, the same path `fchdir` uses. The kernel never walks a relative path from the directory's inode: such a walk would not enter a volume mounted below the directory (`/home/user`) and could not climb out of its own volume with `..`.

Flags: `AT_SYMLINK_NOFOLLOW` (fstatat, statx, fchownat, fchmodat, utimensat, faccessat), `AT_REMOVEDIR` (unlinkat), `AT_SYMLINK_FOLLOW` (linkat; plain `link` follows), `AT_EMPTY_PATH` (fstatat, statx), `AT_EACCESS` (faccessat). Any other flag is `EINVAL`, except in fstatat and statx, which ignore it.

`access` and `faccessat` check the requested `R_OK`/`W_OK`/`X_OK` against the file's mode with the real user and group ids (the effective ones with `AT_EACCESS`), through `fs::vfs_check_access`: root may read and write anything, execute a file with any execute bit, and search any directory. `F_OK` only asks whether the path resolves.

## Who calls it, and what it calls

- Called by: `exception_handler_sync_el0` (`dispatch`), `exception_handler_irq_el0` (`deliver_pending_signals`), the fault paths in `arch` (`kill_current_process`), and `drivers/tty.rs` (`terminal_foreground_pgid`, `terminal_read_check`).
- Calls: `scheduler::with_scheduler` for process state, `memory` for mappings, `loader` for `exec` and `spawn`, `fs` for every path and descriptor, `ipc`, `permission`, and `drivers` (UART, display).

## Contracts

These repeat the invariants in [CLAUDE.md, "Contracts that are easy to break"](../../../CLAUDE.md#contracts-that-are-easy-to-break).

- **The ABI is frozen.** Assigned numbers (0-179) never change, and new calls take the next free number. `vdso/abi_verify.rs` fails the build if a constant in `numbers` is renumbered. Adding a call means: a constant in `numbers`, an `abi_frozen!` line, an arm in `dispatch`, and enough `VDSO_SLOT_COUNT`.
- **I/O on a descriptor never holds the descriptor table.** Take the open file description with `current_file(fd)` (or `get_shared` under a short lock), then do the I/O with no lock held: it may sleep, and a sibling thread spinning on the table lock with IRQs masked would stop the CPU (bz-7fk). Drop a description taken out of the table (`close`, `close_all`, `close_on_exec`) after unlocking.
- **IRQs are masked during a system call.** `dispatch` runs with `PSTATE.I = 1` from exception entry. A handler that blocks calls into the scheduler, which switches to another process.
- **Do not touch user memory inside `with_scheduler`.** A user page may be demand-paged or copy-on-write; the fault handler serves it only when the scheduler lock is free. Copy into a kernel buffer first, then take the lock.
- **Threads share an address space.** Look up page tables and `mmap_regions` through `Scheduler::current_address_space` / `current_address_space_mut`, never `current_process`.
- **Blocking calls must be interruptible.** A new blocking call must check `Process::has_actionable_signal` and return `EINTR`; otherwise the process cannot be stopped or killed while it waits. `dispatch` restarts it when the process was only stopped.
- **Wait status is POSIX-encoded.** Exit code in bits 15:8, death by signal N as N in bits 6:0. The kernel stores death by signal as exit code `-N`.
- **Signal masks are shifted at this boundary.** The kernel keeps signal `n` in bit `n`; user `sigset_t` keeps it in bit `n-1` (see `sys_sigprocmask`).
- **New files belong to their creator.** After `create` or `mkdir`, call `give_to_current_process`; check the parent with `current_process_may` first.
- **`open` takes four arguments** in the kernel ABI (`name`, an unused length, `flags`, `mode`); BSL `raw_open` fills in the unused one.
- **User memory only through the copy helpers.** `validate_user_pointer` rejects null and kernel addresses, but cannot know whether a page is mapped (another thread may unmap it at any time). So handlers never build a slice from a user pointer or dereference it: they copy into a kernel buffer with `copy_from_user` / `get_user` / `copy_bytes_from_user`, and copy results out with `copy_to_user` / `put_user`. Those use the two instructions in `arch/arm64/user_access.rs`; a demand-paged or copy-on-write page is served, an unusable one makes the helper return `EFAULT`. A dereference anywhere else halts the kernel on a bad pointer.

## Files

| File | Role |
|---|---|
| [`mod.rs`](mod.rs) | `numbers`, `dispatch`, errno constants, user-memory helpers, futex and shared-region tables. |
| [`process.rs`](process.rs) | exit, fork, exec, spawn, wait, clone, `kill_current_process`. |
| [`io.rs`](io.rs) | read, write, open, close, pipes, dup, stat. |
| [`vfs.rs`](vfs.rs) | Directory and path calls, mount. |
| [`memory.rs`](memory.rs) | mmap, munmap, mprotect. |
| [`signals.rs`](signals.rs) | Signal calls and `deliver_pending_signals`. |
| [`time.rs`](time.rs) | Clocks and nanosleep. |
| [`scheduler.rs`](scheduler.rs) | Priority, limits, process groups, sessions, foreground group. |
| [`terminal.rs`](terminal.rs) | ioctl and termios. |
| [`threads.rs`](threads.rs) | futex, epoll, TLS, framebuffer. |
| [`multiplexing.rs`](multiplexing.rs) | poll, ppoll, select, pselect6, and the wait loop epoll shares. |
| [`identity.rs`](identity.rs) | UIDs, GIDs, ownership, permissions, timestamps. |
| [`system.rs`](system.rs) | uname, sysinfo, rusage, alarm, reboot. |
| [`bpm.rs`](bpm.rs) | Binary Permission Model channel to `permissiond`. |
| [`posix_abi.rs`](posix_abi.rs) | Linux-compatible calls 115-161 and 173-175. |

## Limitations

- Limitation: read-only mounts are not modelled, so `access(W_OK)` never answers `EROFS`.
- Limitation: no `SA_SIGINFO`, and `sa_mask` is ignored (bz-23t).
- Limitation: `FUTEX_WAIT` ignores its timeout, and `fork`/`exec` from a thread that is not the leader are not supported (bz-avx).
- Limitation: file-backed `MAP_SHARED` behaves like `MAP_PRIVATE` (bz-6mm).
- Not implemented: POSIX timers (`sys_timer_create` and friends return `ENOSYS`), `clock_settime` (`EPERM`), and the `ITIMER_VIRTUAL` / `ITIMER_PROF` interval timers.
- More gaps are listed in [`docs/debt/`](../../../docs/debt/README.md), mainly `kernel-scheduler-signals.md`, `kernel-memory.md` and `filesystems.md`.
