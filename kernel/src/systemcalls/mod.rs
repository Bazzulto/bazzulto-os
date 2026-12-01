// systemcalls/mod.rs — System call dispatch and shared infrastructure.
//
// ┌─────────────────────────────────────────────────────────────────────┐
// │  SYSCALL ABI — FROZEN AT v0.2                                      │
// │                                                                     │
// │  Syscall numbers 0–179 are immutable.                               │
// │  To add a new syscall, use the next available number >= 180.        │
// │  Never reassign an existing number.                                 │
// │                                                                     │
// │  Authoritative reference: docs/specs/syscall-abi.md                 │
// └─────────────────────────────────────────────────────────────────────┘
//
// Syscall ABI (AAPCS64 + Linux-compatible convention):
//   x8  = syscall number
//   x0–x5 = arguments (arg0..arg5)
//   x0  = return value on exit
//
// All handlers take (*mut ExceptionFrame) and modify frame.x[0] to set the
// return value.
//
// Reference:
//   Linux kernel arch/arm64/kernel/syscall.c — syscall entry.
//   POSIX.1-2017 — syscall semantics.

use crate::arch::arm64::exceptions::ExceptionFrame;

// ---------------------------------------------------------------------------
// Syscall number constants
// ---------------------------------------------------------------------------

pub mod numbers {
    pub const EXIT:          u64 = 0;
    pub const WRITE:         u64 = 1;
    pub const READ:          u64 = 2;
    pub const YIELD:         u64 = 3;
    pub const OPEN:          u64 = 4;
    pub const CLOSE:         u64 = 5;
    pub const SEEK:          u64 = 6;
    pub const SPAWN:         u64 = 7;
    pub const LIST:          u64 = 8;
    pub const WAIT:          u64 = 9;
    pub const PIPE:          u64 = 10;
    pub const DUP:           u64 = 11;
    pub const DUP2:          u64 = 12;
    pub const MMAP:          u64 = 13;
    pub const MUNMAP:        u64 = 14;
    pub const FORK:          u64 = 15;
    pub const EXEC:          u64 = 16;
    pub const GETPID:        u64 = 17;
    pub const GETPPID:       u64 = 18;
    pub const CLOCK_GETTIME: u64 = 19;
    pub const NANOSLEEP:     u64 = 20;
    pub const SIGACTION:     u64 = 21;
    pub const KILL:          u64 = 22;
    pub const SIGRETURN:     u64 = 23;
    pub const CREAT:         u64 = 24;
    pub const UNLINK:        u64 = 25;
    pub const FSTAT:         u64 = 26;
    pub const SETFGPID:      u64 = 27;
    pub const DISK_INFO:     u64 = 28;
    pub const GETRANDOM:     u64 = 29;
    pub const NICE:          u64 = 30;
    pub const GETPRIORITY:   u64 = 31;
    pub const SETPRIORITY:   u64 = 32;
    pub const GETRLIMIT:     u64 = 33;
    pub const SETRLIMIT:     u64 = 34;
    pub const GETPGRP:       u64 = 35;
    pub const SETPGID:       u64 = 36;
    pub const GETSID:        u64 = 37;
    pub const SETSID:        u64 = 38;
    pub const TCGETPGRP:     u64 = 39;
    pub const TCSETPGRP:     u64 = 40;
    // Phase 8 — POSIX syscalls
    pub const UNAME:         u64 = 41;
    pub const SYSINFO:       u64 = 42;
    pub const SIGPROCMASK:   u64 = 43;
    pub const SIGPENDING:    u64 = 44;
    pub const SIGSUSPEND:    u64 = 45;
    pub const GETRUSAGE:     u64 = 46;
    pub const PRCTL:         u64 = 47;
    pub const GETTIMEOFDAY:  u64 = 48;
    pub const POLL:          u64 = 49;
    pub const GETUID:        u64 = 50;
    pub const GETGID:        u64 = 51;
    // Phase 9 — VFS syscalls
    pub const CHDIR:         u64 = 52;
    pub const GETCWD:        u64 = 53;
    pub const MKDIR:         u64 = 54;
    pub const RMDIR:         u64 = 55;
    pub const RENAME:        u64 = 56;
    pub const GETDENTS64:    u64 = 57;
    pub const TRUNCATE:      u64 = 58;
    pub const FSYNC:         u64 = 59;
    // Phase 10 — Terminal / TTY
    pub const IOCTL:         u64 = 60;
    pub const TCGETATTR:     u64 = 61;
    pub const TCSETATTR:     u64 = 62;
    // Phase 11 — Futex / threading primitives
    pub const FUTEX:         u64 = 63;
    // Phase 12 — epoll
    pub const EPOLL_CREATE1: u64 = 64;
    pub const EPOLL_CTL:     u64 = 65;
    pub const EPOLL_WAIT:    u64 = 66;
    // Phase 13 — POSIX threads primitives
    pub const CLONE:         u64 = 67;
    pub const SET_TLS:       u64 = 68;
    pub const GETTID:        u64 = 69;
    // Display
    pub const FRAMEBUFFER_MAP: u64 = 70;
    // Phase 14 — FIFOs (named pipes) and POSIX semaphores
    pub const MKFIFO:       u64 = 71;
    pub const SEM_OPEN:     u64 = 72;
    pub const SEM_CLOSE:    u64 = 73;
    pub const SEM_WAIT:     u64 = 74;
    pub const SEM_TRYWAIT:  u64 = 75;
    pub const SEM_POST:     u64 = 76;
    pub const SEM_UNLINK:   u64 = 77;
    pub const SEM_GETVALUE: u64 = 78;
    // Phase 15 — Unix domain sockets
    pub const SOCKET:      u64 = 79;
    pub const BIND:        u64 = 80;
    pub const LISTEN:      u64 = 81;
    pub const ACCEPT:      u64 = 82;
    pub const CONNECT:     u64 = 83;
    pub const SEND:        u64 = 84;
    pub const RECV:        u64 = 85;
    pub const SHUTDOWN:    u64 = 86;
    pub const GETSOCKNAME: u64 = 87;
    pub const GETPEERNAME: u64 = 88;
    pub const SOCKETPAIR:  u64 = 89;
    // Phase 15 — POSIX message queues
    pub const MQ_OPEN:    u64 = 90;
    pub const MQ_CLOSE:   u64 = 91;
    pub const MQ_SEND:    u64 = 92;
    pub const MQ_RECEIVE: u64 = 93;
    pub const MQ_UNLINK:  u64 = 94;
    pub const MQ_GETATTR: u64 = 95;
    // Phase 16 — POSIX I/O multiplexing
    pub const SELECT:     u64 = 96;
    // Phase 17 — Process model extensions
    pub const UMASK:            u64 = 97;
    pub const SIGALTSTACK:      u64 = 98;
    // Phase 18 — POSIX alarm + machine control
    pub const ALARM:            u64 = 99;
    pub const MACHINE_REBOOT:   u64 = 100;
    pub const MACHINE_POWEROFF: u64 = 101;
    // Phase 19 — POSIX UID/GID
    pub const GETEUID:  u64 = 102;
    pub const GETEGID:  u64 = 103;
    pub const SETUID:   u64 = 104;
    pub const SETGID:   u64 = 105;
    pub const SETEUID:  u64 = 106;
    pub const SETEGID:  u64 = 107;
    pub const CHMOD:    u64 = 108;
    pub const FCHMOD:   u64 = 109;
    pub const CHOWN:    u64 = 110;
    pub const FCHOWN:   u64 = 111;
    pub const LCHOWN:   u64 = 112;
    pub const MOUNT:      u64 = 113;
    pub const GETMOUNTS:  u64 = 114;
    // musl/Linux ABI compatibility (numbers 115–161)
    pub const SET_TID_ADDRESS:  u64 = 115;
    pub const SET_ROBUST_LIST:  u64 = 116;
    pub const GET_ROBUST_LIST:  u64 = 117;
    pub const EXIT_GROUP:       u64 = 118;
    pub const BRK:              u64 = 119;
    pub const OPENAT:           u64 = 120;
    pub const FSTATAT:          u64 = 121;
    pub const UNLINKAT:         u64 = 122;
    pub const MKDIRAT:          u64 = 123;
    pub const FTRUNCATE:        u64 = 124;
    pub const FDATASYNC:        u64 = 125;
    pub const PIPE2:            u64 = 126;
    pub const DUP3:             u64 = 127;
    pub const FCNTL:            u64 = 128;
    pub const MPROTECT:         u64 = 129;
    pub const ACCESS:           u64 = 130;
    pub const READLINK:         u64 = 131;
    pub const CLOCK_NANOSLEEP:  u64 = 132;
    pub const CLOCK_GETRES:     u64 = 133;
    pub const WAITID:           u64 = 134;
    pub const TKILL:            u64 = 135;
    pub const TGKILL:           u64 = 136;
    pub const MREMAP:           u64 = 137;
    pub const MADVISE:          u64 = 138;
    pub const MSYNC:            u64 = 139;
    pub const SYMLINK:          u64 = 140;
    pub const LINK:             u64 = 141;
    pub const READLINKAT:       u64 = 142;
    pub const FCHOWNAT:         u64 = 143;
    pub const FCHMODAT:         u64 = 144;
    pub const FCHDIR:           u64 = 145;
    pub const STATX:            u64 = 146;
    pub const READV:            u64 = 147;
    pub const WRITEV:           u64 = 148;
    pub const PREAD64:          u64 = 149;
    pub const PWRITE64:         u64 = 150;
    pub const RENAMEAT:         u64 = 151;
    pub const TIMES:            u64 = 152;
    pub const GETGROUPS:        u64 = 153;
    pub const GETPGID:          u64 = 154;
    pub const CLOCK_SETTIME:    u64 = 155;
    pub const TIMER_CREATE:     u64 = 156;
    pub const TIMER_SETTIME:    u64 = 157;
    pub const TIMER_GETTIME:    u64 = 158;
    pub const TIMER_DELETE:     u64 = 159;
    pub const SETITIMER:        u64 = 160;
    pub const GETITIMER:        u64 = 161;
    // SCM_RIGHTS support — added in v0.3 (M2)
    pub const SENDMSG:          u64 = 162;
    pub const RECVMSG:          u64 = 163;
    // M3 — POSIX identity extensions
    pub const SETREUID:         u64 = 164;
    pub const SETREGID:         u64 = 165;
    pub const SETGROUPS:        u64 = 166;
    // M5 — Binary Permission Model IPC
    pub const BPM_REGISTER:     u64 = 167;  // sys_register_permissiond
    pub const BPM_READ_REQUEST: u64 = 168;  // permissiond reads next request
    pub const BPM_RESPOND:      u64 = 169;  // permissiond submits decision
    pub const UTIMENSAT:        u64 = 170;
    pub const SETHOSTNAME:      u64 = 171;
    pub const SYNC:             u64 = 172;
    // The *at calls that had no entry of their own (bz-65y)
    pub const FACCESSAT:        u64 = 173;
    pub const LINKAT:           u64 = 174;
    pub const SYMLINKAT:        u64 = 175;
    // poll and select with a struct timespec timeout and a temporary signal
    // mask (Linux ppoll, pselect6). POLL (49) and SELECT (96) keep their
    // millisecond and timeval timeouts.
    pub const PPOLL:            u64 = 176;
    pub const PSELECT6:         u64 = 177;
    // renameat with RENAME_NOREPLACE / RENAME_EXCHANGE (Linux renameat2).
    pub const RENAMEAT2:        u64 = 178;
    // epoll_wait with a temporary signal mask (Linux epoll_pwait).
    pub const EPOLL_PWAIT:      u64 = 179;
}

