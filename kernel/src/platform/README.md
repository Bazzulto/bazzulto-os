# Platform: learn the machine, then bring it up

The code that decides what machine the kernel runs on and brings its devices up in order.
There is no board module and no board constant: the kernel reads the firmware's description of the machine at boot (the ACPI tables when Limine returns an RSDP, otherwise the devicetree Limine passes) and uses only what it names.
`discover` reads that description and refuses a machine the [Arm platform baseline](../../../docs/specs/arm-platform-baseline.md) does not accept; `init` brings up the interrupt controller, the timer, the wall clock, the console's receive interrupt, the virtio-mmio devices and the PCIe functions.
The parsing itself is in [`../firmware/acpi/`](../firmware/acpi/README.md) and [`../firmware/devicetree/`](../firmware/devicetree/README.md), which both produce the values of `firmware/description.rs`; the drivers are in [`../arch/arm64/`](../arch/README.md) (GIC, Generic Timer, PSCI) and [`../drivers/`](../drivers/README.md) (UART, PL031, virtio).
Only [`../hal/`](../hal/README.md) and `kernel_main` call into this folder.

See also: [Hardware abstraction](../../../docs/explanation/hardware-abstraction.md), [ADR 0009](../../../docs/decisions/0009-hardware-abstraction-layer.md) and [ADR 0011](../../../docs/decisions/0011-generic-arm-platform-baseline.md).

Background: [`ARCHITECTURE.md`](../../../ARCHITECTURE.md), [`docs/glossary.md`](../../../docs/glossary.md) (GIC, INTID, SPI, PPI, MMIO, HHDM), and [`boot-to-shell.md`](../../../docs/explanation/walkthroughs/boot-to-shell.md).

## Start reading here

1. `mod.rs` `discover`: ACPI first (`describe_acpi`), else the devicetree (`describe_devicetree`), then the checks that can refuse the machine (boot CPU listed, a GIC, the timer interrupt, `CNTFRQ_EL0`). The result is a `Machine`, one of the two descriptions, whose methods answer every later question the same way for both.
2. `mod.rs` `init`: the bring-up order, each step using a value `discover` found.
3. `kernel/src/main.rs` `kernel_main`, "Phase 1b": why discovery runs before `memory_init` (the device registers must be mapped, and only the description says where they are).
4. `mod.rs` `refuse`: what every refusal prints and where.

## Where each value comes from

