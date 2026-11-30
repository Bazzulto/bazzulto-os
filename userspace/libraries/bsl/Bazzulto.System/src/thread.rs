//! Threads: spawn, join, sleep, yield.
//!
//! A thread is a kernel task created with `clone(CLONE_VM | CLONE_THREAD)`:
//! it shares the address space, descriptors and signal handlers of the
//! process. Its stack is an anonymous mapping owned by the [`JoinHandle`].

use alloc::boxed::Box;
use alloc::sync::Arc;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU32, Ordering};
use crate::time::Duration;
use crate::{futex, raw};

const CLONE_VM: u64 = 0x0000_0100;
const CLONE_THREAD: u64 = 0x0001_0000;
const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;
const PROT_READ_WRITE: i32 = 0x1 | 0x2;
const MAP_PRIVATE_ANONYMOUS: i32 = 0x02 | 0x20;

/// Stack size of a thread started by [`Thread::spawn`].
///
/// Stability: stable.
pub const DEFAULT_STACK_SIZE: usize = 256 * 1024;

/// Kernel ID of a thread (`gettid`).
///
/// Stability: stable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThreadId(i32);

impl ThreadId {
    /// The numeric ID, as `gettid` returns it. Stability: stable.
    pub fn as_raw(self) -> i32 {
        self.0
    }
}

/// Thread operations.
///
/// Stability: stable.
pub struct Thread;

impl Thread {
    /// Run `body` on a new thread with a [`DEFAULT_STACK_SIZE`] stack.
    ///
    /// Same as [`Thread::spawn_with_stack_size`].
    ///
    /// Stability: stable.
    pub fn spawn<F, T>(body: F) -> Result<JoinHandle<T>, i32>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        Thread::spawn_with_stack_size(DEFAULT_STACK_SIZE, body)
    }

    /// Run `body` on a new thread whose stack is `stack_size` bytes (rounded
    /// up to whole pages, at least one).
    ///
    /// Returns a [`JoinHandle`] that waits for the thread and yields the
    /// value `body` returns. The stack has no guard page: overflowing it
    /// corrupts memory. A panic in `body` runs the program's panic handler.
    ///
    /// Errors: `-ENOMEM` when the stack cannot be mapped or the kernel
    /// cannot create the thread.
    /// Thread safety: safe. Stability: stable.
    pub fn spawn_with_stack_size<F, T>(stack_size: usize, body: F) -> Result<JoinHandle<T>, i32>
    where
        F: FnOnce() -> T + Send + 'static,
        T: Send + 'static,
    {
        let page = crate::memory::Memory::page_size();
        // The first page holds the thread-ID word; the stack sits above it.
        let region_length = stack_size.max(1).div_ceil(page) * page + page;
        let region = raw::raw_mmap(0, region_length as u64, PROT_READ_WRITE, MAP_PRIVATE_ANONYMOUS);
        if region < 0 {
            return Err(region as i32);
        }
        let region = region as usize;
        let tid_word = region as *mut u32;

        let packet = Arc::new(Packet { result: UnsafeCell::new(None) });
        let thread_packet = packet.clone();
        let start: Box<dyn FnOnce() + Send> = Box::new(move || {
            let value = body();
            // Safety: only this thread writes the result, before it exits;
            // the joiner reads it after the kernel cleared the ID word.
            unsafe { *thread_packet.result.get() = Some(value) };
        });
        let argument = Box::into_raw(Box::new(start)) as usize;

        // AAPCS64 requires a 16-byte aligned stack pointer.
        let stack_top = (region + region_length) & !15;
        let tid = unsafe { clone_thread(stack_top, tid_word, thread_entry, argument) };
        if tid < 0 {
            // Safety: the thread was not created, so the closure is still ours.
            drop(unsafe { Box::from_raw(argument as *mut Box<dyn FnOnce() + Send>) });
            raw::raw_munmap(region as u64, region_length as u64);
            return Err(tid as i32);
        }
        Ok(JoinHandle { region, region_length, id: ThreadId(tid as i32), packet })
    }

    /// ID of the calling thread. Thread safety: safe. Stability: stable.
    pub fn current_id() -> ThreadId {
        ThreadId(raw::raw_gettid() as i32)
    }

    /// Sleep for `duration`.
    ///
    /// Errors: `-EINTR` if a signal handler ran during the sleep.
    /// Thread safety: safe. Stability: stable.
    pub fn sleep(duration: Duration) -> Result<(), i32> {
        crate::time::Time::sleep(duration)
    }

    /// Give up the rest of the time slice. Stability: stable.
    pub fn yield_now() {
        raw::raw_yield();
    }
}

