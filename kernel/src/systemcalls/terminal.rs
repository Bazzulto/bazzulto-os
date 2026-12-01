// terminal.rs — Terminal and TTY syscall implementations.
//
// Syscalls: ioctl, tcgetattr, tcsetattr
// Helpers:  pty_master_index_for_fd

use super::*;

// ---------------------------------------------------------------------------
// Phase 10 — Terminal syscalls
// ---------------------------------------------------------------------------

/// `ioctl(fd, request, arg)` — device control.
///
/// Supported requests:
///   TIOCGWINSZ (0x5413) — get terminal window size into `struct winsize`:
///     u16 ws_row, u16 ws_col, u16 ws_xpixel (0), u16 ws_ypixel (0)
///   TIOCSWINSZ (0x5414) — set terminal window size (PTY pairs only).
///   TIOCGPTN   (0x80045430) — get PTY slave number (write u32 to arg).
///   TIOCSPTLCK (0x40045431) — lock/unlock PTY slave (no-op in this impl).
///   TIOCGPGRP / TIOCSPGRP (0x540F / 0x5410) — get / set the foreground
///     process group through a `pid_t *` (musl's tcgetpgrp / tcsetpgrp).
///
/// Bazzulto's own requests, in the ioctl group 'B' (0x42), encoded like
/// Linux `_IOR('B', n, type)` so they cannot collide with a Linux request
/// musl might make:
///   BZ_PIPE_OLDEST_WRITE (0x80104201) — on a pipe read end: write
///     `[u64 number, u64 unread bytes]` of the oldest write still in the
///     pipe (`[u64::MAX, 0]` when empty), `PipeBuffer::oldest_unread_write`.
///   BZ_TIOCGDISPLAYKEYS (0x80104202) — on the terminal, `CAP_DISPLAY`
///     only: move up to 16 waiting display keys into a `u8[16]` and return
///     how many (`drivers::tty::tty_take_display_keys`).
///   BZ_TIOCSDISPLAYPIPE (0x40044203) — on the terminal, `CAP_DISPLAY`
///     only: `arg` is a descriptor of the caller's, the read end of a pipe;
///     the terminal's own output (writes to /dev/tty, the echo of typed
///     keys) goes into that pipe from now on
///     (`drivers::tty::tty_set_display_output`).
///
/// Reference: Linux include/uapi/asm-generic/ioctls.h.
const TIOCGWINSZ: u64 = 0x5413;

/// TIOCSWINSZ — set window size.
/// Reference: Linux include/uapi/asm-generic/ioctls.h.
const TIOCSWINSZ: u64 = 0x5414;

/// TIOCGPTN — get PTY slave index number.
/// Reference: Linux include/uapi/linux/tty.h.
const TIOCGPTN: u64 = 0x80045430;

/// TIOCSPTLCK — set/clear PTY slave lock.
/// Reference: Linux include/uapi/linux/tty.h.
const TIOCSPTLCK: u64 = 0x40045431;

/// TIOCGPGRP / TIOCSPGRP — get / set the foreground process group.
/// Reference: Linux include/uapi/asm-generic/ioctls.h.
const TIOCGPGRP: u64 = 0x540F;
const TIOCSPGRP: u64 = 0x5410;

/// `_IOR('B', 1, u64[2])`: (2 << 30) | (16 << 16) | ('B' << 8) | 1.
const BZ_PIPE_OLDEST_WRITE: u64 = 0x8010_4201;
/// `_IOR('B', 2, u8[16])`: (2 << 30) | (16 << 16) | ('B' << 8) | 2.
const BZ_TIOCGDISPLAYKEYS: u64 = 0x8010_4202;
/// `_IOW('B', 3, int)`: (1 << 30) | (4 << 16) | ('B' << 8) | 3.
const BZ_TIOCSDISPLAYPIPE: u64 = 0x4004_4203;

