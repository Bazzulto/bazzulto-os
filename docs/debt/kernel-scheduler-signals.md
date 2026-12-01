# Debt: kernel scheduler, signals, threads and IPC waits

The scheduler is `kernel/src/scheduler/mod.rs` (start with its [README](../../kernel/src/scheduler/README.md)); signal system calls are in `kernel/src/systemcalls/signals.rs`, thread calls in `systemcalls/threads.rs` and `systemcalls/process.rs`.
The contracts these items bend (EINTR on actionable signals, stops on the way back to EL0) are listed in `CLAUDE.md`.
What counts as debt, and how to add an item: [README](README.md).

## Job control

### A stop stops only one thread

- Where: `scheduler/mod.rs` `Scheduler::stop_current`, called from `systemcalls/signals.rs` `deliver_pending_signals`.
- Limitation: a stop signal stops the thread that takes it, not the whole thread group.
- Impact: Ctrl-Z on a multithreaded program leaves its other threads running.
- Fix: stop and continue every thread of the group together.
- Issue: none yet.

### Some blocking points ignore pending signals

- Where: pipe and FIFO writes (`fs/pipe.rs`, `fs/fifo.rs`), `systemcalls/threads.rs` `sys_futex` (`FUTEX_WAIT`).
- Limitation: these waits do not check `Process::has_actionable_signal()`, so they neither return `EINTR` nor stop.
- Impact: a process blocked there cannot be interrupted or stopped until something else wakes it.
- Fix: check `has_actionable_signal` in every blocking loop, as the read paths do.
- Issue: none yet (semaphores, message queues and sockets: bz-rsn below).

### IPC waits ignore pending signals

- Where: `ipc/sem.rs`, `ipc/mqueue.rs`, `ipc/socket.rs` (calls to `block_current`).
- Limitation: the waits do not check `has_actionable_signal`.
- Impact: Ctrl-C or Ctrl-Z has no effect on a process waiting on a semaphore, a message queue or a socket.
- Fix: the same check as the read paths, returning `EINTR`.
- Issue: bz-rsn.

### A continued `nanosleep` sleeps the full time again

- Where: `systemcalls/time.rs` `sys_nanosleep`, restarted by `dispatch` after a stop.
- Limitation: the restart re-runs the call with the original duration, not the remaining one.
- Impact: Ctrl-Z then `fg` on `sleep 10` after 8 seconds sleeps 10 more.
- Fix: store the deadline and restart against it (Linux uses a restart block).
- Issue: none yet.

### No orphaned process groups

- Where: `scheduler/mod.rs` (exit and reparenting); `deliver_pending_signals`.
- Limitation: SIGTSTP, SIGTTIN and SIGTTOU stop members of orphaned groups too, and no group gets SIGHUP + SIGCONT when it becomes orphaned (POSIX.1-2017 §2.4.3 "Orphaned Process Group").
- Impact: a stopped job whose shell exits stays stopped forever.
- Fix: track orphaned groups on exit; discard the three stop signals for them and send SIGHUP + SIGCONT to stopped ones.
- Issue: none yet.

### No `TOSTOP`, no SIGTTOU

- Where: `drivers/tty.rs` (write path); `systemcalls/scheduler.rs` `sys_tcsetpgrp`.
- Limitation: a background write to the terminal never raises SIGTTOU, and neither does `tcsetpgrp` from the background.
- Impact: background jobs write over the foreground program.
- Fix: a `TOSTOP` termios flag and the SIGTTOU checks of POSIX.1-2017 §11.1.4.
- Issue: none yet.

### `tcsetpgrp` and `tcgetpgrp` ignore the descriptor

- Where: `systemcalls/scheduler.rs` `sys_tcsetpgrp(_fd, ...)`.
- Limitation: there is one terminal; it belongs to the session that called `tcsetpgrp` last.
- Impact: harmless with one console; wrong as soon as PTYs carry sessions.
- Fix: keep the foreground group per terminal (console and each PTY) and resolve it from the descriptor.
- Issue: none yet.

## Signals

### Handlers get only the signal number

