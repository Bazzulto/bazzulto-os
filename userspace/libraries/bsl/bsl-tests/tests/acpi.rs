#![allow(dead_code)] // the kernel uses parts of the ACPI reader these tests do not.

// Host tests of the kernel's ACPI reader (release 1.1 phase P3, decision D3)
// on the ACPI fixtures in tests/firmware/, and on broken copies of them that
// every parser must refuse. The kernel files are included with #[path], so
// the code tested here is the code that boots. Expected values are the ones
// tests/firmware/README.md states (decoded with `iasl -d`).
//
// The fixtures are single tables: QEMU's test data and the Raspberry Pi 4
// firmware templates have no RSDP or XSDT. To run `describe`, the whole
// path the kernel runs, each test lays the tables out in a buffer that plays
// physical memory and writes an RSDP and an XSDT pointing at them, with
// valid checksums. The Raspberry Pi 4 templates carry checksums the
// firmware computes only when it installs them (tests/firmware/README.md),
// so their checksums are recomputed in that buffer; that is the "checksums
// skipped" the README asks for, and the per-table tests read them without
// any checksum check.

// At the crate root, so the reader's `super::tables`, `super::description`
// and so on resolve as they do in the kernel's `firmware::acpi`.
#[path = "../../../../../kernel/src/firmware/description.rs"]
mod description;
#[path = "../../../../../kernel/src/firmware/acpi/fadt.rs"]
mod fadt;
#[path = "../../../../../kernel/src/firmware/acpi/gtdt.rs"]
mod gtdt;
#[path = "../../../../../kernel/src/firmware/acpi/iort.rs"]
mod iort;
#[path = "../../../../../kernel/src/firmware/acpi/machine.rs"]
mod machine;
#[path = "../../../../../kernel/src/firmware/acpi/madt.rs"]
mod madt;
#[path = "../../../../../kernel/src/firmware/acpi/mcfg.rs"]
mod mcfg;
#[path = "../../../../../kernel/src/firmware/acpi/spcr.rs"]
mod spcr;
#[path = "../../../../../kernel/src/firmware/acpi/tables.rs"]
mod tables;

use description::{ConsoleUart, EcamWindow, Interrupt, MsiRoute, PsciConduit, Region, TimerInterrupts, Trigger, UartKind};
use machine::{describe, InterruptController, MachineDescription};
use madt::{Gicc, Gicd, Madt, MsiFrame};
use spcr::Console;
use tables::{Refusal, Table};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../../tests/firmware");

fn fixture(path: &str) -> Vec<u8> {
    std::fs::read(format!("{FIXTURES}/{path}")).unwrap_or_else(|error| panic!("{path}: {error}"))
}

fn level(intid: u32) -> Option<Interrupt> {
    Some(Interrupt { intid, trigger: Trigger::Level })
}

/// Set the header checksum (offset 9) so the bytes sum to 0.
fn fix_checksum(table: &mut [u8], checksum_offset: usize, length: usize) {
    table[checksum_offset] = 0;
    let sum = table[..length].iter().fold(0u8, |sum, &byte| sum.wrapping_add(byte));
    table[checksum_offset] = 0u8.wrapping_sub(sum);
}

/// A table with its checksum recomputed, after a test changed it.
fn rechecked(mut table: Vec<u8>) -> Vec<u8> {
    let length = table.len();
    table[4..8].copy_from_slice(&(length as u32).to_le_bytes());
    fix_checksum(&mut table, 9, length);
    table
}

/// Physical memory for `describe`: an RSDP, an XSDT and `tables`, at
/// `MEMORY_BASE` onwards. `map` hands out slices of it and `None` outside.
struct Memory {
    bytes: Vec<u8>,
}

const MEMORY_BASE: u64 = 0x4_0000_0000;

impl Memory {
    /// Lay out the RSDP at `MEMORY_BASE`, then the XSDT, then each table
    /// 8-byte aligned. Checksums are made valid.
    fn new(tables: &[Vec<u8>]) -> Memory {
        let xsdt_offset = 40usize;
        let xsdt_length = tables::HEADER_LENGTH + 8 * tables.len();
        let mut bytes = vec![0u8; xsdt_offset + xsdt_length];
        let mut addresses = Vec::new();
        for table in tables {
            while bytes.len() % 8 != 0 {
                bytes.push(0);
            }
            addresses.push(MEMORY_BASE + bytes.len() as u64);
            bytes.extend_from_slice(table);
        }
        // RSDP (ACPI 6.6 §5.2.5.3): revision 2, Length 36, the XSDT address.
        bytes[0..8].copy_from_slice(b"RSD PTR ");
        bytes[9..15].copy_from_slice(b"BZTEST");
        bytes[15] = 2;
        bytes[20..24].copy_from_slice(&36u32.to_le_bytes());
        bytes[24..32].copy_from_slice(&(MEMORY_BASE + xsdt_offset as u64).to_le_bytes());
        fix_checksum(&mut bytes, 8, 20);
        fix_checksum(&mut bytes, 32, 36);
        // XSDT (ACPI 6.6 §5.2.8).
        let xsdt = &mut bytes[xsdt_offset..xsdt_offset + xsdt_length];
        xsdt[0..4].copy_from_slice(b"XSDT");
        xsdt[4..8].copy_from_slice(&(xsdt_length as u32).to_le_bytes());
        xsdt[8] = 1;
        xsdt[10..16].copy_from_slice(b"BZTEST");
        for (index, address) in addresses.iter().enumerate() {
            let offset = tables::HEADER_LENGTH + index * 8;
            xsdt[offset..offset + 8].copy_from_slice(&address.to_le_bytes());
        }
        fix_checksum(xsdt, 9, xsdt_length);
        Memory { bytes }
    }

