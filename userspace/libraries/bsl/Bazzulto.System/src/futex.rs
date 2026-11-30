//! Futex primitives: wait on and wake a 32-bit word, and the lock built on them.
//!
//! The kernel keys futex waiters by virtual address only, across processes
//! (docs/DEBT.md 1.4), so a wake meant for one process can reach a waiter of
//! another. Every BSL wake therefore wakes all waiters of the word: a waiter
//! woken by mistake re-checks its condition and sleeps again, and no wake is
//! lost.

use core::sync::atomic::{AtomicU32, Ordering};
use crate::raw;

const FUTEX_WAIT: i32 = 0;
const FUTEX_WAKE: i32 = 1;

/// Sleep while `*word == expected`.
///
/// Returns immediately if the word already differs. May return without a
/// wake (spurious wakeup), so callers re-check their condition in a loop.
/// The kernel ignores timeouts, so the wait has none.
///
/// Thread safety: safe. Stability: stable.
pub fn wait(word: &AtomicU32, expected: u32) {
    raw::raw_futex(word.as_ptr(), FUTEX_WAIT, expected, core::ptr::null());
}

/// Wake every thread sleeping in [`wait`] on `word`.
///
/// Returns the number of threads woken.
///
/// Thread safety: safe. Stability: stable.
pub fn wake_all(word: &AtomicU32) -> usize {
    let woken = raw::raw_futex(word.as_ptr(), FUTEX_WAKE, u32::MAX, core::ptr::null());
    if woken < 0 { 0 } else { woken as usize }
}

const UNLOCKED: u32 = 0;
const LOCKED: u32 = 1;
const CONTENDED: u32 = 2;

/// A mutual-exclusion lock with no data, sleeping on a futex when contended.
///
/// The building block of `bazzulto_concurrency::Mutex`. Not reentrant: a
/// thread that locks it twice deadlocks.
///
/// Thread safety: `Sync`; any thread may lock, the holder unlocks.
/// Stability: stable.
pub struct RawLock {
    state: AtomicU32,
}

impl RawLock {
    /// A new, unlocked lock. Stability: stable.
    pub const fn new() -> RawLock {
        RawLock { state: AtomicU32::new(UNLOCKED) }
    }

    /// Take the lock, sleeping until it is free. Stability: stable.
    pub fn lock(&self) {
        if self.try_lock() {
            return;
        }
        // Drepper, "Futexes Are Tricky", mutex 2: mark contended, then sleep.
        while self.state.swap(CONTENDED, Ordering::Acquire) != UNLOCKED {
            wait(&self.state, CONTENDED);
        }
    }

    /// Take the lock if it is free. Returns `true` on success.
    ///
    /// Stability: stable.
    pub fn try_lock(&self) -> bool {
        self.state
            .compare_exchange(UNLOCKED, LOCKED, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
    }

    /// Release the lock.
    ///
    /// # Safety
    /// The calling thread must hold the lock.
    ///
    /// Stability: stable.
    pub unsafe fn unlock(&self) {
        if self.state.swap(UNLOCKED, Ordering::Release) == CONTENDED {
            wake_all(&self.state);
        }
    }

    /// Whether the lock is currently held by some thread. Stability: stable.
    pub fn is_locked(&self) -> bool {
        self.state.load(Ordering::Relaxed) != UNLOCKED
    }
}

impl Default for RawLock {
    fn default() -> RawLock {
        RawLock::new()
    }
}
