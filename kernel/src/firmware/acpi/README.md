# ACPI reader

How the kernel learns the machine when the firmware describes it with ACPI tables (the Arm SBBR recipe, BBR DEN0044 §7).
Limine returns the address of the RSDP (Limine PROTOCOL.md "RSDP Feature"); this folder follows it to the tables Bazzulto needs and answers the same questions the [devicetree reader](../devicetree/README.md) answers: how many CPUs, which interrupt controller and where, which interrupts the Generic Timer raises, which UART is the console, and how to call PSCI.
It does not program any device: `kernel/src/platform/` takes the answers and brings the hardware up, and `docs/specs/arm-platform-baseline.md` says which answers are required and how a machine without them is refused.

Only static tables are read. The DSDT and SSDTs hold AML, bytecode that needs an interpreter; Bazzulto has none in release 1.1 (decision D4), so devices described only in AML are invisible. On QEMU `virt` that includes the virtio-mmio disks: under ACPI the kernel boots to the storage refusal until virtio-pci (phase P6).

Nothing here allocates or dereferences a pointer: the caller passes `map(physical, length)`, which returns a byte slice or `None`. The kernel's `map` (`platform::describe_acpi`) accepts only ranges inside the ACPI regions of the Limine memory map and reads them through the HHDM; the host tests' `map` reads a buffer. A table that points outside ACPI memory is therefore a refusal, not a fault, and the same code runs on the host against `tests/firmware/`.

Background: [ARCHITECTURE.md](../../../../ARCHITECTURE.md), [the Arm platform baseline](../../../../docs/specs/arm-platform-baseline.md) sections 1, 5, 6, 7, 9 and 13, [ADR 0011](../../../../docs/decisions/0011-generic-arm-platform-baseline.md), and the fixtures in [`tests/firmware/`](../../../../tests/firmware/README.md).
Sources: ACPI 6.6 (section numbers below), the Microsoft SPCR and DBG2 specifications, Arm BBR DEN0044 and BSA DEN0094.

## Start reading here

1. `tables.rs` header comment: the table tree and the 36-byte header; `xsdt_address` (the RSDP) and `Xsdt::find` / `require`, where every checksum is checked.
2. `machine.rs` `describe`: the order of the tables and what each contributes.
3. `madt.rs`: the interrupt controller structures, and `Redistributors`, which hides the two ways a GICv3's redistributors are described.
4. `fadt.rs`, `gtdt.rs`, `spcr.rs`, `mcfg.rs`: one table each, each with its field layout in the header comment.

```mermaid
flowchart LR
    L["Limine: RSDP address (HHDM)"] --> R["RSDP §5.2.5.3: revision 2, both checksums"]
    R --> X["XSDT §5.2.8: checksum, 64-bit entries"]
    X --> F["FACP §5.2.9: ARM_BOOT_ARCH"]
    X --> M["APIC §5.2.12: GICC, GICD, GICR, ITS, MSI frame"]
    X --> G["GTDT §5.2.25: timer GSIVs and flags"]
    X --> S["SPCR (optional): console UART"]
    X --> C["MCFG (optional): ECAM windows"]
    X --> O["IORT (optional): requester ID to ITS and DeviceID"]
    F --> D["MachineDescription"]
    M --> D
    G --> D
    S --> D
    C --> D
```

## What is read, and from where

| Fact | Table and field | Standard |
|---|---|---|
| The XSDT | RSDP `Signature`, `Checksum`, `Revision` (2 or later), `Length`, `XsdtAddress`, `Extended Checksum` | ACPI 6.6 §5.2.5.3; BBR §7.3.1.1 |
| The other tables | XSDT `Entry` array; each table's header `Signature`, `Length`, `Checksum` | ACPI 6.6 §5.2.6, §5.2.8; BBR §7.3.1.2 |
| PSCI present, conduit | FADT `ARM_BOOT_ARCH` bit 0 `PSCI_COMPLIANT`, bit 1 `PSCI_USE_HVC` (FADT 5.1 or later) | ACPI 6.6 §5.2.9, §5.2.9.4; BBR §7.3.1.3 |
| CPU count, boot CPU listed | MADT GICC (type 0xB) `Flags` bit 0 Enabled, `MPIDR` | ACPI 6.6 §5.2.12.14; BBR §5 |
| GIC version and distributor | MADT GICD (type 0xC) `GIC version`, `Physical Base Address`; exactly one | ACPI 6.6 §5.2.12.15; BSA RB_GIC_01 |
| GICv2 CPU interface | the boot CPU's GICC `Physical Base Address` | ACPI 6.6 §5.2.12.14 |
| GICv3 redistributors | MADT GICR (type 0xE) `Discovery Range Base Address` and `Length`; without any, each enabled GICC's `GICR Base Address` | ACPI 6.6 §5.2.12.17, §5.2.12.14 |
| GICv3 ITS (for P5) | MADT GIC ITS (type 0xF) `GIC ITS ID`, `Physical Base Address` | ACPI 6.6 §5.2.12.18 |
| GICv2m frames (for P5) | MADT GIC MSI Frame (type 0xD) `Physical Base Address`, `Flags` bit 0, `SPI Count`, `SPI Base` | ACPI 6.6 §5.2.12.16; BSA Appendix I |
| Timer interrupts | GTDT `Virtual EL1 Timer GSIV` and flags (EL1), `EL2 Timer GSIV` and flags (EL2); flags bit 0 edge, bit 1 polarity | ACPI 6.6 §5.2.25; BBR §7.3.1.6; BSA RB_PPI_01 |
| Console UART | SPCR `Interface Type`, `Base Address` (Generic Address Structure: address space, access size, address), `Interrupt Type` bit 3, `Global System Interrupt` | SPCR revision 2+; DBG2 Table 3; ACPI 6.6 §5.2.3.2; BBR §7.3.1.8 |
| PCIe ECAM windows | MCFG entries: `Base Address`, `PCI Segment Group Number`, `Start Bus Number`, `End Bus Number` (the window starts at `Base Address + Start << 20`) | PCI Firmware Specification 3.3 §4.1.2; PCIe Base §7.2.2; BBR §7.3.1.9 |
| Boot log | XSDT `OEMID`, FADT `Revision` and `FADT Minor Version` | ACPI 6.6 §5.2.6, §5.2.9 |