- Where: `systemcalls/signals.rs` `sys_sigaction`, `deliver_pending_signals`.
- Limitation: no `SA_SIGINFO` (no `siginfo_t`, no `ucontext`), and `sa_mask` is accepted but not applied while the handler runs.
- Impact: handlers cannot see the fault address or the sender; nested signals are not blocked.
- Fix: build `siginfo_t` and `ucontext_t` in the signal frame; apply `sa_mask` plus the signal itself during the handler.
- Issue: bz-23t.

### Fault signals bypass the handler

- Where: `arch/arm64/exceptions/mod.rs` (EL0 synchronous exceptions).
- Limitation: SIGSEGV from a page fault, SIGSYS from an `svc` outside the vDSO, and SIGBUS, SIGILL or SIGTRAP (misaligned PC or SP, undefined instruction, `brk`) end the process without consulting its handler.
- Impact: a program cannot recover from a forbidden access (for example a guard page it set with `mprotect`).
- Fix: deliver these signals through the normal path, falling back to termination only when the handler is default or the fault repeats inside it.
- Issue: bz-23t.

### No `SA_RESTART`

- Where: `systemcalls/signals.rs`; `systemcalls/mod.rs` `dispatch`.
- Limitation: a call interrupted by a handler always returns `EINTR`; pipe reads now do too.
- Impact: programs that rely on `SA_RESTART` (most of them) see spurious `EINTR`.
- Fix: honour `SA_RESTART` in `dispatch`, using the same restart path as stop/continue.
- Issue: none yet.

### Signal and syscall contract violations

- Where: `systemcalls/signals.rs` `sys_sigprocmask`, `sys_sigpending`, `sys_sigaction`; `sys_creat`; `vdso/abi_verify.rs`.
- Limitation: `sigprocmask` and `sigpending` touch user memory inside `with_scheduler`; `sigaction` accepts handlers for SIGKILL and SIGSTOP; `creat` ignores `mode`; `abi_verify.rs` does not assert numbers 164 to 169.
- Impact: possible deadlock on a user-page fault; POSIX violations.
- Fix: as listed; verify each first.
- Issue: bz-4rd.

## Threads

### Thread-group limits

- Where: `scheduler/mod.rs` `Scheduler::exit_group`; `systemcalls/process.rs` `sys_clone`, `sys_exec`.
- Limitation: `exit` of the leader ends the whole group, so `pthread_exit` from `main` kills the other threads. `fork` and `exec` from a non-leader thread are not supported.
- Impact: valid POSIX thread programs break.
- Fix: let the leader become a zombie until the last thread exits; make `fork`/`exec` work on the address-space owner.
- Issue: bz-avx.

### `clone(CLONE_VM)` without `CLONE_THREAD` copies the address space

- Where: `systemcalls/process.rs` `sys_clone` (non-thread branch).
- Limitation: `vfork` and `posix_spawn` get a copy like `fork`, and the parent is not suspended (`CLONE_VFORK` is ignored). It works only because musl reports child errors through a pipe.
- Impact: slower spawns; any code that relies on shared memory with a `vfork` child breaks.
- Fix: share the address space and suspend the parent until the child calls `exec` or `_exit`.
- Issue: none yet.

### Futex key and timeout

- Where: `systemcalls/threads.rs` `sys_futex`, `FUTEX_TABLE`.
- Limitation: the key is the virtual address alone, so waiters of different processes at the same address share a queue. `FUTEX_WAIT` sleeps with `wake_at_tick: u64::MAX` and ignores the timeout.
- Impact: wakes reach the wrong process (BSL works around it by waking all, see [bsl-libc.md](bsl-libc.md)); timed waits never time out.
- Fix: key private futexes by (address space, address) and shared ones by physical frame; honour the timeout.
- Issue: bz-avx.

### `pthread_cancel` cannot interrupt a blocked thread