    fn map<'a>(&'a self) -> impl Fn(u64, usize) -> Option<&'a [u8]> + 'a {
        move |physical, length| {
            let offset = usize::try_from(physical.checked_sub(MEMORY_BASE)?).ok()?;
            self.bytes.get(offset..offset.checked_add(length)?)
        }
    }

    fn describe(&self, boot_cpu_affinity: u32) -> Result<MachineDescription<'_>, Refusal> {
        describe(self.map(), MEMORY_BASE, boot_cpu_affinity)
    }

    fn xsdt_offset(&self) -> usize {
        40
    }
}

fn qemu(names: &[&str]) -> Vec<Vec<u8>> {
    names.iter().map(|name| fixture(&format!("qemu-virt/acpi/{name}"))).collect()
}

/// What every QEMU `virt` table set has, whatever its options.
fn check_qemu_virt_common(description: &MachineDescription) {
    assert_eq!(&description.oem_id, b"BZTEST");
    assert_eq!(description.fadt_version, (6, 3));
    assert_eq!(description.psci, Some(PsciConduit::Hvc));
    assert_eq!(description.timer, TimerInterrupts { virtual_el1: level(27), physical_el2: level(26) });
    assert_eq!(
        description.console,
        Console::Uart(ConsoleUart {
            kind: UartKind::Pl011,
            registers: Region { base: 0x0900_0000, size: 0x1000 },
            interrupt: level(33),
        })
    );
}

fn regions(description: &MachineDescription) -> Vec<Region> {
    let mut regions = Vec::new();
    description.for_each_device_region(|region| regions.push(region));
    regions
}

// ---------------------------------------------------------------------------
// QEMU virt, whole path
// ---------------------------------------------------------------------------

#[test]
fn qemu_virt_default_gicv2_with_v2m() {
    let memory = Memory::new(&qemu(&["FACP", "APIC", "GTDT", "SPCR", "MCFG", "DSDT"]));
    let description = memory.describe(0).expect("bootable ACPI tables");
    check_qemu_virt_common(&description);
    assert_eq!(description.cpu_count, 1);
    assert_eq!(description.gic_version, 2);
    match description.interrupt_controller {
        InterruptController::GicV2 { distributor, cpu_interface } => {
            assert_eq!(distributor, Region { base: 0x0800_0000, size: 0x1000 });
            assert_eq!(cpu_interface, Region { base: 0x0801_0000, size: 0x2000 });
        }
        InterruptController::GicV3 { .. } => panic!("expected a GICv2"),
    }
    // The GICv2m frame: SPIs 80-143 (README).
    let frames: Vec<_> = description.madt.msi_frames().collect();
    assert_eq!(frames, vec![MsiFrame { base: 0x0802_0000, spis: Some((80, 64)) }]);
    assert_eq!(description.madt.its().count(), 0);
    assert_eq!(
        regions(&description),
        vec![
            Region { base: 0x0800_0000, size: 0x1000 },
            Region { base: 0x0801_0000, size: 0x2000 },
            Region { base: 0x0900_0000, size: 0x1000 },
            // The GICv2m frame.
            Region { base: 0x0802_0000, size: 0x1000 },
            // The MCFG's ECAM window: buses 0-255, 1 MiB each.
            Region { base: 0x40_1000_0000, size: 0x1000_0000 },
        ]
    );
    // README: one ECAM region at 0x4010000000, segment 0, buses 0-255.
    let windows: Vec<_> = description.pcie.expect("an MCFG").windows().collect();
    assert_eq!(windows, vec![EcamWindow { segment: 0, first_bus: 0, last_bus: 255, base: 0x40_1000_0000 }]);
}

#[test]
fn qemu_virt_without_an_mcfg_has_no_pcie() {
    let memory = Memory::new(&qemu(&["FACP", "APIC", "GTDT", "SPCR"]));
    let description = memory.describe(0).expect("bootable ACPI tables");
    assert!(description.pcie.is_none());
}

#[test]
fn qemu_virt_gicv3_without_its() {
    let memory = Memory::new(&qemu(&["FACP", "APIC.its_off", "GTDT", "SPCR"]));
    let description = memory.describe(0).expect("bootable ACPI tables");
    check_qemu_virt_common(&description);
    assert_eq!(description.gic_version, 3);
    match description.interrupt_controller {
        InterruptController::GicV3 { distributor, redistributors } => {
            assert_eq!(distributor, Region { base: 0x0800_0000, size: 0x10000 });
            assert!(redistributors.from_discovery_ranges());
            assert_eq!(redistributors.iter().collect::<Vec<_>>(), vec![Region { base: 0x080A_0000, size: 0xF6_0000 }]);
        }
        InterruptController::GicV2 { .. } => panic!("expected a GICv3"),
    }
    assert_eq!(description.madt.msi_frames().count(), 0);
}

#[test]
fn qemu_virt_gicv3_with_v2m() {
    // With the GTDT of `-device sbsa-gwdt`: a platform watchdog structure
    // after the PE timers, which the reader skips.
    let memory = Memory::new(&qemu(&["FACP", "APIC.msi_gicv2m", "GTDT.gwdt", "SPCR"]));
    let description = memory.describe(0).expect("bootable ACPI tables");
    check_qemu_virt_common(&description);
    assert!(matches!(description.interrupt_controller, InterruptController::GicV3 { .. }));
    assert_eq!(description.madt.msi_frames().collect::<Vec<_>>(), vec![MsiFrame { base: 0x0802_0000, spis: Some((80, 64)) }]);
}

