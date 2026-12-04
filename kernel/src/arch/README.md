# Architecture (AArch64)

This folder holds the code that only makes sense on an ARMv8-A CPU: the first instruction the kernel runs, the exception vector table that every system call, page fault and interrupt passes through, and the drivers for hardware the Arm architecture itself defines (the Generic Interrupt Controller, the Generic Timer and the PSCI firmware calls). It saves the interrupted CPU state into an `ExceptionFrame`, calls a Rust handler, and restores the state with `eret`. It does not decide what to do with an exception: system calls go to [`systemcalls`](../systemcalls/README.md), page faults to [`memory`](../memory/README.md), interrupts to `hal::irq::dispatch`, and process switches to [`scheduler`](../scheduler/README.md).

New to the code base? Read [ARCHITECTURE.md](../../../ARCHITECTURE.md) first, and [What happens from power-on to the shell prompt](../../../docs/explanation/walkthroughs/boot-to-shell.md) for the full boot path. Terms such as EL0, ELR and HHDM are in the [glossary](../../../docs/glossary.md).

## Start reading here

1. `arm64/boot/start.S` `_start`: the kernel's first instruction after Limine hands over. It selects `SP_EL1` (`SP_EL2` at EL2), enables FP/SIMD (`CPACR_EL1.FPEN`), sets up the 64 KiB boot stack, paints it, and calls `kernel_main` (in `kernel/src/main.rs`).
2. `arm64/exceptions/vectors.S` `exception_vectors`: the vector table. Read the table first, then the stubs `__exception_sync_el0` and `__exception_irq_el0` below it.
3. `arm64/exceptions/mod.rs` `ExceptionFrame`: the 288-byte record of the interrupted CPU state. Every handler receives a pointer to it in `x0`.
4. `arm64/exceptions/mod.rs` `exception_handler_sync_el0`: where a system call (`svc`) or a user page fault is classified and sent on.

## How an exception enters and leaves

The CPU jumps to `VBAR_EL1 + offset`, where the offset depends on where the exception came from and what kind it is (ARM ARM DDI 0487 §D1.10.2). `exceptions_init` writes `VBAR_EL1`; `platform::init` (reached through `hal::platform::init`) calls it after the GIC is ready.

**At EL2.** Limine base revision 6 enters the kernel at EL2 with VHE (`HCR_EL2.{E2H,TGE}` = 1) when the firmware ran at EL2 and the CPU has FEAT_VHE. Then every `*_EL1` name the kernel uses (`VBAR_EL1`, `ELR_EL1`, `SPSR_EL1`, `ESR_EL1`, `FAR_EL1`, `SCTLR_EL1`, `TCR_EL1`, `TTBR0/1_EL1`, `MAIR_EL1`, `CPACR_EL1`, `CNTKCTL_EL1`, `TPIDR_EL1`) reaches the EL2 register, exceptions from EL0 are taken to EL2 through the same table, the "EL1" rows below mean "the kernel's level", and the `TLBI ...E1` and `AT S1E1W` instructions act on the EL2&0 translation regime (ARM ARM DDI 0487 §D5.6, "Virtualization Host Extensions"). Only three things differ, each asking `arm64::cpu::kernel_runs_at_el2`: the timer (CNTHP instead of CNTV), the GICv3 system register enable (`ICC_SRE_EL2`), and PSCI (an HVC from EL2 would trap to the kernel itself).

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

`exception_handler_irq_el0` calls `hal::irq::dispatch`, charges the tick to the process (`account_timer_tick`), calls `Scheduler::schedule` when a timer tick happened, and finally `systemcalls::deliver_pending_signals`. This is the only place where a process that never makes a system call is preempted.

## Who calls it, and what it calls

