//! Raw syscall wrappers: one function per kernel call, through the vDSO.
//!
//! Stability: **provisional**. The syscall numbers behind these functions are
//! frozen, but the Rust signatures may still change in a 1.x release. Prefer
//! the typed modules (`process`, `time`, `bazzulto_io`, ...) where they cover
//! the need.
//!
//! Conventions shared by every function here:
//! - Arguments follow the kernel ABI (AAPCS64, x0–x5); the return value is
//!   the kernel's x0: a result `>= 0`, or a negative errno.
//! - Pointer arguments are passed to the kernel unchecked. These functions
//!   are not `unsafe` for historical reasons, but the caller must uphold what
//!   `unsafe` would demand: every pointer valid for the access the call makes
//!   (reads of NUL-terminated strings, writes of the documented size).
//! - Path and name arguments are NUL-terminated bytes; build them with
//!   `crate::c_string`.
//! - Thread safety: every call is safe from any thread, with the semantics
//!   of the kernel call.

use crate::vdso::*;

macro_rules! vdso_call {
    ($slot:expr $(, $argument:expr)*) => {{
        let stub = vdso_slot_va($slot) as *const ();
        vdso_call!(@call stub; $($argument),*)
    }};
    (@call $stub:ident;) => {{
        let function: unsafe extern "C" fn() -> i64 = unsafe { core::mem::transmute($stub) };
        unsafe { function() }
    }};
    (@call $stub:ident; $a0:expr) => {{
        let function: unsafe extern "C" fn(u64) -> i64 = unsafe { core::mem::transmute($stub) };
        unsafe { function($a0 as u64) }
    }};
    (@call $stub:ident; $a0:expr, $a1:expr) => {{
        let function: unsafe extern "C" fn(u64, u64) -> i64 = unsafe { core::mem::transmute($stub) };
        unsafe { function($a0 as u64, $a1 as u64) }
    }};
    (@call $stub:ident; $a0:expr, $a1:expr, $a2:expr) => {{
        let function: unsafe extern "C" fn(u64, u64, u64) -> i64 = unsafe { core::mem::transmute($stub) };
        unsafe { function($a0 as u64, $a1 as u64, $a2 as u64) }
    }};
    (@call $stub:ident; $a0:expr, $a1:expr, $a2:expr, $a3:expr) => {{
        let function: unsafe extern "C" fn(u64, u64, u64, u64) -> i64 = unsafe { core::mem::transmute($stub) };
        unsafe { function($a0 as u64, $a1 as u64, $a2 as u64, $a3 as u64) }
    }};
}

/// `exit(code)`: end the calling thread; for the main thread, the whole
/// process. Only the low 8 bits of `code` reach the parent. Never returns.
#[inline]
pub fn raw_exit(code: i32) -> ! {
    vdso_call!(SLOT_EXIT, code);
    loop {}
}

/// `write(fd, buf, len)`: write up to `len` bytes from `buf`; returns the
/// count written.
#[inline]
pub fn raw_write(fd: i32, buf: *const u8, len: usize) -> i64 {
    vdso_call!(SLOT_WRITE, fd, buf, len)
}

/// `read(fd, buf, len)`: read up to `len` bytes into `buf`; returns the count
/// read, 0 at end of file.
#[inline]
pub fn raw_read(fd: i32, buf: *mut u8, len: usize) -> i64 {
    vdso_call!(SLOT_READ, fd, buf, len)
}

/// `sched_yield()`: give up the rest of the time slice. Returns 0.
#[inline]
pub fn raw_yield() -> i64 {
    vdso_call!(SLOT_YIELD)
}

/// `open(name, flags, mode)`: open the NUL-terminated path `name` with
/// Linux `O_*` `flags`; `mode` sets the permissions of a file `O_CREAT`
/// creates. Returns the new fd.
#[inline]
pub fn raw_open(name: *const u8, flags: i32, mode: u32) -> i64 {
    // The kernel ABI is open(name, name_length, flags, mode); the length is
    // unused because the name is NUL-terminated.
    vdso_call!(SLOT_OPEN, name, 0u64, flags, mode)
}

/// `close(fd)`. Returns 0.
#[inline]
pub fn raw_close(fd: i32) -> i64 {
    vdso_call!(SLOT_CLOSE, fd)
}