use numbers::*;

// ---------------------------------------------------------------------------
// Submodule declarations
// ---------------------------------------------------------------------------

mod process;
pub(crate) use process::kill_current_process;

/// Deliver one pending signal to the current process before it returns to EL0.
pub(crate) unsafe fn deliver_pending_signals(frame: *mut ExceptionFrame) {
    signals::deliver_pending_signals(frame, None);
}
mod io;
mod memory;
mod signals;
mod time;
mod scheduler;
mod vfs;
mod terminal;
mod threads;
mod bpm;
mod identity;
mod system;
mod multiplexing;
pub mod posix_abi;

use self::process::*;
use self::io::*;
use self::memory::*;
use self::signals::*;
use self::time::*;
use self::scheduler::*;
// Terminal job control, used by drivers/tty.rs.
pub use self::scheduler::{session_has_terminal, terminal_foreground_pgid, terminal_read_check};
use self::vfs::*;
// Named sockets are created by ipc/socket.rs through the same path as FIFOs.
pub(crate) use self::vfs::{make_special_node, resolve_to_absolute};
use self::terminal::*;
use self::threads::*;
use self::identity::*;
use self::system::*;
use self::multiplexing::*;

// ---------------------------------------------------------------------------
// Error codes (negated POSIX errno values)
// ---------------------------------------------------------------------------

