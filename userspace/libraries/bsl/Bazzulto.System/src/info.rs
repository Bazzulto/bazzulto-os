//! System information, read from the kernel (`uname`, `sysinfo`).
//!
//! The constant `uname` fields are fetched once and cached; the host name
//! and the `sysinfo` values are read on every call.
//!
//! Thread safety: every function is safe to call from any thread.

use alloc::string::String;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};
use crate::futex::RawLock;
use crate::raw;
use crate::time::{Duration, SystemTime};

const FIELD_LENGTH: usize = 65;
const UNAME_LENGTH: usize = FIELD_LENGTH * 6;
const FIELD_SYSNAME: usize = 0;
const FIELD_NODENAME: usize = 1;
const FIELD_RELEASE: usize = 2;
const FIELD_VERSION: usize = 3;
const FIELD_MACHINE: usize = 4;

struct UnameCache {
    lock: RawLock,
    loaded: AtomicBool,
    buffer: UnsafeCell<[u8; UNAME_LENGTH]>,
}

// Safety: `buffer` is written once, under `lock`, before `loaded` is set;
// afterwards it is only read.
unsafe impl Sync for UnameCache {}

static UNAME: UnameCache = UnameCache {
    lock: RawLock::new(),
    loaded: AtomicBool::new(false),
    buffer: UnsafeCell::new([0; UNAME_LENGTH]),
};

fn field_text(field: &[u8]) -> &str {
    let length = field.iter().position(|&byte| byte == 0).unwrap_or(field.len());
    // The kernel's fields are ASCII; anything else reads as empty.
    core::str::from_utf8(&field[..length]).unwrap_or("")
}

fn cached_field(index: usize) -> &'static str {
    if !UNAME.loaded.load(Ordering::Acquire) {
        UNAME.lock.lock();
        if !UNAME.loaded.load(Ordering::Relaxed) {
            // Safety: the lock is held and no reader runs before `loaded`.
            if raw::raw_uname(UNAME.buffer.get() as *mut u8) == 0 {
                UNAME.loaded.store(true, Ordering::Release);
            }
        }
        unsafe { UNAME.lock.unlock() };
    }
    if !UNAME.loaded.load(Ordering::Acquire) {
        return "";
    }
    // Safety: loaded, so never written again.
    let buffer: &'static [u8; UNAME_LENGTH] = unsafe { &*UNAME.buffer.get() };
    field_text(&buffer[index * FIELD_LENGTH..(index + 1) * FIELD_LENGTH])
}

/// System information.
///
/// Stability: stable.
pub struct Info;

impl Info {
    /// Operating system name (`uname -s`, "Bazzulto"). Stability: stable.
    pub fn os_name() -> &'static str {
        cached_field(FIELD_SYSNAME)
    }

    /// Build description (`uname -v`). Stability: stable.
    pub fn os_version() -> &'static str {
        cached_field(FIELD_VERSION)
    }

    /// Kernel release (`uname -r`). Stability: stable.
    pub fn kernel_version() -> &'static str {
        cached_field(FIELD_RELEASE)
    }

    /// Machine architecture (`uname -m`, "aarch64"). Stability: stable.
    pub fn arch() -> &'static str {
        cached_field(FIELD_MACHINE)
    }

    /// Current host name (`uname -n`); `None` if `uname` fails.
    ///
    /// Stability: stable.
    pub fn hostname() -> Option<String> {
        let mut buffer = [0u8; UNAME_LENGTH];
        if raw::raw_uname(buffer.as_mut_ptr()) != 0 {
            return None;
        }
        Some(crate::text_from_c_bytes(&buffer[FIELD_NODENAME * FIELD_LENGTH..(FIELD_NODENAME + 1) * FIELD_LENGTH]))
    }

    /// Number of CPUs the kernel runs on: always 1 (no SMP). Stability: stable.
    pub fn cpu_count() -> u32 {
        1
    }

    /// Total physical RAM in bytes. Stability: stable.
    pub fn memory_total() -> Option<u64> {
        crate::memory::Memory::total()
    }

    /// Number of live processes. Stability: stable.
    pub fn process_count() -> Option<u64> {
        crate::memory::sysinfo().map(|info| info[3])
    }

    /// Time since boot, in whole seconds. Stability: stable.
    pub fn uptime() -> Option<Duration> {
        crate::memory::sysinfo().map(|info| Duration::secs(info[0]))
    }

    /// Wall-clock time of the boot: now minus [`Info::uptime`].
    ///
    /// Stability: stable.
    pub fn boot_time() -> Option<SystemTime> {
        let uptime = Self::uptime()?.as_secs();
        let now = SystemTime::now();
        now.secs.checked_sub(uptime).map(|secs| SystemTime { secs, nanos: 0 })
    }
}
