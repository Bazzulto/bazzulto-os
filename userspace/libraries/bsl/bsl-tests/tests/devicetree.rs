#![allow(dead_code)] // the kernel uses parts of fdt.rs and machine.rs these tests do not.

// Host tests of the kernel's devicetree reader on every DTB fixture in
// tests/firmware/ (release 1.1 phase P2, decision D3). The kernel files are
// included with #[path], so the code tested here is the code that boots.
// Each expected value is the one tests/firmware/README.md and the fixture's
// own source (`dtc -I dtb -O dts <file>`) state.

// At the crate root, so `machine.rs`'s `super::fdt` and
// `super::description` resolve as they do in the kernel.
#[path = "../../../../../kernel/src/firmware/description.rs"]
mod description;
#[path = "../../../../../kernel/src/firmware/devicetree/fdt.rs"]
mod fdt;
#[path = "../../../../../kernel/src/firmware/devicetree/machine.rs"]
mod machine;

use description::{EcamWindow, MsiFrame, MsiRoute, PciRange, PciSpace};
use fdt::{Fdt, FdtError};
use machine::{
    describe, Console, ConsoleUart, Interrupt, InterruptController, MachineDescription, PsciConduit, Refusal,
    Region, Trigger, UartKind,
};

const FIXTURES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../../../tests/firmware");

fn fixture(path: &str) -> Vec<u8> {
    std::fs::read(format!("{FIXTURES}/{path}")).unwrap_or_else(|error| panic!("{path}: {error}"))
}

fn level(intid: u32) -> Option<Interrupt> {
    Some(Interrupt { intid, trigger: Trigger::Level })
}

fn edge(intid: u32) -> Option<Interrupt> {
    Some(Interrupt { intid, trigger: Trigger::Edge })
}

fn machine(blob: &[u8]) -> MachineDescription<'_> {
    describe(Fdt::new(blob).expect("valid devicetree"), 0).expect("bootable devicetree")
}

fn gic_v3_redistributors(description: &MachineDescription) -> (Region, Vec<Region>) {
    match description.interrupt_controller {
        InterruptController::GicV3 { distributor, redistributors } => (distributor, redistributors.iter().collect()),
        InterruptController::GicV2 { .. } => panic!("expected a GICv3"),
    }
}

/// What every QEMU `virt` DTB has, whatever its options.
fn check_qemu_virt_common(description: &MachineDescription, conduit: PsciConduit) {
    assert_eq!(description.psci, Some(conduit));
    assert_eq!(description.timer.virtual_el1.map(|interrupt| interrupt.intid), Some(27));
    assert_eq!(description.timer.physical_el2.map(|interrupt| interrupt.intid), Some(26));
    assert_eq!(
        description.console,
        Console::Uart(ConsoleUart {
            kind: UartKind::Pl011,
            registers: Region { base: 0x0900_0000, size: 0x1000 },
            interrupt: level(33),
        })
    );
    assert_eq!(description.real_time_clock, Some(Region { base: 0x0901_0000, size: 0x1000 }));
    let virtio: Vec<_> = description.virtio_mmio_nodes().collect();
    assert_eq!(virtio.len(), 32);
    for (slot, node) in virtio.iter().enumerate() {
        assert_eq!(node.registers, Region { base: 0x0A00_0000 + slot as u64 * 0x200, size: 0x200 });
        assert_eq!(node.interrupt, edge(48 + slot as u32));
    }
}

#[test]
fn qemu_virt_gicv2() {
    let blob = fixture("qemu-virt/dtb/virt-gicv2.dtb");
    let description = machine(&blob);
    assert_eq!(description.cpu_count, 1);
    match description.interrupt_controller {
        InterruptController::GicV2 { distributor, cpu_interface } => {
            assert_eq!(distributor, Region { base: 0x0800_0000, size: 0x10000 });
            assert_eq!(cpu_interface, Region { base: 0x0801_0000, size: 0x10000 });
        }
        InterruptController::GicV3 { .. } => panic!("expected a GICv2"),
    }
    check_qemu_virt_common(&description, PsciConduit::Hvc);
    // The timer flags carry a CPU mask in bits [15:8] (0x104): still level.
    assert_eq!(description.timer.virtual_el1, level(27));
}