const EPERM:    i64 = -1;
const ENOENT:   i64 = -2;
const ESRCH:    i64 = -3;
const EINTR:    i64 = -4;
const E2BIG:    i64 = -7;
const ENOEXEC:  i64 = -8;
const EBADF:    i64 = -9;
const ECHILD:   i64 = -10;
const EAGAIN:   i64 = -11;
const ENOMEM:   i64 = -12;
const EACCES:   i64 = -13;
const EFAULT:   i64 = -14;
const EIO:      i64 = -5;
const EEXIST:   i64 = -17;
const ENOTDIR:  i64 = -20;
const EINVAL:   i64 = -22;
const EMFILE:   i64 = -24;
const ENOTTY:   i64 = -25;
const EPIPE:    i64 = -32;
const ENAMETOOLONG: i64 = -36;
const ENOSYS:   i64 = -38;
const ESPIPE:   i64 = -29;

// ---------------------------------------------------------------------------
// mmap flags (Linux ABI values for AArch64)
// ---------------------------------------------------------------------------

/// MAP_SHARED — changes are visible to other processes mapping the same region.
/// Linux value: 0x01.
const MAP_SHARED: i32 = 0x01;

/// MAP_FIXED — place the mapping at exactly the requested address.
/// Any pre-existing mappings in the range are silently replaced.
/// Linux value: 0x10.
const MAP_FIXED: i32 = 0x10;

/// MAP_ANONYMOUS — not backed by a file; contents initialised to zero.
/// Linux value: 0x20.
const MAP_ANONYMOUS: i32 = 0x20;

// ---------------------------------------------------------------------------
// open(2) flags (Linux ABI values for AArch64)
// ---------------------------------------------------------------------------

/// O_CREAT — create the file if it does not exist.
/// Linux AArch64 value: 0x40.
const O_CREAT: i32 = 0x40;

/// O_EXCL — fail with EEXIST if the file already exists (used with O_CREAT).
/// Linux AArch64 value: 0x80.
const O_EXCL: i32 = 0x80;

/// O_TRUNC — truncate the file to zero length on open.
/// Linux AArch64 value: 0x200.
const O_TRUNC: i32 = 0x200;

/// O_NONBLOCK — non-blocking I/O.  On pipes, returns EAGAIN instead of blocking.
/// Linux AArch64 value: 0x800.
const O_NONBLOCK: i32 = 0x800;

/// O_CLOEXEC — close FD on exec().
/// Linux AArch64 value: 0x80000.
const O_CLOEXEC: i32 = 0x80000;

// ---------------------------------------------------------------------------
// futex operation codes (Linux ABI values)
// ---------------------------------------------------------------------------

/// FUTEX_WAIT — sleep if `*uaddr == val`.
const FUTEX_WAIT: i32 = 0;

/// FUTEX_WAKE — wake up to `val` waiters on `uaddr`.
const FUTEX_WAKE: i32 = 1;

// ---------------------------------------------------------------------------
// AT_* constants for *at() syscalls (Linux ABI values)
// ---------------------------------------------------------------------------

/// AT_FDCWD — special dirfd value meaning "use process current working directory".
/// Linux value: -100 (as i32).
const AT_FDCWD: i32 = -100;

/// AT_REMOVEDIR — flag for unlinkat: act like rmdir rather than unlink.
/// Linux value: 0x200.
const AT_REMOVEDIR: i32 = 0x200;

/// AT_SYMLINK_NOFOLLOW — act on a symbolic link in the last component
/// itself, not on its target (fstatat, fchownat, fchmodat, utimensat,
/// faccessat). Linux value: 0x100.
const AT_SYMLINK_NOFOLLOW: i32 = 0x100;

/// AT_EACCESS — faccessat checks with the effective ids instead of the real
/// ones. Linux value: 0x200 (the same bit as AT_REMOVEDIR; each call knows
/// which one it means).
const AT_EACCESS: i32 = 0x200;

/// AT_SYMLINK_FOLLOW — linkat follows a symbolic link in the source path.
/// Linux value: 0x400.
const AT_SYMLINK_FOLLOW: i32 = 0x400;

/// AT_EMPTY_PATH — an empty path names the file open on `dirfd` itself
/// (fstatat, statx; musl's fstat falls back to it). Linux value: 0x1000.
const AT_EMPTY_PATH: i32 = 0x1000;

// ---------------------------------------------------------------------------
// FutexTable — global wait queue for futex(2)
// ---------------------------------------------------------------------------

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::collections::VecDeque;
use core::cell::UnsafeCell;

use crate::process::Pid;

/// Per-address queue of sleeping process IDs.
///
/// Key: user virtual address (u64, page-aligned not required — exact address
///   as passed by the futex syscall).
/// Value: ordered queue of PIDs waiting on that address (FIFO wake order).
struct FutexTable(UnsafeCell<BTreeMap<u64, VecDeque<Pid>>>);

// SAFETY: Bazzulto OS is single-core with IRQs disabled during all kernel
// operations. There is never concurrent access to FutexTable from multiple
// hardware threads.
unsafe impl Sync for FutexTable {}

static FUTEX_TABLE: FutexTable = FutexTable(UnsafeCell::new(BTreeMap::new()));

// ---------------------------------------------------------------------------
// User pointer validation
// ---------------------------------------------------------------------------

/// The descriptor table of the current task (shared by its threads).
pub(crate) unsafe fn current_descriptor_table()
    -> Option<alloc::sync::Arc<crate::sync::SpinLock<crate::fs::vfs::FileDescriptorTable>>>
{
    crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process().map(|process| alloc::sync::Arc::clone(&process.file_descriptor_table))
    })
}