Sizes the tables do not give are architectural: the GICv2 distributor frame is 4 KiB and the CPU interface 8 KiB (GIC IHI 0048B §4.1), the GICv3 distributor 64 KiB and a redistributor's RD_base and SGI_base frames 128 KiB (IHI 0069), the PL011 register map 4 KiB (DDI 0183), a 16550 eight registers.

## Refusals

| Problem | Message |
|---|---|
| FADT, MADT or GTDT missing | `[acpi] refused: no <SIG> table (BBR DEN0044 §7.3.1)` |
| Bad checksum (RSDP, XSDT, or a table read) | `[acpi] refused: <SIG> checksum invalid (ACPI 6.6 §5.2)` |
| Wrong signature, `Length` outside the table, an MCFG whose length is not whole entries, whose End Bus is below its Start Bus, whose window overflows the address space or that shares buses or memory with another entry, RSDP revision before 2, `XsdtAddress` 0, an address outside ACPI memory, FADT before 5.1, GTDT before revision 2, a MADT structure whose `Length` is too short or runs past the table, two GICDs, a GICv2 without a CPU interface address, a GICv3 without redistributors | `[acpi] refused: <SIG> <what> (<citation>)` |
| No GICD | `[platform] refused: no GIC distributor described (BSA DEN0094 RB_GIC_01)` |
| `GIC version` 1 or 5 and up | `[platform] refused: GIC version <n> not supported (BSA DEN0094 RB_GIC_01)` |
| The boot CPU has no enabled GICC | `[platform] refused: boot CPU MPIDR <x> is not in the firmware CPU list (BBR DEN0044 §5)` |

A console problem is never a refusal, because a machine may boot with the framebuffer only (baseline §7): an unsupported SPCR interface type prints `[console] SPCR interface type 0x<t> not supported: no serial console (BSA DEN0094 RB_PER_05)` and an unusable SPCR (revision before 2, I/O address space, an access size the 16550 path does not know) `[console] SPCR <reason>: no serial console`.
A missing timer interrupt is refused by `platform::discover` for the timer the kernel needs, with the same message as on a devicetree.

## Who calls it, and what it calls

- Called by: `kernel/src/platform/mod.rs` (`discover` through `describe_acpi`, before `memory_init`; `init` and `print_machine` read the description), and the host tests in `userspace/libraries/bsl/bsl-tests/tests/acpi.rs`.
- Calls: nothing outside `core` and `../description.rs`.

## Contracts

- **ACPI first, never mixed.** When Limine returns an RSDP the devicetree is ignored, even if there is one (baseline §1 rule 1).
- **Check once, then trust.** `Table::new` cuts each table to its `Length`; `Madt::new` checks every structure's `Length` before any iterator walks them.
- **Every checksum of a table the kernel reads is checked.** Tables the kernel does not read (DSDT) are not.
- **Older tables are accepted when every field read exists in their revision**: QEMU's FADT is 6.3 and its SPCR revision 2 (baseline §13).
- **`GIC version` 0** ("not specified") is taken as a GICv3; the driver then checks `GICD_PIDR2.ArchRev` and refuses anything but 3 or 4 (baseline §5).
- **Polarity is read, not used.** The GIC programs only edge or level (`Trigger`).
- **The SPCR interrupt is level-triggered.** SPCR gives no trigger; the PL011 and the 16550 interrupt outputs are levels.

## Files

| File | Role |
|---|---|
| `mod.rs` | Module list. |
| `tables.rs` | Little-endian field reads, checksums, `Table`, the RSDP (`xsdt_address`), `Xsdt` (`find`, `require`), `Refusal`. |
| `fadt.rs` | `ARM_BOOT_ARCH`: PSCI and its conduit. |
| `iort.rs` | The IORT: nodes, ID mappings, `Iort::its_route` (root complex to ITS group, through SMMUs, to a DeviceID). Layout as a table in the header comment. |
| `madt.rs` | GICC, GICD, GICR, GIC ITS and GIC MSI frame structures; `Redistributors`. |
| `gtdt.rs` | The EL1 virtual and EL2 physical timer interrupts. |
| `spcr.rs` | The console UART: PL011, Arm Generic UART or 16550. |
| `mcfg.rs` | The ECAM windows (`Mcfg`, `EcamWindow`), each entry checked once. |
| `machine.rs` | `describe` and `MachineDescription`; `for_each_device_region`. |

## Limitations

- Limitation: no AML, so nothing described only in the DSDT or an SSDT is found: virtio-mmio devices, an ACPI RTC, PCIe `_TRA` offsets and `_CCA` (decision D4; baseline "Risks"). DMA coherence of PCIe functions comes from the IORT root complex instead (`Iort::root_complex_coherent`, `MachineDescription::pci_dma_coherent`); no IORT means non-coherent.
- Limitation: the PPTT is not read (topology, not needed while one CPU runs).
- Limitation: the GTDT's memory-mapped timers and watchdogs (platform timer structures) are not read; the kernel uses the PE timers only.
- Limitation: the Raspberry Pi 4 tables are firmware templates; no `acpidump` of a machine other than QEMU is in `tests/firmware/` yet (README "Wanted").