#[test]
fn qemu_virt_eight_and_four_cpus() {
    let memory = Memory::new(&qemu(&["FACP", "APIC.topology", "GTDT", "SPCR"]));
    // Any listed PE may be the boot PE: MPIDR affinity 0 to 7.
    for boot_cpu in 0..8 {
        assert_eq!(memory.describe(boot_cpu).expect("bootable ACPI tables").cpu_count, 8);
    }
    let memory = Memory::new(&qemu(&["FACP", "APIC.acpihmatvirt", "GTDT", "SPCR"]));
    assert_eq!(memory.describe(3).expect("bootable ACPI tables").cpu_count, 4);
}

#[test]
fn qemu_virt_without_spcr_has_no_console() {
    let memory = Memory::new(&qemu(&["FACP", "APIC", "GTDT"]));
    assert_eq!(memory.describe(0).expect("bootable ACPI tables").console, Console::None);
}

#[test]
fn qemu_virt_gicv3_redistributors_from_gicc() {
    // The second way to describe redistributors (ACPI 6.6 §5.2.12.17): no
    // GICR structure, a GICR Base Address in each GICC. No fixture uses it,
    // so it is made from `APIC.its_off` by moving the GICR range's base into
    // the GICC and dropping the GICR structure.
    let mut apic = fixture("qemu-virt/acpi/APIC.its_off");
    let mut offset = 44;
    let mut gicr_offset = None;
    while offset < apic.len() {
        match apic[offset] {
            0x0B => apic[offset + 60..offset + 68].copy_from_slice(&0x080A_0000u64.to_le_bytes()),
            0x0E => gicr_offset = Some(offset),
            _ => {}
        }
        offset += apic[offset + 1] as usize;
    }
    let gicr_offset = gicr_offset.expect("APIC.its_off has a GICR structure");
    apic.drain(gicr_offset..gicr_offset + 16);
    let mut tables = qemu(&["FACP", "GTDT", "SPCR"]);
    tables.push(rechecked(apic));
    let memory = Memory::new(&tables);
    let description = memory.describe(0).expect("bootable ACPI tables");
    match description.interrupt_controller {
        InterruptController::GicV3 { redistributors, .. } => {
            assert!(!redistributors.from_discovery_ranges());
            assert_eq!(redistributors.iter().collect::<Vec<_>>(), vec![Region { base: 0x080A_0000, size: 0x20000 }]);
        }
        InterruptController::GicV2 { .. } => panic!("expected a GICv3"),
    }
}

// ---------------------------------------------------------------------------
// Raspberry Pi 4 templates (checksums not checked, see the header)
// ---------------------------------------------------------------------------

fn raspberry(name: &str) -> Vec<u8> {
    fixture(&format!("raspberry-pi-4/acpi-templates/{name}"))
}

#[test]
fn raspberry_pi_4_tables_one_by_one() {
    let apic = raspberry("APIC");
    let madt = Madt::new(Table::new(&apic, "APIC").unwrap()).unwrap();
    let cpus: Vec<Gicc> = madt.gicc().collect();
    assert_eq!(cpus.len(), 4);
    for (index, cpu) in cpus.iter().enumerate() {
        assert!(cpu.enabled);
        assert_eq!(cpu.affinity, index as u32);
        assert_eq!(cpu.cpu_interface_base, 0xFF84_2000);
    }
    assert_eq!(madt.gicd().collect::<Vec<_>>(), vec![Gicd { base: 0xFF84_1000, version: 2 }]);
    // GICv2 without a v2m frame: no PCIe MSI (BSA Table 2).
    assert_eq!(madt.msi_frames().count(), 0);

    let facp = raspberry("FACP");
    assert_eq!(fadt::parse(Table::new(&facp, "FACP").unwrap()).unwrap().psci, Some(PsciConduit::Smc));

    // Flags 2: level, active low. Polarity is read but the GIC has none.
    let gtdt_table = raspberry("GTDT");
    assert_eq!(
        gtdt::parse(Table::new(&gtdt_table, "GTDT").unwrap()).unwrap(),
        TimerInterrupts { virtual_el1: level(27), physical_el2: level(26) }
    );

    let pl011 = raspberry("SPCR.pl011");
    assert_eq!(
        spcr::parse(Table::new(&pl011, "SPCR").unwrap()),
        Console::Uart(ConsoleUart {
            kind: UartKind::Pl011,
            registers: Region { base: 0xFE20_1000, size: 0x1000 },
            interrupt: level(153),
        })
    );
    let mini_uart = raspberry("SPCR.miniuart");
    assert_eq!(spcr::parse(Table::new(&mini_uart, "SPCR").unwrap()), Console::UnsupportedInterface(0x10));
}

#[test]
fn raspberry_pi_4_whole_path() {
    let tables: Vec<Vec<u8>> =
        ["FACP", "APIC", "GTDT", "SPCR.pl011"].iter().map(|name| rechecked(raspberry(name))).collect();
    let memory = Memory::new(&tables);
    let description = memory.describe(2).expect("bootable ACPI tables");
    assert_eq!(description.cpu_count, 4);
    assert_eq!(description.psci, Some(PsciConduit::Smc));
    match description.interrupt_controller {
        InterruptController::GicV2 { distributor, cpu_interface } => {
            assert_eq!(distributor.base, 0xFF84_1000);
            assert_eq!(cpu_interface.base, 0xFF84_2000);
        }
        InterruptController::GicV3 { .. } => panic!("expected a GICv2"),
    }
    // The checksums of the templates as stored are wrong: the kernel would
    // refuse them, which is right for a table an OS receives.
    let memory = Memory::new(&[raspberry("FACP"), raspberry("APIC"), raspberry("GTDT")]);
    assert_eq!(memory.describe(0).err(), Some(Refusal::Checksum("FACP")));
}

// ---------------------------------------------------------------------------
// Refusals: RSDP and XSDT
// ---------------------------------------------------------------------------

fn default_memory() -> Memory {
    Memory::new(&qemu(&["FACP", "APIC", "GTDT", "SPCR"]))
}