/// The open file description behind `fd` in the current task, or `None`
/// (EBADF) when `fd` is not open. This is Linux `fdget`: the table lock is
/// held only for the lookup, so the caller may then do I/O that sleeps
/// (see the locking rule on `FileDescriptorTable`). The description stays
/// alive while the caller holds it, even if another thread closes `fd`.
pub(crate) unsafe fn current_file(fd: i32) -> Option<alloc::sync::Arc<crate::fs::vfs::FileDescriptor>> {
    if fd < 0 {
        return None;
    }
    let table = current_descriptor_table()?;
    let description = table.lock().get_shared(fd as usize);
    description
}

/// Return `true` if the range `[ptr, ptr + len)` is entirely within
/// user virtual address space and does not start at the null page.
///
/// Checks:
///   1. `ptr` is not null (>= PAGE_SIZE = 4096).
///   2. `ptr + len` does not overflow u64.
///   3. `ptr + len <= USER_ADDR_LIMIT` (2^48 on AArch64 with T0SZ=16).
///
/// This does NOT verify that the pages are mapped: another thread can unmap
/// them at any moment. The copy routines below find out by trying, and turn
/// a fault into EFAULT (`arch::arm64::user_access`). Never dereference a
/// user pointer directly, even after this check.
///
/// Reference: Linux arch/arm64/include/asm/uaccess.h `access_ok()`.
#[inline]
pub(crate) fn validate_user_pointer(ptr: u64, len: usize) -> bool {
    const PAGE_SIZE: u64 = 4096;
    let end = ptr.wrapping_add(len as u64);
    ptr >= PAGE_SIZE
        && end >= ptr                              // no overflow
        && end <= crate::process::USER_ADDR_LIMIT
}

/// Copy `kernel_dst.len()` bytes from user address `user_src` into `kernel_dst`.
///
/// Returns `Err(EFAULT)` if the range is outside user space or a page in it
/// is not readable by the process. Together with `copy_to_user` this is the
/// only way the kernel reads or writes user memory; touches user memory, so
/// it must not run inside `with_scheduler`.
///
/// Reference: Linux `copy_from_user()` (arch/arm64/include/asm/uaccess.h).
pub(crate) unsafe fn copy_from_user(user_src: *const u8, kernel_dst: &mut [u8]) -> Result<(), i64> {
    let len = kernel_dst.len();
    if len == 0 {
        return Ok(());
    }
    if !validate_user_pointer(user_src as u64, len)
        || !crate::arch::arm64::user_access::copy_bytes_from_user(kernel_dst, user_src)
    {
        return Err(EFAULT);
    }
    Ok(())
}

/// Copy `kernel_src` to user address `user_dst`.
///
/// Returns `Err(EFAULT)` if the range is outside user space or a page in it
/// is not writable by the process. Bytes before the faulting page may have
/// been written already.
///
/// Reference: Linux `copy_to_user()` (arch/arm64/include/asm/uaccess.h).
pub(crate) unsafe fn copy_to_user(user_dst: *mut u8, kernel_src: &[u8]) -> Result<(), i64> {
    let len = kernel_src.len();
    if len == 0 {
        return Ok(());
    }
    if !validate_user_pointer(user_dst as u64, len)
        || !crate::arch::arm64::user_access::copy_bytes_to_user(user_dst, kernel_src)
    {
        return Err(EFAULT);
    }
    Ok(())
}

/// Read a single value of type T from user address space.
///
/// `T` must be plain data that is valid for every bit pattern (integers,
/// `#[repr(C)]` structs of integers): the bytes come from the process.
pub(crate) unsafe fn get_user<T: Copy>(user_ptr: *const T) -> Result<T, i64> {
    let mut value = core::mem::MaybeUninit::<T>::uninit();
    let bytes = core::slice::from_raw_parts_mut(value.as_mut_ptr() as *mut u8, core::mem::size_of::<T>());
    copy_from_user(user_ptr as *const u8, bytes)?;
    Ok(value.assume_init())
}

/// Write a single value of type T to user address space.
pub(crate) unsafe fn put_user<T: Copy>(user_ptr: *mut T, value: T) -> Result<(), i64> {
    let bytes = core::slice::from_raw_parts(&value as *const T as *const u8, core::mem::size_of::<T>());
    copy_to_user(user_ptr as *mut u8, bytes)
}

/// Copy `length` bytes from user memory into a new heap buffer (the source
/// of a `write`, a socket message, ...). ENOMEM when the heap is exhausted.
pub(crate) unsafe fn copy_bytes_from_user(user_src: *const u8, length: usize) -> Result<alloc::vec::Vec<u8>, i64> {
    if !validate_user_pointer(user_src as u64, length) && length != 0 {
        return Err(EFAULT);
    }
    let mut buffer = alloc::vec::Vec::new();
    buffer.try_reserve_exact(length).map_err(|_| ENOMEM)?;
    buffer.resize(length, 0);
    copy_from_user(user_src, &mut buffer)?;
    Ok(buffer)
}

/// A zeroed heap buffer for data on its way to user memory (the target of
/// a `read`): fill it, then `copy_to_user`. Checks the user range first so
/// that a bad pointer fails before any data is consumed.
pub(crate) unsafe fn bounce_buffer_for_user(user_dst: *mut u8, length: usize) -> Result<alloc::vec::Vec<u8>, i64> {
    if !validate_user_pointer(user_dst as u64, length) && length != 0 {
        return Err(EFAULT);
    }
    let mut buffer = alloc::vec::Vec::new();
    buffer.try_reserve_exact(length).map_err(|_| ENOMEM)?;
    buffer.resize(length, 0);
    Ok(buffer)
}

/// Longest path a syscall accepts, NUL included (POSIX.1-2017 <limits.h>, Linux value).
const PATH_MAX: usize = 4096;

/// Copy a NUL-terminated string from user space onto the kernel heap, at
/// most `limit` bytes before the NUL. Returns the bytes before the NUL.
///
/// Reads up to the end of one page at a time: a string that ends just
/// before an unmapped page is valid, so the copy must not read past it.
pub(crate) unsafe fn copy_string_from_user(ptr: *const u8, limit: usize) -> Result<alloc::vec::Vec<u8>, i64> {
    const PAGE_SIZE: usize = 4096;
    if !validate_user_pointer(ptr as u64, 1) {
        return Err(EFAULT);
    }
    let mut string = alloc::vec::Vec::new();
    string.try_reserve_exact(limit.min(PATH_MAX)).map_err(|_| ENOMEM)?;
    let mut chunk = [0u8; 256];
    loop {
        if string.len() >= limit {
            return Err(ENAMETOOLONG);
        }
        let address = ptr as usize + string.len();
        let to_page_end = PAGE_SIZE - address % PAGE_SIZE;
        let length = to_page_end.min(chunk.len()).min(limit - string.len());
        copy_from_user(address as *const u8, &mut chunk[..length])?;
        if let Some(nul) = chunk[..length].iter().position(|&byte| byte == 0) {
            string.try_reserve(nul).map_err(|_| ENOMEM)?;
            string.extend_from_slice(&chunk[..nul]);
            return Ok(string);
        }
        string.try_reserve(length).map_err(|_| ENOMEM)?;
        string.extend_from_slice(&chunk[..length]);
    }
}