/// `lseek(fd, offset, whence)` with `whence` 0 (SET), 1 (CUR) or 2 (END).
/// Returns the new offset.
#[inline]
pub fn raw_seek(fd: i32, offset: i64, whence: i32) -> i64 {
    vdso_call!(SLOT_SEEK, fd, offset, whence)
}

/// Bazzulto `spawn(name)`: start the program at the NUL-terminated path
/// `name` as a new child with no arguments. Returns the child PID.
#[inline]
pub fn raw_spawn(name: *const u8) -> i64 {
    vdso_call!(SLOT_SPAWN, name, 0u64)
}

/// Like [`raw_spawn`], granting the child the capabilities in
/// `capability_mask` (see `crate::capabilities`). The caller must hold
/// `CAP_SETCAP` and every capability it grants.
#[inline]
pub fn raw_spawn_with_capabilities(name: *const u8, capability_mask: u64) -> i64 {
    vdso_call!(SLOT_SPAWN, name, capability_mask)
}

/// Bazzulto `list(buf, len)`: newline-separated names of the boot ramfs
/// entries. Returns the byte count written.
#[inline]
pub fn raw_list(buf: *mut u8, buf_len: usize) -> i64 {
    vdso_call!(SLOT_LIST, buf, buf_len)
}

/// `wait4(pid, status, options, NULL)`: wait for child `pid` (-1: any). With
/// `options` 1 (WNOHANG) it returns 0 when no child has changed state.
/// Returns the PID and writes the POSIX-encoded status to `*status_out` when
/// it is not null.
#[inline]
pub fn raw_wait(pid: i32, status_out: *mut i32, options: i32) -> i64 {
    vdso_call!(SLOT_WAIT, pid, status_out, options, 0u64)
}

/// `pipe(fds)`: write the read end to `fd_pair[0]` and the write end to
/// `fd_pair[1]`. Returns 0.
#[inline]
pub fn raw_pipe(fd_pair: *mut i32) -> i64 {
    vdso_call!(SLOT_PIPE, fd_pair)
}

/// `dup(fd)`: returns the lowest free fd, a copy of `source_fd`.
#[inline]
pub fn raw_dup(source_fd: i32) -> i64 {
    vdso_call!(SLOT_DUP, source_fd)
}

/// `dup2(source, dest)`: make `dest_fd` a copy of `source_fd`. Returns
/// `dest_fd`.
#[inline]
pub fn raw_dup2(source_fd: i32, dest_fd: i32) -> i64 {
    vdso_call!(SLOT_DUP2, source_fd, dest_fd)
}

/// `mmap(addr, length, prot, flags)` of anonymous memory. Returns the base
/// address.
#[inline]
pub fn raw_mmap(addr: u64, length: u64, prot: i32, flags: i32) -> i64 {
    vdso_call!(SLOT_MMAP, addr, length, prot, flags)
}

/// `munmap(addr, length)`. Returns 0.
#[inline]
pub fn raw_munmap(addr: u64, length: u64) -> i64 {
    vdso_call!(SLOT_MUNMAP, addr, length)
}

/// `fork()`: returns 0 in the child and the child PID in the parent.
#[inline]
pub fn raw_fork() -> i64 {
    vdso_call!(SLOT_FORK)
}

/// `execve(name, argv, envp)`: replace the process image. `argv` and `envp`
/// are NULL-terminated vectors of NUL-terminated strings. Returns only on
/// failure.
#[inline]
pub fn raw_exec(name: *const u8, argv: *const *const u8, envp: *const *const u8) -> i64 {
    vdso_call!(SLOT_EXEC, name, argv, envp)
}

/// `getpid()`: the process ID (the thread-group ID for a thread).
#[inline]
pub fn raw_getpid() -> i64 {
    vdso_call!(SLOT_GETPID)
}

/// `getppid()`: the parent's process ID.
#[inline]
pub fn raw_getppid() -> i64 {
    vdso_call!(SLOT_GETPPID)
}

/// `gettid()`: the calling thread's ID.
#[inline]
pub fn raw_gettid() -> i64 {
    vdso_call!(SLOT_GETTID)
}

/// `clock_gettime(clock, ts)`: write `[seconds, nanoseconds]` (two u64) for
/// clock 0 (REALTIME) or 1 (MONOTONIC) to `timespec_ptr`. Returns 0.
#[inline]
pub fn raw_clock_gettime(clock_id: i32, timespec_ptr: *mut u64) -> i64 {
    vdso_call!(SLOT_CLOCK_GETTIME, clock_id, timespec_ptr)
}

