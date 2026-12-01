//! Process environment: `KEY=VALUE` variables, arguments, well-known paths.
//!
//! The kernel writes the environment onto the initial stack page as a
//! NULL-terminated array of pointers (envp[], x2 on AArch64 SysV ABI entry).
//! `_start` stores that pointer via `init_with_args_envp()`.
//!
//! Design:
//!   - `get` / `contains_key` read the kernel-supplied envp[] array.
//!   - `set` / `delete` maintain a per-process overlay stored in a heap-
//!     allocated `BTreeMap`.  Reads check the overlay first, then fall back to
//!     the kernel array.  This matches the POSIX `setenv(3)` / `getenv(3)` model
//!     where modifications are visible to the current process; children see
//!     them only through an environment built from `all()`.
//!   - `all()` merges the overlay with the kernel array and returns a snapshot.
//!
//! Reference: POSIX.1-2017 §8.1 (Environment Variables), getenv(3), setenv(3).

extern crate alloc;

use alloc::string::String;
use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use crate::futex::RawLock;
use crate::name_bytes::{decode_name_bytes, encode_name_text};

// ---------------------------------------------------------------------------
// Well-known system directories (Bazzulto Path Model)
// ---------------------------------------------------------------------------
//
// These enums are the SINGLE SOURCE OF TRUTH for all system paths.
// To add a new path, add a variant here — do not hardcode paths elsewhere.
//
// Reference: docs/Roadmap.md M3 §3.7, Bazzulto Path Model.

/// Well-known system directories.
///
/// Use `Environment::get_special_folder()` to resolve to a path string.
///
/// Stability: stable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SpecialFolder {
    /// `/system` — system root (binaries, libraries, config, fonts).
    SystemRoot,
    /// `/system/bin` — system executables.
    SystemBin,
    /// `/system/lib` — system shared libraries.
    SystemLib,
    /// `/system/config` — system configuration (passwd, group, services).
    /// Equivalent of `/etc` on traditional Unix.
    SystemConfig,
    /// `/system/config/services` — bzinit service definitions.
    SystemServices,
    /// `/system/fonts` — system font files.
    SystemFonts,
    /// `/system/share` — architecture-independent data (timezones, etc.).
    SystemShare,
    /// `/home/user` — default user home directory.
    UserHome,
    /// `/data` — persistent application data.
    Data,
    /// `/data/temp` — temporary files (cleared on reboot).
    DataTemp,
    /// `/data/logs` — system and application logs.
    DataLogs,
    /// `/apps` — user-installed applications.
    Apps,
    /// `/system/config/policies` — BPM policy store (SHA-256 keyed).
    SystemPolicies,
}

impl SpecialFolder {
    /// Return the absolute path for this folder. Stability: stable.
    pub const fn path(self) -> &'static str {
        match self {
            SpecialFolder::SystemRoot     => "/system",
            SpecialFolder::SystemBin      => "/system/bin",
            SpecialFolder::SystemLib      => "/system/lib",
            SpecialFolder::SystemConfig   => "/system/config",
            SpecialFolder::SystemServices => "/system/config/services",
            SpecialFolder::SystemFonts    => "/system/fonts",
            SpecialFolder::SystemShare    => "/system/share",
            SpecialFolder::UserHome       => "/home/user",
            SpecialFolder::Data           => "/data",
            SpecialFolder::DataTemp       => "/data/temp",
            SpecialFolder::DataLogs       => "/data/logs",
            SpecialFolder::Apps           => "/apps",
            SpecialFolder::SystemPolicies => "/system/config/policies",
        }
    }
}

/// Well-known system files.
///
/// Use `Environment::get_special_file()` to resolve to a path string.
///
/// Stability: stable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SpecialFile {
    /// `/system/config/passwd` — user database (name, uid, gid, shell).
    Passwd,
    /// `/system/config/shadow` — password hashes (root-readable only).
    Shadow,
    /// `/system/config/group` — group database (name, gid, members).
    Group,
    /// `/system/config/hostname` — machine hostname.
    Hostname,
    /// `/system/config/disk-mounts` — disk mount configuration.
    DiskMounts,
}

impl SpecialFile {
    /// Return the absolute path for this file. Stability: stable.
    pub const fn path(self) -> &'static str {
        match self {
            SpecialFile::Passwd     => "/system/config/passwd",
            SpecialFile::Shadow     => "/system/config/shadow",
            SpecialFile::Group      => "/system/config/group",
            SpecialFile::Hostname   => "/system/config/hostname",
            SpecialFile::DiskMounts => "/system/config/disk-mounts",
        }
    }
}

// ---------------------------------------------------------------------------
// Overlay: changes made by this process (set / delete)
// ---------------------------------------------------------------------------
//
// `Some(value)` overrides the kernel array, `None` hides the variable.

struct Overlay {
    lock: RawLock,
    map: UnsafeCell<Option<BTreeMap<String, Option<String>>>>,
}

// Safety: `map` is only touched with `lock` held.
unsafe impl Sync for Overlay {}

static OVERLAY: Overlay = Overlay { lock: RawLock::new(), map: UnsafeCell::new(None) };

fn with_overlay<R>(f: impl FnOnce(&mut BTreeMap<String, Option<String>>) -> R) -> R {
    OVERLAY.lock.lock();
    // Safety: the lock is held.
    let result = f(unsafe { (*OVERLAY.map.get()).get_or_insert_with(BTreeMap::new) });
    unsafe { OVERLAY.lock.unlock() };
    result
}

