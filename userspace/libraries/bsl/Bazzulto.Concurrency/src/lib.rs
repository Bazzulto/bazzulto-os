//! Bazzulto.Concurrency — synchronization between threads: [`Mutex`],
//! [`Condvar`] and [`RwLock`], built on the kernel futex.
//!
//! Threads themselves come from `bazzulto_system::thread`, re-exported here.
//!
//! None of the locks is poisoned by a panic: BSL programs abort on panic.
//! Because kernel futex keys are virtual addresses shared across processes
//! (docs/DEBT.md 1.4), every wake wakes all waiters of a word; waiters
//! re-check their condition, so this only costs extra wakeups.
//!
//! Stability: every item is stable.

#![no_std]
#![warn(missing_docs)]

use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicU32, Ordering};
use bazzulto_system::futex::{self, RawLock};

pub use bazzulto_system::thread::{JoinHandle, Thread, ThreadId};

/// A mutual-exclusion lock protecting a `T`.
///
/// Not reentrant: locking it again from the thread that holds it deadlocks.
///
/// Thread safety: `Sync` when `T: Send`. Stability: stable.
pub struct Mutex<T: ?Sized> {
    lock: RawLock,
    value: UnsafeCell<T>,
}

unsafe impl<T: ?Sized + Send> Send for Mutex<T> {}
unsafe impl<T: ?Sized + Send> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    /// A new, unlocked mutex holding `value`. Stability: stable.
    pub const fn new(value: T) -> Mutex<T> {
        Mutex { lock: RawLock::new(), value: UnsafeCell::new(value) }
    }

    /// Consume the mutex and return the value. Stability: stable.
    pub fn into_inner(self) -> T {
        self.value.into_inner()
    }
}

impl<T: ?Sized> Mutex<T> {
    /// Lock, sleeping until the mutex is free. The guard unlocks on drop.
    ///
    /// Stability: stable.
    pub fn lock(&self) -> MutexGuard<'_, T> {
        self.lock.lock();
        MutexGuard { mutex: self }
    }

    /// Lock if the mutex is free; `None` otherwise. Stability: stable.
    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        self.lock.try_lock().then(|| MutexGuard { mutex: self })
    }

    /// The value, through a unique borrow (no locking needed).
    ///
    /// Stability: stable.
    pub fn get_mut(&mut self) -> &mut T {
        self.value.get_mut()
    }
}

impl<T: Default> Default for Mutex<T> {
    fn default() -> Mutex<T> {
        Mutex::new(T::default())
    }
}

/// Access to the value of a locked [`Mutex`]; unlocks on drop.
///
/// Stability: stable.
pub struct MutexGuard<'a, T: ?Sized> {
    mutex: &'a Mutex<T>,
}

unsafe impl<T: ?Sized + Sync> Sync for MutexGuard<'_, T> {}

impl<T: ?Sized> Deref for MutexGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // Safety: the guard holds the lock.
        unsafe { &*self.mutex.value.get() }
    }
}

impl<T: ?Sized> DerefMut for MutexGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // Safety: the guard holds the lock.
        unsafe { &mut *self.mutex.value.get() }
    }
}

impl<T: ?Sized> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        // Safety: the guard holds the lock.
        unsafe { self.mutex.lock.unlock() };
    }
}

/// A condition variable: threads wait on it, with a [`Mutex`] held, until
/// another thread notifies it.
///
/// Waits can end without a notification (spurious wakeups), so wait in a
/// loop on the condition, or use [`Condvar::wait_while`].
///
/// Thread safety: `Sync`. Stability: stable.
pub struct Condvar {
    sequence: AtomicU32,
}

impl Condvar {
    /// A new condition variable. Stability: stable.
    pub const fn new() -> Condvar {
        Condvar { sequence: AtomicU32::new(0) }
    }

    /// Unlock `guard`'s mutex, sleep until notified, and lock it again.
    ///
    /// Stability: stable.
    pub fn wait<'a, T: ?Sized>(&self, guard: MutexGuard<'a, T>) -> MutexGuard<'a, T> {
        let mutex = guard.mutex;
        // Read the sequence before unlocking: a notify after this point
        // changes it, so the futex wait returns at once instead of sleeping.
        let sequence = self.sequence.load(Ordering::Acquire);
        drop(guard);
        futex::wait(&self.sequence, sequence);
        mutex.lock()
    }

    /// Wait until `condition` is false for the protected value, re-checking
    /// after every wakeup. Stability: stable.
    pub fn wait_while<'a, T: ?Sized>(
        &self,
        mut guard: MutexGuard<'a, T>,
        mut condition: impl FnMut(&mut T) -> bool,
    ) -> MutexGuard<'a, T> {
        while condition(&mut *guard) {
            guard = self.wait(guard);
        }
        guard
    }

    /// Wake a thread waiting on this condition variable. Others may wake too
    /// (see the crate documentation). Stability: stable.
    pub fn notify_one(&self) {
        self.notify_all();
    }

    /// Wake every thread waiting on this condition variable.
    ///
    /// Stability: stable.
    pub fn notify_all(&self) {
        self.sequence.fetch_add(1, Ordering::Release);
        futex::wake_all(&self.sequence);
    }
}