/// `nanosleep(req, NULL)`: sleep for `[seconds, nanoseconds]` at `req`.
/// Returns 0, or `-EINTR` when a signal cut the sleep short.
#[inline]
pub fn raw_nanosleep(req: *const u64) -> i64 {
    vdso_call!(SLOT_NANOSLEEP, req, 0u64)
}

/// `rt_sigaction(signal, new, old, 8)`. `new_act` and `old_act` point to a
/// 152-byte `{sa_handler: u64, sa_flags: u64, sa_restorer: u64, sa_mask:
/// [u64; 16]}`; either may be null.
#[inline]
pub fn raw_sigaction(signal_number: i32, new_act: *const u8, old_act: *mut u8) -> i64 {
    vdso_call!(SLOT_SIGACTION, signal_number, new_act, old_act, 8u64)
}

/// `kill(pid, signal)`. Returns 0.
#[inline]
pub fn raw_kill(pid: i32, signal_number: i32) -> i64 {
    vdso_call!(SLOT_KILL, pid, signal_number)
}

/// `creat(name, mode)`: create or truncate the file, open for writing.
/// Returns the fd.
#[inline]
pub fn raw_creat(name: *const u8, mode: u32) -> i64 {
    vdso_call!(SLOT_CREAT, name, mode)
}

/// `unlink(name)`. Returns 0.
#[inline]
pub fn raw_unlink(name: *const u8) -> i64 {
    vdso_call!(SLOT_UNLINK, name)
}

/// `fstat(fd, buf)`: write the kernel's 128-byte stat record to `stat_buf`
/// (ino u64 at +8, mode u32 at +16, nlink u32 at +20, uid/gid u32 at +24/+28,
/// size u64 at +40, blksize at +48, 512-byte blocks at +56, then access,
/// modification and change times as seconds/nanoseconds pairs from +72;
/// layout in `kernel/src/systemcalls/io.rs`). Returns 0.
#[inline]
pub fn raw_fstat(fd: i32, stat_buf: *mut u8) -> i64 {
    vdso_call!(SLOT_FSTAT, fd, stat_buf)
}

/// Bazzulto `setfgpid(pid)`: make `pid`'s process group the terminal's
/// foreground group (a wrapper of `tcsetpgrp`).
#[inline]
pub fn raw_setfgpid(pid: i32) -> i64 {
    vdso_call!(SLOT_SETFGPID, pid)
}

/// `setpgid(pid, pgid)`: move process `pid` (0: the caller) to group `pgid`
/// (0: its own).
#[inline]
pub fn raw_setpgid(pid: i32, pgid: i32) -> i64 {
    vdso_call!(SLOT_SETPGID, pid, pgid)
}

/// `tcsetpgrp(fd, pgid)`: make `pgid` the foreground group of the terminal.
#[inline]
pub fn raw_tcsetpgrp(fd: i32, pgid: i32) -> i64 {
    vdso_call!(SLOT_TCSETPGRP, fd, pgid)
}

/// `getcwd(buf, len)`: write the NUL-terminated working directory. Returns
/// the byte count including the NUL.
#[inline]
pub fn raw_getcwd(buf: *mut u8, buf_len: usize) -> i64 {
    vdso_call!(SLOT_GETCWD, buf, buf_len)
}

/// `mkdir(path, mode)`. Returns 0.
#[inline]
pub fn raw_mkdir(path: *const u8, mode: u32) -> i64 {
    vdso_call!(SLOT_MKDIR, path, mode)
}

/// `getdents64(fd, buf, len)`: fill `buf` with `linux_dirent64` records
/// (ino u64, off u64, reclen u16, type u8, NUL-terminated name). Returns the
/// byte count, 0 at the end of the directory.
#[inline]
pub fn raw_getdents64(fd: i32, buf: *mut u8, buf_len: usize) -> i64 {
    vdso_call!(SLOT_GETDENTS64, fd, buf, buf_len)
}

/// `chdir(path)`. Returns 0.
#[inline]
pub fn raw_chdir(path: *const u8) -> i64 {
    vdso_call!(SLOT_CHDIR, path)
}

