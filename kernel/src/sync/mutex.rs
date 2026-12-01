// sync/mutex.rs — Sleeping mutex: a lock whose waiters sleep instead of spin.
//
// A `SpinLock` holder must never sleep: on one CPU, a second task that
// spins on the lock would keep the CPU forever and the sleeping holder
// would never run again to release it. Disk I/O sleeps (the requesting task
// blocks until the virtio-blk interrupt completes its request), so the
// state that is held across disk I/O (a mounted volume, a disk's request
// slot) is protected by this `Mutex` instead: a task that finds it taken
// blocks in the scheduler and is woken when its turn comes.
//
// Design, in the order a reader meets it:
//
//   - Fast path: one compare-and-swap on `locked`, no scheduler involved,
//     so an uncontended lock costs the same as a spinlock and works in
//     contexts that cannot sleep (early boot, the idle loop).
//   - Slow path: under the scheduler lock, the caller queues its PID in
//     `waiters` and blocks (`Scheduler::block_current_uninterruptible`).
//   - Release hands the lock directly to the first waiter (`handed_to`)
//     instead of just clearing `locked`. Without the hand-off, a task that
//     releases and immediately re-takes the lock (a writer issuing one
//     write after another) would always win against a woken waiter that
//     has not run yet, and the waiter would starve.
//
// Waiting is uninterruptible, like Linux's D state: a signal wakes the
// waiter, it finds the lock still taken and blocks again. Making it
// interruptible would mean every caller of `lock` handles EINTR, while the
// wait is bounded by one disk operation of the current holder.
//
// Reference: Linux kernel/locking/mutex.c (hand-off to the first waiter,
// `MUTEX_FLAG_HANDOFF`); POSIX.1-2017 has no kernel-side equivalent.

extern crate alloc;

use alloc::collections::VecDeque;
use core::cell::UnsafeCell;
use core::ops::{Deref, DerefMut};
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use crate::process::Pid;

/// A lock protecting a value of type `T` whose waiters sleep.
///
/// Rules (see `kernel/src/sync/README.md`):
/// - take it only in a context that can sleep, or with `try_lock`;
/// - never take it inside `with_scheduler` unless it cannot be contended;
/// - it is not re-entrant.
pub struct Mutex<T> {
    /// True while some task owns the lock (including while it is being
    /// handed to a waiter that has not run yet).
    locked: AtomicBool,
    /// Number of PIDs in `waiters`; lets `lock` and `drop` skip the
    /// scheduler when nobody waits.
    waiting: AtomicUsize,
    /// Tasks blocked in `lock`, oldest first. Only touched under the
    /// scheduler lock.
    waiters: UnsafeCell<VecDeque<Pid>>,
    /// The waiter the previous owner gave the lock to. Only touched under
    /// the scheduler lock.
    handed_to: UnsafeCell<Option<Pid>>,
    data: UnsafeCell<T>,
}

// SAFETY: the lock gives one owner at a time access to `data`; `waiters`
// and `handed_to` are only touched under the scheduler lock.
unsafe impl<T: Send> Send for Mutex<T> {}
unsafe impl<T: Send> Sync for Mutex<T> {}

impl<T> Mutex<T> {
    /// `const fn` so it can initialise a `static`.
    pub const fn new(data: T) -> Self {
        Self {
            locked: AtomicBool::new(false),
            waiting: AtomicUsize::new(0),
            waiters: UnsafeCell::new(VecDeque::new()),
            handed_to: UnsafeCell::new(None),
            data: UnsafeCell::new(data),
        }
    }