fn malformed(signature: &str) -> impl Fn(Result<MachineDescription, Refusal>) + '_ {
    move |result| match result.err() {
        Some(Refusal::Malformed(found, _)) if found == signature => {}
        other => panic!("expected {signature} refused as malformed, got {other:?}"),
    }
}

#[test]
fn rsdp_refusals() {
    let mut memory = default_memory();
    memory.bytes[0] = b'X';
    malformed("RSDP")(memory.describe(0));

    let mut memory = default_memory();
    memory.bytes[8] ^= 1;
    assert_eq!(memory.describe(0).err(), Some(Refusal::Checksum("RSDP")));

    // Revision 0: ACPI 1.0, an RSDT only.
    let mut memory = default_memory();
    memory.bytes[15] = 0;
    fix_checksum(&mut memory.bytes, 8, 20);
    malformed("RSDP")(memory.describe(0));

    // The extended checksum covers the XSDT address.
    let mut memory = default_memory();
    memory.bytes[24] ^= 0x40;
    fix_checksum(&mut memory.bytes, 8, 20);
    assert_eq!(memory.describe(0).err(), Some(Refusal::Checksum("RSDP")));

    let mut memory = default_memory();
    memory.bytes[24..32].fill(0);
    fix_checksum(&mut memory.bytes, 32, 36);
    malformed("RSDP")(memory.describe(0));

    // An RSDP address outside ACPI memory.
    let memory = default_memory();
    assert!(matches!(describe(memory.map(), 0x1000, 0).err(), Some(Refusal::Malformed("RSDP", _))));
}

#[test]
fn xsdt_refusals() {
    let mut memory = default_memory();
    let xsdt = memory.xsdt_offset();
    memory.bytes[xsdt + 10] ^= 1;
    assert_eq!(memory.describe(0).err(), Some(Refusal::Checksum("XSDT")));

    let mut memory = default_memory();
    memory.bytes[xsdt] = b'R';
    fix_checksum(&mut memory.bytes[xsdt..], 9, 36 + 32);
    malformed("XSDT")(memory.describe(0));

    // A Length that cuts an entry in half.
    let mut memory = default_memory();
    memory.bytes[xsdt + 4] -= 4;
    fix_checksum(&mut memory.bytes[xsdt..], 9, 36 + 28);
    malformed("XSDT")(memory.describe(0));

    // An entry pointing outside ACPI memory.
    let mut memory = default_memory();
    memory.bytes[xsdt + 36..xsdt + 44].copy_from_slice(&0x10u64.to_le_bytes());
    fix_checksum(&mut memory.bytes[xsdt..], 9, 36 + 32);
    malformed("XSDT")(memory.describe(0));
}

#[test]
fn missing_mandatory_tables_are_refused() {
    for (missing, present) in [("FACP", ["APIC", "GTDT"]), ("APIC", ["FACP", "GTDT"]), ("GTDT", ["FACP", "APIC"])] {
        let memory = Memory::new(&qemu(&present));
        assert_eq!(memory.describe(0).err(), Some(Refusal::MissingTable(missing)), "without {missing}");
    }
}

#[test]
fn a_table_with_a_bad_checksum_is_refused() {
    for (index, signature) in ["FACP", "APIC", "GTDT", "SPCR"].iter().enumerate() {
        let mut tables = qemu(&["FACP", "APIC", "GTDT", "SPCR"]);
        tables[index][20] ^= 0x55;
        assert_eq!(Memory::new(&tables).describe(0).err(), Some(Refusal::Checksum(signature)));
    }
}

#[test]
fn table_header_refusals() {
    let apic = fixture("qemu-virt/acpi/APIC");
    assert!(matches!(Table::new(&apic, "FACP").err(), Some(Refusal::Malformed("FACP", _))));
    assert!(matches!(Table::new(&apic[..20], "APIC").err(), Some(Refusal::Malformed("APIC", _))));
    let mut short = apic.clone();
    short[4..8].copy_from_slice(&30u32.to_le_bytes());
    assert!(matches!(Table::new(&short, "APIC").err(), Some(Refusal::Malformed("APIC", _))));
    let mut long = apic.clone();
    long[4..8].copy_from_slice(&(apic.len() as u32 + 1).to_le_bytes());
    assert!(matches!(Table::new(&long, "APIC").err(), Some(Refusal::Malformed("APIC", _))));
}

// ---------------------------------------------------------------------------
// Refusals and edge cases: each table
// ---------------------------------------------------------------------------

fn describe_with(table: Vec<u8>) -> Result<(), Refusal> {
    let mut tables: Vec<Vec<u8>> =
        qemu(&["FACP", "APIC", "GTDT", "SPCR"]).into_iter().filter(|existing| existing[0..4] != table[0..4]).collect();
    tables.push(rechecked(table));
    Memory::new(&tables).describe(0).map(|_| ())
}

#[test]
fn fadt_refusals() {
    // ACPI 5.0 (revision 5, minor 0) has no ARM_BOOT_ARCH.
    let mut facp = fixture("qemu-virt/acpi/FACP");
    facp[8] = 5;
    facp[131] = 0;
    assert!(matches!(describe_with(facp).err(), Some(Refusal::Malformed("FACP", _))));
    // Cut before ARM_BOOT_ARCH.
    let facp = fixture("qemu-virt/acpi/FACP")[..116].to_vec();
    assert!(matches!(describe_with(facp).err(), Some(Refusal::Malformed("FACP", _))));
    // PSCI_COMPLIANT clear: no PSCI, still bootable.
    let mut facp = fixture("qemu-virt/acpi/FACP");
    facp[129] = 0;
    let parsed = fadt::parse(Table::new(&rechecked(facp), "FACP").unwrap()).unwrap();
    assert_eq!(parsed.psci, None);
}