#[test]
fn qemu_virt_gicv3_variants() {
    for (file, cpus, conduit) in [
        ("virt-gicv3.dtb", 1, PsciConduit::Hvc),
        ("virt-gicv3-its.dtb", 1, PsciConduit::Hvc),
        ("virt-gicv3-its-smp4.dtb", 4, PsciConduit::Hvc),
        ("virt-el2-gicv3-smp2.dtb", 2, PsciConduit::Smc),
    ] {
        let blob = fixture(&format!("qemu-virt/dtb/{file}"));
        let description = machine(&blob);
        assert_eq!(description.cpu_count, cpus, "{file}");
        let (distributor, redistributors) = gic_v3_redistributors(&description);
        assert_eq!(distributor, Region { base: 0x0800_0000, size: 0x10000 }, "{file}");
        assert_eq!(redistributors, vec![Region { base: 0x080A_0000, size: 0xF6_0000 }], "{file}");
        check_qemu_virt_common(&description, conduit);
    }
}

#[test]
fn qemu_virt_boot_cpu_must_be_listed() {
    let blob = fixture("qemu-virt/dtb/virt-gicv3-its-smp4.dtb");
    let tree = Fdt::new(&blob).unwrap();
    for affinity in 0..4 {
        assert!(describe(tree, affinity).is_ok());
    }
    assert_eq!(describe(tree, 4).err(), Some(Refusal::BootCpuNotListed(4)));
}

#[test]
fn arm_fvp_base_revc() {
    let blob = fixture("arm-fvp-base-revc/dtb/fvp-base-revc.dtb");
    let tree = Fdt::new(&blob).unwrap();
    // 8 PEs with MPIDRs 0x0-0x300 and 0x10000-0x10300.
    for affinity in [0x0, 0x100, 0x300, 0x10000, 0x10300] {
        assert_eq!(describe(tree, affinity).ok().map(|machine| machine.cpu_count), Some(8));
    }
    assert_eq!(describe(tree, 0x1).err(), Some(Refusal::BootCpuNotListed(0x1)));
    let description = describe(tree, 0).unwrap();
    let (distributor, redistributors) = gic_v3_redistributors(&description);
    assert_eq!(distributor, Region { base: 0x2F00_0000, size: 0x10000 });
    assert_eq!(redistributors, vec![Region { base: 0x2F10_0000, size: 0x20_0000 }]);
    assert_eq!(description.psci, Some(PsciConduit::Smc));
    // Flags 0x08: level, active low. The GIC has no polarity control.
    assert_eq!(description.timer.virtual_el1, level(27));
    assert_eq!(description.timer.physical_el2, level(26));
    // stdout-path = "serial0:115200n8": an alias with options, a node three
    // buses down (iofpga 0x90000 -> motherboard 3:0 -> 0x1c000000), and an
    // interrupt through the interrupt-map of bus@8000000 (5 -> SPI 5).
    assert_eq!(
        description.console,
        Console::Uart(ConsoleUart {
            kind: UartKind::Pl011,
            registers: Region { base: 0x1C09_0000, size: 0x1000 },
            interrupt: level(37),
        })
    );
    assert_eq!(description.real_time_clock, Some(Region { base: 0x1C17_0000, size: 0x1000 }));
    // virtio@200000 is status = "disabled".
    let virtio: Vec<_> = description.virtio_mmio_nodes().map(|node| (node.registers.base, node.interrupt)).collect();
    assert_eq!(virtio, vec![(0x1C13_0000, level(74)), (0x1C14_0000, level(75)), (0x1C15_0000, level(76))]);
}