- Called by: the CPU (exceptions), Limine (`_start`), `platform::init` (`exceptions_init`, `gic::init`, `timer::init`, `psci::version`), `hal` (the rest), `Scheduler::fork` (uses `fork_child_resume` as the child's first return address).
- Calls: `systemcalls::dispatch`, `systemcalls::deliver_pending_signals`, `systemcalls::kill_current_process`, `memory::handle_page_fault`, `hal::irq::dispatch`, `hal::timer::current_tick`, `scheduler::with_scheduler`, `vdso::svc_is_from_vdso`, and `drivers::uart` for fault reports.

## Arm-architected drivers

These drivers implement hardware whose programming model the Arm architecture publishes, the same on every Arm BSA system (DEN0094). They know no address and no interrupt number: the platform layer passes in what the firmware described, and the rest of the kernel reaches them only through [`hal`](../hal/README.md).

```mermaid
flowchart LR
    HAL["hal::irq, hal::timer, hal::clock, hal::power, hal::platform"] --> GIC["arm64/gic: init, enable_interrupt, acknowledge, end_of_interrupt"]
    HAL --> TIMER["arm64/timer: init, handle_interrupt, current_tick"]
    HAL --> PSCI["arm64/psci: version, system_off, system_reset"]
    BOARD["platform::init"] -->|"gic::Controller from the MADT or the devicetree"| GIC
    BOARD -->|"EL2 or EL1"| TIMER
```

- **GIC** (`arm64/gic/`): `gic::init` takes the controller the firmware described as a `gic::Controller`, which names no firmware (GICv2 distributor and CPU interface, or GICv3 distributor and redistributor regions: MADT GICR discovery ranges, one region per GICC `GICR Base Address`, or devicetree `reg` entries) and keeps the one active controller in an `enum` (`ActiveGic`), so callers never see `GicV2` or `GicV3` (GIC IHI 0048B, IHI 0069). The GICv2 routes SPIs to the CPU interface bit its own banked `GICD_ITARGETSR0` reports. The GICv3 finds the boot PE's redistributor by matching `GICR_TYPER.Affinity_Value` with `MPIDR_EL1` over every region (stopping at `GICR_TYPER.Last`), checks `GICD_PIDR2.ArchRev`, and uses affinity routing (`ARE_NS`, `GICD_IROUTER`) with every interrupt in Non-secure Group 1. Both program edge or level (`GICD_ICFGR`, `GICR_ICFGR1`) as the firmware says. For PCIe message-signalled interrupts the GIC has two targets (`gic/msi.rs`): GICv2m frames (`v2m.rs`: a written SPI number becomes pending) and, on a GICv3, the ITS (`its.rs`, command encodings in `its_command.rs`) together with the redistributor's LPI tables (`GicV3::enable_lpis`); `msi::allocate` hands a driver a block of vectors, the address and data to program and the INTID, and `msi::enable` lets one reach the CPU. Only the controllers some PCIe function routes to are brought up. See the [walkthrough](../../../docs/explanation/walkthroughs/message-signalled-interrupt.md).
- **Generic Timer** (`arm64/timer.rs`): reads `CNTFRQ_EL0`, arms the EL1 virtual timer (CNTV, at EL1) or the EL2 physical timer (CNTHP, at EL2, through the `CNTP_*` names) every `TICK_INTERVAL_MS` (10 ms) and counts ticks (`current_tick`); `handle_interrupt` is registered with `hal::irq::set_handler` for the INTID the GTDT or the devicetree gives (ARM ARM DDI 0487 chapter D11; baseline §6).
- **PSCI** (`arm64/psci.rs`): `PSCI_VERSION`, `SYSTEM_OFF` and `SYSTEM_RESET` through the HVC or SMC conduit the FADT `ARM_BOOT_ARCH` or the devicetree `/psci` names (Arm DEN0022).
- **CPU facts** (`arm64/cpu.rs`): the exception level (`CurrentEL`) and the boot PE's affinity (`MPIDR_EL1`).

## Contracts

These repeat the invariants in [CLAUDE.md, "Contracts that are easy to break"](../../../CLAUDE.md#contracts-that-are-easy-to-break).

- **`ExceptionFrame` layout is shared with assembly.** `vectors.S` and `process/context_switch.S` use hard-coded offsets (`0x0F8` = SP, `0x100` = ELR, ...). A `const` assertion in `exceptions/mod.rs` fails the build if the struct is not 288 bytes; if you add a field, update every offset by hand.
- **FP/SIMD state lives below the frame.** On every entry from EL0, and on IRQs taken at EL1, `save_fp_state` parks `v0`-`v31`, `FPCR` and `FPSR` in the `FP_STATE_BYTES` directly below the `ExceptionFrame`. The reason: the kernel is compiled with FP/SIMD enabled, so any Rust handler may clobber those registers, and a handler may switch to another process. `Scheduler::fork` copies this block for the child, and signal delivery copies it to and from the user signal frame. Anything that builds a kernel stack to return to EL0 must place this block too (see `fork_child_resume`). Synchronous exceptions taken at EL1 do not save it.
- **`TPIDR_EL0` is not saved here.** User code sets the thread pointer with a plain `msr`; the scheduler reads it back on every switch-out (`Scheduler::save_outgoing_tls`).
- **Kernel faults on user pages.** `exception_handler_sync_el1` serves a fault on a user address only when the scheduler lock is not held (`scheduler_lock_is_held`), because the fault handler itself takes that lock. A fault it cannot serve is redirected only if `ELR_EL1` is one of the two access instructions in `user_access.rs` (`redirect_faulting_user_access`, an exception table with two entries): the copy returns the bytes left and the system call returns `EFAULT`. Those instructions are `LDTRB`/`STTRB`, checked with EL0 permissions. Any other faulting kernel instruction halts, so user memory is touched only through the `systemcalls` copy helpers, and never inside `with_scheduler`.
- **IRQs are masked on entry** (the CPU sets `PSTATE.I`). The restore macros mask them again before writing `ELR_EL1` and `SPSR_EL1`, because a handler may have unmasked them and a nested IRQ would overwrite those registers.
- **Kernel stack overflow.** Before pushing anything at EL1, `check_kernel_stack` probes the stack with `AT S1E1W`. If the guard page is hit, it switches to a per-CPU emergency stack (`KERNEL_STACK_OVERFLOW_STACKS`) and reports through `exception_handler_kernel_stack_overflow`, instead of faulting again on every push. It borrows `TPIDRRO_EL0` as a scratch register; Bazzulto userspace never reads it.
- **Limine boot state.** `start.S` relies on Limine base revision 6: EL1 or EL2 with VHE, MMU on, HHDM mapped for RAM only, interrupts masked, `PSTATE.SPSel` 0, FP/SIMD trapped. It sets `SPSel` because exception entry always uses the current level's stack pointer (ARM ARM §D1.10.1) and sets `CPACR_EL1.FPEN` before any Rust code, because the compiler may emit FP/SIMD instructions anywhere.

## Files

| File | Role |
|---|---|
| [`mod.rs`](mod.rs) | Declares `arm64`. |
| [`arm64/mod.rs`](arm64/mod.rs) | Declares `boot`, `cpu`, `exceptions`, `gic`, `psci`, `timer` and `user_access`. |
| [`arm64/cpu.rs`](arm64/cpu.rs) | `current_exception_level`, `kernel_runs_at_el2`, `affinity`. |
| [`arm64/gic/mod.rs`](arm64/gic/mod.rs) | The active GIC (`ActiveGic`), `init`, `enable_interrupt`, `acknowledge`, `end_of_interrupt`, `INTID_SPURIOUS`. |
| [`arm64/gic/gicv2.rs`](arm64/gic/gicv2.rs) | GICv2 distributor and CPU interface (IHI 0048B). |
| [`arm64/gic/gicv3.rs`](arm64/gic/gicv3.rs) | GICv3 distributor and redistributor; CPU interface through `ICC_*_EL1` (IHI 0069); the redistributor's LPI tables. |
| [`arm64/gic/its.rs`](arm64/gic/its.rs), [`its_command.rs`](arm64/gic/its_command.rs) | The GICv3 ITS: tables, command queue, `map_device`; the command encodings (host-tested). |
| [`arm64/gic/v2m.rs`](arm64/gic/v2m.rs) | GICv2m MSI frames: SPI range, doorbell, SPI allocation. |
| [`arm64/gic/msi.rs`](arm64/gic/msi.rs) | MSI vector allocation over the ITS and the v2m frames (`allocate`, `enable`). |
| [`arm64/timer.rs`](arm64/timer.rs) | The tick timer (CNTV at EL1, CNTHP at EL2), `current_tick`, `TICK_INTERVAL_MS`, counter reads. |
| [`arm64/psci.rs`](arm64/psci.rs) | PSCI `version`, `system_off`, `system_reset`, `Conduit`. |
| [`arm64/boot/start.S`](arm64/boot/start.S) | `_start`, the boot stack (`stack_bottom`..`stack_top`) and its guard page `boot_stack_guard`. |
| [`arm64/boot/mod.rs`](arm64/boot/mod.rs) | Notes that `start.S` is assembled by `build.rs` and placed first in `.text`. |
| [`arm64/exceptions/vectors.S`](arm64/exceptions/vectors.S) | Vector table, save/restore macros, `check_kernel_stack`, `kernel_stack_overflow`, `fork_child_resume`. |
| [`arm64/user_access.rs`](arm64/user_access.rs) | `user_access_copy_from`, `user_access_copy_to`: the only instructions that touch user memory; `redirect_faulting_user_access` turns their faults into `EFAULT`. |
| [`arm64/exceptions/mod.rs`](arm64/exceptions/mod.rs) | `ExceptionFrame`, ESR decoding (`esr_exception_class`, `describe_fault_status`), the Rust handlers, `FP_STATE_BYTES`, `exceptions_init`. |

## Limitations

- Limitation: a user SIGSEGV, SIGBUS, SIGILL, SIGTRAP or SIGSYS from a fault always kills the process; it never runs a handler the process installed (bz-23t).
- Limitation: the kernel is not preemptible. An IRQ taken at EL1 never switches process; only an IRQ taken at EL0 or a blocking system call does.
- Limitation: only the boot CPU's GIC interface is set up (secondary cores stay off until SMP, roadmap v1.3), and LPIs and the ITS are not supported yet (P5).
- Limitation: a kernel fault (`exception_handler_sync_el1` on anything but a recoverable user page or a user copy) prints the frame and halts the whole machine.
- Open bug: an EL1 data abort inside `__exception_sync_el0` was seen once and looks like a kernel stack overflow while saving FP state (bz-r61).
