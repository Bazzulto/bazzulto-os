# Scheduler

The scheduler owns every process and decides which one runs next. It keeps all processes in a pool indexed by PID, a priority run queue per CPU, and the PID running on each CPU. It switches processes (`context_switch`), creates them by `fork` and `clone`, ends them (`exit`, `exit_group`), reaps zombies for `wait`, and moves processes between states when they block, sleep, stop or receive a signal. It does not define what a process contains (that is [`process`](../process/README.md)) and it does not decide when to switch: the timer interrupt and blocking system calls call into it.

See [ARCHITECTURE.md](../../../ARCHITECTURE.md) for context and the [glossary](../../../docs/glossary.md) for PID, zombie, run queue and nice. The first process the scheduler runs is `bzinit`; see [What happens from power-on to the shell prompt](../../../docs/explanation/walkthroughs/boot-to-shell.md).

## Start reading here

1. `mod.rs` `with_scheduler`: the only way to reach the global `Scheduler`. It takes the scheduler spinlock around a closure.
2. `mod.rs` `Scheduler::schedule_on_core`: one scheduling decision. It wakes sleepers and pollers whose readiness changed (`wake_pollers`, see `fs/poll.rs`), sends due `SIGALRM`s, re-queues the current process, picks the next PID and calls `context_switch`.
3. `mod.rs` `Scheduler`: the central structure (`pool`, `run_queues`, `current_pids`, `init_pid`).
4. `mod.rs` `Scheduler::fork`: how a child gets a copy-on-write address space and a kernel stack that resumes exactly where the parent made the system call.

## Process states

A process is always in one `ProcessState` (defined in `process/mod.rs`):

```mermaid
stateDiagram-v2
    [*] --> Ready: fork / clone / spawn / make_ready
    Ready --> Running: schedule_on_core picks it (activate_incoming)
    Running --> Ready: timer tick at EL0, yield
    Running --> Blocked: block_current (pipe, socket ...), block_current_uninterruptible (disk, sync::Mutex)
    Running --> Waiting: sys_wait, no child changed yet
    Running --> Sleeping: nanosleep, poll timeout, futex wait
    Running --> Stopped: stop_current (SIGSTOP, SIGTSTP, SIGTTIN, SIGTTOU)
    Running --> Zombie: exit / exit_group
    Blocked --> Ready: unblock, or a signal (send_signal_to)
    Waiting --> Ready: wake_waiting_parent, or a signal
    Sleeping --> Ready: tick reaches wake_at_tick, futex_make_ready, wake_pollers, or a signal
    Stopped --> Ready: SIGCONT or SIGKILL (send_signal_to)
    Zombie --> [*]: reap (parent's wait frees the slot)
```

| State | Meaning | In a run queue? |
|---|---|---|
| `Ready` | Can run, waiting for a CPU. | Yes |
| `Running` | On a CPU now; `current_pids[cpu]` names it. Its `cpu_context` is stale. | No |
| `Blocked` | Waiting for an event; the event source calls `unblock`. | No |
| `Waiting { for_pid }` | In `wait`/`waitpid` for any child or one child. | No |
| `Sleeping { wake_at_tick }` | Until the tick counter reaches `wake_at_tick`. | No |
| `Stopped` | Job-control stop, until `SIGCONT` or `SIGKILL`. | No |
| `Zombie { exit_code }` | Exited; the slot keeps the exit code for the parent. | No |

The idle process (`Pid::IDLE`, slot 0) is the boot context of each CPU: `kernel_main` ends in a loop of `schedule_next`, `fs::btrfs::commit_due_volumes` and `idle_wait_for_interrupt`. The last one waits with `WFI` and then takes the pending interrupt explicitly: `context_switch` does not save PSTATE, so the idle loop may resume with IRQs masked by the task that blocked, and it must still take the disk completion interrupt that wakes that task. It is never put in a run queue; the scheduler falls back to it when every queue is empty.

## How a switch happens

1. A timer interrupt taken at EL0 (`exception_handler_irq_el0`), an interrupt that woke a task and called `request_reschedule` (the virtio-blk completion), or a blocking system call calls `Scheduler::schedule` or `Scheduler::schedule_no_requeue` (the second does not re-queue the current process, for blocking, stopping and exit).
2. `RunQueue::pop` takes the first PID of the highest non-empty priority level. There are `PRIORITY_LEVELS = 40` levels, one per nice value from -20 to 19, each a FIFO; the bitmap `non_empty_mask` finds the first non-empty level with `trailing_zeros`.
3. `save_outgoing_tls` reads `TPIDR_EL0` into the outgoing process; `activate_incoming` marks the new one `Running` and loads its page table into `TTBR0_EL1` (or clears it for the idle process).
4. The scheduler lock is released, `context_switch` (in `process/context_switch.S`) saves `x19`-`x30` and `SP` of the old process and loads those of the new one, and `ret` continues in the new process's kernel stack. When the old process is chosen again, `context_switch` returns to it and the lock is taken again.

A new process has never called `context_switch`, so its `CpuContext.link_register` points at a trampoline instead: `process_entry_trampoline_el0` for a process built by the loader or a thread from `clone_thread`, `fork_child_resume` (in `vectors.S`) for a `fork` child.

