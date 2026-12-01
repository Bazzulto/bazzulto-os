//! The account tools' shared code: `passwd`, `useradd` and `groups`.
//!
//! Start with the crate README. Three layers:
//!
//! - [`password`]: the salted hash of the shadow file (pure; `su` and the
//!   host tests include the same file).
//! - [`records`]: reading and editing the text of passwd, shadow and group
//!   (pure; host-tested).
//! - this file: what needs the system: reading a password from the terminal
//!   with echo off, a random salt, the lock that serialises writers, and the
//!   crash-safe replacement of an account file.

#![no_std]
extern crate alloc;

#[allow(dead_code)]
#[path = "../../../../kernel/src/crypto/sha256.rs"]
mod sha256;
pub mod password;
pub mod records;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::environment::{Environment, SpecialFile};
use bazzulto_system::raw;
use bazzulto_system::signal::Signal;
use coreutils::{c_path, die_of_signal, file_status, read_file, strerror, write_all, write_stderr, TERMINATING_SIGNALS};

// Linux open(2) flags (kernel systemcalls/mod.rs).
const O_RDWR: i32 = 0x2;
const O_WRONLY: i32 = 0x1;
const O_CREAT: i32 = 0x40;
const O_EXCL: i32 = 0x80;
const O_TRUNC: i32 = 0x200;
const EEXIST: i64 = -17;

/// Print "tool: message" on stderr and exit with `status`.
pub fn fail(tool: &str, message: &str, status: i32) -> ! {
    write_stderr(&format!("{}: {}\n", tool, message));
    raw::raw_exit(status)
}

/// Path of an account file (passwd, shadow or group).
pub fn account_file_path(file: SpecialFile) -> &'static str {
    Environment::get_special_file(file)
}

/// The text of an account file. The files are ASCII; anything that is not
/// UTF-8 is refused rather than rewritten wrongly.
pub fn read_account_file(file: SpecialFile) -> Result<String, i64> {
    const EINVAL: i64 = -22;
    String::from_utf8(read_file(account_file_path(file))?).map_err(|_| EINVAL)
}

// ---------------------------------------------------------------------------
// Salt
// ---------------------------------------------------------------------------

/// A fresh salt: 8 bytes from the getrandom system call, as 16 lowercase
/// hex digits. getrandom mixes the cycle counter into every call (kernel
/// `sys_getrandom`), so two salts taken at different times differ even
/// without a hardware random source; it is not cryptographic yet.
pub fn new_salt() -> Result<String, i64> {
    let mut bytes = [0u8; 8];
    let count = raw::raw_getrandom(bytes.as_mut_ptr(), bytes.len(), 0);
    if count < 0 {
        return Err(count);
    }
    Ok(bytes.iter().map(|byte| format!("{:02x}", byte)).collect())
}

// ---------------------------------------------------------------------------
// Reading a password from the terminal
// ---------------------------------------------------------------------------
//
// The password is read from /dev/tty, the controlling terminal, not from
// standard input: a password must come from the person at the keyboard,
// never from a pipe or a file another program prepared (the same choice as
// getpass(3) and Linux passwd). The terminal keeps its line editing (ICANON)
// but its ECHO flag is cleared, so the kernel's line discipline does not
// print the keys (drivers/tty).
//
// Turning echo off is a change to a shared device: if the program died with
// echo off, the shell would be left typing blind. So the saved mode is
// written back on every way out: the normal end, and a handler for the
// terminating signals (SIGHUP, SIGINT, SIGQUIT, SIGTERM) that restores it
// and then dies of the same signal. SIGKILL cannot be caught; for it, the
// shell restores the terminal mode after a foreground job dies of a signal.
// Ctrl-Z is ignored while echo is off, since a stopped program cannot put
// echo back.

// struct termios is 48 bytes here; c_lflag is the u32 at offset 12.
const TERMIOS_SIZE: usize = 48;
const LOCAL_FLAGS_OFFSET: usize = 12;
const ECHO: u32 = 0x8;
const TCSANOW: i32 = 0;

// Read by the signal handler, so plain statics: set once before the
// handlers are installed.
static mut TERMINAL: i32 = -1;
static mut SAVED_TERMIOS: [u8; TERMIOS_SIZE] = [0; TERMIOS_SIZE];

fn restore_terminal() {
    unsafe {
        if TERMINAL >= 0 {
            raw::raw_tcsetattr(TERMINAL, TCSANOW, (&raw const SAVED_TERMIOS) as *const u8);
        }
    }
}

/// Handler for the terminating signals while echo is off. Async-signal-safe:
/// it only makes system calls.
unsafe extern "C" fn restore_terminal_and_die(signal_number: i32) {
    restore_terminal();
    unsafe {
        let _ = write_all(TERMINAL, b"\n");
    }
    die_of_signal(signal_number);
}