#[test]
fn raspberry_pi_4() {
    let blob = fixture("raspberry-pi-4/dtb/bcm2711-rpi-4-b.dtb");
    let description = machine(&blob);
    assert_eq!(description.cpu_count, 4);
    // gic-400 in /soc at 0x40041000, which soc's ranges map to 0xff800000 + 0x41000.
    match description.interrupt_controller {
        InterruptController::GicV2 { distributor, cpu_interface } => {
            assert_eq!(distributor, Region { base: 0xFF84_1000, size: 0x1000 });
            assert_eq!(cpu_interface, Region { base: 0xFF84_2000, size: 0x2000 });
        }
        InterruptController::GicV3 { .. } => panic!("expected a GICv2"),
    }
    // spin-table CPUs, no /psci node: no PSCI.
    assert_eq!(description.psci, None);
    // No stdout-path in this DTB (the firmware adds it at boot).
    assert_eq!(description.console, Console::None);
    assert_eq!(description.timer.virtual_el1, level(27));
    assert_eq!(description.real_time_clock, None);
    assert_eq!(description.virtio_mmio_nodes().count(), 0);
}

#[test]
fn device_regions_cover_every_device() {
    let blob = fixture("qemu-virt/dtb/virt-gicv2.dtb");
    let description = machine(&blob);
    let mut regions = Vec::new();
    description.for_each_device_region(|region| regions.push(region));
    // Distributor, CPU interface, UART, RTC, 32 virtio-mmio slots, the
    // GICv2m frame, the ECAM window.
    assert_eq!(regions.len(), 38);
    assert!(regions.contains(&Region { base: 0x0900_0000, size: 0x1000 }));
}

#[test]
fn paths_aliases_and_parents() {
    let blob = fixture("arm-fvp-base-revc/dtb/fvp-base-revc.dtb");
    let tree = Fdt::new(&blob).unwrap();
    let serial = tree.find_node_by_path_or_alias("serial0:115200n8").unwrap();
    assert_eq!(serial.name(), "serial@90000");
    assert_eq!(serial.parent().unwrap().name(), "iofpga-bus@300000000");
    assert_eq!(tree.find_node("/psci").unwrap().property_str("method"), Some("smc"));
    // A component without a unit address matches a name with one.
    assert!(tree.find_node("/cpus/cpu").is_some());
    assert!(tree.find_node("/no-such-node").is_none());
    assert!(tree.root().parent().is_none());
}

#[test]
fn every_fixture_parses() {
    let mut count = 0;
    for directory in ["qemu-virt/dtb", "arm-fvp-base-revc/dtb", "raspberry-pi-4/dtb"] {
        for entry in std::fs::read_dir(format!("{FIXTURES}/{directory}")).unwrap() {
            let path = entry.unwrap().path();
            let blob = std::fs::read(&path).unwrap();
            let tree = Fdt::new(&blob).unwrap_or_else(|error| panic!("{}: {error:?}", path.display()));
            assert_eq!(tree.total_size(), blob.len(), "{}", path.display());
            assert!(tree.nodes().count() > 10);
            count += 1;
        }
    }
    assert_eq!(count, 8);
}

#[test]
fn broken_blobs_are_refused() {
    let blob = fixture("qemu-virt/dtb/virt-gicv2.dtb");
    assert_eq!(Fdt::new(&blob[..8]).err(), Some(FdtError::Truncated));
    assert_eq!(Fdt::new(&blob[..blob.len() - 1]).err(), Some(FdtError::Truncated));

    let mut bad_magic = blob.clone();
    bad_magic[0] = 0;
    assert_eq!(Fdt::new(&bad_magic).err(), Some(FdtError::BadMagic));

    let mut old_version = blob.clone();
    old_version[20..24].copy_from_slice(&16u32.to_be_bytes());
    assert_eq!(Fdt::new(&old_version).err(), Some(FdtError::UnsupportedVersion));

    // Replace the first token (FDT_BEGIN_NODE of the root) with 0x7.
    let structure_offset = u32::from_be_bytes(blob[8..12].try_into().unwrap()) as usize;
    let mut bad_token = blob.clone();
    bad_token[structure_offset..structure_offset + 4].copy_from_slice(&7u32.to_be_bytes());
    assert_eq!(Fdt::new(&bad_token).err(), Some(FdtError::Malformed));

    // Every truncation of the structure block is caught, never a panic.
    let structure_size = u32::from_be_bytes(blob[36..40].try_into().unwrap()) as usize;
    for cut in (0..structure_size).step_by(4) {
        let mut short = blob.clone();
        short[36..40].copy_from_slice(&(cut as u32).to_be_bytes());
        assert!(Fdt::new(&short).is_err(), "structure cut at {cut}");
    }
}

