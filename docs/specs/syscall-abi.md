# System call ABI

This spec is the contract between a user program and the kernel for making a system call on AArch64. A program never executes `svc` itself. It branches to slot N of the vDSO (virtual dynamic shared object), a read-only code page the kernel maps at `0x1000`, and slot N executes `svc #N; ret`. The kernel takes the system call number from the SVC immediate, runs the handler, and returns the result in `x0`. An `svc` anywhere outside the vDSO page kills the process with SIGSYS. This spec describes the working tree as of 2026-11-28, which includes uncommitted changes that remove the old `x8` fallback.

Start reading at `kernel/src/arch/arm64/exceptions/mod.rs` `exception_handler_sync_el0` (the `ec::SVC_AARCH64` arm). It checks where the `svc` came from and passes the number to `kernel/src/systemcalls/mod.rs` `dispatch`.

## Source of truth

| What | Where |
|---|---|
| Number to handler | `kernel/src/systemcalls/mod.rs` `numbers` and `dispatch` |
| Where the number comes from, the vDSO check | `kernel/src/arch/arm64/exceptions/mod.rs` `exception_handler_sync_el0` |
| vDSO page contents and addresses | `kernel/src/vdso/mod.rs` `generate_vdso_page`, `VDSO_BASE_VA`, `VDSO_DATA_VA`, `VDSO_SLOT_COUNT`, `VDSO_SLOT_SIZE`, `svc_is_from_vdso`, `SIGRETURN_TRAMPOLINE_VA` |
| Frozen numbers | `kernel/src/vdso/abi_verify.rs` `abi_frozen!` |
| Error values | the `E*` constants at the top of `kernel/src/systemcalls/mod.rs` |
| musl side | `userspace/libraries/libc/patches/musl/arch/aarch64/syscall_arch.h`, `.../arch/aarch64/bits/syscall.h.in`, `.../src/**/aarch64/*.s` |
| BSL side | `userspace/libraries/bsl/Bazzulto.System/src/vdso.rs`, `.../src/raw.rs` `vdso_call!`; C: `userspace/libraries/libbsl/libbsl.c` |

## Example

`write(1, "hi", 2)` in C:

```text
musl __syscall3(1, 1, buf, 2)
  x0 = 1, x1 = buf, x2 = 2
  x16 = 0x1000 + 1 * 8 = 0x1008
  blr x16                       ; x30 = return address
0x1008: svc #1                  ; ESR_EL1.ISS[15:0] = 1
        -> exception_handler_sync_el0 -> dispatch(frame, 1) -> sys_write
        <- eret, x0 = 2 (bytes written) or -errno
0x100C: ret                     ; back to musl
```

## The contract

### Calling a slot

1. The caller puts up to six arguments in `x0` to `x5`.
2. It branches with link (`blr`) to `0x1000 + N * 8`. musl and libbsl put the address in `x16` and declare `x16` and `x30` clobbered. BSL's `vdso_call!` calls the slot as an `extern "C"` function pointer, so the compiler treats it as an ordinary AAPCS64 call.
3. The slot executes `svc #N`. The CPU enters EL1 with `ELR_EL1` pointing at the instruction after the `svc` (ARM ARM DDI 0487 D1.10.1, preferred exception return address).
4. The kernel returns with `eret` to the `ret` in the slot, which returns to the caller through `x30`.

### Choosing the number

- The number is the SVC immediate, `ESR_EL1.ISS[15:0]` (ARM ARM DDI 0487 D13.2.36). `x8` is not read.
- `svc #0` is always `EXIT`. There is no "number in `x8` when the immediate is 0" rule any more.
- Slot 0 is the plain stub `svc #0; ret`, like every other slot. It does not load `x8`.

### The vDSO-only rule