/// The default MADT with the structure of `structure_type` changed by `edit`.
fn edited_apic(name: &str, structure_type: u8, edit: impl Fn(&mut [u8])) -> Vec<u8> {
    let mut apic = fixture(&format!("qemu-virt/acpi/{name}"));
    let mut offset = 44;
    while offset < apic.len() {
        let length = apic[offset + 1] as usize;
        if apic[offset] == structure_type {
            edit(&mut apic[offset..offset + length]);
            break;
        }
        offset += length;
    }
    apic
}

#[test]
fn madt_refusals() {
    let refused = |apic: Vec<u8>| describe_with(apic).err();
    // A structure Length of 0 would loop forever; one past the end reads
    // another table.
    assert!(matches!(refused(edited_apic("APIC", 0x0C, |gicd| gicd[1] = 0)), Some(Refusal::Malformed("APIC", _))));
    assert!(matches!(refused(edited_apic("APIC", 0x0D, |frame| frame[1] = 200)), Some(Refusal::Malformed("APIC", _))));
    // A GICC shorter than the MPIDR field.
    assert!(matches!(refused(edited_apic("APIC", 0x0B, |gicc| gicc[1] = 60)), Some(Refusal::Malformed("APIC", _))));
    // No GICD: change its type to a reserved one.
    assert_eq!(refused(edited_apic("APIC", 0x0C, |gicd| gicd[0] = 0x7F)), Some(Refusal::NoGic));
    // GIC versions 1 and 5 are not supported.
    assert_eq!(refused(edited_apic("APIC", 0x0C, |gicd| gicd[20] = 1)), Some(Refusal::GicVersion(1)));
    assert_eq!(refused(edited_apic("APIC", 0x0C, |gicd| gicd[20] = 5)), Some(Refusal::GicVersion(5)));
    // GIC version 0 ("not specified") is taken as GICv3; the driver checks
    // GICD_PIDR2. Here it has a GICR structure, so the tables are accepted.
    assert_eq!(describe_with(edited_apic("APIC.its_off", 0x0C, |gicd| gicd[20] = 0)), Ok(()));
    // GICv2 without a CPU interface address.
    assert!(matches!(
        refused(edited_apic("APIC", 0x0B, |gicc| gicc[32..40].fill(0))),
        Some(Refusal::Malformed("APIC", _))
    ));
    // GICv3 without any redistributor (GICR range turned into a reserved type).
    assert!(matches!(refused(edited_apic("APIC.its_off", 0x0E, |gicr| gicr[0] = 0x7F)), Some(Refusal::Malformed("APIC", _))));
    // The boot PE is not listed, or its GICC is disabled.
    assert_eq!(default_memory().describe(0x100).err(), Some(Refusal::BootCpuNotListed(0x100)));
    assert_eq!(refused(edited_apic("APIC", 0x0B, |gicc| gicc[12] = 0)), Some(Refusal::BootCpuNotListed(0)));
    // Two GICDs.
    let mut apic = fixture("qemu-virt/acpi/APIC");
    let gicd: Vec<u8> = {
        let mut offset = 44;
        loop {
            let length = apic[offset + 1] as usize;
            if apic[offset] == 0x0C {
                break apic[offset..offset + length].to_vec();
            }
            offset += length;
        }
    };
    apic.extend_from_slice(&gicd);
    assert!(matches!(refused(apic), Some(Refusal::Malformed("APIC", _))));
    // Shorter than its fixed fields.
    let apic = fixture("qemu-virt/acpi/APIC")[..40].to_vec();
    assert!(matches!(refused(apic), Some(Refusal::Malformed("APIC", _))));
}

#[test]
fn gtdt_refusals_and_missing_timers() {
    let mut gtdt_table = fixture("qemu-virt/acpi/GTDT");
    gtdt_table[8] = 1;
    assert!(matches!(describe_with(gtdt_table).err(), Some(Refusal::Malformed("GTDT", _))));
    let gtdt_table = fixture("qemu-virt/acpi/GTDT")[..80].to_vec();
    assert!(matches!(describe_with(gtdt_table).err(), Some(Refusal::Malformed("GTDT", _))));
    // A GSIV of 0 ("not provided") or outside the PPIs is no interrupt; the
    // platform layer then refuses the timer it needs (baseline §6).
    let mut gtdt_table = fixture("qemu-virt/acpi/GTDT");
    gtdt_table[64..68].fill(0);
    gtdt_table[72..76].copy_from_slice(&40u32.to_le_bytes());
    let timers = gtdt::parse(Table::new(&gtdt_table, "GTDT").unwrap()).unwrap();
    assert_eq!(timers, TimerInterrupts { virtual_el1: None, physical_el2: None });
    // Flags bit 0: edge.
    let mut gtdt_table = fixture("qemu-virt/acpi/GTDT");
    gtdt_table[68] = 1;
    let timers = gtdt::parse(Table::new(&gtdt_table, "GTDT").unwrap()).unwrap();
    assert_eq!(timers.virtual_el1, Some(Interrupt { intid: 27, trigger: Trigger::Edge }));
}

