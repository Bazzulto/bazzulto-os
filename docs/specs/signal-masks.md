# Signal masks

This spec is the bit layout of signal sets on each side of the system call boundary. Inside the kernel, signal `n` is bit `n` of a `u64`. In a user `sigset_t` (musl, Linux), signal `n` is bit `n-1`. The three calls that pass a set across the boundary shift it by one bit on the way in and on the way out. Signal numbers are the Linux AArch64 numbers.

Start reading at `kernel/src/systemcalls/signals.rs` `sys_sigprocmask`. The comment above `UNBLOCKABLE_SIGNALS_MASK` states the rule, and the three syscalls below it apply it.

## Source of truth

| What | Where |
|---|---|
| Kernel sets | `kernel/src/process/mod.rs` `Process::pending_signals` (`AtomicU64`), `Process::signal_mask` (`u64`), `Process::sigsuspend_saved_mask` |
| Signal range | `kernel/src/process/mod.rs` `SIGNAL_COUNT` (64) |
| Default-action masks | `kernel/src/process/mod.rs` `STOP_SIGNALS_MASK`, `DEFAULT_IGNORED_SIGNALS_MASK` |
| The shift | `kernel/src/systemcalls/signals.rs` `sys_sigprocmask`, `sys_sigpending`, `sys_sigsuspend` |
| Unblockable signals | `kernel/src/systemcalls/signals.rs` `UNBLOCKABLE_SIGNALS_MASK` |
| Delivery order | `kernel/src/process/mod.rs` `Process::take_pending_signal` |

## Example

Blocking SIGINT (2) and SIGTERM (15):

```text
user sigset_t word 0:  bit 1 | bit 14            = 0x0000_4002
<< 1 at the syscall:   bit 2 | bit 15            = 0x0000_8004   (kernel signal_mask)
>> 1 on the way out:   bit 1 | bit 14            = 0x0000_4002
```

## The contract

### Kernel representation

- `pending_signals` and `signal_mask` are `u64`. Bit `n` is signal `n`. Bit 0 is unused (signal 0 means "no signal" for `kill`).
- `Process::send_signal(n)` sets bit `n` of `pending_signals` with `fetch_or`. It refuses `n == 0` and `n >= SIGNAL_COUNT`.
- `take_pending_signal` picks the lowest set bit of `pending_signals & !signal_mask`. Lower numbers are delivered first.

### Crossing the boundary

| Call | Direction | Operation |
|---|---|---|
| `SIGPROCMASK` (43) | in: `*set` | `(user << 1) & !UNBLOCKABLE_SIGNALS_MASK`, then `SIG_BLOCK` / `SIG_UNBLOCK` / `SIG_SETMASK` |
| `SIGPROCMASK` (43) | out: `*oldset` | `signal_mask >> 1` |
| `SIGPENDING` (44) | out: `*set` | `(pending_signals & signal_mask) >> 1` |
| `SIGSUSPEND` (45) | in: `*mask` | `(user << 1) & !UNBLOCKABLE_SIGNALS_MASK` becomes the temporary mask |

- Only the first 64-bit word of `sigset_t` is read or written. The `sigsetsize` argument is ignored.
- `UNBLOCKABLE_SIGNALS_MASK` is `(1 << 9) | (1 << 19)` in kernel layout: SIGKILL and SIGSTOP can never be blocked.
- `SIGPENDING` reports only pending signals that are blocked, as POSIX defines it.

### Masks that stay in kernel layout

- The signal frame that `deliver_pending_signals` writes on the user stack keeps the mask to restore at word 34 in kernel layout. `sys_sigreturn` reads it back, clears the unblockable bits and installs it unshifted. User code must not interpret or edit that word as a `sigset_t`.
- While a handler runs, the kernel adds bit `n` for the delivered signal `n` to `signal_mask` (POSIX `sigaction`).
- After `sigsuspend`, the handler runs under the temporary mask; the saved mask comes back from `sigsuspend_saved_mask` on the next delivery.

### Signal numbers the kernel names

The kernel has no central table of signal constants. These numbers appear as named constants or documented mask bits:

| N | Name | Where |
|---|---|---|
| 2 | SIGINT | `kernel/src/drivers/tty.rs` `SIGINT` |
| 3 | SIGQUIT | `kernel/src/drivers/tty.rs` `SIGQUIT` |
| 9 | SIGKILL | `kernel/src/scheduler/mod.rs` (`const SIGKILL`), `UNBLOCKABLE_SIGNALS_MASK` |
| 11 | SIGSEGV | literal `11` in `kill_current_process(11)` calls |
| 13 | SIGPIPE | `kernel/src/systemcalls/io.rs` `SIGPIPE` |
| 17 | SIGCHLD | `kernel/src/scheduler/mod.rs` (`const SIGCHLD`), `DEFAULT_IGNORED_SIGNALS_MASK` |
| 18 | SIGCONT | `kernel/src/scheduler/mod.rs` (`const SIGCONT`), `DEFAULT_IGNORED_SIGNALS_MASK` |
| 19 | SIGSTOP | `STOP_SIGNALS_MASK`, `UNBLOCKABLE_SIGNALS_MASK` |
| 20 | SIGTSTP | `kernel/src/drivers/tty.rs` `SIGTSTP`, `STOP_SIGNALS_MASK` |
| 21 | SIGTTIN | `kernel/src/systemcalls/scheduler.rs` `SIGTTIN`, `STOP_SIGNALS_MASK` |
| 22 | SIGTTOU | `STOP_SIGNALS_MASK` |
| 23 | SIGURG | `DEFAULT_IGNORED_SIGNALS_MASK` |
| 31 | SIGSYS | literal `31` in `exception_handler_sync_el0` |

Default actions: a signal in `STOP_SIGNALS_MASK` stops the process, one in `DEFAULT_IGNORED_SIGNALS_MASK` is discarded, and every other signal under `SIG_DFL` ends the process (`deliver_pending_signals`).

## Limitations

- Limitation: `SIGNAL_COUNT` is 64, so valid signals are 1 to 63. Signal 64 (Linux `SIGRTMAX`) cannot be represented: user bit 63 is lost by the `<< 1` shift.
- Limitation: `sigaction` ignores `sa_mask` and `SA_SIGINFO`; only `sa_handler`, `SA_ONSTACK` and `SA_RESTART` are used. Issue bz-23t.
- Limitation: `sigaction` does not refuse a handler or `SIG_IGN` for SIGKILL or SIGSTOP (`Process::set_signal_handler` checks only the range).
- Limitation: `sys_sigprocmask` and `sys_sigpending` read and write the user `sigset_t` inside `with_scheduler`, which breaks the rule that user memory is not touched while the scheduler lock is held (CLAUDE.md, "User memory from the kernel"). A set on a page that is not yet mapped would fault there.
