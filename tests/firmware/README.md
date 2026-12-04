# Firmware table fixtures

This folder keeps the firmware descriptions of real and emulated Arm machines:
ACPI tables and devicetree blobs (DTBs), byte for byte as their source
published or produced them. They are test data for the ACPI and devicetree
parsers of milestone P1 (epic bz-i35): host unit tests feed every file here to
the parsers and compare the machine description they build with what this
README says the machine is. The devicetree tests are
`userspace/libraries/bsl/bsl-tests/tests/devicetree.rs` (run by `make test`);
the ACPI tests are `userspace/libraries/bsl/bsl-tests/tests/acpi.rs` (also
run by `make test`). Phase P4 reads the PCIe ECAM windows from them: the
`MCFG` below, and the `pci-host-ecam-generic` node of every QEMU `virt` DTB
and of the FVP DTB (`qemu_virt_pcie_window_and_ranges`,
`fvp_pcie_has_one_memory_window_and_no_io`, and the MCFG cases of `acpi.rs`);
the Raspberry Pi 4 DTB has a non-ECAM `brcm,bcm2711-pcie` node and so no
window. The enumeration itself (`tests/pcie.rs`) runs on a fake configuration
space, not on a fixture: no dump of a real PCIe configuration space is kept. No kernel code reads these files at run time.

Start with [`docs/specs/arm-platform-baseline.md`](../../docs/specs/arm-platform-baseline.md):
it says what Bazzulto requires from a machine, and its "Validation targets and
fixtures" table says which rule each fixture exercises.
[ADR 0011](../../docs/decisions/0011-generic-arm-platform-baseline.md) says why
machines are fixtures and not design targets.

Rules for this folder:

- Never edit a fixture. A new firmware version is a new file or folder with
  its own provenance line here.