/// Copy a NUL-terminated path from user space onto the kernel heap.
///
/// Returns the bytes before the NUL. EFAULT for a pointer outside user space
/// or an unreadable page, ENAMETOOLONG when no NUL is found within PATH_MAX
/// bytes, ENOMEM when the heap is exhausted (fallible reserve: the
/// infallible path panics on OOM). Touches user memory, so it must not run
/// inside `with_scheduler`.
pub(crate) unsafe fn copy_path_from_user(ptr: *const u8) -> Result<alloc::vec::Vec<u8>, i64> {
    copy_string_from_user(ptr, PATH_MAX)
}

// ---------------------------------------------------------------------------
// dispatch — called from exception_handler_sync_el0 on SVC
// ---------------------------------------------------------------------------

/// Dispatch a syscall from the exception frame.
///
/// # Safety
/// `frame` must point to the ExceptionFrame on the current process's kernel
/// stack.  The frame must be valid for the lifetime of this function.
/// Called with IRQs still masked at EL1 (DAIF.I = 1 from the vector entry).
pub fn dispatch(frame: *mut ExceptionFrame, syscall_number: u64) {
    let arg0 = unsafe { (*frame).x[0] };
    let arg1 = unsafe { (*frame).x[1] };
    let arg2 = unsafe { (*frame).x[2] };
    let arg3 = unsafe { (*frame).x[3] };
    let arg4 = unsafe { (*frame).x[4] };
    let arg5 = unsafe { (*frame).x[5] };

    let return_value: i64 = unsafe {
        match syscall_number {
            EXIT          => sys_exit_raw(arg0 as i64),
            WRITE         => sys_write(arg0 as i32, arg1 as *const u8, arg2 as usize),
            READ          => sys_read(arg0 as i32, arg1 as *mut u8, arg2 as usize),
            YIELD         => sys_yield(),
            OPEN          => sys_openat(AT_FDCWD, arg0 as *const u8, arg2 as i32, arg3 as u32),
            CLOSE         => sys_close(arg0 as i32),
            SEEK          => sys_seek(arg0 as i32, arg1 as i64, arg2 as i32),
            SPAWN         => sys_spawn(arg0 as *const u8, arg1),
            LIST          => sys_list(arg0 as *mut u8, arg1 as usize),
            WAIT          => sys_wait(arg0 as i32, arg1 as *mut i32, arg2 as i32, arg3),
            PIPE          => sys_pipe(arg0 as *mut i32),
            DUP           => sys_dup(arg0 as i32),
            DUP2          => sys_dup2(arg0 as i32, arg1 as i32),
            MMAP          => sys_mmap(arg0, arg1, arg2 as i32, arg3 as i32, arg4 as i32, arg5),
            MUNMAP        => sys_munmap(arg0, arg1),
            FORK          => sys_fork(frame),
            EXEC          => sys_exec(frame, arg0 as *const u8, arg1, arg2),
            GETPID        => sys_getpid(),
            GETPPID       => sys_getppid(),
            CLOCK_GETTIME => sys_clock_gettime(arg0 as i32, arg1 as *mut u64),
            NANOSLEEP     => sys_nanosleep(arg0 as *const u64, arg1 as *mut u64),
            SIGACTION     => sys_sigaction(arg0 as i32, arg1, arg2, arg3 as usize),
            KILL          => sys_kill(arg0 as i32, arg1 as i32),
            SIGRETURN     => sys_sigreturn(frame),
            CREAT         => sys_creat(arg0 as *const u8, arg1 as u32),
            UNLINK        => sys_unlink(AT_FDCWD, arg0 as *const u8),
            FSTAT         => sys_fstat(arg0 as i32, arg1 as *mut u8),
            SETFGPID      => sys_setfgpid(arg0 as i32),
            DISK_INFO     => sys_disk_info(arg0 as *mut u64),
            GETRANDOM     => sys_getrandom(arg0 as *mut u8, arg1 as usize, arg2 as u32),
            NICE          => sys_nice(arg0 as i32),
            GETPRIORITY   => sys_getpriority(arg0 as i32, arg1 as i32),
            SETPRIORITY   => sys_setpriority(arg0 as i32, arg1 as i32, arg2 as i32),
            GETRLIMIT     => sys_getrlimit(arg0 as u32, arg1 as *mut u64),
            SETRLIMIT     => sys_setrlimit(arg0 as u32, arg1 as *const u64),
            GETPGRP       => sys_getpgrp(),
            SETPGID       => sys_setpgid(arg0 as i32, arg1 as i32),
            GETSID        => sys_getsid(arg0 as i32),
            SETSID        => sys_setsid(),
            TCGETPGRP     => sys_tcgetpgrp(arg0 as i32),
            TCSETPGRP     => sys_tcsetpgrp(arg0 as i32, arg1 as i32),
            // Phase 8
            UNAME         => sys_uname(arg0 as *mut u8),
            SYSINFO       => sys_sysinfo(arg0 as *mut u64),
            SIGPROCMASK   => sys_sigprocmask(arg0 as i32, arg1 as *const u64, arg2 as *mut u64, arg3 as usize),
            SIGPENDING    => sys_sigpending(arg0 as *mut u64, arg1 as usize),
            SIGSUSPEND    => sys_sigsuspend(frame, arg0 as *const u64, arg1 as usize),
            GETRUSAGE     => sys_getrusage(arg0 as i32, arg1 as *mut u64),
            PRCTL         => sys_prctl(arg0 as i32, arg1 as *const u8, arg2 as usize),
            GETTIMEOFDAY  => sys_gettimeofday(arg0 as *mut u64, arg1),
            POLL          => sys_poll(arg0 as *mut u8, arg1 as usize, arg2 as i32),
            GETUID        => sys_getuid(),
            GETGID        => sys_getgid(),
            // Phase 10 — Terminal
            IOCTL         => sys_ioctl(arg0 as i32, arg1, arg2),
            TCGETATTR     => sys_tcgetattr(arg0 as i32, arg1 as *mut u8),
            TCSETATTR     => sys_tcsetattr(arg0 as i32, arg1 as i32, arg2 as *const u8),
            // Phase 11 — Futex / threading
            FUTEX         => sys_futex(arg0, arg1 as i32, arg2 as u32, arg3),
            // Phase 12 — epoll
            EPOLL_CREATE1 => sys_epoll_create1(arg0 as i32),
            EPOLL_CTL     => sys_epoll_ctl(arg0 as i32, arg1 as i32, arg2 as i32, arg3),
            EPOLL_WAIT    => sys_epoll_wait(arg0 as i32, arg1, arg2 as i32, arg3 as i32, 0, 0),
            // Phase 13 — POSIX threads primitives
            CLONE         => sys_clone(frame, arg0, arg1, arg2, arg3, arg4),
            SET_TLS       => sys_set_tls(arg0),
            GETTID        => sys_gettid(),
            // Display
            FRAMEBUFFER_MAP => sys_framebuffer_map(arg0 as *mut u64),
            // Phase 9 — VFS syscalls
            CHDIR         => sys_chdir(arg0 as *const u8),
            GETCWD        => sys_getcwd(arg0 as *mut u8, arg1 as usize),
            MKDIR         => sys_mkdir(AT_FDCWD, arg0 as *const u8, arg1 as u32),
            RMDIR         => sys_rmdir(AT_FDCWD, arg0 as *const u8),
            RENAME        => sys_rename(AT_FDCWD, arg0 as *const u8, AT_FDCWD, arg1 as *const u8, 0),
            GETDENTS64    => sys_getdents64(arg0 as i32, arg1 as *mut u8, arg2 as usize),
            TRUNCATE      => sys_truncate(arg0 as *const u8, arg1),
            FSYNC         => sys_fsync(arg0 as i32),
            // Phase 14 — FIFOs and POSIX semaphores
            MKFIFO        => sys_mkfifo(arg0 as *const u8, arg1 as u32),
            SEM_OPEN      => crate::ipc::sem::sys_sem_open(arg0, arg1 as usize, arg2 as i32, arg3 as u32),
            SEM_CLOSE     => crate::ipc::sem::sys_sem_close(arg0 as i32),
            SEM_WAIT      => crate::ipc::sem::sys_sem_wait(arg0 as i32),
            SEM_TRYWAIT   => crate::ipc::sem::sys_sem_trywait(arg0 as i32),
            SEM_POST      => crate::ipc::sem::sys_sem_post(arg0 as i32),
            SEM_UNLINK    => crate::ipc::sem::sys_sem_unlink(arg0, arg1 as usize),
            SEM_GETVALUE  => crate::ipc::sem::sys_sem_getvalue(arg0 as i32, arg1),
            // Phase 15 — Unix domain sockets
            SOCKET      => crate::ipc::socket::sys_socket(arg0 as i32, arg1 as i32, arg2 as i32),
            BIND        => crate::ipc::socket::sys_bind(arg0 as i32, arg1, arg2 as usize),
            LISTEN      => crate::ipc::socket::sys_listen(arg0 as i32, arg1 as i32),
            ACCEPT      => crate::ipc::socket::sys_accept(arg0 as i32, arg1, arg2),
            CONNECT     => crate::ipc::socket::sys_connect(arg0 as i32, arg1, arg2 as usize),
            SEND        => crate::ipc::socket::sys_send(arg0 as i32, arg1, arg2 as usize, arg3 as i32),
            RECV        => crate::ipc::socket::sys_recv(arg0 as i32, arg1, arg2 as usize, arg3 as i32),
            SHUTDOWN    => crate::ipc::socket::sys_shutdown(arg0 as i32, arg1 as i32),
            GETSOCKNAME => crate::ipc::socket::sys_getsockname(arg0 as i32, arg1, arg2),
            GETPEERNAME => crate::ipc::socket::sys_getpeername(arg0 as i32, arg1, arg2),
            SOCKETPAIR  => crate::ipc::socket::sys_socketpair(arg0 as i32, arg1 as i32, arg2 as i32, arg3),
            // Phase 15 — POSIX message queues
            MQ_OPEN    => crate::ipc::mqueue::sys_mq_open(arg0, arg1 as i32, arg2 as u32, arg3),
            MQ_CLOSE   => crate::ipc::mqueue::sys_mq_close(arg0 as i32),
            MQ_SEND    => crate::ipc::mqueue::sys_mq_send(arg0 as i32, arg1, arg2 as usize, arg3 as u32),
            MQ_RECEIVE => crate::ipc::mqueue::sys_mq_receive(arg0 as i32, arg1, arg2 as usize, arg3),
            MQ_UNLINK  => crate::ipc::mqueue::sys_mq_unlink(arg0),
            MQ_GETATTR => crate::ipc::mqueue::sys_mq_getattr(arg0 as i32, arg1),
            // Phase 16 — POSIX I/O multiplexing
            SELECT     => sys_select(arg0 as i32, arg1, arg2, arg3, arg4),
            PPOLL      => sys_ppoll(arg0 as *mut u8, arg1 as usize, arg2, arg3, arg4 as usize),
            PSELECT6   => sys_pselect6(arg0 as i32, arg1, arg2, arg3, arg4, arg5),
            // epoll_wait with a temporary signal mask. EPOLL_WAIT keeps its
            // four arguments: a caller may leave x4 and x5 unset there.
            EPOLL_PWAIT => sys_epoll_wait(arg0 as i32, arg1, arg2 as i32, arg3 as i32, arg4, arg5 as usize),
            // Phase 17 — Process model extensions
            UMASK            => sys_umask(arg0 as u32),
            SIGALTSTACK      => sys_sigaltstack(arg0, arg1),
            // Phase 18 — alarm + machine control
            ALARM            => sys_alarm(arg0),
            MACHINE_REBOOT   => sys_machine_reboot(),
            MACHINE_POWEROFF => sys_machine_poweroff(),
            // Phase 19 — POSIX UID/GID
            GETEUID  => sys_geteuid(),
            GETEGID  => sys_getegid(),
            SETUID   => sys_setuid(arg0 as u32),
            SETGID   => sys_setgid(arg0 as u32),
            SETEUID  => sys_seteuid(arg0 as u32),
            SETEGID  => sys_setegid(arg0 as u32),
            CHMOD    => sys_chmod(AT_FDCWD, arg0 as *const u8, arg1 as u32, 0),
            FCHMOD   => sys_fchmod(arg0 as i32, arg1 as u32),
            CHOWN    => sys_chown(AT_FDCWD, arg0 as *const u8, arg1 as u32, arg2 as u32, 0),
            FCHOWN   => sys_fchown(arg0 as i32, arg1 as u32, arg2 as u32),
            LCHOWN   => sys_chown(AT_FDCWD, arg0 as *const u8, arg1 as u32, arg2 as u32, AT_SYMLINK_NOFOLLOW),
            MOUNT      => sys_mount(arg0, arg1, arg2, arg3, arg4),
            GETMOUNTS  => sys_getmounts(arg0 as *mut u8, arg1 as usize),
            // musl/Linux ABI compatibility (numbers 115-161)
            SET_TID_ADDRESS  => posix_abi::sys_set_tid_address(arg0),
            SET_ROBUST_LIST  => posix_abi::sys_set_robust_list(arg0, arg1 as usize),
            GET_ROBUST_LIST  => posix_abi::sys_get_robust_list(arg0 as i32, arg1, arg2),
            EXIT_GROUP       => posix_abi::sys_exit_group_raw(arg0 as i64),
            BRK              => posix_abi::sys_brk(arg0),
            OPENAT           => sys_openat(arg0 as i32, arg1 as *const u8, arg2 as i32, arg3 as u32),
            FSTATAT          => posix_abi::sys_fstatat(arg0 as i32, arg1 as *const u8, arg2 as *mut u64, arg3 as i32),
            UNLINKAT         => posix_abi::sys_unlinkat(arg0 as i32, arg1 as *const u8, arg2 as i32),
            MKDIRAT          => sys_mkdir(arg0 as i32, arg1 as *const u8, arg2 as u32),
            FTRUNCATE        => posix_abi::sys_ftruncate(arg0 as i32, arg1),
            FDATASYNC        => posix_abi::sys_fdatasync(arg0 as i32),
            PIPE2            => posix_abi::sys_pipe2(arg0 as *mut i32, arg1 as i32),
            DUP3             => posix_abi::sys_dup3(arg0 as i32, arg1 as i32, arg2 as i32),
            FCNTL            => posix_abi::sys_fcntl(arg0 as i32, arg1 as i32, arg2),
            MPROTECT         => memory::sys_mprotect(arg0, arg1 as usize, arg2 as i32),
            ACCESS           => posix_abi::sys_faccessat(AT_FDCWD, arg0 as *const u8, arg1 as i32, 0),
            READLINK         => posix_abi::sys_readlinkat(AT_FDCWD, arg0 as *const u8, arg1 as *mut u8, arg2 as usize),
            CLOCK_NANOSLEEP  => posix_abi::sys_clock_nanosleep(arg0 as i32, arg1 as i32, arg2 as *const u64, arg3 as *mut u64),
            CLOCK_GETRES     => posix_abi::sys_clock_getres(arg0 as i32, arg1 as *mut u64),
            WAITID           => posix_abi::sys_waitid(arg0 as i32, arg1 as i32, arg2 as *mut u8, arg3 as i32, arg4),
            TKILL            => posix_abi::sys_tkill(arg0 as i32, arg1 as i32),
            TGKILL           => posix_abi::sys_tgkill(arg0 as i32, arg1 as i32, arg2 as i32),
            MREMAP           => posix_abi::sys_mremap(arg0, arg1, arg2, arg3 as i32, arg4),
            MADVISE          => posix_abi::sys_madvise(arg0, arg1 as usize, arg2 as i32),
            MSYNC            => posix_abi::sys_msync(arg0, arg1 as usize, arg2 as i32),
            SYMLINK          => posix_abi::sys_symlinkat(arg0 as *const u8, AT_FDCWD, arg1 as *const u8),
            // link() follows a symbolic source, as it always did here (POSIX leaves it open).
            LINK             => posix_abi::sys_linkat(AT_FDCWD, arg0 as *const u8, AT_FDCWD, arg1 as *const u8, AT_SYMLINK_FOLLOW),
            READLINKAT       => posix_abi::sys_readlinkat(arg0 as i32, arg1 as *const u8, arg2 as *mut u8, arg3 as usize),
            FCHOWNAT         => posix_abi::sys_fchownat(arg0 as i32, arg1 as *const u8, arg2 as u32, arg3 as u32, arg4 as i32),
            FCHMODAT         => posix_abi::sys_fchmodat(arg0 as i32, arg1 as *const u8, arg2 as u32, arg3 as i32),
            FCHDIR           => posix_abi::sys_fchdir(arg0 as i32),
            STATX            => posix_abi::sys_statx(arg0 as i32, arg1 as *const u8, arg2 as i32, arg3 as u32, arg4 as *mut u8),
            READV            => posix_abi::sys_readv(arg0 as i32, arg1, arg2 as i32),
            WRITEV           => posix_abi::sys_writev(arg0 as i32, arg1, arg2 as i32),
            PREAD64          => posix_abi::sys_pread64(arg0 as i32, arg1 as *mut u8, arg2 as usize, arg3),
            PWRITE64         => posix_abi::sys_pwrite64(arg0 as i32, arg1 as *const u8, arg2 as usize, arg3),
            RENAMEAT         => sys_rename(arg0 as i32, arg1 as *const u8, arg2 as i32, arg3 as *const u8, 0),
            // renameat with flags. A call of its own: musl's renameat passes
            // only four arguments to RENAMEAT, so x4 there is not a flag word.
            RENAMEAT2        => sys_rename(arg0 as i32, arg1 as *const u8, arg2 as i32, arg3 as *const u8, arg4 as u32),
            TIMES            => posix_abi::sys_times(arg0 as *mut u64),
            GETGROUPS        => identity::sys_getgroups(arg0 as i32, arg1 as *mut u32),
            GETPGID          => posix_abi::sys_getpgid_syscall(arg0 as i32),
            CLOCK_SETTIME    => posix_abi::sys_clock_settime(arg0 as i32, arg1 as *const u64),
            TIMER_CREATE     => posix_abi::sys_timer_create(arg0 as i32, arg1, arg2 as *mut i32),
            TIMER_SETTIME    => posix_abi::sys_timer_settime(arg0 as i32, arg1 as i32, arg2, arg3),
            TIMER_GETTIME    => posix_abi::sys_timer_gettime(arg0 as i32, arg1),
            TIMER_DELETE     => posix_abi::sys_timer_delete(arg0 as i32),
            SETITIMER        => posix_abi::sys_setitimer(arg0 as i32, arg1, arg2),
            GETITIMER        => posix_abi::sys_getitimer(arg0 as i32, arg1),
            // SCM_RIGHTS support (v0.3+)
            SENDMSG          => crate::ipc::socket::sys_sendmsg(arg0 as i32, arg1, arg2 as i32),
            RECVMSG          => crate::ipc::socket::sys_recvmsg(arg0 as i32, arg1, arg2 as i32),
            // M3 — POSIX identity extensions
            SETREUID         => identity::sys_setreuid(arg0 as u32, arg1 as u32),
            SETREGID         => identity::sys_setregid(arg0 as u32, arg1 as u32),
            SETGROUPS        => identity::sys_setgroups(arg0 as usize, arg1 as *const u32),
            // M5 — Binary Permission Model IPC
            BPM_REGISTER     => bpm::sys_register_permissiond(),
            BPM_READ_REQUEST => bpm::sys_bpm_read_request(arg0 as *mut u8, arg1 as usize),
            BPM_RESPOND      => bpm::sys_bpm_respond(arg0 as u32, arg1 as u32, arg2 as *const u8, arg3 as usize),
            UTIMENSAT        => identity::sys_utimensat(arg0 as i32, arg1 as *const u8, arg2 as *const u64, arg3 as i32),
            SETHOSTNAME      => sys_sethostname(arg0 as *const u8, arg1 as usize),
            SYNC             => sys_sync(),
            FACCESSAT        => posix_abi::sys_faccessat(arg0 as i32, arg1 as *const u8, arg2 as i32, arg3 as i32),
            LINKAT           => posix_abi::sys_linkat(arg0 as i32, arg1 as *const u8, arg2 as i32, arg3 as *const u8, arg4 as i32),
            SYMLINKAT        => posix_abi::sys_symlinkat(arg0 as *const u8, arg1 as i32, arg2 as *const u8),
            _          => ENOSYS,
        }
    };


    // For SVC exceptions, ELR_EL1 already holds the address of the instruction
    // AFTER the SVC (ARM ARM DDI 0487 §D1.10.1 "Preferred exception return address").
    // Do NOT advance ELR — it is already the correct return address.
    unsafe {
        (*frame).x[0] = return_value as u64;
    }

    // Deliver any pending signals to the current process before returning
    // to user. A restartable call that ended with EINTR runs again after a
    // handler installed with SA_RESTART (`deliver_pending_signals`).
    let elr = unsafe { (*frame).elr };
    let restartable_call = (return_value == EINTR && restartable_with_sa_restart(syscall_number)).then_some(arg0);
    let stopped = unsafe { signals::deliver_pending_signals(frame, restartable_call) };

    // A call cut short only to stop the process runs again once it is
    // continued, as Linux does with ERESTARTSYS when no handler ran: point ELR
    // back at the 4-byte SVC and give it its first argument again.
    if return_value == EINTR && stopped && unsafe { (*frame).elr } == elr {
        unsafe {
            (*frame).elr = elr - 4;
            (*frame).x[0] = arg0;
        }
    }
}