- Where: the vDSO system call stubs (`kernel/src/vdso/`); musl `__syscall_cp_asm`.
- Limitation: the `svc` runs inside the vDSO, outside musl's `__cp_begin`..`__cp_end` window, so a cancellation signal does not cancel a thread blocked in a call. The handler also lacks the context it would need (see "Handlers get only the signal number").
- Impact: `pthread_cancel` on a blocked thread waits until the call returns on its own.
- Fix: a cancellation-point vDSO entry whose `svc` address musl can test, plus `SA_SIGINFO`.
- Issue: none yet.

### The robust futex list is never walked

- Where: `systemcalls/posix_abi.rs` `sys_set_robust_list` (stores `robust_list_head`); thread exit in `systemcalls/process.rs`.
- Limitation: the kernel stores the list head but does not walk it when a thread dies.
- Impact: a thread that dies holding a robust mutex leaves it locked; `EOWNERDEAD` never happens.
- Fix: walk the list on thread exit, set `FUTEX_OWNER_DIED` and wake one waiter (Linux `exit_robust_list`).
- Issue: none yet.

### `tgkill` ignores the thread group

- Where: `systemcalls/posix_abi.rs` `sys_tgkill`.
- Limitation: `tgid` is not checked; it behaves like `tkill`.
- Impact: a recycled TID can receive a signal meant for an old thread of another group.
- Fix: return `ESRCH` when `tid` is not in group `tgid`.
- Issue: none yet.

## Scheduling and time

### The kernel is not preemptible

- Where: `scheduler/mod.rs` `Scheduler::schedule_on_core`; `arch/arm64/exceptions/mod.rs` (the tick only switches when taken at EL0).
- Limitation: a process switches only on a tick taken at EL0 or when a system call blocks.
- Impact: a long system call (a big Btrfs write) holds the CPU.
- Fix: preemption points in long kernel loops, or a preemptible kernel with preempt counts.
- Issue: none yet.

### CPU time is charged per tick, mostly as user time

- Where: `arch/arm64/exceptions/mod.rs` `account_timer_tick`; `systemcalls/system.rs` `sys_getrusage`; `systemcalls/posix_abi.rs` `sys_times`.
- Limitation: time is counted in 10 ms ticks. System calls run with IRQs masked, so a tick that falls inside the kernel is charged on return to EL0, as user time. `sys` measures only waits with IRQs enabled.
- Impact: `time` and `getrusage` under-report system time.
- Fix: read `CNTPCT_EL0` at kernel entry and exit and charge the difference.
- Issue: none yet.

### `setitimer` does not re-arm

- Where: `systemcalls/posix_abi.rs` `sys_setitimer`, `sys_getitimer`.
- Limitation: `ITIMER_REAL` fires once: `it_interval` is ignored. `ITIMER_VIRTUAL` and `ITIMER_PROF` return `ENOSYS`.
- Impact: periodic timers built on `setitimer` fire once.
- Fix: re-arm from `it_interval` when the alarm fires.
- Issue: none yet.

## IPC

### One wake-up for every poller, and no edge-triggered epoll

- Where: `fs/poll.rs` (`readiness_changed`, `Scheduler::wake_pollers`); `fs/epoll.rs`.
- Limitation: there are no per-file wait queues. Every readiness change (a pipe write, a key press) wakes every task sleeping in `poll`, `select` or `epoll_wait`, which then scans all of its descriptors again. epoll is level-triggered only: `EPOLLET`, `EPOLLONESHOT` and `EPOLLEXCLUSIVE` are accepted and ignored, and an epoll descriptor polled itself always reads as ready.
- Impact: with many pollers, each change costs a scan per poller; programs that rely on edge-triggered epoll see the same event again until they drain the file.
- Fix: wait queues on pipes, sockets and terminals (Linux `wait_queue_head_t`), registered by the scan; edge-triggered state per epoll interest.
- Issue: none yet.

### `SCM_RIGHTS` handles one control message and has no test

- Where: `ipc/socket.rs` `sys_sendmsg`, `sys_recvmsg`.
- Limitation: only the first `cmsghdr` is processed, and no case in `tests/run_qemu.py` passes a descriptor.
- Impact: unverified; descriptor passing may break silently.
- Fix: walk every control message; add a test that passes an fd across a Unix socket.
- Issue: none yet.