## Who calls it, and what it calls

- Called by: `kernel_main` (`scheduler_init`, `schedule_next`, `set_init_pid`), `smp::ap_entry` (`schedule_next`), the exception handlers in `arch` (`schedule`, `scheduler_lock_is_held`), almost every file in `systemcalls`, `memory::handle_page_fault`, `loader::spawn_from_vfs`, and the code that wakes blocked processes (`drivers/tty.rs`, `fs/pipe.rs`, `fs/fifo.rs`, `fs/epoll.rs`, `ipc/socket.rs`, `ipc/sem.rs`, `ipc/mqueue.rs`).
- Calls: `process` (`Process::new`, `context_switch`, `KernelStack`), `memory` (`PageTable::cow_copy_user`, `with_physical_allocator`, `Process::unmap_range`), `smp::current_cpu`, `platform::qemu_virt::timer::current_tick`, and `permission::ipc_channel::unregister_permissiond` on exit.

## Contracts

These repeat the invariants in [CLAUDE.md, "Contracts that are easy to break"](../../../CLAUDE.md#contracts-that-are-easy-to-break).

- **One lock, not re-entrant.** `SCHEDULER_RAW_LOCK` is a plain `AtomicBool` spinlock. Calling `with_scheduler` inside `with_scheduler` deadlocks, and so does a page fault on user memory inside it (the fault handler takes the lock). It is a raw flag instead of `sync::SpinLock` because `schedule_on_core` must release it before `context_switch` and take it again after, which a guard cannot express.
- **IRQs masked.** Every `Scheduler` method that can switch must run with `PSTATE.I = 1`.
- **Do not use `schedule()` inside `with_scheduler` from the idle loop.** Use `schedule_next`, which owns the lock directly; otherwise the lock is released twice.
- **Threads share the leader's address space.** A thread has `address_space_owner = Some(leader)` and no page table of its own. Use `current_address_space[_mut]` for memory, `current_process[_mut]` for per-thread state such as signals.
- **`TPIDR_EL0` is saved on every switch-out**, because user code sets it without a system call.
- **Stops happen on the way back to EL0.** A sender only marks the signal pending (`send_signal_to`); the target stops itself in `deliver_pending_signals` through `stop_current`. `SIGCONT` and `SIGKILL` resume a stopped process.
- **Every new zombie sends SIGCHLD to whoever must reap it** (`wake_waiting_parent`, POSIX.1-2017 `_exit`): a process that exits to its parent, a retired thread and an adopted zombie to init. Its default action is to ignore it, but it wakes a parent that sleeps, which re-checks its condition and sleeps again; a parent that catches it (bzinit) learns of the exit while blocked in `poll`. Without it bzinit, which sleeps until a child exits, would leave thread zombies (and their kernel stacks) unreaped.
- **Pollers sleep with `poll_sequence` set** (`fs::poll::wait_for_change`) and are woken by `wake_pollers` when the readiness sequence moved: directly from `fs::poll::readiness_changed` when the lock is free, else from the next `schedule_on_core`.
- **Blocking calls return `EINTR` on a signal.** `send_signal_to` moves a `Blocked`, `Sleeping` or `Waiting` target to `Ready`; the system call must then see `Process::has_actionable_signal` and return `EINTR`.
- **Except uninterruptible waits.** A disk request (`virtio_blk`) and a `sync::Mutex` wait use `block_current_uninterruptible`: a signal still wakes the task, which finds its condition false and blocks again, and only `end_uninterruptible_wait` ends the wait (Linux D state). Why: the task owns a lock or a disk request in flight that nobody else could finish; each such wait lasts at most a few disk operations. `Process::in_uninterruptible_wait` marks it, and `exit_group` sleeps one tick at a time until no other thread of the group is in such a wait before it retires them, so no sleeping lock is left taken by a dead thread.
- **Orphans go to `bzinit`.** `exit_group` reparents children to `init_pid` so their zombies can be reaped.

## Files

| File | Role |
|---|---|
| [`mod.rs`](mod.rs) | `ProcessPool`, `RunQueue`, `Scheduler` (schedule, fork, clone_thread, exit, reap, signals, mmap helpers), the scheduler lock, `with_scheduler`, `schedule_next`, `PageTable::activate_el0`. |

## Limitations

- Limitation: the kernel is not preemptible. A process switches only on a timer tick taken at EL0 or when a system call blocks, so a long system call keeps the CPU ([debt](../../../docs/debt/kernel-scheduler-signals.md)).
- Limitation: QEMU is started without `-smp`, so only CPU 0 runs. `make_ready` always queues on the current CPU, and `exit_group` assumes no other thread of the group runs on another CPU.
- Limitation: a stop stops only the thread that takes the signal, not the whole thread group, and a process blocked where `has_actionable_signal` is not checked (pipe write, futex, semaphores, message queues, sockets, FIFOs) stops only after it wakes (bz-rsn; [debt](../../../docs/debt/kernel-scheduler-signals.md)).
- Limitation: sleeping processes are found by scanning the whole pool on every scheduling decision on CPU 0.
- Limitation: `fork` and `exec` from a thread that is not the group leader are not supported (bz-avx).