| Value | Source (ACPI) | Source (devicetree) | Standard | Used by |
|---|---|---|---|---|
| Interrupt controller version and registers | MADT GICD `GIC version`, `Physical Base Address`; GICv2 CPU interface from the boot CPU's GICC | `arm,gic-400` / `arm,cortex-a15-gic` / `arm,gic-v3` `reg` | ACPI 6.6 §5.2.12.14-15; Linux bindings `arm,gic.yaml`, `arm,gic-v3.yaml`; BSA RB_GIC_01 | `gic::init` |
| Redistributor regions (GICv3) | MADT GICR structures, else each GICC `GICR Base Address` | `reg` entries after the distributor | ACPI 6.6 §5.2.12.17; binding `arm,gic-v3.yaml` | `GicV3::new` |
| This PE's redistributor (GICv3) | walk of the regions, `GICR_TYPER.Affinity_Value` = `MPIDR_EL1` affinity, `GICR_TYPER.Last` | same | GIC IHI 0069 | `GicV3::new` |
| Number of SPIs | `GICD_TYPER.ITLinesNumber` | same | IHI 0048B §4.3.2, IHI 0069 | both GIC drivers |
| SPI target (GICv2) | banked `GICD_ITARGETSR0` | same | IHI 0048B §4.3.12 | `GicV2::init` |
| CPUs, boot CPU listed | MADT GICC `Flags` Enabled, `MPIDR` | `/cpus/cpu*` `reg` | ACPI 6.6 §5.2.12.14; DTSpec §3.8; BBR §5 | `discover` |
| Timer interrupt and trigger | GTDT `Virtual EL1 Timer GSIV` (EL1) or `EL2 Timer GSIV` (EL2) and flags | `arm,armv8-timer` `virt` / `hyp-phys` | ACPI 6.6 §5.2.25; binding `timer/arm,arch_timer.yaml`; BSA RB_PPI_01 | `timer::init` |
| Timer frequency | `CNTFRQ_EL0` | same | ARM ARM D11; BSA RB_TIME_02 | `timer::init` |
| Console UART type, registers, interrupt | SPCR `Interface Type`, `Base Address`, `Global System Interrupt` | `/chosen` `stdout-path` | SPCR rev 2+, BBR §7.3.1.8; EBBR Table 2.7 | `hal::uart::init`, `uart_interrupt` |
| PSCI conduit | FADT `ARM_BOOT_ARCH` `PSCI_COMPLIANT`, `PSCI_USE_HVC`; the version from `PSCI_VERSION` | `/psci` `method`; same | ACPI 6.6 §5.2.9.4; binding `arm/psci.yaml`; PSCI DEN0022 | `hal::power` |
| Wall clock at boot | Limine "Date at Boot", else the epoch (an ACPI RTC is AML only) | Limine "Date at Boot", else `arm,pl031`, else the epoch | baseline §10 | `hal::clock::set_boot_time` |
| Block and input devices | PCIe functions with the virtio vendor ID (no AML: decision D4), see PCIe | `virtio,mmio` `reg` and `interrupts`, or PCIe functions | binding `virtio/mmio.yaml`; virtio 1.2 §4.1 | `drivers::virtio` |
| DMA coherence | IORT root complex Cache Coherent Attribute (DEN0049 Table 6); silence is non-coherent | `dma-coherent` on the host bridge or the `virtio,mmio` node | baseline §4, decision D14 | `hal::dma` through `drivers::virtio` |
| PCIe ECAM windows | MCFG entries (segment, base of bus 0, start and end bus) | `pci-host-ecam-generic` `reg`, `bus-range`, `linux,pci-domain` | PCI Firmware Specification 3.3 §4.1.2; binding `pci/host-generic-pci.yaml`; PCIe Base §7.2.2; BSA RPCI_IN_01 | `drivers::pcie::init`, `memory_init` (maps them) |
| MSI controllers and routes | MADT GIC ITS and GIC MSI frame structures; IORT root complex ID mappings (to an ITS group, through an SMMU if there is one) | `arm,gic-v3-its` and `arm,gic-v2m-frame` nodes; host bridge `msi-map` or `msi-parent` | Arm IORT DEN0049; ACPI 6.6 §5.2.12.16, §5.2.12.18; Linux `msi-map` binding; BSA DEN0094 | `gic::msi`, `hal::pcie::enable_interrupts` |
| PCIe host bridge windows | none: AML (decision D4) | `pci-host-ecam-generic` `ranges` | PCI bus binding §2.2.1 | BAR check in `drivers::pcie` |
| Exception level | `CurrentEL` | same | ARM ARM §C5.2.1 | timer choice, GICv3 `ICC_SRE_EL2`, PSCI |

## Bring-up order (`init`)

