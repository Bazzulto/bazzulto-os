# Process

This folder defines what a process is: the `Process` struct with its identity, state, kernel stack, saved registers, address space, signals, file descriptors and credentials. It also holds the two assembly routines that move the CPU between processes: `context_switch` and `process_entry_trampoline_el0`. It does not decide when a process runs or how it is created; the [`scheduler`](../scheduler/README.md) owns the pool of processes and calls `context_switch`, and the [`loader`](../loader/README.md) and `fork` fill new processes in.

See [ARCHITECTURE.md](../../../ARCHITECTURE.md) and the [glossary](../../../docs/glossary.md) (PID, thread group, kernel stack, callee-saved register). The first user process is created during boot; see [What happens from power-on to the shell prompt](../../../docs/explanation/walkthroughs/boot-to-shell.md).

## Start reading here

1. `mod.rs` `Process`: the central structure. Skim the field groups: identity, scheduling, address space, signals, threads, credentials, files.
2. `mod.rs` `CpuContext` and `context_switch.S` `context_switch`: the 104 bytes saved when a process leaves the CPU, and the short routine that swaps them.
3. `mod.rs` `KernelStack`: each process's 64 KiB kernel stack and its guard page.
4. `mod.rs` `ProcessState`: the lifecycle; the state diagram is in the [scheduler README](../scheduler/README.md#process-states).

## Two kinds of saved state

A process that is not running has its registers saved in two places, and the difference matters:

```text
Process.cpu_context (CpuContext, 104 bytes)
    x19-x28, x29, x30, SP of the *kernel* code that called context_switch.
    Saved by context_switch; tells the CPU where to resume inside the kernel.

top of Process.kernel_stack
    ExceptionFrame (288 bytes): x0-x30, SP_EL0, ELR, SPSR of the *user* code.
    FP/SIMD state (528 bytes) below it.
    Saved by vectors.S on kernel entry; restored by eret on the way back to EL0.
```

`context_switch` only saves callee-saved registers (AAPCS64 §6.1.1). The caller-saved ones are already dead at the call site, because the compiler treats `context_switch` as an ordinary function call. When the process runs again, `context_switch` returns into the scheduler, the scheduler returns into the system call or interrupt handler, and `vectors.S` restores the user registers from the `ExceptionFrame`.

A process that has never run has no kernel frames to return through. Its creator sets `cpu_context.link_register` to a trampoline and `cpu_context.stack_pointer` to the prepared frame:

- `process_entry_trampoline_el0` (in `context_switch.S`) for a process built by `loader::spawn_from_vfs` or `sys_spawn`, and for a new thread from `Scheduler::clone_thread`: it loads the `ExceptionFrame` and executes `eret` to user mode.
- `fork_child_resume` (in `arch/arm64/exceptions/vectors.S`) for a `fork` child: it restores the copied FP/SIMD block and the copied frame, so the child returns from `fork` with `x0 = 0`.

## Identity

`Pid` is a pool index (`u16`, up to `scheduler::PID_MAX = 32768`) plus a generation counter (`u8`). The generation changes each time a slot is reused, so a stale `Pid` held by another process no longer matches. User space sees only the index. A thread is a `Process` with `is_thread = true`, `tgid` set to the leader's index, and `address_space_owner = Some(leader)`; it has its own kernel stack, registers, signal mask and TLS pointer (`tls_base`) but no page table.

## Who calls it, and what it calls

- Called by: the scheduler (creates `Process` with `Process::new`, calls `context_switch`, `send_signal`, `take_pending_signal`), every `systemcalls` file (reads and writes process fields under `with_scheduler`), `memory::handle_page_fault` (`mmap_regions`, `MmapBacking`), the loader, and `arch` (`USER_ADDR_LIMIT`).
- Calls: `memory` (`KernelStack::allocate` unmaps its guard page through `with_kernel_page_table`; `PageTable`), `fs` (`FileDescriptorTable`, `Inode`), `permission` (granted permissions), `sync::SpinLock`.

## Contracts

These repeat the invariants in [CLAUDE.md, "Contracts that are easy to break"](../../../CLAUDE.md#contracts-that-are-easy-to-break).

- **Layouts shared with assembly.** `CpuContext` must stay 104 bytes with the offsets in `context_switch.S`; a `const` assertion checks the size. `process_entry_trampoline_el0` also hard-codes the `ExceptionFrame` offsets from `vectors.S`.
- **A new image starts with clean FP/SIMD state.** `process_entry_trampoline_el0` zeroes v0-v31, FPCR and FPSR before its `eret`: nothing restores them on that path, so they would still hold the registers of the process that ran before (bz-3xv). `sys_exec` zeroes the parked block instead, because it returns through `restore_fp_state`.
- **`cpu_context` is valid only while the process is not `Running`.** While it runs, the CPU holds the real values.
- **`pending_signals` is atomic**, because signals are sent from any context, including interrupt handlers (`Process::send_signal`). It is read and cleared only by the process itself, on its way back to EL0.
- **Signal bit numbering.** In the kernel, signal `n` is bit `n` of `pending_signals` and `signal_mask`; user `sigset_t` uses bit `n-1`. The shift happens in `systemcalls/signals.rs`.
- **Blocking needs `has_actionable_signal`.** It is true when a pending, unblocked signal would run a handler, stop the process or end it. A blocking system call must return `EINTR` then.
- **Threads use the owner's address space.** `page_table` and `mmap_regions` are meaningful only on the address-space owner; reach them with `Scheduler::current_address_space[_mut]`.
- **The file descriptor table is shared by threads** (`Arc<SpinLock<FileDescriptorTable>>`) and copied at `fork`.
- **Kernel stack guard.** `KernelStack::allocate` takes the stack from the kernel heap and unmaps one page below it, so an overflow faults instead of corrupting the heap. `Drop` maps the page back before freeing, because the heap writes its metadata there. Every stack is painted with `KERNEL_STACK_PAINT` so `/proc/kstack` can report the deepest use.

## Files

| File | Role |
|---|---|
| [`mod.rs`](mod.rs) | `Pid`, `ProcessState`, `SignalAction`, `MmapRegion`, `MmapBacking`, `CpuContext`, `KernelStack`, `Process`, resource limits and nice levels, constants such as `USER_ADDR_LIMIT` and `MMAP_USER_BASE`. |
| [`context_switch.S`](context_switch.S) | `context_switch`, `process_entry_trampoline_el0`. |

## Limitations

- Limitation: `exit` of the thread-group leader ends every thread, so `pthread_exit` from `main` kills the others (bz-avx).
- Limitation: a zombie keeps its whole `Process` slot (kernel stack included) until the parent reaps it; its user pages are not freed (see the [memory README](../memory/README.md#limitations)).