/// `getrusage(who, buf)`: `who` 0 (SELF), -1 (CHILDREN) or 1 (THREAD).
/// Writes four u64 to `buf`: user seconds, user microseconds, system
/// seconds, system microseconds. Returns 0.
#[inline]
pub fn raw_getrusage(who: i32, buf: *mut u8) -> i64 {
    vdso_call!(SLOT_GETRUSAGE, who, buf)
}

/// Bazzulto `framebuffer_map(out)`: map the boot framebuffer and write its
/// description to `out`. Needs `CAP_DISPLAY`.
#[inline]
pub fn raw_framebuffer_map(out: *mut u64) -> i64 {
    vdso_call!(SLOT_FRAMEBUFFER_MAP, out)
}

/// `umask(mask)`: set the file-creation mask; returns the previous one.
#[inline]
pub fn raw_umask(mask: u32) -> u32 {
    vdso_call!(SLOT_UMASK, mask) as u32
}

/// `sigaltstack(new, old)` with 24-byte `{ss_sp: u64, ss_flags: u32, pad,
/// ss_size: u64}` structures; either may be null.
#[inline]
pub fn raw_sigaltstack(new_stack: *const u8, old_stack: *mut u8) -> i64 {
    vdso_call!(SLOT_SIGALTSTACK, new_stack, old_stack)
}

/// `alarm(seconds)`: schedule SIGALRM (0 cancels). Returns the seconds left
/// on the previous alarm.
#[inline]
pub fn raw_alarm(seconds: u64) -> u64 {
    vdso_call!(SLOT_ALARM, seconds) as u64
}

/// Reboot the machine (PSCI SYSTEM_RESET). Does not return when permitted.
#[inline]
pub fn raw_machine_reboot() -> ! {
    vdso_call!(SLOT_MACHINE_REBOOT);
    loop {}
}

/// Power the machine off (PSCI SYSTEM_OFF). Does not return when permitted.
#[inline]
pub fn raw_machine_poweroff() -> ! {
    vdso_call!(SLOT_MACHINE_POWEROFF);
    loop {}
}

/// Bazzulto `mount(source, target, fstype)`: mount the device path `source`
/// (`//dev:diskb:1/`) at `target` as `fstype`. Returns 0.
#[inline]
pub fn raw_mount(source: *const u8, target: *const u8, fstype: *const u8) -> i64 {
    vdso_call!(SLOT_MOUNT, source, target, fstype)
}

/// Bazzulto `getmounts(buf, len)`: serialize the mount table. With a null or
/// too small `buf`, returns the size needed; otherwise the bytes written.
/// Each record: u8 length + mountpoint, u8 length + source, u8 length +
/// fstype, u64 total 512-byte blocks, u64 free blocks.
#[inline]
pub fn raw_getmounts(buf_ptr: *mut u8, buf_len: usize) -> i64 {
    vdso_call!(SLOT_GETMOUNTS, buf_ptr, buf_len)
}

/// `uname(buf)`: write six 65-byte NUL-terminated fields (sysname, nodename,
/// release, version, machine, domainname) to `buf`. Returns 0.
#[inline]
pub fn raw_uname(buf: *mut u8) -> i64 {
    vdso_call!(SLOT_UNAME, buf)
}

/// Bazzulto `sysinfo(buf)`: write four u64 to `buf`: uptime seconds, total
/// RAM bytes, free RAM bytes, process count. Returns 0.
#[inline]
pub fn raw_sysinfo(buf: *mut u64) -> i64 {
    vdso_call!(SLOT_SYSINFO, buf)
}

/// `symlink(target, linkpath)`. Returns 0.
#[inline]
pub fn raw_symlink(target: *const u8, linkpath: *const u8) -> i64 {
    vdso_call!(SLOT_SYMLINK, target, linkpath)
}

/// `setuid(uid)`. Returns 0.
#[inline]
pub fn raw_setuid(uid: u32) -> i64 {
    vdso_call!(SLOT_SETUID, uid)
}

/// `setgid(gid)`. Returns 0.
#[inline]
pub fn raw_setgid(gid: u32) -> i64 {
    vdso_call!(SLOT_SETGID, gid)
}

/// `getuid()`: the real user ID.
#[inline]
pub fn raw_getuid() -> u32 {
    vdso_call!(SLOT_GETUID) as u32
}

/// `getgid()`: the real group ID.
#[inline]
pub fn raw_getgid() -> u32 {
    vdso_call!(SLOT_GETGID) as u32
}

