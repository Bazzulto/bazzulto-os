//! vDSO trampoline layout.
//!
//! The kernel maps a read-only page at [`VDSO_BASE`] into every process.
//! Slot N is the 8-byte stub `svc #N; ret` at `VDSO_BASE + N * 8`
//! (`kernel/src/vdso/mod.rs`, `VDSO_SLOT_SIZE`); slot 19 (clock_gettime)
//! branches to a fast path that reads the counter in userspace. Slot N is
//! syscall number N, frozen by `kernel/src/vdso/abi_verify.rs`.
//! The vDSO is also the only place a process may execute `svc`: the kernel
//! kills with SIGSYS any process whose system call comes from anywhere else.
//!
//! Stability: **provisional** — the slot numbers are frozen; the Rust
//! module layout may change.

/// Virtual address at which the kernel maps the vDSO page.
pub const VDSO_BASE: usize = 0x1000;

/// Bytes per vDSO slot: `svc #N` (4 bytes) + `ret` (4 bytes).
pub const VDSO_SLOT_SIZE: usize = 8;

/// Virtual address of the stub for `slot`.
#[inline(always)]
pub const fn vdso_slot_va(slot: usize) -> usize {
    VDSO_BASE + slot * VDSO_SLOT_SIZE
}

/// vDSO slot (and syscall number) of `exit`.
pub const SLOT_EXIT: usize = 0;
/// vDSO slot (and syscall number) of `write`.
pub const SLOT_WRITE: usize = 1;
/// vDSO slot (and syscall number) of `read`.
pub const SLOT_READ: usize = 2;
/// vDSO slot (and syscall number) of `yield`.
pub const SLOT_YIELD: usize = 3;
/// vDSO slot (and syscall number) of `open`.
pub const SLOT_OPEN: usize = 4;
/// vDSO slot (and syscall number) of `close`.
pub const SLOT_CLOSE: usize = 5;
/// vDSO slot (and syscall number) of `seek`.
pub const SLOT_SEEK: usize = 6;
/// vDSO slot (and syscall number) of `spawn`.
pub const SLOT_SPAWN: usize = 7;
/// vDSO slot (and syscall number) of `list`.
pub const SLOT_LIST: usize = 8;
/// vDSO slot (and syscall number) of `wait`.
pub const SLOT_WAIT: usize = 9;
/// vDSO slot (and syscall number) of `pipe`.
pub const SLOT_PIPE: usize = 10;
/// vDSO slot (and syscall number) of `dup`.
pub const SLOT_DUP: usize = 11;
/// vDSO slot (and syscall number) of `dup2`.
pub const SLOT_DUP2: usize = 12;
/// vDSO slot (and syscall number) of `mmap`.
pub const SLOT_MMAP: usize = 13;
/// vDSO slot (and syscall number) of `munmap`.
pub const SLOT_MUNMAP: usize = 14;
/// vDSO slot (and syscall number) of `fork`.
pub const SLOT_FORK: usize = 15;
/// vDSO slot (and syscall number) of `exec`.
pub const SLOT_EXEC: usize = 16;
/// vDSO slot (and syscall number) of `getpid`.
pub const SLOT_GETPID: usize = 17;
/// vDSO slot (and syscall number) of `getppid`.
pub const SLOT_GETPPID: usize = 18;
/// vDSO slot (and syscall number) of `clock_gettime`.
pub const SLOT_CLOCK_GETTIME: usize = 19;
/// vDSO slot (and syscall number) of `nanosleep`.
pub const SLOT_NANOSLEEP: usize = 20;
/// vDSO slot (and syscall number) of `sigaction`.
pub const SLOT_SIGACTION: usize = 21;
/// vDSO slot (and syscall number) of `kill`.
pub const SLOT_KILL: usize = 22;
/// vDSO slot (and syscall number) of `sigreturn`.
pub const SLOT_SIGRETURN: usize = 23;
/// vDSO slot (and syscall number) of `creat`.
pub const SLOT_CREAT: usize = 24;
/// vDSO slot (and syscall number) of `unlink`.
pub const SLOT_UNLINK: usize = 25;
/// vDSO slot (and syscall number) of `fstat`.
pub const SLOT_FSTAT: usize = 26;
/// vDSO slot (and syscall number) of `setfgpid`.
pub const SLOT_SETFGPID: usize = 27;
/// vDSO slot (and syscall number) of `disk_info`.
pub const SLOT_DISK_INFO: usize = 28;
/// vDSO slot (and syscall number) of `getrandom`.
pub const SLOT_GETRANDOM: usize = 29;
/// vDSO slot (and syscall number) of `nice`.
pub const SLOT_NICE: usize = 30;
/// vDSO slot (and syscall number) of `getpriority`.
pub const SLOT_GETPRIORITY: usize = 31;
/// vDSO slot (and syscall number) of `setpriority`.
pub const SLOT_SETPRIORITY: usize = 32;
/// vDSO slot (and syscall number) of `getrlimit`.
pub const SLOT_GETRLIMIT: usize = 33;
/// vDSO slot (and syscall number) of `setrlimit`.
pub const SLOT_SETRLIMIT: usize = 34;
/// vDSO slot (and syscall number) of `getpgrp`.
pub const SLOT_GETPGRP: usize = 35;
/// vDSO slot (and syscall number) of `setpgid`.
pub const SLOT_SETPGID: usize = 36;
/// vDSO slot (and syscall number) of `getsid`.
pub const SLOT_GETSID: usize = 37;
/// vDSO slot (and syscall number) of `setsid`.
pub const SLOT_SETSID: usize = 38;
/// vDSO slot (and syscall number) of `tcgetpgrp`.
pub const SLOT_TCGETPGRP: usize = 39;
/// vDSO slot (and syscall number) of `tcsetpgrp`.
pub const SLOT_TCSETPGRP: usize = 40;
/// vDSO slot (and syscall number) of `uname`.
pub const SLOT_UNAME: usize = 41;
/// vDSO slot (and syscall number) of `sysinfo`.
pub const SLOT_SYSINFO: usize = 42;
/// vDSO slot (and syscall number) of `sigprocmask`.
pub const SLOT_SIGPROCMASK: usize = 43;
/// vDSO slot (and syscall number) of `sigpending`.
pub const SLOT_SIGPENDING: usize = 44;
/// vDSO slot (and syscall number) of `sigsuspend`.
pub const SLOT_SIGSUSPEND: usize = 45;
/// vDSO slot (and syscall number) of `getrusage`.
pub const SLOT_GETRUSAGE: usize = 46;
/// vDSO slot (and syscall number) of `prctl`.
pub const SLOT_PRCTL: usize = 47;
/// vDSO slot (and syscall number) of `gettimeofday`.
pub const SLOT_GETTIMEOFDAY: usize = 48;
/// vDSO slot (and syscall number) of `poll`.
pub const SLOT_POLL: usize = 49;
/// vDSO slot (and syscall number) of `getuid`.
pub const SLOT_GETUID: usize = 50;
/// vDSO slot (and syscall number) of `getgid`.
pub const SLOT_GETGID: usize = 51;
/// vDSO slot (and syscall number) of `chdir`.
pub const SLOT_CHDIR: usize = 52;
/// vDSO slot (and syscall number) of `getcwd`.
pub const SLOT_GETCWD: usize = 53;
/// vDSO slot (and syscall number) of `mkdir`.
pub const SLOT_MKDIR: usize = 54;
/// vDSO slot (and syscall number) of `rmdir`.
pub const SLOT_RMDIR: usize = 55;
/// vDSO slot (and syscall number) of `rename`.
pub const SLOT_RENAME: usize = 56;
/// vDSO slot (and syscall number) of `getdents64`.
pub const SLOT_GETDENTS64: usize = 57;
/// vDSO slot (and syscall number) of `truncate`.
pub const SLOT_TRUNCATE: usize = 58;
/// vDSO slot (and syscall number) of `fsync`.
pub const SLOT_FSYNC: usize = 59;
/// vDSO slot (and syscall number) of `ioctl`.
pub const SLOT_IOCTL: usize = 60;
/// vDSO slot (and syscall number) of `tcgetattr`.
pub const SLOT_TCGETATTR: usize = 61;
/// vDSO slot (and syscall number) of `tcsetattr`.
pub const SLOT_TCSETATTR: usize = 62;
/// vDSO slot (and syscall number) of `futex`.
pub const SLOT_FUTEX: usize = 63;
/// vDSO slot (and syscall number) of `epoll_create1`.
pub const SLOT_EPOLL_CREATE1: usize = 64;
/// vDSO slot (and syscall number) of `epoll_ctl`.
pub const SLOT_EPOLL_CTL: usize = 65;
/// vDSO slot (and syscall number) of `epoll_wait`.
pub const SLOT_EPOLL_WAIT: usize = 66;
/// vDSO slot (and syscall number) of `clone`.
pub const SLOT_CLONE: usize = 67;
/// vDSO slot (and syscall number) of `set_tls`.
pub const SLOT_SET_TLS: usize = 68;
/// vDSO slot (and syscall number) of `gettid`.
pub const SLOT_GETTID: usize = 69;
/// vDSO slot (and syscall number) of `framebuffer_map`.
pub const SLOT_FRAMEBUFFER_MAP: usize = 70;
/// vDSO slot (and syscall number) of `mkfifo`.
pub const SLOT_MKFIFO: usize = 71;
/// vDSO slot (and syscall number) of `sem_open`.
pub const SLOT_SEM_OPEN: usize = 72;
/// vDSO slot (and syscall number) of `sem_close`.
pub const SLOT_SEM_CLOSE: usize = 73;
/// vDSO slot (and syscall number) of `sem_wait`.
pub const SLOT_SEM_WAIT: usize = 74;
/// vDSO slot (and syscall number) of `sem_trywait`.
pub const SLOT_SEM_TRYWAIT: usize = 75;
/// vDSO slot (and syscall number) of `sem_post`.
pub const SLOT_SEM_POST: usize = 76;
/// vDSO slot (and syscall number) of `sem_unlink`.
pub const SLOT_SEM_UNLINK: usize = 77;
/// vDSO slot (and syscall number) of `sem_getvalue`.
pub const SLOT_SEM_GETVALUE: usize = 78;
/// vDSO slot (and syscall number) of `socket`.
pub const SLOT_SOCKET: usize = 79;
/// vDSO slot (and syscall number) of `bind`.
pub const SLOT_BIND: usize = 80;
/// vDSO slot (and syscall number) of `listen`.
pub const SLOT_LISTEN: usize = 81;
/// vDSO slot (and syscall number) of `accept`.
pub const SLOT_ACCEPT: usize = 82;
/// vDSO slot (and syscall number) of `connect`.
pub const SLOT_CONNECT: usize = 83;
/// vDSO slot (and syscall number) of `send`.
pub const SLOT_SEND: usize = 84;
/// vDSO slot (and syscall number) of `recv`.
pub const SLOT_RECV: usize = 85;
/// vDSO slot (and syscall number) of `shutdown`.
pub const SLOT_SHUTDOWN: usize = 86;
/// vDSO slot (and syscall number) of `getsockname`.
pub const SLOT_GETSOCKNAME: usize = 87;
/// vDSO slot (and syscall number) of `getpeername`.
pub const SLOT_GETPEERNAME: usize = 88;
/// vDSO slot (and syscall number) of `socketpair`.
pub const SLOT_SOCKETPAIR: usize = 89;
/// vDSO slot (and syscall number) of `mq_open`.
pub const SLOT_MQ_OPEN: usize = 90;
/// vDSO slot (and syscall number) of `mq_close`.
pub const SLOT_MQ_CLOSE: usize = 91;
/// vDSO slot (and syscall number) of `mq_send`.
pub const SLOT_MQ_SEND: usize = 92;
/// vDSO slot (and syscall number) of `mq_receive`.
pub const SLOT_MQ_RECEIVE: usize = 93;
/// vDSO slot (and syscall number) of `mq_unlink`.
pub const SLOT_MQ_UNLINK: usize = 94;
/// vDSO slot (and syscall number) of `mq_getattr`.
pub const SLOT_MQ_GETATTR: usize = 95;
/// vDSO slot (and syscall number) of `select`.
pub const SLOT_SELECT: usize = 96;
/// vDSO slot (and syscall number) of `umask`.
pub const SLOT_UMASK: usize = 97;
/// vDSO slot (and syscall number) of `sigaltstack`.
pub const SLOT_SIGALTSTACK: usize = 98;
/// vDSO slot (and syscall number) of `alarm`.
pub const SLOT_ALARM: usize = 99;
/// vDSO slot (and syscall number) of `machine_reboot`.
pub const SLOT_MACHINE_REBOOT: usize = 100;
/// vDSO slot (and syscall number) of `machine_poweroff`.
pub const SLOT_MACHINE_POWEROFF: usize = 101;
/// vDSO slot (and syscall number) of `geteuid`.
pub const SLOT_GETEUID: usize = 102;
/// vDSO slot (and syscall number) of `getegid`.
pub const SLOT_GETEGID: usize = 103;
/// vDSO slot (and syscall number) of `setuid`.
pub const SLOT_SETUID: usize = 104;
/// vDSO slot (and syscall number) of `setgid`.
pub const SLOT_SETGID: usize = 105;
/// vDSO slot (and syscall number) of `chmod`.
pub const SLOT_CHMOD: usize = 108;
/// vDSO slot (and syscall number) of `chown`.
pub const SLOT_CHOWN: usize = 110;
/// vDSO slot (and syscall number) of `mount`.
pub const SLOT_MOUNT: usize = 113;
/// vDSO slot (and syscall number) of `getmounts`.
pub const SLOT_GETMOUNTS: usize = 114;
/// vDSO slot (and syscall number) of `fstatat`.
pub const SLOT_FSTATAT: usize = 121;
/// vDSO slot (and syscall number) of `fcntl`.
pub const SLOT_FCNTL: usize = 128;
/// vDSO slot (and syscall number) of `readlink`.
pub const SLOT_READLINK: usize = 131;
/// vDSO slot (and syscall number) of `symlink`.
pub const SLOT_SYMLINK: usize = 140;
/// vDSO slot (and syscall number) of `link`.
pub const SLOT_LINK: usize = 141;
/// vDSO slot (and syscall number) of `getgroups`.
pub const SLOT_GETGROUPS: usize = 153;
/// vDSO slot (and syscall number) of `setreuid`.
pub const SLOT_SETREUID: usize = 164;
/// vDSO slot (and syscall number) of `setregid`.
pub const SLOT_SETREGID: usize = 165;
/// vDSO slot (and syscall number) of `setgroups`.
pub const SLOT_SETGROUPS: usize = 166;
/// vDSO slot of `bpm_register` (Binary Permission Model daemon only).
pub const SLOT_BPM_REGISTER: usize = 167;
/// vDSO slot of `bpm_read_request` (Binary Permission Model daemon only).
pub const SLOT_BPM_READ_REQUEST: usize = 168;
/// vDSO slot of `bpm_respond` (Binary Permission Model daemon only).
pub const SLOT_BPM_RESPOND: usize = 169;
/// vDSO slot (and syscall number) of `utimensat`.
pub const SLOT_UTIMENSAT: usize = 170;
/// vDSO slot (and syscall number) of `sethostname`.
pub const SLOT_SETHOSTNAME: usize = 171;