/// Call `f(key, value)` for each `KEY=VALUE` entry of the kernel envp array.
/// Entries without `=` are skipped; bytes that are not UTF-8 are decoded with
/// `name_bytes`, so nothing is lost.
fn for_each_kernel_env(mut f: impl FnMut(String, String)) {
    let envp = crate::envp_raw();
    if envp.is_null() {
        return;
    }
    let mut index = 0usize;
    loop {
        // Safety: envp[] is NULL-terminated and lives as long as the process.
        let entry = unsafe { *envp.add(index) };
        if entry.is_null() {
            break;
        }
        index += 1;
        let bytes = unsafe { core::slice::from_raw_parts(entry, crate::c_string_length(entry)) };
        let Some(equals) = bytes.iter().position(|&byte| byte == b'=') else { continue };
        f(decode_name_bytes(&bytes[..equals]), decode_name_bytes(&bytes[equals + 1..]));
    }
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// The process environment and arguments.
///
/// Reads see the environment the process started with plus the changes made
/// through this type. Changes are not passed to children by `raw_exec`; they
/// are by `process::exec` and `process::ProcessBuilder`, which use
/// [`Environment::all`].
///
/// Names and values that are not UTF-8 are decoded losslessly with
/// `name_bytes`; [`Environment::get_bytes`] returns the raw bytes.
///
/// Thread safety: every method is safe to call from any thread.
/// Stability: stable.
pub struct Environment;

impl Environment {
    /// Value of variable `key`, or `None` if it is not set (POSIX getenv).
    ///
    /// Stability: stable.
    pub fn get(key: &str) -> Option<String> {
        if let Some(entry) = with_overlay(|map| map.get(key).cloned()) {
            return entry;
        }
        let mut result = None;
        for_each_kernel_env(|name, value| {
            if name == key {
                result = Some(value);
            }
        });
        result
    }

    /// Value of variable `key` as raw bytes, or `None` if it is not set.
    ///
    /// Stability: stable.
    pub fn get_bytes(key: &str) -> Option<Vec<u8>> {
        Self::get(key).map(|value| encode_name_text(&value))
    }

    /// Whether variable `key` is set. Stability: stable.
    pub fn contains_key(key: &str) -> bool {
        Self::get(key).is_some()
    }

    /// Set `key` to `value`, replacing any previous value (POSIX setenv).
    ///
    /// Stability: stable.
    pub fn set(key: &str, value: &str) {
        with_overlay(|map| {
            map.insert(String::from(key), Some(String::from(value)));
        });
    }

    /// Remove variable `key` (POSIX unsetenv). Stability: stable.
    pub fn delete(key: &str) {
        with_overlay(|map| {
            map.insert(String::from(key), None);
        });
    }

    /// Set a variable from a `KEY=VALUE` string; without `=` the whole string
    /// is the key and the value is empty. Stability: stable.
    pub fn putenv(entry: &str) {
        match entry.find('=') {
            Some(equals) => Self::set(&entry[..equals], &entry[equals + 1..]),
            None => Self::set(entry, ""),
        }
    }

    /// Remove every variable (POSIX clearenv). [`crate::envp_raw`] is null
    /// afterwards. Stability: stable.
    pub fn clearenv() {
        with_overlay(|map| {
            map.clear();
            crate::PROCESS_ENVP.store(core::ptr::null_mut(), core::sync::atomic::Ordering::Relaxed);
        });
    }

    /// Snapshot of every variable, sorted by name. Stability: stable.
    pub fn all() -> BTreeMap<String, String> {
        let mut result = BTreeMap::new();
        for_each_kernel_env(|key, value| {
            result.insert(key, value);
        });
        with_overlay(|map| {
            for (key, value) in map.iter() {
                match value {
                    Some(value) => { result.insert(key.clone(), value.clone()); }
                    None => { result.remove(key); }
                }
            }
        });
        result
    }

    /// The process arguments, `argv[0]` first (see [`crate::args`]).
    ///
    /// Stability: stable.
    pub fn args() -> Vec<String> {
        crate::args().map(String::from).collect()
    }

    /// The process arguments as raw bytes (see [`crate::args_bytes`]).
    ///
    /// Stability: stable.
    pub fn args_bytes() -> Vec<Vec<u8>> {
        crate::args_bytes().map(Vec::from).collect()
    }

    /// Path of a well-known system directory. Stability: stable.
    pub fn get_special_folder(folder: SpecialFolder) -> &'static str {
        folder.path()
    }

    /// Path of a well-known system file. Stability: stable.
    pub fn get_special_file(file: SpecialFile) -> &'static str {
        file.path()
    }

    /// Directory for temporary files: `$TMPDIR`, or `/tmp` (a tmpfs).
    ///
    /// Stability: stable.
    pub fn temp_dir() -> String {
        Self::get("TMPDIR").unwrap_or_else(|| String::from("/tmp"))
    }

    /// Home directory: `$HOME`, or `/home/user`. Stability: stable.
    pub fn home_dir() -> String {
        Self::get("HOME").unwrap_or_else(|| String::from(SpecialFolder::UserHome.path()))
    }

    /// Login name from `$USER`, if set. Stability: stable.
    pub fn username() -> Option<String> {
        Self::get("USER")
    }
}