/// `geteuid()`: the effective user ID.
#[inline]
pub fn raw_geteuid() -> u32 {
    vdso_call!(SLOT_GETEUID) as u32
}

/// `getegid()`: the effective group ID.
#[inline]
pub fn raw_getegid() -> u32 {
    vdso_call!(SLOT_GETEGID) as u32
}

/// `getgroups(size, list)`: with `size` 0 returns the number of
/// supplementary groups; otherwise fills `list[..size]` and returns the
/// count.
#[inline]
pub fn raw_getgroups(size: i32, list: *mut u32) -> i64 {
    vdso_call!(SLOT_GETGROUPS, size, list)
}

/// `tcgetattr(fd, termios)`: fill the 48-byte termios at `termios_ptr`.
/// `-ENOTTY` when `fd` is not the terminal.
#[inline]
pub fn raw_tcgetattr(fd: i32, termios_ptr: *mut u8) -> i64 {
    vdso_call!(SLOT_TCGETATTR, fd, termios_ptr)
}

/// `tcsetattr(fd, actions, termios)` from the 48-byte termios at
/// `termios_ptr`.
#[inline]
pub fn raw_tcsetattr(fd: i32, optional_actions: i32, termios_ptr: *const u8) -> i64 {
    vdso_call!(SLOT_TCSETATTR, fd, optional_actions, termios_ptr)
}

/// `dirfd` value meaning "relative to the current working directory".
pub const AT_FDCWD: i32 = -100;

/// `rmdir(path)`. Returns 0.
#[inline]
pub fn raw_rmdir(path: *const u8) -> i64 {
    vdso_call!(SLOT_RMDIR, path)
}

/// `rename(old, new)`, replacing `new_path`. Returns 0.
#[inline]
pub fn raw_rename(old_path: *const u8, new_path: *const u8) -> i64 {
    vdso_call!(SLOT_RENAME, old_path, new_path)
}

/// `getrandom(buf, len, flags)`: fill `buf` with `len` bytes from the
/// kernel's random source; returns the count written. `flags` is ignored.
/// The source is not cryptographic yet (`docs/debt/security-permissions.md`).
#[inline]
pub fn raw_getrandom(buf: *mut u8, len: usize, flags: u32) -> i64 {
    vdso_call!(SLOT_GETRANDOM, buf, len, flags)
}

/// `fsync(fd)`. Returns 0.
#[inline]
pub fn raw_fsync(fd: i32) -> i64 {
    vdso_call!(SLOT_FSYNC, fd)
}

/// `ioctl(fd, request, argument)` with a Linux request number (e.g.
/// TIOCGWINSZ 0x5413).
#[inline]
pub fn raw_ioctl(fd: i32, request: u64, argument: u64) -> i64 {
    vdso_call!(SLOT_IOCTL, fd, request, argument)
}

/// `chmod(path, mode)`. Returns 0.
#[inline]
pub fn raw_chmod(path: *const u8, mode: u32) -> i64 {
    vdso_call!(SLOT_CHMOD, path, mode)
}

/// `chown(path, uid, gid)`; `u32::MAX` keeps that ID. Returns 0.
#[inline]
pub fn raw_chown(path: *const u8, user_id: u32, group_id: u32) -> i64 {
    vdso_call!(SLOT_CHOWN, path, user_id, group_id)
}

/// `fstatat(dirfd, path, buf, flags)`: like [`raw_fstat`] by path.
#[inline]
pub fn raw_fstatat(dirfd: i32, path: *const u8, stat_buf: *mut u8, flags: i32) -> i64 {
    vdso_call!(SLOT_FSTATAT, dirfd as i64, path, stat_buf, flags)
}

/// `readlink(path, buf, len)`: the link target, not NUL-terminated. Returns
/// the byte count.
#[inline]
pub fn raw_readlink(path: *const u8, buf: *mut u8, buf_len: usize) -> i64 {
    vdso_call!(SLOT_READLINK, path, buf, buf_len)
}

/// `link(old, new)`: create the hard link `new_path`. Returns 0.
#[inline]
pub fn raw_link(old_path: *const u8, new_path: *const u8) -> i64 {
    vdso_call!(SLOT_LINK, old_path, new_path)
}

