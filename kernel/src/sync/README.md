# Synchronization

This folder holds the kernel's general-purpose lock: `SpinLock<T>`, a ticket spinlock that wraps the data it protects and hands out an RAII guard (`SpinLockGuard`). It is used for state shared by many owners: a process's file descriptor table, and a mounted Btrfs, FAT32 or BAFS volume. It does not mask interrupts, it does not sleep, and it is not the scheduler's lock: the scheduler uses its own raw flag (`SCHEDULER_RAW_LOCK` in [`scheduler/mod.rs`](../scheduler/mod.rs)), and the memory allocators rely on masked interrupts instead of a lock (see [memory](../memory/README.md#contracts)).

See the [glossary](../../../docs/glossary.md) for spinlock, ticket lock and acquire/release ordering, and [ARCHITECTURE.md](../../../ARCHITECTURE.md) for where locks sit in the kernel.

## Start reading here

1. `spinlock.rs` `SpinLock::lock`: take a ticket, then spin until `now_serving` reaches it.
2. `spinlock.rs` `SpinLockGuard` and its `Drop`: the release.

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

## Who calls it, and what it calls

- Called by: `process::Process` (`file_descriptor_table: Arc<SpinLock<FileDescriptorTable>>`), `fs::btrfs`, `fs::fat32`, `fs::bafs_driver` (one lock per mounted volume), and `systemcalls/system.rs` (`HOST_NAME`). `memory/heap.rs` only mentions it as the planned replacement for masking IRQs.
- Calls: only `core::sync::atomic`.

## Contracts

- **Not interrupt-safe.** `lock` does not mask IRQs. If an interrupt handler tries to take a lock that the interrupted code holds on the same CPU, the CPU deadlocks. Today this is avoided because the kernel runs with IRQs masked during system calls; do not take a `SpinLock` from an IRQ handler.
- **Not re-entrant.** Locking the same `SpinLock` twice on one CPU deadlocks.
- **Hold it briefly.** Waiters burn CPU. Note that Btrfs currently does its disk I/O with the volume lock held (bz-5d3; [debt](../../../docs/debt/filesystems.md)).
- **`force_unlock` is for emergencies only**, after the guard was forgotten with `core::mem::forget`. Nothing calls it today.

## Files

| File | Role |
|---|---|
| [`mod.rs`](mod.rs) | Re-exports `SpinLock` and `SpinLockGuard`. |
| [`spinlock.rs`](spinlock.rs) | `SpinLock<T>`, `SpinLockGuard`. |

## Limitations

- Not implemented: an IRQ-saving lock variant, sleeping locks (mutex, wait queue) and reader-writer locks. The `mod.rs` header plans the IRQ-saving variant for SMP bring-up.