impl Default for Condvar {
    fn default() -> Condvar {
        Condvar::new()
    }
}

const WRITE_LOCKED: u32 = u32::MAX;
const MAX_READERS: u32 = u32::MAX - 1;

/// A reader-writer lock: many readers or one writer.
///
/// Readers that arrive while no writer holds the lock always get in, so a
/// steady stream of readers can starve a writer.
///
/// Thread safety: `Sync` when `T: Send + Sync`. Stability: stable.
pub struct RwLock<T: ?Sized> {
    /// 0: free; 1..=MAX_READERS: that many readers; WRITE_LOCKED: a writer.
    state: AtomicU32,
    value: UnsafeCell<T>,
}

unsafe impl<T: ?Sized + Send> Send for RwLock<T> {}
unsafe impl<T: ?Sized + Send + Sync> Sync for RwLock<T> {}

impl<T> RwLock<T> {
    /// A new, unlocked lock holding `value`. Stability: stable.
    pub const fn new(value: T) -> RwLock<T> {
        RwLock { state: AtomicU32::new(0), value: UnsafeCell::new(value) }
    }

    /// Consume the lock and return the value. Stability: stable.
    pub fn into_inner(self) -> T {
        self.value.into_inner()
    }
}

impl<T: ?Sized> RwLock<T> {
    /// Lock for reading, sleeping while a writer holds the lock.
    ///
    /// Stability: stable.
    pub fn read(&self) -> RwLockReadGuard<'_, T> {
        loop {
            if let Some(guard) = self.try_read() {
                return guard;
            }
            let state = self.state.load(Ordering::Relaxed);
            if state == WRITE_LOCKED || state == MAX_READERS {
                futex::wait(&self.state, state);
            }
        }
    }

    /// Lock for reading if no writer holds the lock. Stability: stable.
    pub fn try_read(&self) -> Option<RwLockReadGuard<'_, T>> {
        let mut state = self.state.load(Ordering::Relaxed);
        while state < MAX_READERS {
            match self.state.compare_exchange_weak(state, state + 1, Ordering::Acquire, Ordering::Relaxed) {
                Ok(_) => return Some(RwLockReadGuard { lock: self }),
                Err(current) => state = current,
            }
        }
        None
    }

    /// Lock for writing, sleeping while anyone holds the lock.
    ///
    /// Stability: stable.
    pub fn write(&self) -> RwLockWriteGuard<'_, T> {
        loop {
            if let Some(guard) = self.try_write() {
                return guard;
            }
            let state = self.state.load(Ordering::Relaxed);
            if state != 0 {
                futex::wait(&self.state, state);
            }
        }
    }

    /// Lock for writing if nobody holds the lock. Stability: stable.
    pub fn try_write(&self) -> Option<RwLockWriteGuard<'_, T>> {
        self.state
            .compare_exchange(0, WRITE_LOCKED, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| RwLockWriteGuard { lock: self })
    }

    /// The value, through a unique borrow (no locking needed).
    ///
    /// Stability: stable.
    pub fn get_mut(&mut self) -> &mut T {
        self.value.get_mut()
    }
}

impl<T: Default> Default for RwLock<T> {
    fn default() -> RwLock<T> {
        RwLock::new(T::default())
    }
}

/// Shared access to the value of a read-locked [`RwLock`].
///
/// Stability: stable.
pub struct RwLockReadGuard<'a, T: ?Sized> {
    lock: &'a RwLock<T>,
}

impl<T: ?Sized> Deref for RwLockReadGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // Safety: readers exclude writers.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T: ?Sized> Drop for RwLockReadGuard<'_, T> {
    fn drop(&mut self) {
        let previous = self.lock.state.fetch_sub(1, Ordering::Release);
        // The last reader lets writers in; a full reader count lets readers in.
        if previous == 1 || previous == MAX_READERS {
            futex::wake_all(&self.lock.state);
        }
    }
}

/// Exclusive access to the value of a write-locked [`RwLock`].
///
/// Stability: stable.
pub struct RwLockWriteGuard<'a, T: ?Sized> {
    lock: &'a RwLock<T>,
}

impl<T: ?Sized> Deref for RwLockWriteGuard<'_, T> {
    type Target = T;
    fn deref(&self) -> &T {
        // Safety: the writer is alone.
        unsafe { &*self.lock.value.get() }
    }
}

impl<T: ?Sized> DerefMut for RwLockWriteGuard<'_, T> {
    fn deref_mut(&mut self) -> &mut T {
        // Safety: the writer is alone.
        unsafe { &mut *self.lock.value.get() }
    }
}

impl<T: ?Sized> Drop for RwLockWriteGuard<'_, T> {
    fn drop(&mut self) {
        self.lock.state.store(0, Ordering::Release);
        futex::wake_all(&self.lock.state);
    }
}