/// `utimensat(dirfd, path, times, flags)`: `times` points to two
/// `[seconds, nanoseconds]` pairs (access, modification), or is null for
/// "now". Returns 0.
#[inline]
pub fn raw_utimensat(dirfd: i32, path: *const u8, times: *const u64, flags: i32) -> i64 {
    vdso_call!(SLOT_UTIMENSAT, dirfd as i64, path, times, flags)
}

/// `sethostname(name, length)` (root only). Returns 0.
#[inline]
pub fn raw_sethostname(name: *const u8, length: usize) -> i64 {
    vdso_call!(SLOT_SETHOSTNAME, name, length)
}

/// `futex(word, operation, value, timeout)` with operation 0 (WAIT: sleep
/// while `*word == value`; `-EAGAIN` if it differs) or 1 (WAKE: wake up to
/// `value` waiters; returns the count). The kernel ignores `timeout`.
#[inline]
pub fn raw_futex(word: *mut u32, operation: i32, value: u32, timeout: *const u64) -> i64 {
    vdso_call!(SLOT_FUTEX, word, operation, value, timeout)
}

/// `poll(fds, count, timeout_milliseconds)`: wait until one of the `count`
/// Linux `struct pollfd` entries at `fds` (`{ fd: i32, events: i16,
/// revents: i16 }`) is ready, the timeout passes (negative: no limit) or a
/// signal arrives (`-EINTR`). Returns how many entries have a non-zero
/// `revents`.
#[inline]
pub fn raw_poll(fds: *mut u8, count: usize, timeout_milliseconds: i32) -> i64 {
    vdso_call!(SLOT_POLL, fds, count, timeout_milliseconds)
}

/// `fcntl(fd, command, argument)`.
#[inline]
pub fn raw_fcntl(fd: i32, command: i32, argument: u64) -> i64 {
    vdso_call!(SLOT_FCNTL, fd, command, argument)
}

/// Register the caller as the Binary Permission Model daemon.
#[inline]
pub fn raw_bpm_register() -> i64 {
    vdso_call!(SLOT_BPM_REGISTER)
}

/// Copy the next permission request into `buf` without blocking. Returns its
/// size, 0 when none is pending; a size above `len` means nothing was copied
/// and the request is still queued.
#[inline]
pub fn raw_bpm_read_request(buf: *mut u8, len: usize) -> i64 {
    vdso_call!(SLOT_BPM_READ_REQUEST, buf, len)
}

/// Answer the request of `blocked_pid` with `decision` and the granted patterns.
#[inline]
pub fn raw_bpm_respond(blocked_pid: u32, decision: u32, patterns: *const u8, len: usize) -> i64 {
    vdso_call!(SLOT_BPM_RESPOND, blocked_pid, decision, patterns, len)
}

/// `socket(domain, type, protocol)`: a new socket. The kernel supports only
/// `domain` 1 (`AF_UNIX`) with `type` 1 (`SOCK_STREAM`) or 2 (`SOCK_DGRAM`).
/// Returns the new fd.
#[inline]
pub fn raw_socket(domain: i32, socket_type: i32, protocol: i32) -> i64 {
    vdso_call!(SLOT_SOCKET, domain, socket_type, protocol)
}

/// `bind(fd, address, length)`: give the socket the name in the
/// `sockaddr_un` at `address` (`length` bytes). Returns 0.
#[inline]
pub fn raw_bind(fd: i32, address: *const u8, length: usize) -> i64 {
    vdso_call!(SLOT_BIND, fd, address, length)
}

/// `listen(fd, backlog)`: accept connections on a bound socket. Returns 0.
#[inline]
pub fn raw_listen(fd: i32, backlog: i32) -> i64 {
    vdso_call!(SLOT_LISTEN, fd, backlog)
}

/// `accept(fd, address, length)`: wait for the next connection and return
/// the fd of its server end. `address` and `length` may both be null.
#[inline]
pub fn raw_accept(fd: i32, address: *mut u8, length: *mut u32) -> i64 {
    vdso_call!(SLOT_ACCEPT, fd, address, length)
}

/// `connect(fd, address, length)`: connect to the listening socket named by
/// the `sockaddr_un` at `address`. Needs write permission on the socket
/// file (`EACCES`). Returns 0.
#[inline]
pub fn raw_connect(fd: i32, address: *const u8, length: usize) -> i64 {
    vdso_call!(SLOT_CONNECT, fd, address, length)
}