#[test]
fn spcr_variants_and_refusals() {
    let parse = |edit: &dyn Fn(&mut Vec<u8>)| {
        let mut table = fixture("qemu-virt/acpi/SPCR");
        edit(&mut table);
        let table = rechecked(table);
        spcr::parse(Table::new(&table, "SPCR").unwrap())
    };
    assert!(matches!(parse(&|table| table[8] = 1), Console::Unusable(_)));
    assert!(matches!(parse(&|table| table.truncate(60)), Console::Unusable(_)));
    // Address space 1: system I/O, which Arm does not have.
    assert!(matches!(parse(&|table| table[40] = 1), Console::Unusable(_)));
    assert_eq!(parse(&|table| table[44..52].fill(0)), Console::None);
    assert_eq!(parse(&|table| table[36] = 0x10), Console::UnsupportedInterface(0x10));
    // Interface types 0x0D and 0x0E are the Arm Generic UART: the PL011 driver.
    for interface_type in [0x0D, 0x0E] {
        assert!(matches!(parse(&|table| table[36] = interface_type), Console::Uart(ConsoleUart { kind: UartKind::Pl011, .. })));
    }
    // A 16550 with 32-bit registers (type 0x12, access size 3).
    assert_eq!(
        parse(&|table| {
            table[36] = 0x12;
            table[43] = 3;
        }),
        Console::Uart(ConsoleUart {
            kind: UartKind::Ns16550 { reg_shift: 2, reg_io_width: 4 },
            registers: Region { base: 0x0900_0000, size: 32 },
            interrupt: level(33),
        })
    );
    assert!(matches!(
        parse(&|table| {
            table[36] = 0x00;
            table[43] = 5;
        }),
        Console::Unusable(_)
    ));
    // Interrupt Type 0, or not a GIC SPI: polled.
    assert!(matches!(parse(&|table| table[52] = 0), Console::Uart(ConsoleUart { interrupt: None, .. })));
    assert!(matches!(parse(&|table| table[54] = 20), Console::Uart(ConsoleUart { interrupt: None, .. })));
}

// ---------------------------------------------------------------------------
// MCFG
// ---------------------------------------------------------------------------

/// The QEMU MCFG (one entry) with entries appended or edited, then fixed up.
fn mcfg_with(entries: &[(u64, u16, u8, u8)]) -> Vec<u8> {
    let mut table = fixture("qemu-virt/acpi/MCFG")[..44].to_vec();
    for &(base, segment, first_bus, last_bus) in entries {
        table.extend_from_slice(&base.to_le_bytes());
        table.extend_from_slice(&segment.to_le_bytes());
        table.extend_from_slice(&[first_bus, last_bus, 0, 0, 0, 0]);
    }
    rechecked(table)
}

fn mcfg_windows(table: &[u8]) -> Result<Vec<EcamWindow>, Refusal> {
    let table = Table::new(table, "MCFG").unwrap();
    mcfg::Mcfg::new(table).map(|mcfg| mcfg.windows().collect())
}

#[test]
fn mcfg_entries_become_windows_that_start_at_their_first_bus() {
    // The fixture itself.
    let fixture = fixture("qemu-virt/acpi/MCFG");
    assert_eq!(
        mcfg_windows(&fixture).unwrap(),
        vec![EcamWindow { segment: 0, first_bus: 0, last_bus: 255, base: 0x40_1000_0000 }]
    );
    // Two segments; the second starts at bus 16, so its window begins 16 MiB
    // after the Base Address, which is the address of bus 0.
    let table = mcfg_with(&[(0x40_1000_0000, 0, 0, 15), (0x50_0000_0000, 3, 16, 31)]);
    assert_eq!(
        mcfg_windows(&table).unwrap(),
        vec![
            EcamWindow { segment: 0, first_bus: 0, last_bus: 15, base: 0x40_1000_0000 },
            EcamWindow { segment: 3, first_bus: 16, last_bus: 31, base: 0x50_0100_0000 },
        ]
    );
    // No entries at all is a table with no PCIe.
    assert!(mcfg_windows(&mcfg_with(&[])).unwrap().is_empty());
}

#[test]
fn mcfg_refusals() {
    let malformed = |table: Vec<u8>| assert!(matches!(mcfg_windows(&table), Err(Refusal::Malformed("MCFG", _))), "{table:?}");
    // End below Start.
    malformed(mcfg_with(&[(0x40_1000_0000, 0, 9, 8)]));
    // The window would run past the 64-bit address space.
    malformed(mcfg_with(&[(u64::MAX - 0xFFFF, 0, 0, 255)]));
    malformed(mcfg_with(&[(u64::MAX, 0, 1, 1)]));
    // The same buses of a segment twice, or the same memory twice.
    malformed(mcfg_with(&[(0x40_1000_0000, 0, 0, 15), (0x50_0000_0000, 0, 15, 31)]));
    malformed(mcfg_with(&[(0x40_1000_0000, 0, 0, 15), (0x40_1000_0000, 1, 0, 15)]));
    // A length that is not the header, 8 reserved bytes and whole entries.
    let mut short = mcfg_with(&[(0x40_1000_0000, 0, 0, 15)]);
    short.truncate(short.len() - 4);
    malformed(rechecked(short));
    malformed(rechecked(fixture("qemu-virt/acpi/MCFG")[..40].to_vec()));
}

#[test]
fn a_broken_mcfg_stops_describe() {
    let tables = |mcfg: Vec<u8>| {
        let mut tables = qemu(&["FACP", "APIC", "GTDT", "SPCR"]);
        tables.push(mcfg);
        Memory::new(&tables).describe(0).map(|_| ())
    };
    assert!(matches!(tables(mcfg_with(&[(0x40_1000_0000, 0, 9, 8)])).err(), Some(Refusal::Malformed("MCFG", _))));
    // A checksum that does not add up. `Memory::new` fixes only the XSDT's.
    let mut bad = fixture("qemu-virt/acpi/MCFG");
    bad[9] = bad[9].wrapping_add(1);
    assert_eq!(tables(bad).err(), Some(Refusal::Checksum("MCFG")));
}

// ---------------------------------------------------------------------------
// MSI targets (release 1.1 phase P5): MADT ITS and MSI frames, the IORT
// ---------------------------------------------------------------------------

