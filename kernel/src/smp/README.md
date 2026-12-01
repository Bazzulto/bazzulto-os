# SMP (symmetric multiprocessing)

This folder gives each CPU core its own small data block (`PerCpuData`) and contains the entry point for the secondary cores (`ap_entry`). The boot core (BSP, bootstrap processor) wakes the other cores (APs, application processors) through Limine's SMP protocol; each AP installs its stack, its per-CPU block, the exception vectors, its GIC CPU interface and its timer, and then enters the scheduler's idle loop. This folder does not schedule; the [scheduler](../scheduler/README.md) keeps one run queue per CPU and uses `current_cpu` to find its own.

**Today the kernel runs on one core.** QEMU is started without `-smp`, so Limine reports a single CPU and no AP is woken. The code here is the groundwork for multicore, and several parts of the kernel still assume a single core (see Limitations).

See the [glossary](../../../docs/glossary.md) for BSP, AP, per-CPU data and `TPIDR_EL1`, and [ARCHITECTURE.md](../../../ARCHITECTURE.md) for context. The boot order is in [What happens from power-on to the shell prompt](../../../docs/explanation/walkthroughs/boot-to-shell.md).

## Start reading here

1. `mod.rs` `per_cpu_init` and `current_cpu`: how a core finds its own `PerCpuData` through the `TPIDR_EL1` register.
2. `mod.rs` `ap_entry`: everything a secondary core does from Limine's hand-off to the idle loop.
3. `kernel/src/main.rs` `kernel_main`, phase 3.5: the BSP loop that assigns CPU ids, writes `goto_address` for each AP, and waits on `AP_ONLINE_COUNT`.

## How a core finds its own data

```text
PER_CPU[0..MAX_CPUS]       one 64-byte PerCpuData per core (one cache line each)
per_cpu_init(id):          msr tpidr_el1, &PER_CPU[id]
current_cpu():             mrs tpidr_el1 -> &mut PerCpuData
```

`TPIDR_EL1` is a register that only EL1 can read and that each core has its own copy of (ARM ARM DDI 0487 §D13.2.113). Storing the block's address there gives every core a private pointer with no lookup and no lock. Each block fills a whole 64-byte cache line so that two cores writing their own blocks do not invalidate each other's cache (false sharing).

## Who calls it, and what it calls

- Called by: `kernel_main` (`per_cpu_init(0)` for the BSP, before `platform_init` unmasks IRQs, `ap_entry` as each AP's `goto_address`, `AP_ONLINE_COUNT`), the scheduler (`current_cpu`, `MAX_CPUS`), and `arch/arm64/exceptions` (`MAX_CPUS` sizes the emergency stacks).
- Calls: `arch::arm64::exceptions::exceptions_init`, `platform::qemu_virt::ap_gic_cpu_interface_init`, `platform::qemu_virt::ap_timer_arm_this_core`, `scheduler::schedule_next`.

## Contracts

- **`per_cpu_init` before `current_cpu`, and so before IRQs are unmasked.** Until `TPIDR_EL1` is set, `current_cpu` reads a null pointer, and the timer interrupt reaches it through the scheduler. `Scheduler::current_cpu_id` clamps the id to `MAX_CPUS - 1` as a guard.
- **`MAX_CPUS = 4` is hard-coded in assembly.** `kernel_stack_overflow` in `vectors.S` masks the CPU number with `#3`; a `const` assertion in `exceptions/mod.rs` fails the build if `MAX_CPUS` changes.
- **The BSP is always CPU 0.** APs take Limine's `processor_id` as their id, passed in `SmpCpuInfo::extra_argument`, which the BSP writes before `goto_address`.
- **Each AP has a static 64 KiB stack** (`AP_STACKS`, indexed by `cpu_id - 1`); the BSP uses the boot stack from `start.S`.

## Files

| File | Role |
|---|---|
| [`mod.rs`](mod.rs) | `MAX_CPUS`, `PerCpuData`, `PER_CPU`, `per_cpu_init`, `current_cpu`, `AP_STACKS`, `ap_stack_top`, `AP_ONLINE_COUNT`, `ap_entry`. |

## Limitations

- Limitation: multicore is not enabled. The heap and physical allocator are protected only by masking IRQs, `FutexTable` in `systemcalls/mod.rs` assumes one core, `Scheduler::make_ready` always queues on the current CPU, and `exit_group` cannot stop a thread running on another CPU ([debt](../../../docs/debt/kernel-platform.md)).
- Limitation: `PerCpuData::current_pid` and `PerCpuData::kernel_sp` are never read or written after initialization; the scheduler keeps the running PID in `Scheduler::current_pids`.
- Limitation: `ap_entry` switches stacks with inline `mov sp` inside a Rust function, which is only safe while nothing the compiler placed on the old stack is used afterwards.
