// bsl_concurrency — Bazzulto.Concurrency: threads, Mutex, Condvar, RwLock.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::sync::Arc;
use alloc::vec::Vec;
use bazzulto_concurrency::{Condvar, Mutex, RwLock, Thread};
use bsl_test_support::{check, finish};

const THREADS: usize = 4;
const INCREMENTS: usize = 2000;

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);

    let answer = Thread::spawn(|| 6 * 7).and_then(|handle| handle.join());
    check(answer == Ok(42), "Thread::spawn + join");
    check(Thread::current_id().as_raw() == bazzulto_system::process::getpid(), "main thread id is the pid");

    // Mutex: no increment is lost, even when a holder yields mid-update.
    let counter = Arc::new(Mutex::new(0usize));
    let workers: Vec<_> = (0..THREADS)
        .filter_map(|_| {
            let counter = counter.clone();
            Thread::spawn(move || {
                for step in 0..INCREMENTS {
                    let mut value = counter.lock();
                    let seen = *value;
                    if step % 128 == 0 {
                        Thread::yield_now();
                    }
                    *value = seen + 1;
                }
            })
            .ok()
        })
        .collect();
    check(workers.len() == THREADS, "spawn worker threads");
    for worker in workers {
        check(worker.join().is_ok(), "join worker");
    }
    check(*counter.lock() == THREADS * INCREMENTS, "Mutex keeps every increment");
    check(counter.try_lock().is_some(), "Mutex::try_lock when free");

    // Condvar: a consumer waits for the items a producer pushes.
    let queue = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
    let consumer_queue = queue.clone();
    let consumer = Thread::spawn(move || {
        let (items, ready) = &*consumer_queue;
        let mut total = 0u32;
        for _ in 0..10 {
            let mut guard = ready.wait_while(items.lock(), |items: &mut Vec<u32>| items.is_empty());
            total += guard.remove(0);
        }
        total
    });
    for item in 1..=10u32 {
        let (items, ready) = &*queue;
        items.lock().push(item);
        ready.notify_one();
        if item % 3 == 0 {
            Thread::yield_now();
        }
    }
    check(consumer.and_then(|consumer| consumer.join()) == Ok(55), "Condvar producer/consumer");

    // Condvar::notify_all wakes every waiter.
    let gate = Arc::new((Mutex::new(false), Condvar::new()));
    let waiters: Vec<_> = (0..3)
        .filter_map(|_| {
            let gate = gate.clone();
            Thread::spawn(move || {
                let (open, changed) = &*gate;
                drop(changed.wait_while(open.lock(), |open: &mut bool| !*open));
            })
            .ok()
        })
        .collect();
    Thread::yield_now();
    *gate.0.lock() = true;
    gate.1.notify_all();
    check(waiters.into_iter().all(|waiter| waiter.join().is_ok()), "Condvar::notify_all");

    // RwLock: readers share; a writer excludes everyone.
    let table = Arc::new(RwLock::new(Vec::<u32>::new()));
    {
        let first = table.read();
        let second = table.read();
        check(first.is_empty() && second.is_empty(), "RwLock concurrent readers");
        check(table.try_write().is_none(), "RwLock::try_write blocked by readers");
    }
    let writers: Vec<_> = (0..THREADS as u32)
        .filter_map(|base| {
            let table = table.clone();
            Thread::spawn(move || {
                for offset in 0..50 {
                    table.write().push(base * 100 + offset);
                    if offset % 10 == 0 {
                        Thread::yield_now();
                    }
                    let length = table.read().len();
                    assert!(length > 0);
                }
            })
            .ok()
        })
        .collect();
    for writer in writers {
        check(writer.join().is_ok(), "join RwLock writer");
    }
    check(table.read().len() == THREADS * 50, "RwLock keeps every write");
    check(table.try_write().is_some(), "RwLock free after use");

    finish("bsl_concurrency")
}