#[test]
fn a_tree_without_a_gic_is_refused() {
    // Same machine, GIC compatible renamed: no supported controller left.
    let blob = fixture("qemu-virt/dtb/virt-gicv2.dtb");
    let needle = b"arm,cortex-a15-gic";
    let position = blob.windows(needle.len()).position(|window| window == needle).unwrap();
    let mut renamed = blob.clone();
    renamed[position..position + 3].copy_from_slice(b"xxx");
    let tree = Fdt::new(&renamed).unwrap();
    assert_eq!(describe(tree, 0).err(), Some(Refusal::NoGic));
}

// ---------------------------------------------------------------------------
// PCIe host bridges (release 1.1 phase P4)
// ---------------------------------------------------------------------------

#[test]
fn qemu_virt_pcie_window_and_ranges() {
    for name in ["virt-gicv2", "virt-gicv3", "virt-gicv3-its", "virt-gicv3-its-smp4", "virt-el2-gicv3-smp2"] {
        let blob = fixture(&format!("qemu-virt/dtb/{name}.dtb"));
        let description = machine(&blob);
        // `reg` is 0x4010000000 + 256 MiB, `bus-range` 0-255, `linux,pci-domain` 0.
        assert_eq!(
            description.ecam_windows().collect::<Vec<_>>(),
            vec![EcamWindow { segment: 0, first_bus: 0, last_bus: 255, base: 0x40_1000_0000 }],
            "{name}"
        );
        let range = |space, pci_address, cpu_address, size| PciRange { segment: 0, space, pci_address, cpu_address, size };
        assert_eq!(
            description.pci_ranges().collect::<Vec<_>>(),
            vec![
                range(PciSpace::Io, 0, 0x3eff_0000, 0x1_0000),
                range(PciSpace::Memory32, 0x1000_0000, 0x1000_0000, 0x2eff_0000),
                range(PciSpace::Memory64, 0x80_0000_0000, 0x80_0000_0000, 0x80_0000_0000),
            ],
            "{name}"
        );
        let mut regions = Vec::new();
        description.for_each_device_region(|region| regions.push(region));
        assert!(regions.contains(&Region { base: 0x40_1000_0000, size: 0x1000_0000 }), "{name}");
    }
}

#[test]
fn fvp_pcie_has_one_memory_window_and_no_io() {
    let blob = fixture("arm-fvp-base-revc/dtb/fvp-base-revc.dtb");
    let description = machine(&blob);
    assert_eq!(
        description.ecam_windows().collect::<Vec<_>>(),
        vec![EcamWindow { segment: 0, first_bus: 0, last_bus: 255, base: 0x4000_0000 }]
    );
    // No `linux,pci-domain`: the first host is segment 0.
    assert_eq!(
        description.pci_ranges().collect::<Vec<_>>(),
        vec![PciRange { segment: 0, space: PciSpace::Memory32, pci_address: 0x5000_0000, cpu_address: 0x5000_0000, size: 0x1000_0000 }]
    );
}

#[test]
fn a_board_without_an_ecam_host_has_no_pcie() {
    // The Raspberry Pi 4's PCIe node is `brcm,bcm2711-pcie`, not ECAM.
    let blob = fixture("raspberry-pi-4/dtb/bcm2711-rpi-4-b.dtb");
    let description = machine(&blob);
    assert_eq!(description.ecam_windows().count(), 0);
    assert_eq!(description.pci_ranges().count(), 0);
}

