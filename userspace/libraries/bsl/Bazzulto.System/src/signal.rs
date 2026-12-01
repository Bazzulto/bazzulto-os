//! Signals: send them and set their dispositions.
//!
//! Numbers are the Linux generic ones the kernel uses. Handlers receive
//! only the signal number (no `SA_SIGINFO`, see docs/DEBT.md 1.3).
//!
//! Thread safety: dispositions are per process; every function is safe to
//! call from any thread.

use crate::{check, raw};

/// A signal. Stability: stable.
#[repr(i32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Signal {
    /// Hangup (1).
    Hup = 1,
    /// Interrupt, Ctrl-C (2).
    Int = 2,
    /// Quit, Ctrl-\ (3).
    Quit = 3,
    /// Illegal instruction (4).
    Ill = 4,
    /// Abort (6).
    Abrt = 6,
    /// Bus error (7).
    Bus = 7,
    /// Floating-point exception (8).
    Fpe = 8,
    /// Kill; cannot be caught or ignored (9).
    Kill = 9,
    /// User-defined 1 (10).
    Usr1 = 10,
    /// Segmentation fault (11).
    Segv = 11,
    /// User-defined 2 (12).
    Usr2 = 12,
    /// Write to a pipe with no reader (13).
    Pipe = 13,
    /// Alarm clock (14).
    Alrm = 14,
    /// Termination request (15).
    Term = 15,
    /// Child stopped or exited (17).
    Chld = 17,
    /// Continue a stopped process (18).
    Cont = 18,
    /// Stop; cannot be caught or ignored (19).
    Stop = 19,
    /// Terminal stop, Ctrl-Z (20).
    Tstp = 20,
    /// Background read from the terminal (21).
    Ttin = 21,
    /// Background write to the terminal (22).
    Ttou = 22,
    /// Window size change (28).
    Winch = 28,
}

// rt_sigaction layout (152 bytes): sa_handler u64 at 0, sa_flags u64 at 8,
// sa_restorer u64 at 16, sa_mask [u64; 16] at 24.
fn set_disposition(signal: Signal, handler: u64) -> Result<(), i32> {
    let mut action = [0u8; 152];
    action[0..8].copy_from_slice(&handler.to_le_bytes());
    check(raw::raw_sigaction(signal as i32, action.as_ptr(), core::ptr::null_mut())).map(|_| ())
}

const SIG_DFL: u64 = 0;
const SIG_IGN: u64 = 1;

impl Signal {
    /// The signal number. Stability: stable.
    pub fn number(self) -> i32 {
        self as i32
    }

    /// Send `signal` to process `pid` (0: the caller's group, negative: the
    /// group `-pid`).
    ///
    /// Errors: `-ESRCH`, `-EPERM`. Stability: stable.
    pub fn send(pid: i32, signal: Signal) -> Result<(), i32> {
        crate::process::kill(pid, signal as i32)
    }

    /// Run `handler` when `signal` arrives. The handler runs on the
    /// interrupted thread's stack and must only do async-signal-safe work.
    ///
    /// Errors: `-EINVAL` for `Kill` and `Stop`. Stability: stable.
    pub fn handle(signal: Signal, handler: unsafe extern "C" fn(i32)) -> Result<(), i32> {
        set_disposition(signal, handler as u64)
    }

    /// Ignore `signal`. Errors: `-EINVAL` for `Kill` and `Stop`.
    ///
    /// Stability: stable.
    pub fn ignore(signal: Signal) -> Result<(), i32> {
        set_disposition(signal, SIG_IGN)
    }

    /// Restore the default action of `signal`. Stability: stable.
    pub fn reset(signal: Signal) -> Result<(), i32> {
        set_disposition(signal, SIG_DFL)
    }
}

/// SIGHUP. Stability: stable.
pub const SIGHUP: i32 = 1;
/// SIGINT. Stability: stable.
pub const SIGINT: i32 = 2;
/// SIGQUIT. Stability: stable.
pub const SIGQUIT: i32 = 3;
/// SIGILL. Stability: stable.
pub const SIGILL: i32 = 4;
/// SIGABRT. Stability: stable.
pub const SIGABRT: i32 = 6;
/// SIGFPE. Stability: stable.
pub const SIGFPE: i32 = 8;
/// SIGKILL. Stability: stable.
pub const SIGKILL: i32 = 9;
/// SIGSEGV. Stability: stable.
pub const SIGSEGV: i32 = 11;
/// SIGPIPE. Stability: stable.
pub const SIGPIPE: i32 = 13;
/// SIGALRM. Stability: stable.
pub const SIGALRM: i32 = 14;
/// SIGTERM. Stability: stable.
pub const SIGTERM: i32 = 15;
/// SIGCHLD. Stability: stable.
pub const SIGCHLD: i32 = 17;
/// SIGCONT. Stability: stable.
pub const SIGCONT: i32 = 18;
/// SIGSTOP. Stability: stable.
pub const SIGSTOP: i32 = 19;