/// The calls that SA_RESTART restarts after a handler ran: those that wait
/// on a slow device or on another process, after Linux signal(7)
/// "Interruption of system calls and library functions by signal
/// handlers": read and write on pipes, FIFOs, sockets and terminals, ioctl,
/// open of a FIFO, wait, socket accept, connect, send and receive, and
/// POSIX message queues. Never restarted, with or without SA_RESTART:
/// poll, select, epoll_wait, nanosleep, sigsuspend, futex and the
/// semaphore waits; those always return EINTR to the handler's program.
fn restartable_with_sa_restart(syscall_number: u64) -> bool {
    matches!(syscall_number,
        READ | WRITE | READV | WRITEV | PREAD64 | PWRITE64 | IOCTL
        | OPEN | OPENAT | WAIT | WAITID
        | ACCEPT | CONNECT | SEND | RECV | SENDMSG | RECVMSG
        | MQ_SEND | MQ_RECEIVE)
}

/// `st_dev` of an inode: distinguishes the mounted volumes, since inode
/// numbers are only unique inside one of them.
fn device_number(inode: &dyn crate::fs::Inode) -> u64 {
    inode.btrfs_identity().map_or(0, |(volume, _)| (volume as u64 >> 4) & 0xffff_ffff)
}

/// Store times at `out[offset..]` as consecutive (seconds, nanoseconds)
/// pairs of 64-bit words.
fn write_stat_times(out: &mut [u8], offset: usize, times: &[crate::fs::FileTime]) {
    for (index, &(seconds, nanoseconds)) in times.iter().enumerate() {
        let at = offset + index * 16;
        out[at..at + 8].copy_from_slice(&seconds.to_le_bytes());
        out[at + 8..at + 16].copy_from_slice(&(nanoseconds as u64).to_le_bytes());
    }
}

/// POSIX permission check of the calling process against an inode's stat.
pub(crate) unsafe fn current_process_may(stat: &crate::fs::InodeStat, access: u32) -> bool {
    crate::scheduler::with_scheduler(|scheduler| match scheduler.current_process() {
        Some(process) => crate::fs::vfs_check_access(
            stat, process.euid, process.egid,
            &process.supplemental_groups, process.ngroups, access,
        ).is_ok(),
        None => true,
    })
}

/// Make the calling process the owner of an inode it has just created.
pub(super) unsafe fn give_to_current_process(inode: &dyn crate::fs::Inode) {
    let owner = crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process().map(|process| (process.euid, process.egid))
    });
    if let Some((uid, gid)) = owner {
        let _ = inode.set_owner(uid, gid);
    }
}
