# Platform: learn the machine, then bring it up

The code that decides what machine the kernel runs on and brings its devices up in order.
There is no board module and no board constant: the kernel reads the firmware's description of the machine at boot (release 1.1 phase P2: the devicetree Limine passes) and uses only what it names.
`discover` reads that description and refuses a machine the [Arm platform baseline](../../../docs/specs/arm-platform-baseline.md) does not accept; `init` brings up the interrupt controller, the timer, the wall clock, the console's receive interrupt and the virtio-mmio devices.
The parsing itself is in [`../firmware/devicetree/`](../firmware/devicetree/README.md); the drivers are in [`../arch/arm64/`](../arch/README.md) (GIC, Generic Timer, PSCI) and [`../drivers/`](../drivers/README.md) (UART, PL031, virtio).
Only [`../hal/`](../hal/README.md) and `kernel_main` call into this folder.

See also: [Hardware abstraction](../../../docs/explanation/hardware-abstraction.md), [ADR 0009](../../../docs/decisions/0009-hardware-abstraction-layer.md) and [ADR 0011](../../../docs/decisions/0011-generic-arm-platform-baseline.md).

Background: [`ARCHITECTURE.md`](../../../ARCHITECTURE.md), [`docs/glossary.md`](../../../docs/glossary.md) (GIC, INTID, SPI, PPI, MMIO, HHDM), and [`boot-to-shell.md`](../../../docs/explanation/walkthroughs/boot-to-shell.md).

## Start reading here

1. `mod.rs` `discover`: ACPI first (refused until phase P3), then the devicetree, then the checks that can refuse the machine (boot CPU listed, a GIC, the timer interrupt, `CNTFRQ_EL0`).
2. `mod.rs` `init`: the bring-up order, each step using a value `discover` found.
3. `kernel/src/main.rs` `kernel_main`, "Phase 1b": why discovery runs before `memory_init` (the device registers must be mapped, and only the description says where they are).
4. `mod.rs` `refuse`: what every refusal prints and where.

## Where each value comes from

| Value | Source (devicetree) | Standard | Used by |
|---|---|---|---|
| Interrupt controller version and registers | `arm,gic-400` / `arm,cortex-a15-gic` / `arm,gic-v3` `reg` | Linux bindings `arm,gic.yaml`, `arm,gic-v3.yaml`; BSA RB_GIC_01 | `gic::init` |
| This PE's redistributor (GICv3) | walk of the redistributor regions, `GICR_TYPER.Affinity_Value` = `MPIDR_EL1` affinity, `GICR_TYPER.Last` | GIC IHI 0069 | `GicV3::new` |
| Number of SPIs | `GICD_TYPER.ITLinesNumber` | IHI 0048B §4.3.2, IHI 0069 | both GIC drivers |
| SPI target (GICv2) | banked `GICD_ITARGETSR0` | IHI 0048B §4.3.12 | `GicV2::init` |
| Timer interrupt | `arm,armv8-timer` `virt` (EL1) or `hyp-phys` (EL2) | binding `timer/arm,arch_timer.yaml`; BSA RB_PPI_01 | `timer::init` |
| Timer frequency | `CNTFRQ_EL0` | ARM ARM D11; BSA RB_TIME_02 | `timer::init` |
| Console UART type, registers, interrupt | `/chosen` `stdout-path` | EBBR Table 2.7; DTSpec §3.6 | `hal::uart::init`, `uart_interrupt` |
| PSCI conduit | `/psci` `method` (`arm,psci-0.2` or later); its version from `PSCI_VERSION` | binding `arm/psci.yaml`; PSCI DEN0022 | `hal::power` |
| Wall clock at boot | Limine "Date at Boot", else `arm,pl031`, else the epoch | baseline §10 | `hal::clock::set_boot_time` |
| Block and input devices | `virtio,mmio` `reg` and `interrupts` | binding `virtio/mmio.yaml` | `drivers::virtio` |
| Trigger (edge or level) of every interrupt | the interrupt specifier's flags | binding `arm,gic.yaml` | `gic::enable_interrupt` |
| Exception level | `CurrentEL` | ARM ARM §C5.2.1 | timer choice, GICv3 `ICC_SRE_EL2`, PSCI |

## Bring-up order (`init`)

1. Log the machine (`print_machine`): CPUs, GIC, timer INTIDs, console, PSCI, RTC.
2. `gic::init` with the described controller (refused with the driver's reason if, for example, no redistributor matches the boot CPU).
3. Register `timer_tick` (which calls `timer::handle_interrupt`) for the timer INTID, enable it at timer priority with its trigger, `timer::init(at_el2)`: CNTHP at EL2, CNTV at EL1.
4. `psci::version`: the first PSCI call, logged.
5. The boot time to `hal::clock::set_boot_time` (for `clock_gettime` and the vDSO).
6. When the console UART has an interrupt: register `uart_interrupt`, enable it, `uart::enable_receive_interrupt`; without one, `timer_tick` polls the UART on every tick.
7. `drivers::virtio::register` for every `virtio,mmio` node with an interrupt.
8. `exceptions_init`: install the vector table and unmask IRQs.

Disks and the keyboard come later: `kernel_main` calls `hal::disk::init` and `hal::keyboard::init` once the scheduler exists.

## Who calls it, and what it calls

- Callers: `kernel_main` (`refuse`), `hal::platform` (`discover`, `for_each_device_region`, `init`), `hal::uart` (`console_uart`), `hal::power` (`psci_conduit`).
- Callees: `firmware::devicetree`, `arch::arm64::{cpu, gic, timer, psci, exceptions}`, `drivers::{uart, pl031, virtio, console}`, `hal::irq`, `hal::clock`.

## Contracts

- **Discover before mapping, map before touching.** Limine base revision 6 maps no device registers; `memory_init` maps exactly the regions `for_each_device_region` names, so no driver may touch a register the description does not list.
- **One description, never mixed.** With an RSDP the kernel refuses (until P3) even if a devicetree is also present: ACPI wins (baseline §1 rule 1).
- **Refusals stop the boot.** `refuse` prints on the UART (once it is known) and on the framebuffer, then waits in `wfi` with IRQs masked. Nothing is guessed.
- **Register before enabling.** A driver calls `hal::irq::set_handler` for its INTID before `hal::irq::enable`.
- **The description is read-only after `discover`** and borrows the devicetree blob, which stays in bootloader-reclaimable memory the kernel never reclaims.

## Files

| File | Role |
|---|---|
| `mod.rs` | `discover`, `for_each_device_region`, `console_uart`, `psci_conduit`, `init`, `print_machine`, `refuse`. |

## Limitations

- Limitation: ACPI machines are refused until phase P3 (bz-i35.3) adds the ACPI reader.
- Limitation: virtio-mmio DMA is assumed coherent; cache maintenance for a device without `dma-coherent` is phase P6 (decision D14).
- Limitation: the 16550 path of the UART driver is checked against the binding and the data sheet only; no QEMU configuration of the test matrix has a 16550 console.