/// Replace the value of property `name` of the first node whose name starts
/// with `node_prefix`, keeping its length (the blob is patched in place).
fn patch_property(blob: &mut [u8], node_prefix: &str, name: &str, value: &[u32]) {
    let be = |bytes: &[u8], at: usize| u32::from_be_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
    let (structure, strings) = (be(blob, 8), be(blob, 12));
    let mut position = structure;
    let mut node = String::new();
    loop {
        match be(blob, position) {
            1 => {
                let end = blob[position + 4..].iter().position(|&byte| byte == 0).unwrap();
                node = String::from_utf8(blob[position + 4..position + 4 + end].to_vec()).unwrap();
                position += (4 + end + 1 + 3) & !3;
            }
            2 | 4 => position += 4,
            3 => {
                let (length, name_offset) = (be(blob, position + 4), be(blob, position + 8));
                let name_start = strings + name_offset;
                let found = &blob[name_start..name_start + blob[name_start..].iter().position(|&byte| byte == 0).unwrap()];
                if node.starts_with(node_prefix) && found == name.as_bytes() {
                    assert_eq!(length, value.len() * 4, "{name} has another length");
                    for (index, cell) in value.iter().enumerate() {
                        blob[position + 12 + index * 4..position + 16 + index * 4].copy_from_slice(&cell.to_be_bytes());
                    }
                    return;
                }
                position += 12 + ((length + 3) & !3);
            }
            _ => panic!("{node_prefix}: no property {name}"),
        }
    }
}

fn refused_pcie(edit: impl Fn(&mut Vec<u8>)) -> Refusal {
    let mut blob = fixture("qemu-virt/dtb/virt-gicv2.dtb");
    edit(&mut blob);
    describe(Fdt::new(&blob).unwrap(), 0).err().expect("a refused devicetree")
}

#[test]
fn a_contradictory_pcie_node_is_refused() {
    let is_pcie_refusal = |refusal: Refusal| matches!(refusal, Refusal::Devicetree(what) if what.contains("pci-host-ecam-generic"));
    // bus-range with the last bus below the first, and past bus 255.
    assert!(is_pcie_refusal(refused_pcie(|blob| patch_property(blob, "pcie@", "bus-range", &[9, 8]))));
    assert!(is_pcie_refusal(refused_pcie(|blob| patch_property(blob, "pcie@", "bus-range", &[0, 256]))));
    // reg too small for 256 buses (1 MiB each): 1 MiB.
    assert!(is_pcie_refusal(refused_pcie(|blob| patch_property(blob, "pcie@", "reg", &[0x40, 0x1000_0000, 0, 0x10_0000]))));
    // reg that wraps the address space.
    assert!(is_pcie_refusal(refused_pcie(|blob| patch_property(blob, "pcie@", "reg", &[u32::MAX, u32::MAX - 0xFFF, 0, 0x1000_0000]))));
    // A segment that does not fit 16 bits.
    assert!(is_pcie_refusal(refused_pcie(|blob| patch_property(blob, "pcie@", "linux,pci-domain", &[0x1_0001]))));
    // With 16 buses, 16 MiB of reg is enough and the node is accepted.
    let mut blob = fixture("qemu-virt/dtb/virt-gicv2.dtb");
    patch_property(&mut blob, "pcie@", "bus-range", &[0, 15]);
    let description = machine(&blob);
    assert_eq!(description.ecam_windows().next().unwrap().last_bus, 15);
}

// ---------------------------------------------------------------------------
// MSI targets (release 1.1 phase P5): msi-map, msi-parent, ITS and v2m nodes
// ---------------------------------------------------------------------------

fn regions_of(description: &MachineDescription) -> Vec<Region> {
    let mut regions = Vec::new();
    description.for_each_device_region(|region| regions.push(region));
    regions
}

