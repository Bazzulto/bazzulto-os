# Architecture (AArch64)

This folder holds the code that only makes sense on an ARMv8-A CPU: the first instruction the kernel runs, and the exception vector table that every system call, page fault and interrupt passes through. It saves the interrupted CPU state into an `ExceptionFrame`, calls a Rust handler, and restores the state with `eret`. It does not decide what to do with an exception: system calls go to [`systemcalls`](../systemcalls/README.md), page faults to [`memory`](../memory/README.md), interrupts to `platform::irq_dispatch`, and process switches to [`scheduler`](../scheduler/README.md).

New to the code base? Read [ARCHITECTURE.md](../../../ARCHITECTURE.md) first, and [What happens from power-on to the shell prompt](../../../docs/explanation/walkthroughs/boot-to-shell.md) for the full boot path. Terms such as EL0, ELR and HHDM are in the [glossary](../../../docs/glossary.md).

## Start reading here

1. `arm64/boot/start.S` `_start`: the kernel's first instruction after Limine hands over. It selects `SP_EL1`, sets up the 64 KiB boot stack, paints it, and calls `kernel_main` (in `kernel/src/main.rs`).
2. `arm64/exceptions/vectors.S` `exception_vectors`: the vector table. Read the table first, then the stubs `__exception_sync_el0` and `__exception_irq_el0` below it.
3. `arm64/exceptions/mod.rs` `ExceptionFrame`: the 288-byte record of the interrupted CPU state. Every handler receives a pointer to it in `x0`.
4. `arm64/exceptions/mod.rs` `exception_handler_sync_el0`: where a system call (`svc`) or a user page fault is classified and sent on.

## How an exception enters and leaves

The CPU jumps to `VBAR_EL1 + offset`, where the offset depends on where the exception came from and what kind it is (ARM ARM DDI 0487 §D1.10.2). `exceptions_init` writes `VBAR_EL1`; `platform::qemu_virt::platform_init` calls it after the GIC is ready, and `smp::ap_entry` calls it on each secondary core.

| Offset from `VBAR_EL1` | Taken from | Kind | Stub in `vectors.S` | Rust handler |
|---|---|---|---|---|
| `0x000`-`0x180` | EL1 using `SP_EL0` | all | `__exception_unexpected` | `exception_handler_unexpected` (halts) |
| `0x200` | EL1 using `SP_EL1` (kernel) | Synchronous | `__exception_sync_el1` | `exception_handler_sync_el1` |
| `0x280` | EL1 using `SP_EL1` (kernel) | IRQ | `__exception_irq_el1` | `exception_handler_irq_el1` |
| `0x300`, `0x380` | EL1 using `SP_EL1` | FIQ, SError | `__exception_unexpected` | halts |
| `0x400` | EL0, AArch64 (user) | Synchronous | `__exception_sync_el0` | `exception_handler_sync_el0` |
| `0x480` | EL0, AArch64 (user) | IRQ | `__exception_irq_el0` | `exception_handler_irq_el0` |
| `0x500`, `0x580` | EL0, AArch64 | FIQ, SError | `__exception_unexpected` | halts |
| `0x600`-`0x780` | EL0, AArch32 | all | `__exception_unexpected` | halts (32-bit code is not supported) |

Each slot is 128 bytes, too small for the save code, so each slot is a single branch to a stub below the table. The `EL1 using SP_EL0` group is never used because `_start` sets `SPSel = 1`.

A stub does four things:

```text
__exception_sync_el0:
    save_exception_frame_el0     // x0-x30, SP_EL0, ELR, SPSR, ESR, FAR -> 288 bytes on the kernel stack
    save_fp_state                // v0-v31, FPCR, FPSR -> 528 bytes just below the frame
    bl exception_handler_sync_el0
    restore_fp_state
    restore_exception_frame_el0  // writes ELR/SPSR/SP_EL0 back, then eret
```

The kernel stack of the interrupted process then looks like this (addresses grow upward):

```text
top of KernelStack ─────────────────────────────
                    ExceptionFrame (288 bytes)     <- handler's x0 points here
                    FP/SIMD state (FP_STATE_BYTES = 528)
                    Rust handler frames ...
```

`exception_handler_sync_el0` decodes the Exception Syndrome Register (ESR_EL1) exception class:

- **SVC from AArch64**: checks `vdso::svc_is_from_vdso`, then calls `systemcalls::dispatch` with the SVC immediate as the system call number. See [systemcalls](../systemcalls/README.md).
- **Data or instruction abort from EL0**: calls `memory::handle_page_fault`. If it returns `false`, the process gets SIGSEGV through `systemcalls::kill_current_process`.
- **Anything else** (misaligned PC or SP, `brk`, undefined instruction): the process dies with SIGBUS, SIGTRAP or SIGILL, as Linux does. The kernel never halts for a user mistake.

`exception_handler_irq_el0` calls `platform::irq_dispatch`, charges the tick to the process (`account_timer_tick`), calls `Scheduler::schedule` when a timer tick happened, and finally `systemcalls::deliver_pending_signals`. This is the only place where a process that never makes a system call is preempted.

## Who calls it, and what it calls