- Before dispatching, the kernel checks `vdso::svc_is_from_vdso(ELR_EL1)`: the `svc` address (`ELR_EL1 - 4`) must lie in `[0x1000, 0x2000)`.
- Otherwise the kernel prints `[svc] SIGSYS pid=...` on the UART and calls `systemcalls::kill_current_process(31)`. Signal 31 is SIGSYS. No handler runs: the process ends, and its parent sees "killed by signal 31" (see [wait-status.md](wait-status.md)).
- `tests/libc/test_rawsvc.c` checks this rule: a child that runs `svc #0` with `x8 = 17` dies with SIGSYS. The regression case is `"pin: raw svc gets SIGSYS"` in `tests/run_qemu.py`.
- The `svc #19` in the fast `clock_gettime` fallback and the sigreturn slot are both inside the page, so they pass the check.

### Arguments, return value and errors

- `dispatch` reads `x0` to `x5` from the `ExceptionFrame` as `arg0` to `arg5`.
- The handler returns an `i64`. `dispatch` stores it in `frame.x[0]`.
- Success is a value `>= 0`. Failure is a negated POSIX errno with Linux values, for example `EINVAL = -22`, `ENOSYS = -38`.
- Every other general register (`x1` to `x30`) is restored from the frame on return (`restore_exception_frame_el0` in `vectors.S`), except where a handler changes the frame on purpose (`FORK`, `EXEC`, `CLONE`, `SIGRETURN`, signal delivery).
- A number with no arm in `dispatch` returns `ENOSYS`.
- After the handler, `dispatch` calls `signals::deliver_pending_signals`. If the handler returned `EINTR` only because the process was stopped and then continued, `dispatch` moves `ELR` back 4 bytes onto the `svc` and restores `x0`, so the call runs again.

### The vDSO pages

| VA | Size | Content | EL0 access |
|---|---|---|---|
| `0x1000` (`VDSO_BASE_VA`) | 4 KiB | `VDSO_SLOT_COUNT = 448` slots of 8 bytes (`svc #N; ret`), then the fast `clock_gettime` at byte `0xE00` (word `FAST_CLOCK_GETTIME_WORD_OFFSET = 896`). The rest is `nop`. | read, execute (`PAGE_FLAGS_USER_CODE`) |
| `0x3000` (`VDSO_DATA_VA`) | 4 KiB | `VdsoData`: `boot_rtc_seconds` (`u64`) at offset 0 | read only (`PAGE_FLAGS_USER_DATA_READ_ONLY`) |

- Slot 19 (`CLOCK_GETTIME`) is not a plain stub. It is `b <fast clock_gettime>; nop`. The fast path handles `CLOCK_REALTIME` (0) and `CLOCK_MONOTONIC` (1) by reading `CNTPCT_EL0` and `CNTFRQ_EL0`. Any other clock falls back to `svc #19`.
- Slot 447 is reserved. musl maps the Linux calls Bazzulto lacks to it (`bits/syscall.h.in`), and it returns `ENOSYS`. It must never be assigned.
- `SIGRETURN_TRAMPOLINE_VA` is slot 23 (`0x10B8`). Signal delivery puts it in `x30`, so a handler that returns executes `svc #23` from inside the page.
- Both physical pages are shared by every process. `loader::load_elf` maps them with `vdso_map_into_process` and `vdso_map_data_into_process`; `fork` gets them through the copied page table.

### How userspace finds the vDSO

- The address is fixed: `0x1000`. It is compiled into musl (`__VDSO_BASE` in `syscall_arch.h`), BSL (`VDSO_BASE` in `vdso.rs`) and libbsl (`VDSO_BASE` in `libbsl.c`).
- The kernel does not publish it in the auxiliary vector. `loader::load_elf` sets only `AT_PAGESZ`, `AT_RANDOM`, `AT_UID`, `AT_EUID`, `AT_GID`, `AT_EGID`, `AT_SECURE`, and for a dynamic program `AT_PHDR`, `AT_PHNUM`, `AT_PHENT`, `AT_ENTRY`, `AT_BASE`. There is no `AT_SYSINFO_EHDR`.
- musl's ELF-symbol vDSO lookup is disabled (`#undef VDSO_USEFUL` in `syscall_arch.h`).

### The frozen ABI