- Never add a file whose source and licence are not recorded here.
- Never fabricate a table. Files are copied, extracted or produced by the
  commands below; a machine with no obtainable dump goes to [Wanted](#wanted).
- `SHA256SUMS` lists every fixture; `shasum -a 256 -c SHA256SUMS` run in this
  folder checks that nothing changed.

## Layout

```text
tests/firmware/
├── qemu-virt/
│   ├── acpi/                 QEMU's own expected ACPI tables for aarch64 virt
│   ├── acpi-edk2/            MADT and IORT of the GICv3 + ITS and GICv3 + v2m machines, as edk2 installs them
│   └── dtb/                  DTBs dumped from qemu-system-aarch64 -machine virt
├── arm-fvp-base-revc/dtb/    Arm Fixed Virtual Platform, Base RevC
├── raspberry-pi-4/
│   ├── dtb/                  Raspberry Pi firmware DTB for the Pi 4 Model B
│   └── acpi-templates/       ACPI tables stored inside the Pi 4 UEFI firmware image
└── SHA256SUMS
```

ACPI files are named by their table signature (`APIC` is the MADT, `FACP` the
FADT), with a suffix for a variant (`APIC.its_off`). To read one:
`iasl -d <file>` (ACPICA). To read a DTB: `dtc -I dtb -O dts <file>`.

## qemu-virt/acpi

- Source: the QEMU repository, `tests/data/acpi/aarch64/virt/`, tag
  `v11.1.3`, commit `005c61c0ef6f6ae615283440b4bb7be51b2c6ddd`
  (https://gitlab.com/qemu-project/qemu/-/tree/v11.1.3/tests/data/acpi/aarch64/virt).
  QEMU's `tests/qtest/bios-tables-test.c` boots the machine with UEFI and
  compares the tables it gets with these files, so they are exactly what QEMU
  11.1.3 hands to an OS.
- Licence: part of QEMU, GPL-2.0 (QEMU `LICENSE`). Kept as separate test data;
  no Bazzulto code is derived from them.
- Copied unchanged, all 39 files.
- Machine options, from `bios-tables-test.c` at the same tag (all with
  `-cpu cortex-a57` under UEFI):

| Suffix | Options | What changes |
|---|---|---|
| (none) | `-machine ras=on` and SMBIOS type 4 speeds | default: GICv2 + GICv2m frame (SPIs 80-143), 1 PE |
| `.its_off` | `-M gic-version=3,iommu=smmuv3,its=off` | GICv3, no ITS, no MSI frame |
| `.msi_gicv2m` | `-M gic-version=3,iommu=smmuv3,msi=gicv2m` | GICv3 with a GICv2m frame instead of an ITS |
| `.topology` | `-smp sockets=1,clusters=2,cores=2,threads=2` and cache topology | 8 PEs, PPTT |
| `.acpihmatvirt` | `-machine hmat=on -smp 4,sockets=2` and 3 NUMA nodes | 4 PEs, SRAT, HMAT |
| `.numamem` | one NUMA node | SRAT |
| `.memhp` | `nvdimm=on`, `pc-dimm`, 2 NUMA nodes | NFIT, SLIT, SRAT, SSDT |
| `.acpipcihp`, `.hpoffacpiindex`, `.pxb` | PCIe root ports, PCIe expander bridge | DSDT variants |
| `.smmuv3-legacy`, `.smmuv3-dev` | `-M iommu=smmuv3`, or `-device arm-smmuv3` | IORT with SMMUv3 nodes |
| `.viot` | virtio-iommu | VIOT |
| `.gwdt`, `.wdat` | `-device sbsa-gwdt` (with `wdat=on`) | GTDT watchdog, WDAT |

What the default tables say (decoded while collecting them, 2026-12-01):
MADT GICD at `0x08000000` version 2, MSI frame at `0x08020000`; GTDT
Non-secure EL1 timer GSIV 30, virtual timer GSIV 27, EL2 timer GSIV 26,
virtual EL2 timer absent (0); SPCR revision 2, interface type 0x03 (PL011) at
`0x09000000`, GSIV 33, configured baud rate code 3; FADT revision 6.3,
`HW_REDUCED_ACPI` set, `ARM_BOOT_ARCH` = 0x3 (PSCI over HVC); MCFG one ECAM
region at `0x4010000000`, segment 0, buses 0-255 (the table the P4 reader and
its refusal tests start from).

## qemu-virt/acpi-edk2

- Why: QEMU's test data above has no MADT and IORT of a GICv3 machine **with
  an ITS** (`APIC.its_off` and `APIC.msi_gicv2m` are the ITS-less ones), and
  the IORT with a root complex mapping to an ITS group is what release 1.1
  phase P5 reads to find a PCIe function's DeviceID (Arm DEN0049).
- Source: produced on 2026-12-04 with the Homebrew build of QEMU 11.1.3 and
  its `edk2-aarch64-code.fd`: boot `qemu-system-aarch64 -display none -cpu
  cortex-a57 -m 256M -machine virt,<options> -bios edk2-aarch64-code.fd`, wait
  for the firmware to install the tables, then `pmemsave 0x40000000
  0x10000000 <file>` in the QEMU monitor and cut each table out of the RAM
  image by its signature, a `Length` in range and a valid checksum. Nothing
  is edited. As a check, the tables of the default machine came out
  byte-identical to `qemu-virt/acpi/APIC` (172 bytes) and `IORT` (84 bytes),
  so edk2 installs QEMU's tables as it receives them.
- Licence: generated by QEMU's ACPI table builder (GPL-2.0, as the tables
  above); no copyright claim is attached to the generated data. Kept as
  separate test data.

| File | `-machine virt,...` | What it shows |
|---|---|---|
| `APIC.gicv3-its` | `gic-version=3` | GICD, one GICR range, one GIC ITS structure (ID 0, base `0x08080000`) |
| `IORT.gicv3-its` | `gic-version=3` | an ITS group node (ITS ID 0) and a root complex of segment 0 whose one mapping sends IDs `0..0xFFFF` to output base 0 at the ITS group |
| `APIC.gicv3-v2m` | `gic-version=3,msi=gicv2m` | GICD, GICR range, one MSI frame at `0x08020000`, SPIs 80 to 143 stated in the table |
| `IORT.gicv3-v2m` | `gic-version=3,msi=gicv2m` | a root complex with no ID mappings: nothing for the ITS to do |

## qemu-virt/dtb

- Source: produced on 2026-12-01 with the Homebrew build of QEMU 11.1.3
  (`qemu-system-aarch64 --version`), outside the Bazzulto build, with
  `qemu-system-aarch64 -nographic -display none -cpu cortex-a57 -m 1G -machine virt,<options>,dumpdtb=<file>`.
- Licence: generated by QEMU from its machine model; no copyright claim is
  attached to the generated data. Treated like the QEMU tables above.
- QEMU pads a dumped DTB to 1 MiB and records that padded size in the header,
  so each file was rewritten with `dtc -I dtb -O dtb` (DTC 1.8.1), which drops
  the padding only. `dtc -I dtb -O dts` gives identical text before and after.
- `/chosen` holds random `rng-seed` and `kaslr-seed` values that change on
  every run; parsers must not compare them.

| File | `-machine virt,...` options | What it shows |
|---|---|---|
| `virt-gicv2.dtb` | `gic-version=2` (same as the default) | `arm,cortex-a15-gic`, GICv2m frame, PSCI `hvc`, 1 PE |
| `virt-gicv3.dtb` | `gic-version=3,its=off` | `arm,gic-v3`, no MSI controller |
| `virt-gicv3-its.dtb` | `gic-version=3,its=on` | `arm,gic-v3-its` |
| `virt-gicv3-its-smp4.dtb` | `gic-version=3,its=on`, `-smp 4` | 4 PEs, `enable-method = "psci"` |
| `virt-gicv3-v2m.dtb` | `gic-version=3,msi=gicv2m` | `arm,gic-v3` with an `arm,gic-v2m-frame` child; `msi-map` names it (added in P5) |
| `virt-el2-gicv3-smp2.dtb` | `virtualization=on,gic-version=3`, `-smp 2` | firmware at EL2: PSCI `smc` |

`acpi=off` produced the same tree as the default apart from the seeds, so it
is not stored.

## arm-fvp-base-revc/dtb

- Source: Linux `v7.3`, `arch/arm64/boot/dts/arm/fvp-base-revc.dts` with its
  includes `rtsm_ve-motherboard.dtsi`, `rtsm_ve-motherboard-rs2.dtsi`,
  `include/dt-bindings/interrupt-controller/arm-gic.h` and `irq.h`
  (https://github.com/torvalds/linux/tree/v7.3/arch/arm64/boot/dts/arm).
  This is the devicetree for Arm's own Fixed Virtual Platform (Base RevC
  AEMv8-A model), the reference machine Arm firmware is developed on.
- Licence: GPL-2.0 (`SPDX-License-Identifier: GPL-2.0` in the source).
- Produced on 2026-12-01 with
  `clang -E -P -nostdinc -undef -D__DTS__ -x assembler-with-cpp -I <include dir> fvp-base-revc.dts | dtc -I dts -O dtb`,
  the same preprocessing the Linux `dtbs` build does.
- What it shows: 8 PEs with MPIDRs `0x0`-`0x300` and `0x10000`-`0x10300`,
  `arm,gic-v3` with `arm,gic-v3-its`, PSCI 0.2 over `smc`,
  `pci-host-ecam-generic`, four `arm,pl011` UARTs.

## raspberry-pi-4/dtb

- Source: `bcm2711-rpi-4-b.dtb` from the Raspberry Pi 4 UEFI firmware
  release `v1.53` (https://github.com/pftf/RPi4/releases/tag/v1.53, asset
  `RPi4_UEFI_Firmware_v1.53.zip`, SHA-256
  `ca9973e2a7a546b3df871cfb7382e656829114b6dfa424f40dc67cc90a217d88`). The
  file is the Raspberry Pi foundation's DTB (from the `raspberrypi/firmware`
  boot files) that the UEFI firmware passes on in devicetree mode, before the
  VideoCore firmware patches memory and `/chosen` at boot.