/// Ask each of `prompts` in turn on the terminal and return the lines typed,
/// without their newline. Err when there is no terminal or it reaches end of
/// file (Ctrl-D).
pub fn read_passwords(prompts: &[&str]) -> Result<Vec<Vec<u8>>, &'static str> {
    let terminal = raw::raw_open(c_path("/dev/tty").as_ptr(), O_RDWR, 0);
    if terminal < 0 {
        return Err("no terminal to read the password from");
    }
    let terminal = terminal as i32;
    let mut termios = [0u8; TERMIOS_SIZE];
    if raw::raw_tcgetattr(terminal, termios.as_mut_ptr()) < 0 {
        raw::raw_close(terminal);
        return Err("no terminal to read the password from");
    }
    unsafe {
        SAVED_TERMIOS = termios;
        TERMINAL = terminal;
    }
    for signal in TERMINATING_SIGNALS {
        let _ = Signal::handle(signal, restore_terminal_and_die);
    }
    let _ = Signal::ignore(Signal::Tstp);

    let flags = u32::from_le_bytes(termios[LOCAL_FLAGS_OFFSET..LOCAL_FLAGS_OFFSET + 4].try_into().unwrap_or([0; 4]));
    termios[LOCAL_FLAGS_OFFSET..LOCAL_FLAGS_OFFSET + 4].copy_from_slice(&(flags & !ECHO).to_le_bytes());
    raw::raw_tcsetattr(terminal, TCSANOW, termios.as_ptr());

    let mut answers: Vec<Vec<u8>> = Vec::new();
    for prompt in prompts {
        let _ = write_all(terminal, prompt.as_bytes());
        let line = read_line(terminal);
        // The newline the user typed was not echoed either.
        let _ = write_all(terminal, b"\n");
        match line {
            Some(line) => answers.push(line),
            None => break,
        }
    }

    restore_terminal();
    unsafe {
        TERMINAL = -1;
    }
    raw::raw_close(terminal);
    for signal in TERMINATING_SIGNALS {
        let _ = Signal::reset(signal);
    }
    let _ = Signal::reset(Signal::Tstp);
    if answers.len() == prompts.len() { Ok(answers) } else { Err("end of input") }
}

/// One line from the terminal, without "\n" (or "\r\n"); None at end of file.
fn read_line(terminal: i32) -> Option<Vec<u8>> {
    let mut line: Vec<u8> = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        if raw::raw_read(terminal, byte.as_mut_ptr(), 1) != 1 {
            return None;
        }
        match byte[0] {
            b'\n' => break,
            other => line.push(other),
        }
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    Some(line)
}

// ---------------------------------------------------------------------------
// The lock
// ---------------------------------------------------------------------------
//
// Two programs editing the same file at once would each read the old text
// and the second rename would throw away the first one's change. Every
// writer therefore holds a lock for its whole read-modify-write: the lock
// is the file LOCK_PATH, created with O_CREAT|O_EXCL, which the kernel
// creates only if no file of that name exists, as one step. Whoever creates
// it holds the lock; the others are told the files are busy. Removing the
// file releases it.
//
// While the lock is held the terminating signals and Ctrl-Z are ignored,
// so an update is never cut in the middle and the lock never stays behind.
// Only SIGKILL or a crash can leave it: then the files are still whole
// (see replace_file) and root removes the lock file by hand.

/// The lock file; in /system/config, so only root can create it.
pub const LOCK_PATH: &str = "/system/config/.accounts.lock";

/// Proof that the caller holds the account-file lock.
pub struct AccountLock;

impl AccountLock {
    /// Take the lock, or explain why not.
    pub fn acquire() -> Result<AccountLock, String> {
        for signal in TERMINATING_SIGNALS {
            let _ = Signal::ignore(signal);
        }
        let _ = Signal::ignore(Signal::Tstp);
        let fd = raw::raw_open(c_path(LOCK_PATH).as_ptr(), O_WRONLY | O_CREAT | O_EXCL, 0o600);
        if fd == EEXIST {
            return Err(format!("account files are busy ({} exists; remove it if no account tool is running)", LOCK_PATH));
        }
        if fd < 0 {
            return Err(format!("cannot lock the account files: {}", strerror(fd)));
        }
        raw::raw_close(fd as i32);
        Ok(AccountLock)
    }

    pub fn release(self) {
        raw::raw_unlink(c_path(LOCK_PATH).as_ptr());
    }

    /// Release the lock, then `fail`.
    pub fn fail(&self, tool: &str, message: &str, status: i32) -> ! {
        raw::raw_unlink(c_path(LOCK_PATH).as_ptr());
        fail(tool, message, status)
    }
}

// ---------------------------------------------------------------------------
// Crash-safe replacement
// ---------------------------------------------------------------------------

/// Replace the contents of the account file `path` so that a crash at any
/// moment leaves either the old file or the new one, never a mix:
///
/// 1. write the new text to "<path>.new" in the same directory, so it is on
///    the same volume and the rename below is a rename, not a copy;
/// 2. fsync it, so its data is on disk before any name points at it;
/// 3. give it the owner, group and mode of the original (shadow stays 0600
///    root): the new file belongs to whoever created it;
/// 4. rename it over `path`. Btrfs makes a rename one transaction
///    (fs/btrfs `BtrfsVolume::apply`), so the name points at the old inode
///    or the new one.
///
/// Requires the lock (the ".new" name is fixed). On failure the ".new" file
/// is removed and `path` is untouched.
pub fn replace_file(_lock: &AccountLock, path: &str, contents: &str) -> Result<(), i64> {
    let original = file_status(path)?;
    let temporary = format!("{}.new", path);
    let temporary_c = c_path(&temporary);
    let result = (|| {
        // 0600 from the start: the text may be shadow's.
        let fd = raw::raw_open(temporary_c.as_ptr(), O_WRONLY | O_CREAT | O_TRUNC, 0o600);
        if fd < 0 {
            return Err(fd);
        }
        let fd = fd as i32;
        let written = write_all(fd, contents.as_bytes());
        let synced = raw::raw_fsync(fd);
        raw::raw_close(fd);
        written?;
        check(synced)?;
        check(raw::raw_chown(temporary_c.as_ptr(), original.user_id, original.group_id))?;
        check(raw::raw_chmod(temporary_c.as_ptr(), original.permissions()))?;
        check(raw::raw_rename(temporary_c.as_ptr(), c_path(path).as_ptr()))
    })();
    if result.is_err() {
        raw::raw_unlink(temporary_c.as_ptr());
    }
    result
}

fn check(result: i64) -> Result<(), i64> {
    if result < 0 { Err(result) } else { Ok(()) }
}
