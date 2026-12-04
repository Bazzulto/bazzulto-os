# Arm platform baseline

This spec is the contract between Bazzulto and the machine it boots on. It
says, area by area, what the Arm generic platform standards guarantee, what
they leave optional, what Bazzulto **requires** (and refuses to boot without),
what it **supports** as optional variants, and what it **never assumes**. It is
the "baseline" that [ADR 0011](../decisions/0011-generic-arm-platform-baseline.md)
asks for: a machine is a valid Bazzulto target when it meets this document, not
when it looks like QEMU `virt`.

Start reading at `kernel/src/main.rs` `kernel_main` and the Limine requests above it, where the kernel asks Limine for the
firmware handoff (`DEVICE_TREE_BLOB_REQUEST`, `MEMMAP_REQUEST`,
`FRAMEBUFFER_REQUEST`), and at `kernel/src/hal/README.md`, the layer every
discovered value must go through. The rules marked "owner decision" were taken on
2026-12-01 and are recorded in [release 1.1](../releases/1.1.md). Implemented
so far (release 1.1 phases P2 to P7, bz-i35.2 to bz-i35.7): both paths of
section 1, ACPI first (RSDP, XSDT, FADT, MADT, GTDT and SPCR, section 13)
and the devicetree without ACPI; Limine base revision 6 with EL1 and EL2
entry (section 2); the GIC (GICv2, GICv3 with redistributors from MADT GICR
or GICC structures), timer, console UART, PSCI and wall clock from either
description (sections 3, 5, 6, 7, 9, 10); virtio-mmio storage on a
devicetree and virtio 1.x (PCIe) storage and keyboard on both (sections 11, 12;
phase P6, bz-i35.6), with DMA cache maintenance unless the firmware says a
device is coherent (section 4); PCIe enumeration through ECAM from the MCFG or a
`pci-host-ecam-generic` node (section 8); MSI and MSI-X through a GICv3 ITS (DeviceID
from the IORT or `msi-map`) or a GICv2m frame (section 5, release 1.1 phase P5, bz-i35.5); NVMe controllers (class 01h/08h/02h) with
logical blocks of 512 to 4096 bytes on every disk driver (section 11, phase P7, bz-i35.7). Not implemented yet: the
other drivers behind PCIe (AHCI, xHCI: P8 and P9); [Current debt](#current-debt-against-this-baseline)
lists what still breaks a rule.

## Sources

Every rule below cites one of these documents. Versions are the ones read for
this spec (2026-12-01).

| Short name | Document | Version read | Where |
|---|---|---|---|
| BSA | Arm Base System Architecture, DEN0094 | 1.2 (DEN0094E, 2025) | Arm document service; copy read from the kib.kiev.ua mirror of Arm PDFs |
| VBSA | Arm Virtual Base System Architecture, DEN0150 | 1.0 (2025) | same mirror |
| BBR | Arm Base Boot Requirements, DEN0044 | 2.2, Issue I (DEN0044_0202_I_en, 2025) | documentation-service.arm.com/static/68512137d12d1a1df64f239d |
| EBBR | Embedded Base Boot Requirements | 2.4.0 (11 March 2026) | arm-software.github.io/ebbr, tag `v2.4.0` |
| SR FAQ | Arm SystemReady FAQ | 3.4 (107981_0304_01_en) | documentation-service.arm.com/static/68f78cde587fd957f5f00584 |
| PSCI | Arm Power State Coordination Interface, DEN0022 | PSCI 1.2, Issue E (March 2023) | documentation-service.arm.com/static/640f584656ea36189d4e94a4 |
| IORT | IO Remapping Table, DEN0049 | E.f (April 2024) | documentation-service.arm.com/static/664381bb38084307512b9c43 |
| ACPI | Advanced Configuration and Power Interface | 6.6 (May 2025), the version BBR §7.1 requires | uefi.org (section numbers as cited by BBR; field layouts checked against ACPICA `actbl*.h`) |
| SPCR | Serial Port Console Redirection Table (Microsoft) | table revision 4, document 1.10 (May 2023) | learn.microsoft.com, "Serial Port Console Redirection Table" |
| DBG2 | Debug Port Table 2 (Microsoft), Table 3 "Serial Port Subtypes" | as linked from SPCR | learn.microsoft.com |
| DTSpec | Devicetree Specification | v0.4 | github.com/devicetree-org/devicetree-specification, tag `v0.4` |
| Linux bindings | `Documentation/devicetree/bindings/` | Linux v7.3 | the bindings BBR/EBBR defer to through DTSpec |
| Limine | Limine Boot Protocol, `PROTOCOL.md` | trunk, 2026-12-01 (base revisions 0 to 6) | codeberg.org/Limine/limine-protocol |
| ARM ARM | Arm Architecture Reference Manual for A-profile, DDI 0487 | as cited elsewhere in the kernel | developer.arm.com |

What the standards are, in one line each:

- **BSA** says what *hardware* a generic Arm system has (processor features,
  interrupt controller, timer, UART, PCIe rules).
- **BBR** says what *firmware* hands to the OS: UEFI, PSCI, and either ACPI
  (the **SBBR** recipe, servers and PCs) or a devicetree (the **EBBR** recipe,
  embedded boards).
- **SystemReady** certifies machines that meet both: the *SystemReady band*
  requires BSA (or VBSA for a virtual machine) plus SBBR; the *SystemReady
  Devicetree band* requires EBBR (SR FAQ §3.7).

## Terms

- **PE (processing element)**: a CPU core as the Arm specifications name it.
- **MPIDR**: the Multiprocessor Affinity Register, the hardware id of a PE
  (ARM ARM `MPIDR_EL1`). Firmware tables name PEs by MPIDR.
- **GIC**: Generic Interrupt Controller. **GICD** is its distributor, **GICC**
  the GICv2 CPU interface, **GICR** the GICv3 redistributor, **ITS** the GICv3
  Interrupt Translation Service, **GICv2m** an MSI frame for GICv2 (BSA
  Appendix I).
- **SGI / PPI / SPI / LPI**: interrupt classes of the GIC: software generated
  (INTID 0-15), private per PE (16-31), shared (32-1019), and message based
  locality-specific (8192 and up, GICv3 only).
- **GSIV**: Global System Interrupt Vector, the interrupt number ACPI tables
  use. On Arm a GSIV is the GIC INTID.
- **ECAM**: PCI Express Enhanced Configuration Access Mechanism, the
  memory-mapped window for PCIe configuration space (BSA Appendix E.1).
- **MSI / MSI-X**: Message Signaled Interrupts: a PCIe device raises an
  interrupt by writing to a GIC register.
- **Conduit**: the instruction that calls firmware, `SMC` (to EL3) or `HVC`
  (to a hypervisor at EL2) (PSCI §5).
- **AML**: ACPI Machine Language, the bytecode inside the DSDT and SSDT
  tables. Bazzulto does not interpret it (see [Firmware tables](#13-firmware-tables)).
- **HHDM**: Limine's higher half direct map of physical memory.

## How to read each area

Each area below has the same five parts:

1. **Standard requires**: what a conforming machine always has, with the rule id.
2. **Standard leaves open**: what is optional or IMPLEMENTATION DEFINED.
3. **Bazzulto requires**: what the kernel refuses to boot without, and the
   exact refusal message.
4. **Bazzulto supports**: the optional variants the kernel handles.
5. **Bazzulto never assumes**: values that must be read from the machine.

Every refusal message has the form

```text
[platform] refused: <what is missing or unsupported> (<citation>)
```

and is printed on every console the kernel already has when the check runs
(the Limine framebuffer first, the UART once it is discovered). After a
refusal the boot CPU stops in a `wfi` loop; nothing is guessed.

## 1. Discovery: where every value comes from

The firmware describes the machine in exactly one of two languages. BBR §6.4.3
makes ACPI mandatory for SBBR and allows a devicetree only as a "minimal
Devicetree" without "any platform hardware description". EBBR §2.4 requires
"one, but not both" of ACPI and a devicetree. Bazzulto therefore picks one
description at boot and never mixes them.

```mermaid
flowchart TD
    entry["kernel_main: Limine responses"] --> rsdp{"RSDP response?"}
    rsdp -- yes --> checkacpi{"RSDP rev >= 2, XSDT valid, checksums ok?"}
    checkacpi -- yes --> acpi["ACPI path: FADT, MADT, GTDT, SPCR, MCFG, IORT"]
    checkacpi -- no --> refuseacpi["refuse: broken ACPI"]
    rsdp -- no --> dtb{"DTB response?"}
    dtb -- yes --> checkdt{"magic, version >= 17, /cpus, GIC, timer?"}
    checkdt -- yes --> dt["Devicetree path: /cpus, GIC, timer, psci, stdout-path, pcie"]
    checkdt -- no --> refusedt["refuse: incomplete devicetree"]
    dtb -- no --> refusenone["refuse: no firmware description"]
    acpi --> hal["HAL: one machine description"]
    dt --> hal
```

`kernel_main` (`kernel/src/main.rs`) asks Limine for both responses; `platform::discover` (`kernel/src/platform/mod.rs`) takes this decision. The ACPI path is `kernel/src/firmware/acpi/` (`tables::xsdt_address` checks the RSDP, `Xsdt::find` each table and its checksum, `machine::describe` the FADT, MADT, GTDT and SPCR); it reads a table only inside the ACPI regions of the Limine memory map. The devicetree path is `kernel/src/firmware/devicetree/` (`Fdt::new` checks the header, `machine::describe` the nodes). Both produce the values of `kernel/src/firmware/description.rs`, so nothing after discovery depends on the path.

Rules:

1. **ACPI first.** If Limine returns an RSDP (Limine "RSDP Feature"), the
   kernel uses ACPI and ignores the devicetree completely, even if one is also
   present. Reason: under SBBR a devicetree, when present, carries no hardware
   description (BBR §6.4.3).
2. **Devicetree second.** Without an RSDP, the kernel uses the DTB from the
   Limine "Device Tree Blob Feature" (taken from the UEFI configuration table,
   as EBBR §2.4 provides it).
3. **Otherwise refuse:**
   `[platform] refused: firmware gave neither ACPI nor a devicetree (BBR DEN0044 §6.4.3, EBBR §2.4)`.
4. **Memory comes from neither.** RAM always comes from the Limine memory map,
   which is the UEFI memory map (BBR §6.4.1). Limine removes `memory@` nodes
   from the DTB and says to ignore `/chosen` (Limine "Device Tree Blob
   Feature" notes).
5. **The device itself is the last word.** Where a device can describe itself
   (PCIe configuration space, GIC `TYPER` registers, `CNTFRQ_EL0`, NVMe
   `IDENTIFY`), the kernel reads it there and uses the table only to find the
   device.

## 2. Boot firmware and handoff

**Standard requires.** UEFI 2.11 with the AArch64 bindings (BBR §6.1). The
firmware boots at EL2 on physical systems (BBR §6.3.1.1); a guest may boot at
EL1 (BBR §6.3.1.2). All RAM in the UEFI memory map is identity-mapped and
write-back during boot services (BBR §6.4.1). PSCI is present (BBR §4).

**Standard leaves open.** Whether the OS is entered at EL1 or EL2 (EBBR
§2.3.1). Whether runtime services beyond the mandatory ones work.

**Bazzulto requires.** UEFI boot through Limine with **Limine base revision
6**. The kernel's base revision tag asks for 6 and the kernel checks that the
bootloader honoured it (`LIMINE_BASE_REVISION_SUPPORTED`); otherwise
`[platform] refused: bootloader does not support Limine base revision 6 (Limine "Base Revisions")`.
The kernel is entered in AArch64, little-endian, with a 4 KiB translation
granule (Limine "Machine State at Entry", aarch64). Without a Limine memory map response:
`[platform] refused: no memory map from the bootloader (Limine Memory Map Feature, BBR DEN0044 §6.4.1)`.

**Bazzulto supports.** Entry at EL1 and entry at EL2 with FEAT_VHE, both as
first-class cases: Limine base revision 6 enters the kernel at EL2 whenever
the bootloader runs at EL2 and the PE has VHE, which BBR §6.3.1.1 makes the
normal case on physical machines (Limine: "the executable is entered at EL2 with VHE
enabled" when the bootloader runs at EL2 and VHE exists). At EL2 with VHE the
`*_EL1` register names reach the EL2 registers (`HCR_EL2.{E2H,TGE}` = 1), so
the kernel code is the same; the timer choice differs (see
[Generic Timer](#6-generic-timer)).

**Bazzulto never assumes.** The exception level: it reads `CurrentEL`. That
FP/SIMD is enabled: with base revision 6 `CPACR_EL1` is 0 at entry and the
kernel enables FP/SIMD before the first FP or SIMD instruction (Limine, base
revision 6). Any UEFI runtime service: Limine exits boot services and does not
call `SetVirtualAddressMap`, so reset, shutdown and time use PSCI and the
Limine boot time instead (sections [9](#9-power-reset-and-cpu-bring-up) and
[10](#10-wall-clock-rtc)).

Why base revision 6 (owner decision, 2026-12-01): revisions 0 to 5 are
deprecated by Limine; revision 4 and later guarantee that every ACPI table is
mapped in the HHDM and that `MAIR_EL1.Attr1` holds the framebuffer's correct
memory type (Limine, "Base Revision 4"); revision 6 defines the full register
state at entry, EL2 included.

## 3. Processing elements (CPUs)

**Standard requires.** All PEs Armv8-A or Armv9-A, architecturally symmetric
(BSA RB_PE_01), with FP and Advanced SIMD (RB_PE_03), 4 KiB stage 1 granules
(RB_PE_04), coherent in one Inner Shareable domain (RB_PE_05), little-endian
(RB_PE_07), EL1 and EL0 in AArch64 (RB_PE_08), CRC32 (RB_PE_13). At most 8 PEs
with GICv2 and up to 2^28 with GICv3 (RB_PE_02).

**Standard leaves open.** The number of PEs and their MPIDR values. SVE (RB_PE_14).
Large System Extensions (FEAT_LSE) are only a *future* requirement in BSA 1.2
(§3.3.4, RB_PE_25). EL2 and EL3 presence for the OS (RB_PE_18, RB_PE_23 apply
to hypervisor and secure use).

**Bazzulto requires.** A readable PE list: in ACPI, MADT GICC structures
(type 0xB) with valid MPIDR entries (BBR §5); in a devicetree, `/cpus/cpu*`
nodes with `reg` (DTSpec §3.8). The boot PE must appear in the list:
`[platform] refused: boot CPU MPIDR <x> is not in the firmware CPU list (BBR DEN0044 §5)`.

**Bazzulto supports.** Any number of PEs and any MPIDR layout (the Arm FVP
fixture uses `cpu@0` to `cpu@10300`). In 1.1 only the boot PE runs; the
others stay powered off (section [9](#9-power-reset-and-cpu-bring-up)).

**Bazzulto never assumes.** Core count; contiguous or zero-based MPIDRs; the
physical address size (read `ID_AA64MMFR0_EL1.PARange`, BSA RB_SMMU_06); LSE
atomics, SVE, PAuth or any feature not in BSA §3.3.1 (the kernel and
userspace are built without `+lse`); the counter frequency (section 6).

## 4. Memory map and memory attributes

**Standard requires.** No fixed memory map: "There must be no dependence on
memory or peripherals being located at certain physical locations" (BSA §3.4.1,
IFFCQD). Unpopulated addresses respond with an abort or error in finite time
(RB_MEM_01, RB_MEM_02). The UEFI memory map lists all RAM and the memory used
for boot; RAM defaults to `EFI_MEMORY_WB` (BBR §6.4.1). DMA from devices uses
write-back cacheable or non-cacheable or device attributes (BSA RB_PER_09);
I/O-coherent DMA is Inner Write-Back, Inner Shareable (RB_PER_10). PCIe memory
space can be mapped as Device or Normal Non-cacheable (BSA RPCI_MM_01,
RPCI_MM_02).

**Standard leaves open.** Where RAM and devices are, how much RAM there is,
whether RAM is contiguous, whether a device's DMA is cache-coherent (ACPI
`_CCA`, ACPI §6.2.18; IORT memory access properties, IORT Table 6;
devicetree `dma-coherent`, DTSpec §2.3).

**Bazzulto requires.** At least one usable region in the Limine memory map
large enough for the kernel heap and the first process; otherwise
`[platform] refused: not enough usable RAM (<n> MiB found)` (a Bazzulto limit,
not a standard rule).

**Bazzulto supports.** Any number of usable regions anywhere in the physical
address space the PE reports.

**Bazzulto never assumes.** A RAM base (`0x40000000` is QEMU's, not Arm's), a
RAM size, that RAM is below 4 GiB, that MMIO is below 4 GiB, or that a
device's DMA is coherent. Device registers are mapped Device-nGnRE; PCIe BARs
are mapped Device-nGnRE (RPCI_MM_01). A DMA buffer is treated as
**non-coherent** (cleaned before the device reads, invalidated after the
device writes) unless the firmware says the device is coherent (owner
decision, 2026-12-01): IORT root
complex or named component "Memory access properties" CCA = 1 (IORT Table 6)
on ACPI, or `dma-coherent` on the device or its bus on a devicetree. GIC and
SMMU tables are never placed in PCIe memory (BSA §3.4.1, IWRTGF).

## 5. Interrupt controller

**Standard requires.** One of: GICv2, GICv2 with GICv2m, GICv3 or later (BSA
RB_GIC_01), in the valid combinations of BSA Table 2:

| GIC | Max PEs | PCIe MSI |
|---|---|---|
| v2 | 8 | no PCIe support |
| v2 + v2m | 8 | MSI(-X) to SPI (Appendix I) |
| v3 without ITS | 2^28 | valid only with no PCIe |
| v3 + ITS | 2^28 | full MSI(-X) support |

GICv3 with GICv2m frames and no ITS is permitted but "not recommended" (BSA
IFQFPG). A GICv3 must support two Security states (RB_GIC_04); at least 8
Non-secure SGIs, INTIDs 0-7 (RB_GIC_05). The UART interrupt is an SPI (BSA
RB_PER_06).

**Standard leaves open.** Base addresses, the number of SPIs, the number and
layout of redistributors, the SPI range of each GICv2m frame, the ITS DeviceID
of each PCIe requester (IORT Table 17 "Root Complex Node" and its ID mappings, Table 4),
and the PPI number of each per-PE interrupt (BSA §3.6, IQKQRP: the INTIDs in
Table 3 are only "recommended").

**Bazzulto requires.**

- ACPI: one MADT GICD structure (type 0xC) with `GIC version` 2, 3 or 4, and
  one GICC structure (type 0xB) per PE. GICv3/v4 redistributors come from GICR
  structures (type 0xE) or, when there are none, from the `GICR Base Address`
  of each GICC (ACPI §5.2.12; both forms appear in the QEMU fixtures).
- Devicetree: an interrupt controller node compatible with `arm,gic-400`,
  `arm,cortex-a15-gic` (GICv2) or `arm,gic-v3` (Linux bindings
  `interrupt-controller/arm,gic.yaml`, `arm,gic-v3.yaml`).
- Refusals:
  `[platform] refused: no GIC distributor described (BSA DEN0094 RB_GIC_01)` and
  `[platform] refused: GIC version <n> not supported (BSA DEN0094 RB_GIC_01)`
  for version 1, 5 or a reserved value. A MADT `GIC version` of 0 means "not
  specified"; the kernel then reads `GICD_PIDR2.ArchRev` (defined for GICv3
  and later in GIC IHI 0069) and refuses as above if that is not 3 or 4.

**Bazzulto supports.** GICv2; GICv3 and GICv4 through the GICv3 interface;
Non-secure Group 1 interrupts only. MSI targets, in this order of preference:
an ITS (MADT type 0xF, or `arm,gic-v3-its`) with the DeviceID taken from the
IORT root complex ID mappings (IORT Table 4, Table 17) or the devicetree
`msi-map`; otherwise a GICv2m frame (MADT type 0xD, or `arm,gic-v2m-frame`)
with the SPI base and count from the MADT frame when its flag bit 0 is set,
else from the frame's `MSI_TYPER` register (BSA Appendix I.9.1), or from
`arm,msi-base-spi` / `arm,msi-num-spis`.

**Bazzulto never assumes.** Any GIC address (QEMU's `0x08000000` is a fixture
value); the number of SPIs (read `GICD_TYPER.ITLinesNumber`); the
redistributor stride (walk `GICR_TYPER.Last`); that an ITS exists; that
RequesterID equals DeviceID; any PPI or SPI number (every one comes from a
table); edge or level for an SPI (from the describing table or interrupt
cells). The GIC has no polarity control, so the polarity bits of GTDT and
devicetree flags are read and checked but not programmed. Without an MSI
target for a function the kernel gives that function no interrupts and says
`[msi] <ssss:bb:dd.f>: <reason>: device refused`, for example `the firmware names
no MSI controller for this function (IORT or msi-map; ADR 0011)`. (The earlier
wording, one `[pcie] no MSI controller ...: PCIe devices disabled` line for the
whole machine, became per function because the route depends on the function's
requester ID.)

As implemented (P5): an ITS is brought up only if some enumerated function
routes to it, with a flat device table sized for the largest DeviceID in use,
one collection (the boot PE), `GITS_BASER` page size negotiated 64 KiB, 16 KiB,
then 4 KiB, and the redistributor's LPI tables for 14 INTID bits
(`GICD_TYPER.IDbits` must offer them). Tables and queue are programmed Inner
Shareable write-back; hardware that reads back non-shareable is refused
(cache maintenance is not implemented). A GICv2m frame hands out SPIs in
aligned runs. Multiple-message MSI, MSI-X and per-vector masking are supported;
INTx never. ITS fields and bit positions follow GIC IHI 0069 (section numbers
not cited: not verified) and match Linux `irq-gic-v3-its.c`.

## 6. Generic Timer

**Standard requires.** The Generic Timer system counter (BSA RB_TIME_01), at
least 10 MHz (RB_TIME_02), no roll-over within 10 years (RB_TIME_03), 56 to 64
bits wide (RB_TIME_04). Both EL1 timers are mapped to PPIs (RB_PPI_01);
recommended INTIDs 30 (CNTP, Non-secure physical) and 27 (CNTV, virtual). A
virtual environment provides both the virtual and the physical counter
(VBSA RV_L1TM_01). ACPI describes the timers in the GTDT (BBR §7.3.1.6; ACPI
§5.2.25); a devicetree in an `arm,armv8-timer` node whose `interrupts` are,
in order, secure physical (optional), non-secure physical, virtual, EL2
physical, EL2 virtual, or are named by `interrupt-names` `sec-phys`, `phys`,
`virt`, `hyp-phys`, `hyp-virt` (Linux binding `timer/arm,arch_timer.yaml`).

**Standard leaves open.** The counter frequency above 10 MHz, the PPI
numbers, trigger and polarity, and whether the timers are always on (GTDT flag
bit 2).

**Bazzulto requires.** A timer interrupt for the timer it uses:

| Kernel runs at | Timer used | Register names | Interrupt from |
|---|---|---|---|
| EL1 | EL1 virtual timer (CNTV) | `CNTV_CTL_EL0`, `CNTV_CVAL_EL0`, `CNTVCT_EL0` | GTDT `Virtual EL1 Timer GSIV`; DT `virt` |
| EL2 with VHE | EL2 physical timer (CNTHP), reached through the `CNTP_*_EL0` names under `HCR_EL2.E2H` | `CNTP_CTL_EL0`, `CNTP_CVAL_EL0`, `CNTPCT_EL0` | GTDT `Non-Secure EL2 Timer GSIV`; DT `hyp-phys` |

This choice is an owner decision of 2026-12-01. The EL1 virtual timer is
chosen because a hypervisor passes it through
without trapping, which is why VBSA requires the virtual counter; at EL2 the
EL2 physical timer is chosen because the GTDT `Virtual EL2 Timer` field
exists only from GTDT revision 3 and is 0 in the QEMU fixture. If the needed
interrupt is missing or 0:
`[platform] refused: no interrupt for the <name> timer (BSA DEN0094 RB_PPI_01)`.
If `CNTFRQ_EL0` reads 0:
`[platform] refused: CNTFRQ_EL0 is 0, firmware did not program the counter frequency (BSA DEN0094 RB_TIME_02)`.

**Bazzulto supports.** Any frequency; level or edge PPIs as described.

**Bazzulto never assumes.** INTID 27, 30 or 26; a counter frequency (it is
read from `CNTFRQ_EL0` and differs between machines and QEMU versions); that
the memory-mapped timer (`CNTBaseN`) exists (it is required only without always-on PE timers, BSA RB_TIME_06).

## 7. Console UART

**Standard requires.** Nothing unconditionally: a UART is only "recommended"
(BSA IFPJBF). When the OS can enumerate a UART as console, it is either the
Arm Generic UART (BSA Appendix B, a register subset of PL011 r1p5) or a fully
16550-compatible UART (BSA RB_PER_05), its interrupt is an SPI (RB_PER_06),
and it is Non-secure (RB_PER_07). On ACPI the console is described by SPCR,
which is present only "when serial console redirection is present and
enabled", revision 2 or later (BBR §7.3.1.8), with the interface types:

| UART | SPCR / DBG2 subtype | DSDT `_HID` |
|---|---|---|
| 16550 compatible | 0x01 (existing OSes), 0x12 (future OSes) | IMPLEMENTATION DEFINED |
| PL011 | 0x03 | `ARMH0011` |
| Arm Generic UART | 0x0E | `ARMH0011` or `ARMHB000` |

(BBR §7.3.1.8 table; subtype values in DBG2 Table 3.) On a devicetree the
console is `/chosen/stdout-path`, which EBBR requires (EBBR Table 2.7).

**Standard leaves open.** Whether there is a UART at all, its type, address,
interrupt, clock, baud rate, and register access width (SPCR `Base Address`
is a Generic Address Structure with an access size).

**Bazzulto requires.** Nothing: a machine without a console UART boots with
the framebuffer console only. A machine with neither a framebuffer nor a
supported UART boots silently, since there is no place to print a refusal.

**Bazzulto supports.**

- ACPI SPCR revision 2 or later with Interface Type 0x03 (PL011), 0x0E (Arm
  Generic UART) or 0x0D (the deprecated Generic UART variant with 32-bit
  accesses only, DBG2 Table 3), used
  through the BSA Appendix B register subset only: `UARTDR`, `UARTRSR/ECR`,
  `UARTFR`, `UARTIMSC`, `UARTRIS`, `UARTMIS`, `UARTICR`.
- 16550 (owner decision, 2026-12-01: both UART families of BSA RB_PER_05
  are supported): SPCR Interface Type 0x00, 0x01 or 0x12; devicetree `ns16550a` with
  `reg-shift` and `reg-io-width` (Linux binding `serial/8250.yaml`).
- Devicetree `arm,pl011` (`serial/pl011.yaml`) and `arm,sbsa-uart`
  (`serial/arm,sbsa-uart.yaml`).
- The interrupt from SPCR `Global System Interrupt` when `Interrupt Type`
  bit 3 (Arm GIC) is set; polled operation when `Interrupt Type` is 0
  (SPCR revision 4 allows it).

Any other type (for example 0x10, the BCM2835 mini UART of the Raspberry Pi 4
fixture) is not used, and the kernel says
`[console] SPCR interface type 0x<t> not supported: no serial console (BSA DEN0094 RB_PER_05)`.

**Bazzulto never assumes.** A UART address or interrupt; a UART clock; a baud
rate. The kernel **never writes** the baud rate divisors (`UARTIBRD`,
`UARTFBRD`) or `UARTLCR_H`: the Generic UART does not have them (BSA Appendix
B: "This specification does not describe registers that are needed to
configure the UART"), and SPCR's Configured Baud Rate 0 means "as is".
Firmware has configured the line; the kernel only moves bytes.

## 8. PCI Express

**Standard requires.** When PCIe exists: configuration space through ECAM
(BSA RPCI_IN_01), usable with no OS-visible programming after boot (RPCI_IN_02),
all devices behind one host bridge in one ECAM region (RPCI_IN_03). Devices
that generate interrupts support MSI or MSI-X (RPCI_MSI_1). Legacy INTx is
converted to level SPIs (RPCI_LI_01 to RPCI_LI_03). ACPI describes ECAM in
the MCFG, which is required if PCIe is supported (BBR §7.3.1.9; PCI Firmware
Specification 3.3 §4.1.2). UEFI firmware assigns resources and reports
"resources produced by the PCI(e) root bridge" (BBR §6.3.5).

**Standard leaves open.** Number and base of ECAM regions and segments (BSA
IKRTMM), bus ranges, MMIO windows, whether a fixed CPU-to-PCI address offset
is used for 32-bit BARs (BSA RPCI_MM_04 method 2, described by ACPI `_TRA`,
BBR §7.5.5.2), whether there is an SMMU.

**Bazzulto requires.** Nothing: PCIe is optional. Without MCFG (ACPI) or a
`pci-host-ecam-generic` node (devicetree, Linux binding
`pci/host-generic-pci.yaml`) the kernel runs without PCIe.

**Bazzulto supports.** Every MCFG entry (segment, ECAM base, start and end
bus) and every ECAM host node (`reg`, `bus-range`, `ranges`, `msi-map` or
`msi-parent`). Enumeration of every bus in range, ARI included (BSA IYLNHP).
MSI-X, then MSI (section [5](#5-interrupt-controller)). BARs exactly as
firmware assigned them.

**Bazzulto never assumes.** A segment count, an ECAM base, that bus 0 is the
only root, that the CPU address of a BAR equals its PCI bus address beyond
what the description says. Specifically:

- The kernel does not reassign BARs or bridge windows. A device whose BAR is
  unassigned (0) is skipped with
  `[pcie] <ssss:bb:dd.f>: BAR <n> not assigned by firmware: device skipped (BBR DEN0044 §6.3.5)`;
  a BAR outside every `ranges` window of its devicetree host bridge with
  `[pcie] <ssss:bb:dd.f>: BAR <n> is outside the host bridge windows: device skipped (BBR DEN0044 §6.3.5)`.
  A device whose BARs are placed but whose memory or I/O decode is off is
  kept (UEFI enables decode only for the devices it used): the driver that
  uses the device sets the Command bits itself. Phase P4 first wrote that such
  a device is skipped; the decode check moved to the drivers because it
  refused devices the firmware had placed correctly.
- Enumeration reads every bus of every window, not only the buses behind the
  root bus's bridges (several root buses may share a window, QEMU's
  `pxb-pcie`), and follows ARI function chains (`drivers/pcie`).
- The kernel never uses INTx: on ACPI the INTx routing is in AML (`_PRT`),
  which Bazzulto does not interpret.
- Limitation: on ACPI the `_TRA` translation offset lives in AML, so a host
  bridge that uses BSA RPCI_MM_04 method 2 is not detected; the kernel treats
  BAR values as CPU physical addresses. This holds on every fixture machine.

## 9. Power, reset and CPU bring-up

**Standard requires.** PSCI and SMCCC (BBR §4); PSCI 1.2 compliance, where
PSCI_VERSION, CPU_SUSPEND, CPU_OFF, CPU_ON, AFFINITY_INFO, SYSTEM_OFF,
SYSTEM_RESET and PSCI_FEATURES are mandatory (BBR §4.2; PSCI §6.9 Table 17).
Secondary PEs started by firmware are put off with CPU_OFF before the OS is
entered (BBR §5). ACPI states PSCI and its conduit in the FADT
`ARM_BOOT_ARCH` flags (BBR §7.3.1.3; ACPI §5.2.9.4): bit 0 `PSCI_COMPLIANT`,
bit 1 `PSCI_USE_HVC` (HVC instead of SMC). A devicetree has a `/psci` node
with `method` = `"smc"` or `"hvc"` (Linux binding `arm/psci.yaml`). EBBR
recommends PSCI 1.0 or later (EBBR §3.2.1).

**Standard leaves open.** The conduit; the PSCI version above the minimum;
the optional functions (SYSTEM_RESET2, SYSTEM_SUSPEND, ...). Machines without
EL3 may lack PSCI and use the ACPI parking protocol (MADT GICC `Parked
Address`, BBR §7.3.1.5) or a devicetree `spin-table` (the Raspberry Pi 4 DTB
fixture). EBBR 2.3.0 deprecated spin tables for AArch64.

**Bazzulto requires.** Nothing to boot on one PE. PSCI is needed to power off
and reboot; without it `poweroff` and `reboot` print
`[power] no PSCI: cannot power off or reset; halting (BBR DEN0044 §4)` and the
CPU halts.

**Bazzulto supports.** PSCI 0.2 or later, through the conduit the firmware
names; the version is read with PSCI_VERSION before any other call.
Poweroff is SYSTEM_OFF and reboot is SYSTEM_RESET; BBR §6.5.4 lets the OS
call PSCI directly instead of UEFI `ResetSystem`.

**Bazzulto never assumes.** The conduit (QEMU uses HVC by default and SMC
with `virtualization=on`; the Raspberry Pi 4 ACPI fixture uses SMC). In 1.1
the secondary PEs stay **off**, exactly as firmware hands them over (BBR §5):
the kernel does not call CPU_ON and does not use the Limine MP feature,
because that feature starts every PE and leaves it spinning in bootloader
memory (owner decision, 2026-12-01; removing the MP request is phase P2 of
[release 1.1](../releases/1.1.md)). Starting PEs belongs to the SMP milestone
(roadmap v1.3) and will use PSCI CPU_ON only.

## 10. Wall clock (RTC)

**Standard requires.** BSA defines no real-time clock device. SBBR systems
expose the RTC through UEFI runtime `GetTime()` and `SetTime()` (BBR §6.5.3);
EBBR systems with an RTC support them at least before `ExitBootServices()`
(EBBR §2.7.1.1). An ACPI Time and Alarm device, if present, uses the same RTC
(BBR §7.6.2) but is an AML object.

**Standard leaves open.** Whether there is an RTC at all (EBBR), and which
device it is.

**Bazzulto requires.** Nothing.

**Bazzulto supports.** The Limine "Date at Boot Feature", a UNIX timestamp
"taken from the system RTC" at boot, plus the
Generic Timer counter for the time elapsed since. Without that response the
system clock starts at the UNIX epoch (owner decision, 2026-12-01) and the kernel says
`[time] firmware gave no boot time: clock starts at 1970-01-01T00:00:00Z`.

**Bazzulto never assumes.** A PL031 or any other RTC device; that the RTC can
be written. Setting the date (`settimeofday`) changes the system clock only;
Limitation: the new time does not survive a reboot (bz-i35).

## 11. Storage

**Standard requires.** If the machine has SATA, the controller is AHCI 1.3 or
later (BSA RB_PER_03); other controllers are allowed when they are not needed
to boot and install an OS (RB_PER_04). BSA and BBR require no NVMe or virtio.

**Standard leaves open.** The storage controller, the number of disks and
their order.

**Bazzulto requires.** A Btrfs root volume labelled `BAZZULTO` on a supported
controller; otherwise
`[storage] refused: no disk with a Btrfs volume labelled BAZZULTO on a supported controller`.

**Bazzulto supports.**

- On PCIe: AHCI 1.3 or later SATA controllers (PCI class 01h, subclass 06h,
  programming interface 01h), NVMe (PCI class 01h, subclass 08h, programming
  interface 02h; NVM Express Base 2.0 and the NVM command set), and
  virtio-blk (virtio 1.x "modern" PCI transport). AHCI is in scope because BSA RB_PER_03 makes it the only
  allowed SATA controller, so a SATA-only machine must work (owner decision,
  2026-12-01).
- On a devicetree: virtio-mmio nodes (`virtio,mmio`), which is how QEMU
  `virt` describes them; on ACPI, QEMU describes virtio-mmio only in AML, so
  they are not used there.
- Logical block sizes that are a power of two from 512 to 4096 bytes, on
  every controller (an NVMe LBA format, a SATA logical sector, a virtio-blk
  `blk_size`) (owner decision, 2026-12-01). Any other size is skipped with
  `[storage] <device>: logical block size <s> not supported: skipped`; the
  NVMe driver says `[nvme] <function>: the namespace's logical block size is
  not a power of two from 512 to 4096 bytes ...: device refused` and the
  virtio-blk one `[blk] <disk>: ... the logical block size (blk_size) is not a
  power of two from 512 to 4096 ...: skipped`.
- NVMe specifics: the memory page size is the controller's `CAP.MPSMIN`
  (never assumed 4 KiB), one I/O queue pair, PRP data transfers cut to MDTS,
  one MSI-X or MSI vector through `hal::pcie::enable_interrupts` (a function
  with neither is refused), the first active namespace only, and no
  per-block metadata or end-to-end protection information (refused with a
  message). A normal shutdown (`CC.SHN`) is requested before power-off and
  reset.

**Bazzulto never assumes.** How many disks exist, their order, or which one
holds the root: the root is found by its Btrfs label. A 512-byte block size:
a 4096-byte native disk is as valid as a 512-byte one.

## 12. Keyboard and framebuffer

**Standard requires.** A USB 3 host controller, if present, is xHCI 1.0 or
later (BSA RB_PER_02); USB 2 is EHCI 1.1 or later (RB_PER_01). Graphics
firmware is recommended to offer GOP with a directly accessible framebuffer
whose base is a CPU physical address (BBR §6.3.4; EBBR §2.2.2 note).

**Standard leaves open.** Whether there is a keyboard, a screen, which
resolution and pixel format.

**Bazzulto requires.** Nothing. Without a keyboard the console reads from the
UART; without a framebuffer it writes to the UART.

**Bazzulto supports.** USB HID boot-protocol keyboards behind xHCI on PCIe;
virtio-input on PCIe; virtio-input on virtio-mmio (devicetree only). The
first Limine framebuffer (the UEFI GOP mode Limine selected) with
`memory_model` = `LIMINE_FRAMEBUFFER_RGB` and 32 bits per pixel, using the
red, green and blue mask sizes and shifts from the response.

**Bazzulto never assumes.** A resolution, a pitch (`pitch` is not
`width * 4`), a pixel order, that the framebuffer is below 4 GiB, or its
memory type (Limine base revision 4 puts the correct type in
`MAIR_EL1.Attr1`). Another pixel format disables the framebuffer console with
`[display] framebuffer format <bpp> bpp model <m> not supported: no screen console`.

## 13. Firmware tables

### ACPI

Bazzulto parses tables and never interprets AML (DSDT and SSDT bodies). Every
value it needs is in a static table:

| Table | Standard status | Bazzulto | What it gives |
|---|---|---|---|
| RSDP | mandatory, `RsdtAddress` 0 and `XsdtAddress` valid (BBR §7.3.1.1; ACPI §5.2.5) | required, revision 2 or later, both checksums valid | XSDT address |
| XSDT | mandatory (BBR §7.3.1.2; ACPI §5.2.8) | required, checksum valid | the other tables |
| FADT (`FACP`) | mandatory, `HW_REDUCED_ACPI` set (BBR §7.3.1.3; ACPI §5.2.9) | required; revision 5 with minor revision 1 or later, or revision 6 or later (`ARM_BOOT_ARCH` appeared in ACPI 5.1) | PSCI present, conduit |
| MADT (`APIC`) | mandatory (BBR §7.3.1.5; ACPI §5.2.12) | required | PEs, GIC, ITS, v2m frames |
| GTDT | mandatory (BBR §7.3.1.6; ACPI §5.2.25) | required | timer interrupts and flags |
| SPCR | when a serial console is enabled, revision 2 or later (BBR §7.3.1.8) | optional | console UART |
| DBG2 | when serial debug is enabled (BBR §7.3.1.7) | ignored | debug UART (kept for the debugger) |
| MCFG | when PCIe exists (BBR §7.3.1.9) | optional; checksum, entry lengths, bus order and overlaps are checked, a broken one is refused | ECAM windows |
| IORT | recommended (BBR Appendix E; IORT DEN0049) | required only to use an ITS | RequesterID to DeviceID, DMA coherency |
| PPTT | mandatory in BBR 2.2 (§7.3.1.10) | ignored in 1.1 | topology (not needed while one PE runs) |
| DSDT, SSDT | mandatory DSDT (BBR §7.3.1.4) | present but never interpreted | AML |

Refusals: a missing mandatory table gives
`[acpi] refused: no <SIG> table (BBR DEN0044 §7.3.1)`; a bad checksum gives
`[acpi] refused: <SIG> checksum invalid (ACPI 6.6 §5.2)`; any other broken
table (wrong signature, a `Length` or structure length outside the table, an
RSDP before revision 2, a table address outside the firmware's ACPI memory,
a FADT before 5.1, a GTDT before revision 2, two GICDs, a GICv3 without
redistributors) gives `[acpi] refused: <SIG> <what> (<citation>)`. The full
list is in `kernel/src/firmware/acpi/README.md`. The kernel accepts
tables older than the ACPI 6.6 that BBR §7.3 asks for, as long as every field
it reads exists in the table's revision, because QEMU `virt` produces a
revision 6.3 FADT and a revision 2 SPCR.

### Devicetree

| Node or property | Standard status | Bazzulto |
|---|---|---|
| header: magic `0xd00dfeed`, version 17 or later, `last_comp_version` 16 | DTSpec §5.2; EBBR §2.4.2 | required |
| `/cpus/cpu*` with `reg` (MPIDR) | DTSpec §3.7, §3.8 | required |
| interrupt controller (`arm,gic-400`, `arm,cortex-a15-gic`, `arm,gic-v3`) | Linux bindings | required |
| `arm,armv8-timer` | Linux binding | required |
| `/psci` | Linux binding | optional (power off, reboot) |
| `/chosen/stdout-path` | required by EBBR Table 2.7 | optional (console); Limine says `/chosen` may be stale, so only `stdout-path` is read |
| `pci-host-ecam-generic` | Linux binding | optional; `reg`, `bus-range` and `ranges` read, a contradictory node refused |
| `memory@` | DTSpec §3.4 | never read (Limine removes them; RAM comes from the memory map) |

Refusal: `[dt] refused: <what> missing or malformed (<citation>)`.

## Validation targets and fixtures

Machines are validation targets, never design targets (ADR 0011). Their
firmware tables are kept in [`tests/firmware/`](../../tests/firmware/README.md)
so host tests can run the parsers on all of them. Each fixture exercises a
part of this baseline:

| Fixture | Exercises |
|---|---|
| `qemu-virt/acpi/` (QEMU v11.1.3) | GICv2 + v2m (default), GICv3 without ITS (`.its_off`), GICv3 + v2m (`.msi_gicv2m`), 4 and 8 PEs, PSCI over HVC, PL011 SPCR revision 2, MCFG above 4 GiB, IORT with and without SMMUv3 |
| `qemu-virt/acpi-edk2/` | MADT and IORT of GICv3 + ITS (root complex mapping `0..0xFFFF` to an ITS group) and of GICv3 + v2m, as edk2 installs them: the ITS and DeviceID path of P5 |
| `qemu-virt/dtb/` | the same machine described as a devicetree: GICv2 + v2m, GICv3, GICv3 + ITS, GICv3 + v2m, 4 PEs, PSCI over SMC at EL2 |
| `arm-fvp-base-revc/dtb/` | Arm's reference model: 8 PEs with non-contiguous MPIDRs, GICv3 + ITS, PSCI over SMC, ECAM host |
| `raspberry-pi-4/dtb/` | a board outside the baseline: `spin-table` CPUs, no PSCI node, non-ECAM PCIe, GIC-400 |
| `raspberry-pi-4/acpi-templates/` | the board's EDK2 UEFI firmware in ACPI mode: GICv2 without v2m (no PCIe MSI), PSCI over SMC, timer flags active-low, SPCR type 0x10 (unsupported) and 0x03 |

The P1 exit (roadmap): the release image boots on QEMU `virt` with ACPI and
PCIe-only devices, and on at least one machine from another vendor.

## Current debt against this baseline

Phase P1 (bz-cu2) confined the QEMU `virt` constants to the platform layer
and phase P2 (bz-i35.2) removed them: no address, INTID or frequency of a
particular machine remains in `kernel/src/`, and `tools/check_hardware_boundary.py`
now checks the whole kernel. What still breaks a rule:

- NVMe (phase P7) has run only on QEMU's `nvme` device. The NVM Command
  Set and NVMe over PCIe Transport specifications were not available when it
  was written: Read and Write, the Identify Namespace layout, BAR0 and the
  doorbell placement follow QEMU and other drivers. See `docs/DEBT.md` 1.9.
- AML is not interpreted (decision D4), so under ACPI the devices QEMU
  describes only in the DSDT (its virtio-mmio disks and keyboard) are not
  found; the reference test machine has its disks and keyboard on PCIe
  (virtio-pci, phase P6) and boots to a shell through ACPI.
- The GICC `GICR Base Address` form of section 5 and a 16550 SPCR console are
  tested on the host only; the UART receive interrupt is exercised by no case.
- The DMA cache maintenance of section 4 runs only when the firmware is
  silent or contradicted by `dma=noncoherent`; QEMU's devices are coherent, so
  it is exercised on QEMU only by forcing it (matrix `noncoherent`), never on
  a machine that really needs it. A devicetree `dma-coherent` is read on the
  device node itself, not its parents.
- Logical block sizes other than 512 bytes are not read from virtio-blk
  `blk_size` (breaks section 11; phase P7 brings D12 to every controller).
- No QEMU configuration has a 16550, a UART without an interrupt (input
  then polled every tick) or a framebuffer without a UART, so those paths
  are checked against the standards but not run.
