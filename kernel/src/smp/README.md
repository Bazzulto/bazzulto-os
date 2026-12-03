# SMP (symmetric multiprocessing)

This folder gives each CPU core its own small data block (`PerCpuData`) and lets a core find its own block through the `TPIDR_EL1` register. It does not schedule; the [scheduler](../scheduler/README.md) keeps one run queue per CPU slot and uses `current_cpu` to find its own.

**Only the boot CPU runs.** Release 1.1 leaves every secondary core powered off, exactly as the firmware handed it over (Arm BBR DEN0044 §5; [release 1.1](../../../docs/releases/1.1.md) decision D10). The kernel makes no Limine MP request: that request starts every core and parks it in bootloader memory, and the old path that used it took Limine's `processor_id` (an ACPI Processor UID, 0 for every core without ACPI) as the per-CPU index, which panicked with more than one core. Starting cores is the SMP milestone (roadmap v1.3) and will use PSCI `CPU_ON` only ([baseline §9](../../../docs/specs/arm-platform-baseline.md#9-power-reset-and-cpu-bring-up)).

See the [glossary](../../../docs/glossary.md) for BSP, AP, per-CPU data and `TPIDR_EL1`, and [ARCHITECTURE.md](../../../ARCHITECTURE.md) for context. The boot order is in [What happens from power-on to the shell prompt](../../../docs/explanation/walkthroughs/boot-to-shell.md).

## Start reading here

1. `mod.rs` `per_cpu_init` and `current_cpu`: how a core finds its own `PerCpuData` through the `TPIDR_EL1` register.
2. `kernel/src/main.rs` `kernel_main`: `per_cpu_init(0)` for the boot CPU, before `hal::platform::init` unmasks IRQs.

## How a core finds its own data

```text
PER_CPU[0..MAX_CPUS]       one 64-byte PerCpuData per core (one cache line each)
per_cpu_init(id):          msr tpidr_el1, &PER_CPU[id]
current_cpu():             mrs tpidr_el1 -> &mut PerCpuData
```

`TPIDR_EL1` is a register that only EL1 can read and that each core has its own copy of (ARM ARM DDI 0487 §D13.2.113). Storing the block's address there gives every core a private pointer with no lookup and no lock. Each block fills a whole 64-byte cache line so that two cores writing their own blocks do not invalidate each other's cache (false sharing).

## Who calls it, and what it calls

- Called by: `kernel_main` (`per_cpu_init(0)` for the boot CPU), the scheduler (`current_cpu`, `MAX_CPUS`), and `arch/arm64/exceptions` (`MAX_CPUS` sizes the emergency stacks).
- Calls: nothing.

## Contracts

- **`per_cpu_init` before `current_cpu`, and so before IRQs are unmasked.** Until `TPIDR_EL1` is set, `current_cpu` reads a null pointer, and the timer interrupt reaches it through the scheduler. `Scheduler::current_cpu_id` clamps the id to `MAX_CPUS - 1` as a guard.
- **`MAX_CPUS` is a kernel table size, not a machine fact.** It sizes the per-CPU blocks, the scheduler's run queues and the emergency stacks; the number of cores a machine has is read from the firmware (the devicetree `/cpus` node). `kernel_stack_overflow` in `vectors.S` masks the CPU number with `#3`; a `const` assertion in `exceptions/mod.rs` fails the build if `MAX_CPUS` changes.
- **The boot CPU is always CPU 0.**

## Files

| File | Role |
|---|---|
| [`mod.rs`](mod.rs) | `MAX_CPUS`, `PerCpuData`, `PER_CPU`, `per_cpu_init`, `current_cpu`. |

## Limitations

- Limitation: multicore is not enabled. The heap and physical allocator are protected only by masking IRQs, `FutexTable` in `systemcalls/mod.rs` assumes one core, `Scheduler::make_ready` always queues on the current CPU, and `exit_group` cannot stop a thread running on another CPU ([debt](../../../docs/debt/kernel-platform.md)).
- Limitation: `PerCpuData::current_pid` and `PerCpuData::kernel_sp` are never read or written after initialization; the scheduler keeps the running PID in `Scheduler::current_pids`.