1. Log the machine (`print_machine`): which firmware described it, CPUs, GIC (with the redistributor form, ITS and MSI frames under ACPI), timer INTIDs, console, PSCI, RTC.
2. `Machine::init_interrupt_controller` turns the description into a `gic::Controller` and calls `gic::init` (refused with the driver's reason if, for example, no redistributor matches the boot CPU).
3. Register `timer_tick` (which calls `timer::handle_interrupt`) for the timer INTID, enable it at timer priority with its trigger, `timer::init(at_el2)`: CNTHP at EL2, CNTV at EL1.
4. `psci::version`: the first PSCI call, logged.
5. The boot time to `hal::clock::set_boot_time` (for `clock_gettime` and the vDSO).
6. When the console UART has an interrupt: register `uart_interrupt`, enable it, `uart::enable_receive_interrupt`; without one, `timer_tick` polls the UART on every tick.
7. `drivers::virtio::register_mmio` for every `virtio,mmio` node with an interrupt (devicetree only; under ACPI the kernel says there are none), with the node's `dma-coherent`.
8. `drivers::pcie::init`: every function behind the ECAM windows the firmware described (MCFG or `pci-host-ecam-generic`), logged with its BARs; a function with an unassigned BAR is refused (phase P4, [`../drivers/pcie/README.md`](../drivers/pcie/README.md)).
9. `gic::msi::init`: bring up the ITS (LPI tables, device, collection and command tables) or read the GICv2m frames' SPI ranges, only for what some enumerated PCIe function routes to (`Machine::msi_route`: IORT or MADT under ACPI, `msi-map` or `msi-parent` under a devicetree). Phase P5.
10. `exceptions_init`: install the vector table and unmask IRQs, then `drivers::pcie::run_selftests` (the MSI and MSI-X proof on QEMU's `edu` and virtio-rng, if present).

Disks and the keyboard come later: `kernel_main` calls `hal::disk::init` and `hal::keyboard::init` once the scheduler exists. Without a disk holding the Btrfs volume labelled `BAZZULTO`, `kernel_main` stops with `[storage] refused: no disk with a Btrfs volume labelled BAZZULTO on a supported controller` (baseline §11); under ACPI on QEMU this is where a boot with no virtio-pci disk ends (the `nodisk-*` configurations of the test matrix check it). `drivers::virtio::register_pci` runs right after the PCIe enumeration and finds the virtio functions.

The kernel command line may say `dma=noncoherent` (read in `kernel_main` before `init`): every device is then treated as non-coherent whatever the firmware says (`dma_is_coherent`, `pci_dma_coherent`).

## Who calls it, and what it calls

- Callers: `kernel_main` (`refuse`), `hal::platform` (`discover`, `for_each_device_region`, `init`), `hal::uart` (`console_uart`), `hal::power` (`psci_conduit`).
- Callees: `firmware::acpi`, `firmware::devicetree`, `arch::arm64::{cpu, gic, timer, psci, exceptions}`, `drivers::{uart, pl031, virtio, pcie, console}`, `hal::irq`, `hal::clock`.

## Contracts

- **Discover before mapping, map before touching.** Limine base revision 6 maps no device registers; `memory_init` maps exactly the regions `for_each_device_region` names, so no driver may touch a register the description does not list.
- **One description, never mixed.** With an RSDP the kernel reads ACPI and ignores a devicetree that is also present (baseline §1 rule 1).
- **ACPI tables only where the memory map says.** `describe_acpi`'s `map` accepts a table range only inside an ACPI reclaimable, ACPI NVS or reserved-mapped region of the Limine memory map (Limine base revision 4 guarantees every table is there, and the HHDM maps those regions), so a wrong pointer in a table is a refusal, not a fault.
- **Refusals stop the boot.** `refuse` prints on the UART (once it is known) and on the framebuffer, then waits in `wfi` with IRQs masked. Nothing is guessed.
- **Register before enabling.** A driver calls `hal::irq::set_handler` for its INTID before `hal::irq::enable`.
- **The description is read-only after `discover`** and borrows the devicetree blob (bootloader-reclaimable memory) or the ACPI tables (ACPI memory), neither of which the kernel reclaims.

## Files

| File | Role |
|---|---|
| `mod.rs` | `Machine`, `discover` (`describe_acpi`, `describe_devicetree`), `for_each_device_region`, `console_uart`, `psci_conduit`, `init`, `print_machine`, `refuse`. |

## Limitations

- Limitation: under ACPI no virtio-mmio device is found (QEMU describes them only in AML, decision D4); the regression suite runs on virtio-pci devices there, and the devicetree and virtio-mmio paths are test-matrix subsets (`dt-*`).
- Limitation: a devicetree `dma-coherent` is read on the node itself (the host bridge, the `virtio,mmio` node), not on its parents.
- Limitation: the 16550 path of the UART driver is checked against the binding and the data sheet only; no QEMU configuration of the test matrix has a 16550 console.