#[test]
fn qemu_virt_its_dtbs_route_to_the_its_with_the_requester_id() {
    for name in ["virt-gicv3-its", "virt-gicv3-its-smp4", "virt-el2-gicv3-smp2"] {
        let blob = fixture(&format!("qemu-virt/dtb/{name}.dtb"));
        let description = machine(&blob);
        assert_eq!(description.its_frames().collect::<Vec<_>>(), vec![Region { base: 0x0808_0000, size: 0x2_0000 }], "{name}");
        assert_eq!(description.msi_frames().count(), 0, "{name}");
        // `msi-map = <0 &its 0 0x10000>`: the DeviceID is the requester ID.
        assert_eq!(description.msi_route(0, 0x0108), Some(MsiRoute::Its { registers: 0x0808_0000, device_id: 0x0108 }), "{name}");
        assert_eq!(description.msi_route(0, 0xFFFF), Some(MsiRoute::Its { registers: 0x0808_0000, device_id: 0xFFFF }), "{name}");
        // Past the map's 0x10000 IDs, and a segment the tree does not have.
        assert_eq!(description.msi_route(0, 0x1_0000), None, "{name}");
        assert_eq!(description.msi_route(1, 0x0108), None, "{name}");
        assert!(regions_of(&description).contains(&Region { base: 0x0808_0000, size: 0x2_0000 }), "{name}");
    }
}

#[test]
fn qemu_virt_v2m_dtbs_route_to_the_frame() {
    // GICv2 + v2m, and GICv3 + v2m (`msi=gicv2m`): `msi-map` names the v2m node.
    for name in ["virt-gicv2", "virt-gicv3-v2m"] {
        let blob = fixture(&format!("qemu-virt/dtb/{name}.dtb"));
        let description = machine(&blob);
        assert_eq!(description.its_frames().count(), 0, "{name}");
        // QEMU states no SPI range in the node: the driver reads `MSI_TYPER`.
        assert_eq!(
            description.msi_frames().collect::<Vec<_>>(),
            vec![MsiFrame { registers: Region { base: 0x0802_0000, size: 0x1000 }, spis: None }],
            "{name}"
        );
        assert_eq!(description.msi_route(0, 0x0108), Some(MsiRoute::Frame { registers: 0x0802_0000 }), "{name}");
        assert!(regions_of(&description).contains(&Region { base: 0x0802_0000, size: 0x1000 }), "{name}");
    }
}

#[test]
fn a_gicv3_without_its_or_frame_has_no_msi_target() {
    let blob = fixture("qemu-virt/dtb/virt-gicv3.dtb");
    let description = machine(&blob);
    assert_eq!(description.its_frames().count(), 0);
    assert_eq!(description.msi_frames().count(), 0);
    // `msi-map` is absent: no controller is named.
    assert_eq!(description.msi_route(0, 0x0108), None);
}

#[test]
fn fvp_routes_to_its_through_msi_map() {
    let blob = fixture("arm-fvp-base-revc/dtb/fvp-base-revc.dtb");
    let description = machine(&blob);
    assert_eq!(description.its_frames().collect::<Vec<_>>(), vec![Region { base: 0x2f02_0000, size: 0x2_0000 }]);
    assert_eq!(description.msi_route(0, 0x0010), Some(MsiRoute::Its { registers: 0x2f02_0000, device_id: 0x0010 }));
}

#[test]
fn dma_coherence_comes_from_dma_coherent_properties() {
    // QEMU `virt` marks its PCIe host bridge and every virtio-mmio node.
    let blob = fixture("qemu-virt/dtb/virt-gicv2.dtb");
    let description = machine(&blob);
    assert!(description.pci_dma_coherent(0));
    assert!(description.virtio_mmio_nodes().all(|node| node.dma_coherent));
    // No host bridge for that segment: not coherent (decision D14).
    assert!(!description.pci_dma_coherent(9));
}