struct Packet<T> {
    result: UnsafeCell<Option<T>>,
}

// Safety: the result is written once by the thread and read by the joiner
// after the thread has exited (ordered by the kernel clearing the ID word).
unsafe impl<T: Send> Sync for Packet<T> {}

/// Owner of a running thread: [`JoinHandle::join`] waits for it.
///
/// Dropping a handle without joining detaches the thread; its stack is then
/// never unmapped.
///
/// Thread safety: `Send`; join from any thread. Stability: stable.
pub struct JoinHandle<T> {
    region: usize,
    region_length: usize,
    id: ThreadId,
    packet: Arc<Packet<T>>,
}

unsafe impl<T: Send> Send for JoinHandle<T> {}

impl<T> JoinHandle<T> {
    /// ID of the thread. Stability: stable.
    pub fn thread_id(&self) -> ThreadId {
        self.id
    }

    /// Wait for the thread to exit, free its stack, and return what its body
    /// returned.
    ///
    /// Errors: `-EIO` when the thread ended without returning (its body
    /// called `exit` or panicked into a handler that ended the thread).
    /// Stability: stable.
    pub fn join(self) -> Result<T, i32> {
        // Safety: the region is mapped until this handle unmaps it below.
        let tid_word = unsafe { &*(self.region as *const AtomicU32) };
        // CLONE_CHILD_CLEARTID: the kernel zeroes the word once the thread
        // is off its stack, then wakes the word.
        loop {
            let tid = tid_word.load(Ordering::Acquire);
            if tid == 0 {
                break;
            }
            futex::wait(tid_word, tid);
        }
        raw::raw_munmap(self.region as u64, self.region_length as u64);
        // Safety: the thread has exited; nobody else touches the result.
        unsafe { (*self.packet.result.get()).take() }.ok_or(-crate::errno::EIO)
    }
}

extern "C" fn thread_entry(argument: usize) -> ! {
    // Safety: `argument` is the box leaked by spawn_with_stack_size.
    let body = unsafe { Box::from_raw(argument as *mut Box<dyn FnOnce() + Send>) };
    body();
    raw::raw_exit(0)
}

/// Create a thread that starts in `entry(argument)` on `stack_top`, with
/// `tid_word` set to its ID now and cleared when it exits.
///
/// The child resumes after the vDSO `svc` with the parent's registers but
/// x0 = 0 and the new stack, so the branch to `entry` happens in assembly:
/// it must not touch the parent's stack frame.
unsafe fn clone_thread(stack_top: usize, tid_word: *mut u32, entry: extern "C" fn(usize) -> !, argument: usize) -> i64 {
    let flags = CLONE_VM | CLONE_THREAD | CLONE_PARENT_SETTID | CLONE_CHILD_CLEARTID;
    let result: i64;
    unsafe {
        core::arch::asm!(
            "blr x16",
            "cbnz x0, 2f",
            "mov x0, x10",
            "br x9",
            "2:",
            in("x16") crate::vdso::vdso_slot_va(crate::vdso::SLOT_CLONE),
            inlateout("x0") flags => result,
            in("x1") stack_top,
            in("x2") tid_word,
            in("x3") 0u64,
            in("x4") tid_word,
            in("x9") entry,
            in("x10") argument,
            clobber_abi("C"),
        );
    }
    result
}