    /// Take the lock if it is free and nobody is queued for it. Never sleeps.
    pub fn try_lock(&self) -> Option<MutexGuard<'_, T>> {
        // A queued waiter has priority over a newcomer (fairness).
        if self.waiting.load(Ordering::SeqCst) != 0 {
            return None;
        }
        self.locked
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .ok()
            .map(|_| MutexGuard { mutex: self })
    }

    /// Take the lock, sleeping while another task owns it.
    ///
    /// The calling task must be able to sleep (not the idle loop, not with
    /// the scheduler lock held) whenever the lock may be contended.
    pub fn lock(&self) -> MutexGuard<'_, T> {
        if let Some(guard) = self.try_lock() {
            return guard;
        }
        // `with_scheduler` below cannot nest. Fail loudly instead of
        // spinning forever on our own lock. (One CPU, as QEMU runs it: with
        // several, another CPU could hold the lock legitimately.)
        if crate::scheduler::scheduler_lock_is_held() {
            panic!("sync::Mutex contended inside with_scheduler");
        }
        // Count ourselves before looking at `locked` again, so a release
        // that clears `locked` either sees us in `waiting` and hands the
        // lock over, or happened before our compare-and-swap below, which
        // then succeeds. Either way no wake-up is lost.
        self.waiting.fetch_add(1, Ordering::SeqCst);
        loop {
            // SAFETY: process context with IRQs masked (system call or EL0
            // IRQ); `waiters` and `handed_to` are only used under this lock.
            let acquired = unsafe {
                crate::scheduler::with_scheduler(|scheduler| {
                    let me = scheduler.current_pid();
                    let waiters = &mut *self.waiters.get();
                    let handed_to = &mut *self.handed_to.get();
                    let owned = if *handed_to == Some(me) {
                        // The previous owner left `locked` set for us and
                        // already took us out of `waiters`.
                        *handed_to = None;
                        true
                    } else if handed_to.is_none() && self.locked
                        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
                        .is_ok()
                    {
                        waiters.retain(|&pid| pid != me);
                        true
                    } else {
                        false
                    };
                    if owned {
                        scheduler.end_uninterruptible_wait();
                        return true;
                    }
                    if me == Pid::IDLE {
                        panic!("sync::Mutex contended in a context that cannot sleep");
                    }
                    if !waiters.contains(&me) {
                        waiters.push_back(me);
                    }
                    // Woken by a hand-off, or by a signal (then we loop and
                    // block again: the wait is uninterruptible).
                    scheduler.block_current_uninterruptible();
                    false
                })
            };
            if acquired {
                self.waiting.fetch_sub(1, Ordering::SeqCst);
                return MutexGuard { mutex: self };
            }
        }
    }

    /// Release: hand the lock to the oldest waiter that still exists, or
    /// clear `locked` when there is none.
    fn unlock(&self) {
        if self.waiting.load(Ordering::SeqCst) == 0 {
            self.locked.store(false, Ordering::SeqCst);
            // A waiter that counted itself after our first check will find
            // `locked` clear in its compare-and-swap.
            return;
        }
        // SAFETY: see `lock`.
        unsafe {
            crate::scheduler::with_scheduler(|scheduler| {
                let waiters = &mut *self.waiters.get();
                while let Some(pid) = waiters.pop_front() {
                    if scheduler.is_live_task(pid) {
                        *self.handed_to.get() = Some(pid);
                        scheduler.unblock(pid);
                        return;
                    }
                    // Defensive: `exit_group` never retires a queued waiter
                    // (it is in an uninterruptible wait), but a task that is
                    // gone could never take the lock, so forget it.
                    self.waiting.fetch_sub(1, Ordering::SeqCst);
                }
                self.locked.store(false, Ordering::Release);
            });
        }
    }
}

/// RAII guard returned by `Mutex::lock` and `Mutex::try_lock`.
pub struct MutexGuard<'a, T> {
    mutex: &'a Mutex<T>,
}

impl<T> Deref for MutexGuard<'_, T> {
    type Target = T;

    #[inline]
    fn deref(&self) -> &T {
        // SAFETY: the guard proves ownership of the lock.
        unsafe { &*self.mutex.data.get() }
    }
}

impl<T> DerefMut for MutexGuard<'_, T> {
    #[inline]
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: the guard proves exclusive ownership of the lock.
        unsafe { &mut *self.mutex.data.get() }
    }
}

impl<T> Drop for MutexGuard<'_, T> {
    fn drop(&mut self) {
        self.mutex.unlock();
    }
}