- Licence: built from the Raspberry Pi Linux tree,
  `arch/arm/boot/dts/broadcom/bcm2711-rpi-4-b.dts` and its includes, GPL-2.0;
  terms in the Raspberry Pi boot files README
  (https://github.com/raspberrypi/firmware/blob/master/README.md).
- What it shows: a board outside the baseline. CPUs use
  `enable-method = "spin-table"` (no PSCI node), `arm,gic-400`,
  `brcm,bcm2711-pcie` (not ECAM), `brcm,bcm2835-aux-uart` next to `arm,pl011`.

## raspberry-pi-4/acpi-templates

- Source: `RPI_EFI.fd` from the same `v1.53` release zip. The Raspberry Pi 4
  UEFI firmware is the EDK2 port in `edk2-platforms`
  (`Platform/RaspberryPi/RPi4`); in ACPI mode it hands these tables to the OS.
- Licence: `RPI_EFI.fd` is BSD-2-Clause-Patent (pftf/RPi4 `Readme.md`,
  "License").
- Extracted on 2026-12-01 with `uefi-firmware-parser` (PyPI `uefi_firmware`)
  `-b -e`: the tables are the raw sections of the firmware file
  `7e374e25-8e01-4fee-87f2-390c23c606cd` (`EFI_ACPI_TABLE_STORAGE_GUID`),
  each cut to the length in its own header.
- **These are templates, not what an OS receives.** At boot the firmware
  patches some fields (for example which UART the SPCR and DBG2 name) and the
  ACPI table driver computes the checksums when it installs a table, so most
  checksums here are wrong and there is no MCFG, RSDP or XSDT. Parser tests
  must skip checksum checks for this folder and say so.

| File | What it shows |
|---|---|
| `APIC` | GICD version 2 at `0xFF841000`, four GICC structures, no GICv2m frame (BSA Table 2: no PCIe MSI) |
| `GTDT` | timer GSIVs 30, 27, 26; flags with polarity bit set (active low) |
| `FACP` | `HW_REDUCED_ACPI` set, `ARM_BOOT_ARCH` = 0x1 (PSCI over SMC) |
| `SPCR.pl011` | interface type 0x03 at `0xFE201000`, GSIV 153 |
| `SPCR.miniuart` | interface type 0x10 (BCM2835 mini UART, not a BSA UART) at `0xFE215000`, GSIV 125 |
| `DBG2.pl011`, `DBG2.miniuart` | the matching debug port tables |
| `IORT`, `PPTT`, `DSDT`, `SSDT.pcie` | the remaining static tables (the DSDT and SSDT are AML) |

## Wanted

Machines whose tables would widen the coverage, not collected because no dump
with a clear source and licence was found:

- A SystemReady band server (Ampere Altra or AmpereOne, AWS Graviton,
  NVIDIA Grace): ACPI tables from `acpidump` on real hardware, with GICv3 +
  ITS, IORT with SMMUv3, several PCIe segments, PSCI over SMC.
- QEMU `sbsa-ref` with its TF-A and EDK2 firmware (tables come from
  `edk2-platforms` `SbsaQemu`, not from QEMU).
- Raspberry Pi 4 ACPI tables as the OS receives them (`acpidump` under Linux
  booted through the UEFI firmware), to replace the templates.
- Apple Silicon virtual machines (UTM, Parallels, VirtualBox,
  Virtualization.framework): ACPI or DTB dumps.
- A machine with a 16550 console UART (SPCR type 0x00, 0x01 or 0x12).
- Arm Juno r2 or FVP ACPI tables built from `edk2-platforms`
  (`Platform/ARM/`); this needs an ACPICA `iasl` build of the ASL sources.

A contributor who owns one of these machines can add its tables with
`acpidump -b` (Linux, ACPICA) or `cp /sys/firmware/fdt` (Linux), plus a
provenance entry here.
