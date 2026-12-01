# Synchronization

This folder holds the kernel's two general-purpose locks. `SpinLock<T>` is a ticket spinlock that wraps the data it protects and hands out an RAII guard (`SpinLockGuard`); it is for short critical sections that never sleep, such as a process's file descriptor table. `Mutex<T>` is a sleeping lock: a task that finds it taken blocks in the scheduler instead of spinning; it protects state held across disk I/O, which sleeps: a mounted Btrfs, FAT32 or BAFS volume and each disk's request slot. Neither masks interrupts, and neither is the scheduler's lock: the scheduler uses its own raw flag (`SCHEDULER_RAW_LOCK` in [`scheduler/mod.rs`](../scheduler/mod.rs)), and the memory allocators rely on masked interrupts instead of a lock (see [memory](../memory/README.md#contracts)).

See the [glossary](../../../docs/glossary.md) for spinlock, ticket lock and acquire/release ordering, and [ARCHITECTURE.md](../../../ARCHITECTURE.md) for where locks sit in the kernel.

## Start reading here

1. `spinlock.rs` `SpinLock::lock`: take a ticket, then spin until `now_serving` reaches it.
2. `spinlock.rs` `SpinLockGuard` and its `Drop`: the release.
3. `mutex.rs` `Mutex::lock` and `Mutex::unlock`: the sleeping lock, its waiter queue and the hand-off.

## How the ticket lock works

```text
next_ticket = 5, now_serving = 3
  CPU A holds ticket 3 (in the critical section)
  CPU B holds ticket 4 (spinning)
  CPU C calls lock(): fetch_add(next_ticket) -> gets 5, spins
A drops its guard: now_serving = 4 -> B enters
B drops its guard: now_serving = 5 -> C enters
```

Each caller takes a number from `next_ticket` with one atomic `fetch_add`, then waits until `now_serving` equals it. Callers therefore enter in arrival order (FIFO), so no CPU can starve. A simple test-and-set flag would let one CPU win repeatedly.

The ordering is what makes the data safe, not just the mutual exclusion. Taking the ticket and reading `now_serving` use `Acquire`; the release increments `now_serving` with `Release`. On AArch64 these become load-acquire and store-release instructions (`LDAR`/`STLR`, or the LSE `LDADDA`/`STADDL`), so every write made inside the critical section is visible to the next holder before it sees the lock as free (ARM ARM DDI 0487 §B2.9). No separate `DMB` barrier is needed.

## How the sleeping mutex works

```mermaid
sequenceDiagram
    participant A as task A (owner)
    participant M as Mutex
    participant B as task B
    participant S as Scheduler
    A->>M: lock: compare-and-swap locked false to true
    B->>M: lock: taken; waiting += 1
    B->>S: under the scheduler lock: queue B, block_current_uninterruptible
    A->>M: drop guard: waiting > 0
    M->>S: under the scheduler lock: handed_to = B, unblock(B)
    S->>B: B runs, finds handed_to == B: owns the lock
```

- **Fast path without the scheduler.** An uncontended `lock` or `try_lock` is one compare-and-swap, so it also works where nobody can sleep (boot, the idle loop).
- **Hand-off.** The release gives the lock to the oldest waiter instead of clearing `locked`. Why: on one CPU, the releasing task keeps running; if it took the lock again before the woken waiter ran (a writer issuing write after write), the waiter would starve. `try_lock` also refuses while anyone waits.
- **Uninterruptible.** A signal wakes a waiter; it finds the lock still taken and blocks again. The wait lasts at most the owner's current operation, and making every caller handle `EINTR` would gain little. `Process::in_uninterruptible_wait` marks the waiter (see the [scheduler contracts](../scheduler/README.md#contracts)).
- **No lost wake-up.** A waiter counts itself in `waiting` before its last compare-and-swap; a releaser that saw `waiting == 0` cleared `locked` before that compare-and-swap, which then succeeds.

## Who calls it, and what it calls

- `SpinLock` is called by: `process::Process` (`file_descriptor_table: Arc<SpinLock<FileDescriptorTable>>`), `fs::vfs` (`DirectoryPath`, an open directory's remembered path), `fs::btrfs` (`VOLUMES`, the list of mounted volumes), and `systemcalls/system.rs` (`HOST_NAME`). `memory/heap.rs` only mentions it as the planned replacement for masking IRQs. It calls only `core::sync::atomic`.
- `Mutex` is called by: `fs::btrfs`, `fs::fat32`, `fs::bafs_driver` (one lock per mounted volume) and `platform::qemu_virt::virtio_blk` (through `hal::disk`) (`DEVICE_LOCKS`, one per disk). It calls the scheduler (`with_scheduler`, `block_current_uninterruptible`, `end_uninterruptible_wait`, `unblock`, `is_live_task`).

## Contracts

- **Not interrupt-safe.** `lock` does not mask IRQs. If an interrupt handler tries to take a lock that the interrupted code holds on the same CPU, the CPU deadlocks. Today this is avoided because the kernel runs with IRQs masked during system calls; do not take a `SpinLock` from an IRQ handler.
- **Not re-entrant.** Locking the same `SpinLock` twice on one CPU deadlocks.
- **Hold it briefly, and never across a sleep.** Waiters burn CPU; on one CPU, a task spinning on a lock whose owner sleeps spins forever with IRQs masked. Use `Mutex` for anything held across disk I/O. The file descriptor table follows this: a system call takes the open file description (`Arc<FileDescriptor>`) out under the lock and does its I/O after releasing it (`fs/vfs.rs` `FileDescriptorTable`, bz-7fk). An open directory's remembered path (`fs::vfs::DirectoryPath`) is locked only to copy or rewrite it.
- **`Mutex` needs a context that can sleep when contended.** Not the idle task (use `try_lock`), and not inside `with_scheduler` (the slow path takes the scheduler lock; contention there panics instead of deadlocking).
- **`force_unlock` is for emergencies only**, after the guard was forgotten with `core::mem::forget`. Nothing calls it today.

## Files

| File | Role |
|---|---|
| [`mod.rs`](mod.rs) | Re-exports `SpinLock`, `SpinLockGuard`, `Mutex`, `MutexGuard`. |
| [`mutex.rs`](mutex.rs) | `Mutex<T>`, `MutexGuard`: the sleeping lock. |
| [`spinlock.rs`](spinlock.rs) | `SpinLock<T>`, `SpinLockGuard`. |

## Limitations

- Not implemented: an IRQ-saving lock variant and reader-writer locks. The `mod.rs` header plans the IRQ-saving variant for SMP bring-up.