- A number in `systemcalls::numbers` is never renumbered or reused. New calls take the next free number.
- `kernel/src/vdso/abi_verify.rs` enforces this at compile time. Each `abi_frozen!(NAME == value)` is a `const` assertion that fails the build if `numbers::NAME` changes.
- It also asserts that `svc #0` encodes as `0xD4000001` and that `VDSO_SLOT_COUNT > 179` (the highest number, `EPOLL_PWAIT`).
- The addresses `0x1000` and `0x3000`, the 8-byte slot size and "slot N is call N" are ABI too. No assertion checks them; changing them breaks every binary.

### musl patches

The overlay in `userspace/libraries/libc/patches/musl/` is copied onto the musl submodule by `make musl-patch`. None of the patched files sets `x8`; each one branches to a vDSO slot.

| File | Slot used | Note |
|---|---|---|
| `arch/aarch64/syscall_arch.h` | N | `__syscall0` to `__syscall6`: `blr` to `0x1000 + n * 8` |
| `arch/aarch64/bits/syscall.h.in` | n/a | `__NR_*` set to Bazzulto numbers; unsupported Linux calls map to 447 or to a near equivalent |
| `src/thread/aarch64/syscall_cp.s` | nr | `__syscall_cp_asm`: tail call `br` into the slot |
| `src/thread/aarch64/clone.s` | 67 `CLONE`, 0 `EXIT` | keeps the return address in `x17` |
| `src/process/aarch64/vfork.s` | 67 `CLONE` | flags `0x4111`: SIGCHLD, `CLONE_VM` and `CLONE_VFORK` |
| `src/thread/aarch64/__unmapself.s` | 14 `MUNMAP`, 0 `EXIT` | |
| `src/signal/aarch64/restore.s` | 23 `SIGRETURN` | fallback only: the kernel ignores `sa_restorer` |
| `src/unistd/faccessat.c`, `linkat.c`, `symlinkat.c` | 173, 174, 175 | the kernel entries take `dirfd` and the flags (`faccessat` as Linux's `faccessat2`) |
| `arch/aarch64/bits/syscall.h.in` `__NR_ppoll`, `__NR_pselect6`, `__NR_renameat2`, `__NR_epoll_pwait` | 176, 177, 178, 179 | calls of their own: `poll` (49) takes milliseconds and `select` (96) a `timeval`, where `ppoll` and `pselect6` pass a `timespec` and a signal mask; `renameat` (151) and `epoll_wait` (66) get four arguments, so they cannot carry `renameat2`'s flags or `epoll_pwait`'s mask. `epoll_pwait2` maps to 447 (ENOSYS) |

## Slot table

Generated from `kernel/src/systemcalls/mod.rs` `numbers` and the `dispatch` match. "Frozen" means an `abi_frozen!` line exists for it in `abi_verify.rs`. Numbers 180 to 446 are unassigned and return `ENOSYS`; 447 is reserved (see above).

| N | Constant | Handler (`dispatch` arm) | Frozen |
|---|---|---|---|
| 0 | `EXIT` | `sys_exit_raw` | yes |
| 1 | `WRITE` | `sys_write` | yes |
| 2 | `READ` | `sys_read` | yes |
| 3 | `YIELD` | `sys_yield` | yes |
| 4 | `OPEN` | `sys_openat` (`AT_FDCWD`) | yes |
| 5 | `CLOSE` | `sys_close` | yes |
| 6 | `SEEK` | `sys_seek` | yes |
| 7 | `SPAWN` | `sys_spawn` | yes |
| 8 | `LIST` | `sys_list` | yes |
| 9 | `WAIT` | `sys_wait` | yes |
| 10 | `PIPE` | `sys_pipe` | yes |
| 11 | `DUP` | `sys_dup` | yes |
| 12 | `DUP2` | `sys_dup2` | yes |
| 13 | `MMAP` | `sys_mmap` | yes |
| 14 | `MUNMAP` | `sys_munmap` | yes |
| 15 | `FORK` | `sys_fork` | yes |
| 16 | `EXEC` | `sys_exec` | yes |
| 17 | `GETPID` | `sys_getpid` | yes |
| 18 | `GETPPID` | `sys_getppid` | yes |
| 19 | `CLOCK_GETTIME` | `sys_clock_gettime` | yes |
| 20 | `NANOSLEEP` | `sys_nanosleep` | yes |
| 21 | `SIGACTION` | `sys_sigaction` | yes |
| 22 | `KILL` | `sys_kill` | yes |
| 23 | `SIGRETURN` | `sys_sigreturn` | yes |
| 24 | `CREAT` | `sys_creat` | yes |
| 25 | `UNLINK` | `sys_unlink` (`AT_FDCWD`) | yes |
| 26 | `FSTAT` | `sys_fstat` | yes |
| 27 | `SETFGPID` | `sys_setfgpid` | yes |
| 28 | `DISK_INFO` | `sys_disk_info` | yes |
| 29 | `GETRANDOM` | `sys_getrandom` | yes |
| 30 | `NICE` | `sys_nice` | yes |
| 31 | `GETPRIORITY` | `sys_getpriority` | yes |
| 32 | `SETPRIORITY` | `sys_setpriority` | yes |
| 33 | `GETRLIMIT` | `sys_getrlimit` | yes |
| 34 | `SETRLIMIT` | `sys_setrlimit` | yes |
| 35 | `GETPGRP` | `sys_getpgrp` | yes |
| 36 | `SETPGID` | `sys_setpgid` | yes |
| 37 | `GETSID` | `sys_getsid` | yes |
| 38 | `SETSID` | `sys_setsid` | yes |
| 39 | `TCGETPGRP` | `sys_tcgetpgrp` | yes |
| 40 | `TCSETPGRP` | `sys_tcsetpgrp` | yes |
| 41 | `UNAME` | `sys_uname` | yes |
| 42 | `SYSINFO` | `sys_sysinfo` | yes |
| 43 | `SIGPROCMASK` | `sys_sigprocmask` | yes |
| 44 | `SIGPENDING` | `sys_sigpending` | yes |
| 45 | `SIGSUSPEND` | `sys_sigsuspend` | yes |
| 46 | `GETRUSAGE` | `sys_getrusage` | yes |
| 47 | `PRCTL` | `sys_prctl` | yes |
| 48 | `GETTIMEOFDAY` | `sys_gettimeofday` | yes |
| 49 | `POLL` | `sys_poll` | yes |
| 50 | `GETUID` | `sys_getuid` | yes |
| 51 | `GETGID` | `sys_getgid` | yes |
| 52 | `CHDIR` | `sys_chdir` | yes |
| 53 | `GETCWD` | `sys_getcwd` | yes |
| 54 | `MKDIR` | `sys_mkdir` (`AT_FDCWD`) | yes |
| 55 | `RMDIR` | `sys_rmdir` (`AT_FDCWD`) | yes |
| 56 | `RENAME` | `sys_rename` (`AT_FDCWD`) | yes |
| 57 | `GETDENTS64` | `sys_getdents64` | yes |
| 58 | `TRUNCATE` | `sys_truncate` | yes |
| 59 | `FSYNC` | `sys_fsync` | yes |
| 60 | `IOCTL` | `sys_ioctl` | yes |
| 61 | `TCGETATTR` | `sys_tcgetattr` | yes |
| 62 | `TCSETATTR` | `sys_tcsetattr` | yes |
| 63 | `FUTEX` | `sys_futex` | yes |
| 64 | `EPOLL_CREATE1` | `sys_epoll_create1` | yes |
| 65 | `EPOLL_CTL` | `sys_epoll_ctl` | yes |
| 66 | `EPOLL_WAIT` | `sys_epoll_wait` | yes |
| 67 | `CLONE` | `sys_clone` | yes |
| 68 | `SET_TLS` | `sys_set_tls` | yes |
| 69 | `GETTID` | `sys_gettid` | yes |
| 70 | `FRAMEBUFFER_MAP` | `sys_framebuffer_map` | yes |
| 71 | `MKFIFO` | `sys_mkfifo` | yes |
| 72 | `SEM_OPEN` | `ipc::sem::sys_sem_open` | yes |
| 73 | `SEM_CLOSE` | `ipc::sem::sys_sem_close` | yes |
| 74 | `SEM_WAIT` | `ipc::sem::sys_sem_wait` | yes |
| 75 | `SEM_TRYWAIT` | `ipc::sem::sys_sem_trywait` | yes |
| 76 | `SEM_POST` | `ipc::sem::sys_sem_post` | yes |
| 77 | `SEM_UNLINK` | `ipc::sem::sys_sem_unlink` | yes |
| 78 | `SEM_GETVALUE` | `ipc::sem::sys_sem_getvalue` | yes |
| 79 | `SOCKET` | `ipc::socket::sys_socket` | yes |
| 80 | `BIND` | `ipc::socket::sys_bind` | yes |
| 81 | `LISTEN` | `ipc::socket::sys_listen` | yes |
| 82 | `ACCEPT` | `ipc::socket::sys_accept` | yes |
| 83 | `CONNECT` | `ipc::socket::sys_connect` | yes |
| 84 | `SEND` | `ipc::socket::sys_send` | yes |
| 85 | `RECV` | `ipc::socket::sys_recv` | yes |
| 86 | `SHUTDOWN` | `ipc::socket::sys_shutdown` | yes |
| 87 | `GETSOCKNAME` | `ipc::socket::sys_getsockname` | yes |
| 88 | `GETPEERNAME` | `ipc::socket::sys_getpeername` | yes |
| 89 | `SOCKETPAIR` | `ipc::socket::sys_socketpair` | yes |
| 90 | `MQ_OPEN` | `ipc::mqueue::sys_mq_open` | yes |
| 91 | `MQ_CLOSE` | `ipc::mqueue::sys_mq_close` | yes |
| 92 | `MQ_SEND` | `ipc::mqueue::sys_mq_send` | yes |
| 93 | `MQ_RECEIVE` | `ipc::mqueue::sys_mq_receive` | yes |
| 94 | `MQ_UNLINK` | `ipc::mqueue::sys_mq_unlink` | yes |
| 95 | `MQ_GETATTR` | `ipc::mqueue::sys_mq_getattr` | yes |
| 96 | `SELECT` | `sys_select` | yes |
| 97 | `UMASK` | `sys_umask` | yes |
| 98 | `SIGALTSTACK` | `sys_sigaltstack` | yes |
| 99 | `ALARM` | `sys_alarm` | yes |
| 100 | `MACHINE_REBOOT` | `sys_machine_reboot` | yes |
| 101 | `MACHINE_POWEROFF` | `sys_machine_poweroff` | yes |
| 102 | `GETEUID` | `sys_geteuid` | yes |
| 103 | `GETEGID` | `sys_getegid` | yes |
| 104 | `SETUID` | `sys_setuid` | yes |
| 105 | `SETGID` | `sys_setgid` | yes |
| 106 | `SETEUID` | `sys_seteuid` | yes |
| 107 | `SETEGID` | `sys_setegid` | yes |
| 108 | `CHMOD` | `sys_chmod` (`AT_FDCWD`) | yes |
| 109 | `FCHMOD` | `sys_fchmod` | yes |
| 110 | `CHOWN` | `sys_chown` (`AT_FDCWD`) | yes |
| 111 | `FCHOWN` | `sys_fchown` | yes |
| 112 | `LCHOWN` | `sys_chown` (`AT_FDCWD`, `AT_SYMLINK_NOFOLLOW`) | yes |
| 113 | `MOUNT` | `sys_mount` | yes |
| 114 | `GETMOUNTS` | `sys_getmounts` | yes |
| 115 | `SET_TID_ADDRESS` | `posix_abi::sys_set_tid_address` | yes |
| 116 | `SET_ROBUST_LIST` | `posix_abi::sys_set_robust_list` | yes |
| 117 | `GET_ROBUST_LIST` | `posix_abi::sys_get_robust_list` | yes |
| 118 | `EXIT_GROUP` | `posix_abi::sys_exit_group_raw` | yes |
| 119 | `BRK` | `posix_abi::sys_brk` | yes |
| 120 | `OPENAT` | `sys_openat` | yes |
| 121 | `FSTATAT` | `posix_abi::sys_fstatat` | yes |
| 122 | `UNLINKAT` | `posix_abi::sys_unlinkat` | yes |
| 123 | `MKDIRAT` | `sys_mkdir` | yes |
| 124 | `FTRUNCATE` | `posix_abi::sys_ftruncate` | yes |
| 125 | `FDATASYNC` | `posix_abi::sys_fdatasync` | yes |
| 126 | `PIPE2` | `posix_abi::sys_pipe2` | yes |
| 127 | `DUP3` | `posix_abi::sys_dup3` | yes |
| 128 | `FCNTL` | `posix_abi::sys_fcntl` | yes |
| 129 | `MPROTECT` | `memory::sys_mprotect` | yes |
| 130 | `ACCESS` | `posix_abi::sys_faccessat` (`AT_FDCWD`) | yes |
| 131 | `READLINK` | `posix_abi::sys_readlinkat` (`AT_FDCWD`) | yes |
| 132 | `CLOCK_NANOSLEEP` | `posix_abi::sys_clock_nanosleep` | yes |
| 133 | `CLOCK_GETRES` | `posix_abi::sys_clock_getres` | yes |
| 134 | `WAITID` | `posix_abi::sys_waitid` | yes |
| 135 | `TKILL` | `posix_abi::sys_tkill` | yes |
| 136 | `TGKILL` | `posix_abi::sys_tgkill` | yes |
| 137 | `MREMAP` | `posix_abi::sys_mremap` | yes |
| 138 | `MADVISE` | `posix_abi::sys_madvise` | yes |
| 139 | `MSYNC` | `posix_abi::sys_msync` | yes |
| 140 | `SYMLINK` | `posix_abi::sys_symlinkat` (`AT_FDCWD`) | yes |
| 141 | `LINK` | `posix_abi::sys_linkat` (`AT_FDCWD`, `AT_SYMLINK_FOLLOW`) | yes |
| 142 | `READLINKAT` | `posix_abi::sys_readlinkat` | yes |
| 143 | `FCHOWNAT` | `posix_abi::sys_fchownat` | yes |
| 144 | `FCHMODAT` | `posix_abi::sys_fchmodat` | yes |
| 145 | `FCHDIR` | `posix_abi::sys_fchdir` | yes |
| 146 | `STATX` | `posix_abi::sys_statx` | yes |
| 147 | `READV` | `posix_abi::sys_readv` | yes |
| 148 | `WRITEV` | `posix_abi::sys_writev` | yes |
| 149 | `PREAD64` | `posix_abi::sys_pread64` | yes |
| 150 | `PWRITE64` | `posix_abi::sys_pwrite64` | yes |
| 151 | `RENAMEAT` | `sys_rename` (flags 0) | yes |
| 152 | `TIMES` | `posix_abi::sys_times` | yes |
| 153 | `GETGROUPS` | `identity::sys_getgroups` | yes |
| 154 | `GETPGID` | `posix_abi::sys_getpgid_syscall` | yes |
| 155 | `CLOCK_SETTIME` | `posix_abi::sys_clock_settime` | yes |
| 156 | `TIMER_CREATE` | `posix_abi::sys_timer_create` | yes |
| 157 | `TIMER_SETTIME` | `posix_abi::sys_timer_settime` | yes |
| 158 | `TIMER_GETTIME` | `posix_abi::sys_timer_gettime` | yes |
| 159 | `TIMER_DELETE` | `posix_abi::sys_timer_delete` | yes |
| 160 | `SETITIMER` | `posix_abi::sys_setitimer` | yes |
| 161 | `GETITIMER` | `posix_abi::sys_getitimer` | yes |
| 162 | `SENDMSG` | `ipc::socket::sys_sendmsg` | yes |
| 163 | `RECVMSG` | `ipc::socket::sys_recvmsg` | yes |
| 164 | `SETREUID` | `identity::sys_setreuid` | yes |
| 165 | `SETREGID` | `identity::sys_setregid` | yes |
| 166 | `SETGROUPS` | `identity::sys_setgroups` | yes |
| 167 | `BPM_REGISTER` | `bpm::sys_register_permissiond` | yes |
| 168 | `BPM_READ_REQUEST` | `bpm::sys_bpm_read_request` | yes |
| 169 | `BPM_RESPOND` | `bpm::sys_bpm_respond` | yes |
| 170 | `UTIMENSAT` | `identity::sys_utimensat` | yes |
| 171 | `SETHOSTNAME` | `sys_sethostname` | yes |
| 172 | `SYNC` | `sys_sync` | yes |
| 173 | `FACCESSAT` | `posix_abi::sys_faccessat` | yes |
| 174 | `LINKAT` | `posix_abi::sys_linkat` | yes |
| 175 | `SYMLINKAT` | `posix_abi::sys_symlinkat` | yes |
| 176 | `PPOLL` | `multiplexing::sys_ppoll` | yes |
| 177 | `PSELECT6` | `multiplexing::sys_pselect6` | yes |
| 178 | `RENAMEAT2` | `sys_rename` (flags in x4) | yes |
| 179 | `EPOLL_PWAIT` | `sys_epoll_wait` (signal mask in x4, x5) | yes |

## Bazzulto ioctl requests

`ioctl` (slot 60) takes Linux request numbers for the terminal (`TIOCGWINSZ`, `TIOCSPGRP`, ...). Bazzulto adds three of its own in the ioctl group `'B'` (0x42), encoded like Linux `_IOR('B', n, type)` (`(2 << 30) | (sizeof(type) << 16) | ('B' << 8) | n`) or `_IOW` (`1 << 30` instead of `2 << 30`). All are in `kernel/src/systemcalls/terminal.rs` `sys_ioctl`; `bzdisplayd` is their only user.

| Request | Value | On | Argument | Returns |
|---|---|---|---|---|
| `BZ_PIPE_OLDEST_WRITE` | `0x80104201` | a pipe read end | `u64[2]` written: number and unread byte count of the oldest write still in the pipe, `[u64::MAX, 0]` when empty | 0; `ENOTTY` on another kind of descriptor; `EBADF` |
| `BZ_TIOCGDISPLAYKEYS` | `0x80104202` | the terminal (`/dev/tty`) | `u8[16]` written: waiting display keys, oldest first (1 Shift-PgUp, 2 Shift-PgDn, 3 any other key) | how many keys; `EPERM` without `CAP_DISPLAY`; `ENOTTY` |
| `BZ_TIOCSDISPLAYPIPE` | `0x40044203` | the terminal (`/dev/tty`) | `int`, by value: a descriptor of the caller's that is the read end of a pipe | 0, and from then on writes to the terminal and the echo of typed keys go into that pipe as well as the UART; `EPERM` without `CAP_DISPLAY`; `EINVAL` if the descriptor is not a pipe read end; `EBADF`; `ENOTTY` |

- Write numbers come from one counter shared by every pipe (`kernel/src/fs/pipe.rs` `WRITE_SEQUENCE`), so the numbers of two pipes compare: the lower one was written first. A pipe numbers its last 32 unread writes separately; beyond that, new writes join the newest record.
- Display keys are explained in `kernel/src/drivers/README.md` and the bzdisplayd README ("Scrollback"); the terminal's display output in `kernel/src/drivers/README.md` ("Output") and `kernel/src/drivers/tty.rs` ("Terminal output"). A second `BZ_TIOCSDISPLAYPIPE` (a restarted bzdisplayd) replaces the first.

## Limitations

- Limitation: the header comment of `kernel/src/systemcalls/mod.rs` still says "x8 = syscall number"; the number is the SVC immediate (above). This spec and `numbers` are the reference.
- Limitation: the comments inside `generate_vdso_page` give stale offsets for the fast `clock_gettime` (word 416, byte `0x680`, "offset 0x480" in the file header). The code uses word 896, byte `0xE00`.
- Limitation: `pthread_cancel` cannot interrupt a thread blocked in a call, because the `svc` is in the vDSO, outside musl's `__cp_begin`/`__cp_end` window ([debt](../debt/kernel-scheduler-signals.md)).
- The vDSO-only rule is tracked as bz-y3f. In the working tree it is implemented (kernel check, musl patches, `test_rawsvc`); the issue is still open.
