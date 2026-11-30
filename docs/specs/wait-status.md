# Wait status

This spec is the format of the `int` that `wait4` (`WAIT`, call 9) writes to `*status`, and how the kernel turns its internal exit code into it. The encoding is the one POSIX `<sys/wait.h>` macros and musl expect: exit code in bits 15:8, killing signal in bits 6:0. The kernel keeps a death by signal N as the negative exit code `-N`, and converts it only when the parent collects the child.

Start reading at `kernel/src/systemcalls/process.rs` `sys_wait`. It is the only place that builds a status word. `kernel/src/systemcalls/posix_abi.rs` `sys_waitid` decodes that word again into a `siginfo_t`.

## Source of truth

| What | Where |
|---|---|
| Encoding | `kernel/src/systemcalls/process.rs` `sys_wait` (the `scheduler.reap` and `take_job_control_report` branches) |
| Normal exit, masked to 8 bits | `kernel/src/systemcalls/process.rs` `sys_exit_group_raw` |
| Death by signal stored as `-N` | `kernel/src/systemcalls/process.rs` `kill_current_process` |
| Stop and continue reports | `kernel/src/process/mod.rs` `JobControlReport`, `Process::job_control_report`; `Scheduler::stop_current` |
| `waitid` decoding | `kernel/src/systemcalls/posix_abi.rs` `sys_waitid` |
| BSL decoding | `userspace/libraries/bsl/Bazzulto.System/src/process.rs` (`status & 0x7f`, `(status >> 8) & 0xff`) |

## Example

| Child does | Kernel stores | `*status` | musl macros |
|---|---|---|---|
| `exit(3)` | exit code `3` | `0x0300` | `WIFEXITED`, `WEXITSTATUS = 3` |
| `exit(300)` | `300 & 0xFF = 44` | `0x2C00` | `WEXITSTATUS = 44` |
| SIGSYS (31) | exit code `-31` | `0x001F` | `WIFSIGNALED`, `WTERMSIG = 31` |
| stopped by SIGTSTP (20) | report `Stopped { signal: 20 }` | `0x147F` | `WIFSTOPPED`, `WSTOPSIG = 20` |
| continued by SIGCONT | report `Continued` | `0xFFFF` | `WIFCONTINUED` |

## The contract

### What the kernel stores

- A normal exit keeps `exit_code & 0xFF` as a non-negative `i32` (`sys_exit_group_raw`, after POSIX `_exit`). Negative values are therefore never produced by a normal exit.
- A death by signal N keeps `-N` (`kill_current_process(N)` calls `terminate_current_process(-(N as i32))`). Callers: default fatal action in `signals::deliver_pending_signals`, SIGSEGV from the page-fault path and from a bad signal frame, SIGSYS from an `svc` outside the vDSO (see [syscall-abi.md](syscall-abi.md)).
- A stop or a continue is not an exit code. It is a `JobControlReport` kept on the child until the parent collects it.

### How `sys_wait` encodes it

| Event | Condition | Status word |
|---|---|---|
| Exited | `exit_code >= 0` | `(exit_code & 0xFF) << 8` |
| Killed by signal N | `exit_code < 0` | `(-exit_code) & 0x7F` |
| Stopped by signal N | report `Stopped`, `options & WUNTRACED` (2) | `(N << 8) \| 0x7F` |
| Continued | report `Continued`, `options & WCONTINUED` (8) | `0xFFFF` |

- A reaped child is reported before any pending stop or continue report.
- A stop or continue report is consumed when it is returned, so it is reported once.
- `WNOHANG` (1) returns 0 when nothing is ready.
- The status is written only when `status` is non-null and below `USER_ADDR_LIMIT`.
- The return value is the child's pid index, `ECHILD` when the caller has no matching child, or `EINTR` when an actionable signal arrives while waiting.

### `waitid`

`sys_waitid` calls `sys_wait` and decodes the word back into `siginfo_t`:

| Status word | `si_code` | `si_status` |
|---|---|---|
| `0xFFFF` | 6 (`CLD_CONTINUED`) | 18 (SIGCONT) |
| low byte `0x7F` | 5 (`CLD_STOPPED`) | bits 15:8 |
| bits 6:0 non-zero | 2 (`CLD_KILLED`) | bits 6:0 |
| otherwise | 1 (`CLD_EXITED`) | bits 15:8 |

`si_signo` is 17 (SIGCHLD), `si_pid` is the pid index; the 128-byte buffer is zeroed first.

## Limitations

- Not implemented: the core-dump flag (`0x80`, `WCOREDUMP`). It is never set.
- Not implemented: `CLD_DUMPED` and `CLD_TRAPPED` in `waitid`.
- Limitation: `sys_wait` ignores the `rusage` argument.
- Limitation: `waitid` with `WNOWAIT` is not honoured: the child is reaped anyway. Unverified whether any caller depends on it.