/// The tables edk2 installed on QEMU `virt` (tests/firmware/README.md,
/// "qemu-virt/acpi-edk2").
fn edk2(names: &[&str]) -> Vec<Vec<u8>> {
    names.iter().map(|name| fixture(&format!("qemu-virt/acpi-edk2/{name}"))).collect()
}

#[test]
fn qemu_virt_gicv3_its_gets_its_and_the_requester_id_as_device_id() {
    let mut tables = qemu(&["FACP", "GTDT", "SPCR", "MCFG"]);
    tables.extend(edk2(&["APIC.gicv3-its", "IORT.gicv3-its"]));
    let memory = Memory::new(&tables);
    let description = memory.describe(0).expect("bootable ACPI tables");
    assert_eq!(description.its_frames().collect::<Vec<_>>(), vec![Region { base: 0x0808_0000, size: 0x2_0000 }]);
    assert_eq!(description.msi_frames().count(), 0);
    // Requester ID 0x0108 is 00:21.0; the IORT maps 0..0xFFFF to DeviceIDs 0.. unchanged.
    assert_eq!(description.msi_route(0, 0x0108), Some(MsiRoute::Its { registers: 0x0808_0000, device_id: 0x0108 }));
    assert_eq!(description.msi_route(0, 0x4100), Some(MsiRoute::Its { registers: 0x0808_0000, device_id: 0x4100 }));
    // The IORT describes segment 0 only.
    assert_eq!(description.msi_route(1, 0x0108), None);
    // The ITS control and translation frames are mapped like any device.
    assert!(regions(&description).contains(&Region { base: 0x0808_0000, size: 0x2_0000 }));
}

#[test]
fn qemu_virt_v2m_machines_route_to_the_frame_without_a_device_id() {
    let mut tables = qemu(&["FACP", "GTDT", "SPCR", "MCFG"]);
    tables.extend(edk2(&["APIC.gicv3-v2m", "IORT.gicv3-v2m"]));
    let memory = Memory::new(&tables);
    let description = memory.describe(0).expect("bootable ACPI tables");
    assert_eq!(description.its_frames().count(), 0);
    assert_eq!(
        description.msi_frames().collect::<Vec<_>>(),
        vec![description::MsiFrame { registers: Region { base: 0x0802_0000, size: 0x1000 }, spis: Some((80, 64)) }]
    );
    // This IORT has a root complex and no ID mappings: no ITS route, so the frame.
    assert_eq!(description.msi_route(0, 0x0108), Some(MsiRoute::Frame { registers: 0x0802_0000 }));

    // The default GICv2 machine: QEMU's own APIC and IORT.
    let memory = Memory::new(&qemu(&["FACP", "APIC", "GTDT", "SPCR", "MCFG", "IORT"]));
    let description = memory.describe(0).expect("bootable ACPI tables");
    assert_eq!(description.msi_route(0, 0x0008), Some(MsiRoute::Frame { registers: 0x0802_0000 }));
}

#[test]
fn a_machine_without_its_or_frame_has_no_msi_route() {
    // GICv3 with its=off and no MSI frame (QEMU's APIC.its_off).
    let memory = Memory::new(&qemu(&["FACP", "APIC.its_off", "GTDT", "SPCR", "IORT.its_off"]));
    let description = memory.describe(0).expect("bootable ACPI tables");
    assert_eq!(description.msi_route(0, 0x0008), None);
}

/// Append an IORT node: type, revision, mapping count, node-specific bytes
/// from offset 16, then the mappings `(input base, id count - 1, output
/// base, output reference, flags)`. Returns the node's offset in the table.
fn iort_node(table: &mut Vec<u8>, node_type: u8, specific: &[u8], mappings: &[(u32, u32, u32, u32, u32)]) -> usize {
    let offset = table.len();
    let mapping_array = 16 + specific.len();
    let length = mapping_array + mappings.len() * 20;
    table.push(node_type);
    table.extend_from_slice(&(length as u16).to_le_bytes());
    table.push(0);
    table.extend_from_slice(&0u32.to_le_bytes());
    table.extend_from_slice(&(mappings.len() as u32).to_le_bytes());
    table.extend_from_slice(&(if mappings.is_empty() { 0 } else { mapping_array as u32 }).to_le_bytes());
    table.extend_from_slice(specific);
    for (input, count, output, reference, flags) in mappings {
        for value in [input, count, output, reference, flags] {
            table.extend_from_slice(&value.to_le_bytes());
        }
    }
    offset
}

fn iort_table(build: impl FnOnce(&mut Vec<u8>)) -> Vec<u8> {
    let mut table = vec![0u8; 48];
    table[0..4].copy_from_slice(b"IORT");
    table[8] = 5;
    table[10..16].copy_from_slice(b"BZTEST");
    table[40..44].copy_from_slice(&48u32.to_le_bytes());
    build(&mut table);
    let nodes = {
        let mut count = 0u32;
        let mut at = 48;
        while at < table.len() {
            at += u16::from_le_bytes([table[at + 1], table[at + 2]]) as usize;
            count += 1;
        }
        count
    };
    table[36..40].copy_from_slice(&nodes.to_le_bytes());
    rechecked(table)
}

fn iort_of(bytes: &[u8]) -> Result<iort::Iort<'_>, Refusal> {
    iort::Iort::new(Table::new(bytes, "IORT").unwrap())
}

/// A root complex node's fixed fields: memory access properties, ATS
/// attribute, segment number, address size limit and padding to 36 bytes
/// less the 16-byte header.
fn root_complex(segment: u32) -> Vec<u8> {
    let mut specific = vec![0u8; 20];
    specific[12..16].copy_from_slice(&segment.to_le_bytes());
    specific
}