pub(super) unsafe fn sys_ioctl(fd: i32, request: u64, arg: u64) -> i64 {
    match request {
        TIOCGWINSZ => {
            // Check if fd is a PTY master; if so, use the PTY's window size.
            let pty_index: Option<usize> = pty_master_index_for_fd(fd);
            let (rows, cols) = if let Some(index) = pty_index {
                crate::drivers::pty::pty_get_window_size(index)
            } else {
                crate::drivers::tty::tty_get_winsize_pair()
            };
            // struct winsize: ws_row, ws_col, ws_xpixel, ws_ypixel.
            match put_user(arg as *mut [u16; 4], [rows, cols, 0, 0]) {
                Ok(()) => 0,
                Err(error) => error,
            }
        }
        TIOCSWINSZ => {
            let [rows, cols] = match get_user(arg as *const [u16; 2]) {
                Ok(size) => size,
                Err(error) => return error,
            };
            if let Some(index) = pty_master_index_for_fd(fd) {
                crate::drivers::pty::pty_set_window_size(index, rows, cols);
            } else {
                crate::drivers::tty::tty_set_winsize(rows, cols);
            }
            0
        }
        TIOCGPTN => {
            // Write the PTY index as u32 to the user pointer.
            match pty_master_index_for_fd(fd) {
                Some(index) => match put_user(arg as *mut u32, index as u32) {
                    Ok(()) => 0,
                    Err(error) => error,
                },
                None => EINVAL,
            }
        }
        TIOCSPTLCK => {
            // Lock/unlock PTY slave — this implementation does not enforce
            // locking; accept the call and return success.
            0
        }
        TIOCGPGRP => {
            match put_user(arg as *mut i32, super::scheduler::sys_tcgetpgrp(fd) as i32) {
                Ok(()) => 0,
                Err(error) => error,
            }
        }
        TIOCSPGRP => {
            match get_user(arg as *const i32) {
                Ok(group) => super::scheduler::sys_tcsetpgrp(fd, group),
                Err(error) => error,
            }
        }
        BZ_PIPE_OLDEST_WRITE => {
            let oldest = match current_file(fd).as_deref() {
                Some(crate::fs::vfs::FileDescriptor::Pipe(handle))
                    if handle.end() == crate::fs::pipe::PipeEnd::ReadEnd =>
                    handle.buffer_mut().oldest_unread_write(),
                Some(_) => return ENOTTY,
                None => return EBADF,
            };
            match put_user(arg as *mut [u64; 2], [oldest.0, oldest.1 as u64]) {
                Ok(()) => 0,
                Err(error) => error,
            }
        }
        BZ_TIOCGDISPLAYKEYS | BZ_TIOCSDISPLAYPIPE => {
            let check = terminal_check(fd);
            if check != 0 {
                return check;
            }
            // Only the display server: the keys and the terminal's output
            // are the screen's, and a process that took them could read
            // what is typed.
            let authorized = crate::scheduler::with_scheduler(|scheduler| {
                scheduler.current_process()
                    .is_some_and(|process| process.capabilities & crate::process::CAP_DISPLAY != 0)
            });
            if !authorized {
                return EPERM;
            }
            if request == BZ_TIOCSDISPLAYPIPE {
                return match current_file(arg as i32) {
                    Some(description) if matches!(&*description, crate::fs::vfs::FileDescriptor::Pipe(handle)
                        if handle.end() == crate::fs::pipe::PipeEnd::ReadEnd) =>
                    {
                        crate::drivers::tty::tty_set_display_output(description);
                        0
                    }
                    Some(_) => EINVAL,
                    None => EBADF,
                };
            }
            let mut keys = [0u8; 16];
            let count = crate::drivers::tty::tty_take_display_keys(&mut keys);
            match put_user(arg as *mut [u8; 16], keys) {
                Ok(()) => count as i64,
                Err(error) => error,
            }
        }
        _ => ENOTTY,
    }
}

/// Return the PTY table index if `fd` refers to a PTY master inode, else None.
///
/// # Safety
/// Must be called with IRQs disabled (scheduler access).
unsafe fn pty_master_index_for_fd(fd: i32) -> Option<usize> {
    match &*current_file(fd)? {
        crate::fs::vfs::FileDescriptor::InoFile { inode, .. } => inode.pty_master_index(),
        _ => None,
    }
}

/// `tcgetattr(fd, termios_ptr)` — get terminal attributes.
///
/// ABI: termios_ptr points to a `struct termios` (c_iflag, c_oflag, c_cflag, c_lflag: u32; c_cc: [u8; 32])
/// Total size: 4*4 + 32 = 48 bytes.
///
/// Reference: POSIX.1-2017 §11.1.
/// 0 when `fd` is the terminal, ENOTTY for any other open descriptor.
unsafe fn terminal_check(fd: i32) -> i64 {
    if fd < 0 {
        return EBADF;
    }
    crate::scheduler::with_scheduler(|scheduler| {
        let Some(process) = scheduler.current_process() else { return EBADF };
        let table = process.file_descriptor_table.lock();
        match table.get(fd as usize) {
            Some(crate::fs::vfs::FileDescriptor::Tty) => 0,
            Some(crate::fs::vfs::FileDescriptor::InoFile { inode, .. }) if inode.is_terminal() => 0,
            Some(_) => ENOTTY,
            None => EBADF,
        }
    })
}

pub(super) unsafe fn sys_tcgetattr(fd: i32, termios_ptr: *mut u8) -> i64 {
    let check = terminal_check(fd);
    if check != 0 {
        return check;
    }
    let mut termios = core::mem::MaybeUninit::<crate::drivers::tty::Termios>::uninit();
    crate::drivers::tty::tty_tcgetattr(termios.as_mut_ptr());
    match put_user(termios_ptr as *mut crate::drivers::tty::Termios, termios.assume_init()) {
        Ok(()) => 0,
        Err(error) => error,
    }
}

/// `tcsetattr(fd, optional_actions, termios_ptr)` — set terminal attributes.
///
/// `optional_actions`: TCSANOW=0, TCSADRAIN=1, TCSAFLUSH=2 (we treat all as immediate).
pub(super) unsafe fn sys_tcsetattr(fd: i32, _optional_actions: i32, termios_ptr: *const u8) -> i64 {
    let check = terminal_check(fd);
    if check != 0 {
        return check;
    }
    match get_user(termios_ptr as *const crate::drivers::tty::Termios) {
        Ok(termios) => {
            crate::drivers::tty::tty_tcsetattr(&termios);
            0
        }
        Err(error) => error,
    }
}