- Called by: the CPU (exceptions), Limine (`_start`), `platform_init` and `smp::ap_entry` (`exceptions_init`), `Scheduler::fork` (uses `fork_child_resume` as the child's first return address).
- Calls: `systemcalls::dispatch`, `systemcalls::deliver_pending_signals`, `systemcalls::kill_current_process`, `memory::handle_page_fault`, `platform::irq_dispatch`, `scheduler::with_scheduler`, `vdso::svc_is_from_vdso`, and `drivers::uart` for fault reports.

## Contracts

These repeat the invariants in [CLAUDE.md, "Contracts that are easy to break"](../../../CLAUDE.md#contracts-that-are-easy-to-break).

- **`ExceptionFrame` layout is shared with assembly.** `vectors.S` and `process/context_switch.S` use hard-coded offsets (`0x0F8` = SP, `0x100` = ELR, ...). A `const` assertion in `exceptions/mod.rs` fails the build if the struct is not 288 bytes; if you add a field, update every offset by hand.
- **FP/SIMD state lives below the frame.** On every entry from EL0, and on IRQs taken at EL1, `save_fp_state` parks `v0`-`v31`, `FPCR` and `FPSR` in the `FP_STATE_BYTES` directly below the `ExceptionFrame`. The reason: the kernel is compiled with FP/SIMD enabled, so any Rust handler may clobber those registers, and a handler may switch to another process. `Scheduler::fork` copies this block for the child, and signal delivery copies it to and from the user signal frame. Anything that builds a kernel stack to return to EL0 must place this block too (see `fork_child_resume`). Synchronous exceptions taken at EL1 do not save it.
- **`TPIDR_EL0` is not saved here.** User code sets the thread pointer with a plain `msr`; the scheduler reads it back on every switch-out (`Scheduler::save_outgoing_tls`).
- **Kernel faults on user pages.** `exception_handler_sync_el1` serves a fault on a user address only when the scheduler lock is not held (`scheduler_lock_is_held`), because the fault handler itself takes that lock. A fault it cannot serve is redirected only if `ELR_EL1` is one of the two access instructions in `user_access.rs` (`redirect_faulting_user_access`, an exception table with two entries): the copy returns the bytes left and the system call returns `EFAULT`. Those instructions are `LDTRB`/`STTRB`, checked with EL0 permissions. Any other faulting kernel instruction halts, so user memory is touched only through the `systemcalls` copy helpers, and never inside `with_scheduler`.
- **IRQs are masked on entry** (the CPU sets `PSTATE.I`). The restore macros mask them again before writing `ELR_EL1` and `SPSR_EL1`, because a handler may have unmasked them and a nested IRQ would overwrite those registers.
- **Kernel stack overflow.** Before pushing anything at EL1, `check_kernel_stack` probes the stack with `AT S1E1W`. If the guard page is hit, it switches to a per-CPU emergency stack (`KERNEL_STACK_OVERFLOW_STACKS`) and reports through `exception_handler_kernel_stack_overflow`, instead of faulting again on every push. It borrows `TPIDRRO_EL0` as a scratch register; Bazzulto userspace never reads it.
- **Limine boot state.** `start.S` relies on the Limine protocol: EL1, MMU on, HHDM mapped, interrupts masked. It sets `SPSel` because exception entry at EL1 always uses `SP_EL1` (ARM ARM §D1.10.1).

## Files

| File | Role |
|---|---|
| [`mod.rs`](mod.rs) | Declares `arm64`. |
| [`arm64/mod.rs`](arm64/mod.rs) | Declares `boot` and `exceptions`. |
| [`arm64/boot/start.S`](arm64/boot/start.S) | `_start`, the boot stack (`stack_bottom`..`stack_top`) and its guard page `boot_stack_guard`. |
| [`arm64/boot/mod.rs`](arm64/boot/mod.rs) | Notes that `start.S` is assembled by `build.rs` and placed first in `.text`. |
| [`arm64/exceptions/vectors.S`](arm64/exceptions/vectors.S) | Vector table, save/restore macros, `check_kernel_stack`, `kernel_stack_overflow`, `fork_child_resume`. |
| [`arm64/user_access.rs`](arm64/user_access.rs) | `user_access_copy_from`, `user_access_copy_to`: the only instructions that touch user memory; `redirect_faulting_user_access` turns their faults into `EFAULT`. |
| [`arm64/exceptions/mod.rs`](arm64/exceptions/mod.rs) | `ExceptionFrame`, ESR decoding (`esr_exception_class`, `describe_fault_status`), the Rust handlers, `FP_STATE_BYTES`, `exceptions_init`. |

## Limitations

- Limitation: a user SIGSEGV, SIGBUS, SIGILL, SIGTRAP or SIGSYS from a fault always kills the process; it never runs a handler the process installed (bz-23t).
- Limitation: the kernel is not preemptible. An IRQ taken at EL1 never switches process; only an IRQ taken at EL0 or a blocking system call does.
- Limitation: a kernel fault (`exception_handler_sync_el1` on anything but a recoverable user page or a user copy) prints the frame and halts the whole machine.
- Open bug: an EL1 data abort inside `__exception_sync_el0` was seen once and looks like a kernel stack overflow while saving FP state (bz-r61).