#[test]
fn iort_follows_an_smmu_and_skips_single_mappings_where_they_are_not_allowed() {
    // Layout: ITS group at 48 (24 bytes, ITS 7), SMMUv3 at 72 mapping IDs
    // 0x100..=0x1FF to 0x2000.. at the ITS group, root complex of segment 3
    // mapping 0..=0xFFF to 0x100.. at the SMMU. The SMMU also carries a
    // single mapping, which is a firmware bug on that node type and is ignored.
    let table = iort_table(|table| {
        let mut group = Vec::new();
        group.extend_from_slice(&1u32.to_le_bytes());
        group.extend_from_slice(&7u32.to_le_bytes());
        let its = iort_node(table, 0, &group, &[]);
        assert_eq!(its, 48);
        let smmu = iort_node(table, 4, &[0u8; 40], &[(0, 0, 0x9999, its as u32, 1), (0x100, 0xFF, 0x2000, its as u32, 0)]);
        iort_node(table, 2, &root_complex(3), &[(0, 0xFFF, 0x100, smmu as u32, 0)]);
    });
    let iort = iort_of(&table).expect("well-formed IORT");
    // ID 0x10 -> 0x110 at the SMMU -> 0x2010 at the ITS.
    assert_eq!(iort.its_route(3, 0x10), Some(iort::ItsRoute { its_identifier: 7, device_id: 0x2010 }));
    assert_eq!(iort.its_route(3, 0xFF), Some(iort::ItsRoute { its_identifier: 7, device_id: 0x20FF }));
    // ID 0x100 becomes 0x200 at the SMMU, past its mapping's range (0x100..=0x1FF).
    assert_eq!(iort.its_route(3, 0x100), None);
    // ID 0x1000 is outside the root complex range.
    assert_eq!(iort.its_route(3, 0x1000), None);
    // Wrong segment.
    assert_eq!(iort.its_route(0, 0x10), None);
}

#[test]
fn iort_single_mapping_on_a_root_complex_ignores_the_input_id() {
    let table = iort_table(|table| {
        let mut group = Vec::new();
        group.extend_from_slice(&2u32.to_le_bytes());
        group.extend_from_slice(&4u32.to_le_bytes());
        group.extend_from_slice(&5u32.to_le_bytes());
        let its = iort_node(table, 0, &group, &[]);
        iort_node(table, 2, &root_complex(0), &[(0, 0, 0x42, its as u32, 1)]);
    });
    let iort = iort_of(&table).unwrap();
    // The first ITS of the group serves the device.
    assert_eq!(iort.its_route(0, 0xABCD), Some(iort::ItsRoute { its_identifier: 4, device_id: 0x42 }));
}

#[test]
fn iort_refusals() {
    let well_formed = iort_table(|table| {
        let its = iort_node(table, 0, &[1, 0, 0, 0, 0, 0, 0, 0], &[]);
        iort_node(table, 2, &root_complex(0), &[(0, 0xFFFF, 0, its as u32, 0)]);
    });
    assert!(iort_of(&well_formed).is_ok());

    // A node Length past the end of the table.
    let mut broken = well_formed.clone();
    broken[48 + 1] = 0xFF;
    assert!(matches!(iort_of(&rechecked(broken)), Err(Refusal::Malformed("IORT", _))));
    // A mapping array outside its node.
    let mut broken = well_formed.clone();
    let root_complex_at = 48 + 24;
    broken[root_complex_at + 8..root_complex_at + 12].copy_from_slice(&9u32.to_le_bytes());
    assert!(matches!(iort_of(&rechecked(broken)), Err(Refusal::Malformed("IORT", _))));
    // An ITS group that claims more ITSs than it holds.
    let mut broken = well_formed.clone();
    broken[48 + 16..48 + 20].copy_from_slice(&9u32.to_le_bytes());
    assert!(matches!(iort_of(&rechecked(broken)), Err(Refusal::Malformed("IORT", _))));
    // A table shorter than its fixed fields.
    let mut short = well_formed[..40].to_vec();
    short = rechecked(short);
    assert!(matches!(iort_of(&short), Err(Refusal::Malformed("IORT", _))));
    // A mapping loop (two SMMUs pointing at each other) ends, finding nothing.
    let looping = iort_table(|table| {
        let first = table.len();
        let second = first + 16 + 40 + 20;
        iort_node(table, 4, &[0u8; 40], &[(0, 0xFFFF, 0, second as u32, 0)]);
        iort_node(table, 4, &[0u8; 40], &[(0, 0xFFFF, 0, first as u32, 0)]);
        iort_node(table, 2, &root_complex(0), &[(0, 0xFFFF, 0, first as u32, 0)]);
    });
    assert_eq!(iort_of(&looping).unwrap().its_route(0, 1), None);
}

#[test]
fn iort_root_complex_says_whether_dma_is_coherent() {
    // QEMU's IORT marks its root complex coherent (Cache Coherent Attribute 1).
    let memory = Memory::new(&qemu(&["FACP", "APIC", "GTDT", "SPCR", "MCFG", "IORT"]));
    let description = memory.describe(0).expect("bootable ACPI tables");
    assert!(description.pci_dma_coherent(0));
    // A segment the IORT does not describe is not coherent (decision D14).
    assert!(!description.pci_dma_coherent(5));

    let table_with = |attribute: u32| {
        iort_table(|table| {
            let mut specific = root_complex(2);
            specific[0..4].copy_from_slice(&attribute.to_le_bytes());
            iort_node(table, 2, &specific, &[]);
        })
    };
    let coherent = table_with(1);
    let non_coherent = table_with(0);
    assert_eq!(iort_of(&coherent).unwrap().root_complex_coherent(2), Some(true));
    assert_eq!(iort_of(&non_coherent).unwrap().root_complex_coherent(2), Some(false));
    assert_eq!(iort_of(&coherent).unwrap().root_complex_coherent(3), None);
}
