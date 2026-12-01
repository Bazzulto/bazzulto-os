//! The account tools' shared code: `passwd`, `useradd` and `groups`.
//!
//! Start with the crate README. Three layers:
//!
//! - [`password`]: the salted hash of the shadow file (pure; `su` and the
//!   host tests include the same file).
//! - [`records`]: reading and editing the text of passwd, shadow and group
//!   (pure; host-tested).
//! - this file: what needs the system: a random salt, the lock that
//!   serialises writers, and the crash-safe replacement of an account file.
//!   Reading a password from the terminal with echo off is shared with `su`,
//!   so it lives in the coreutils library (`coreutils::password_prompt`);
//!   it is re-exported here as `read_passwords`.

#![no_std]
extern crate alloc;

#[allow(dead_code)]
#[path = "../../../../kernel/src/crypto/sha256.rs"]
mod sha256;
pub mod password;
pub mod records;

use alloc::format;
use alloc::string::String;
use bazzulto_system::environment::{Environment, SpecialFile};
use bazzulto_system::raw;
use bazzulto_system::signal::Signal;
use coreutils::{c_path, file_status, read_file, strerror, write_all, write_stderr, TERMINATING_SIGNALS};
pub use coreutils::password_prompt::read_passwords;

// Linux open(2) flags (kernel systemcalls/mod.rs).
const O_WRONLY: i32 = 0x1;
const O_CREAT: i32 = 0x40;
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
// The lock
// ---------------------------------------------------------------------------
//
// Two programs editing the same file at once would each read the old text
// and the second rename would throw away the first one's change. Every
// writer therefore holds a lock for its whole read-modify-write: the file
// LOCK_PATH, which holds the decimal PID of its holder. Whoever creates it
// holds the lock; the others are told the files are busy. Removing the
// file releases it.
//
// Taking it (publish_pid_file): write "<pid>\n" to a private file
// "<LOCK_PATH>.new-<pid>", then link() it to LOCK_PATH and remove the
// private name. link creates the name only if no file of that name exists
// (EEXIST otherwise), in one step: kernel sys_linkat checks the name and
// links it, and on tmpfs nothing runs in between because its operations
// never sleep (the same argument as sys_renameat). That is O_CREAT|O_EXCL
// for an existing file; but unlike an
// O_EXCL create followed by a write, the file it publishes is already
// complete, so nobody ever sees a lock without its PID.
//
// While the lock is held the terminating signals and Ctrl-Z are ignored,
// so an update is never cut in the middle. Only SIGKILL or a crash can
// leave the lock behind, and the account files are still whole then (see
// replace_file). Such a lock is stale, and the next tool reclaims it:
//
//   - A crash means a reboot. LOCK_PATH is in /run, the tmpfs that is empty
//     at every boot, so a lock never outlives the boot it was taken in.
//     That matters because PIDs start again at every boot: an old PID would
//     name some unrelated live process.
//   - A holder killed by SIGKILL: kill(pid, 0) sends no signal but answers
//     ESRCH when no process has that PID (kernel sys_kill). A holder that
//     is dead but not yet reaped (a zombie) still counts as alive, as on
//     Linux; its parent reaps it soon.
//
// Removing a stale lock races with other tools. If A and B both read the
// dead PID X, A removes the lock and takes it, and B then removes A's
// fresh lock, both would hold it. So a reclaimer of X first takes a second
// lock, "<LOCK_PATH>.reclaim-X", named after the PID it found, the same
// way (it can itself be reclaimed when its holder died). Holding it, it
// reads LOCK_PATH again and removes it only if it still holds X. Nothing
// else can replace a lock that holds X meanwhile: a new holder needs the
// name to be free, and any other reclaimer of X needs the marker. A slow B
// that takes the marker after A finished reads A's PID and reports busy.

/// The lock file; in /run (root-only writes, empty at boot).
pub const LOCK_PATH: &str = "/run/accounts.lock";

const ESRCH: i64 = -3;
const ENOENT: i64 = -2;

/// Proof that the caller holds the account-file lock.
pub struct AccountLock;

impl AccountLock {
    /// Take the lock, or explain why not.
    pub fn acquire() -> Result<AccountLock, String> {
        for signal in TERMINATING_SIGNALS {
            let _ = Signal::ignore(signal);
        }
        let _ = Signal::ignore(Signal::Tstp);
        match take_lock_file(LOCK_PATH) {
            Ok(None) => Ok(AccountLock),
            Ok(Some(holder)) => Err(format!("account files are busy (process {} holds {})", holder, LOCK_PATH)),
            Err(error) => Err(format!("cannot lock the account files: {}", strerror(error))),
        }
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

/// Take the lock file `path` for this process, reclaiming it from a dead
/// holder (see "The lock"). Ok(None): taken; Ok(Some(pid)): a live process
/// holds it (or is reclaiming it).
fn take_lock_file(path: &str) -> Result<Option<i32>, i64> {
    loop {
        match publish_pid_file(path) {
            0 => return Ok(None),
            EEXIST => {}
            error => return Err(error),
        }
        // Gone again since the link: try once more.
        let Some(holder) = lock_holder(path)? else { continue };
        if holder_alive(holder) {
            return Ok(Some(holder));
        }
        let marker = format!("{}.reclaim-{}", path, holder);
        if let Some(reclaimer) = take_lock_file(&marker)? {
            return Ok(Some(reclaimer));
        }
        let still_stale = lock_holder(path) == Ok(Some(holder));
        let removed = if still_stale { raw::raw_unlink(c_path(path).as_ptr()) } else { 0 };
        raw::raw_unlink(c_path(&marker).as_ptr());
        if removed < 0 && removed != ENOENT {
            return Err(removed);
        }
    }
}

/// Create `path` holding this process's PID, only if `path` does not
/// exist: 0, EEXIST, or another negative errno.
fn publish_pid_file(path: &str) -> i64 {
    let pid = raw::raw_getpid();
    let private = c_path(&format!("{}.new-{}", path, pid));
    let fd = raw::raw_open(private.as_ptr(), O_WRONLY | O_CREAT | O_TRUNC, 0o600);
    if fd < 0 {
        return fd;
    }
    let written = write_all(fd as i32, format!("{}\n", pid).as_bytes());
    raw::raw_close(fd as i32);
    let linked = match written {
        Ok(()) => raw::raw_link(private.as_ptr(), c_path(path).as_ptr()),
        Err(error) => error,
    };
    raw::raw_unlink(private.as_ptr());
    linked
}

/// The PID in the lock file `path`, None when there is no such file. A
/// file without a valid PID (it cannot come from publish_pid_file) names
/// PID 0, which holder_alive treats as dead.
fn lock_holder(path: &str) -> Result<Option<i32>, i64> {
    match read_file(path) {
        Ok(bytes) => Ok(Some(
            core::str::from_utf8(&bytes).ok().and_then(|text| text.trim().parse().ok()).unwrap_or(0),
        )),
        Err(ENOENT) => Ok(None),
        Err(error) => Err(error),
    }
}

/// True unless `pid` is certainly not a live holder: not a valid PID, this
/// very process (which does not hold the lock it is asking for), or a PID
/// no process has (ESRCH). EPERM or any other answer counts as alive.
fn holder_alive(pid: i32) -> bool {
    pid > 0 && pid as i64 != raw::raw_getpid() && raw::raw_kill(pid, 0) != ESRCH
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
