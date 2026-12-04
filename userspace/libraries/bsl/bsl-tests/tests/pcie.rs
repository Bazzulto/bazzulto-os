#![allow(dead_code)] // the kernel uses parts of description.rs these tests do not.

// Host tests of the PCIe enumeration (release 1.1 phase P4) on a fake
// configuration space. The kernel file is included with #[path], so the
// code tested here is the code that boots. The fake behaves as the PCIe
// Base specification says a BAR does (§7.5.1.2.1): writing all ones leaves
// only the implemented address bits set, the low bits read as the BAR's
// type, and a restore writes the old value back.

// At the crate root, so `config.rs`'s `super::description` resolves as it
// does in the kernel's `drivers::pcie`.
#[path = "../../../../../kernel/src/firmware/description.rs"]
mod description;
#[path = "../../../../../kernel/src/drivers/pcie/config.rs"]
mod config;
#[path = "../../../../../kernel/src/drivers/pcie/msi.rs"]
mod msi;
// The virtio-pci capability parser names `crate::drivers::pcie::config`,
// where it lives in the kernel.
mod drivers {
    pub mod pcie {
        pub(crate) use crate::config;
    }
}
#[path = "../../../../../kernel/src/drivers/virtio/capability.rs"]
mod capability;
use capability::{Layout, Refusal, Structure};

use config::{enumerate, Bar, BridgeBuses, ConfigSpace, Function};
use description::{EcamWindow, PciRange, PciSpace};
use std::cell::RefCell;
use std::collections::HashMap;

/// How one BAR of a fake function is built.
#[derive(Clone, Copy)]
enum BarSpec {
    Mem32 { size: u32, address: u32 },
    /// `address_bits`: how many address bits the device implements.
    Mem64 { size: u64, address: u64, prefetchable: bool, address_bits: u32 },
    Io { size: u32, address: u32 },
}

struct FakeFunction {
    registers: [u32; 1024],
    /// Per dword offset: the bits a write can change (BARs only).
    writable: HashMap<usize, u32>,
}

#[derive(Default)]
struct Fake {
    functions: RefCell<HashMap<(u8, u8), FakeFunction>>,
    /// Every write, to check that BARs and Command are restored.
    writes: RefCell<Vec<(u8, u8, u16, u32)>>,
}

const VENDOR: u16 = 0x1af4;

impl Fake {
    /// Add a function: `class` is base << 16 | sub << 8 | interface,
    /// `header_type` includes bit 7 for multi-function.
    fn add(&self, bus: u8, devfn: u8, device_id: u16, class: u32, header_type: u8, bars: &[BarSpec]) -> &Self {
        let mut function = FakeFunction { registers: [0; 1024], writable: HashMap::new() };
        function.registers[0] = VENDOR as u32 | (device_id as u32) << 16;
        function.registers[1] = 0x0006; // Command: memory decode and bus master on
        function.registers[2] = class << 8 | 1; // revision 1
        function.registers[3] = (header_type as u32) << 16;
        let mut slot = 4;
        for spec in bars {
            match *spec {
                BarSpec::Mem32 { size, address } => {
                    function.registers[slot] = address;
                    function.writable.insert(slot, !(size - 1) & !0xF);
                    slot += 1;
                }
                BarSpec::Mem64 { size, address, prefetchable, address_bits } => {
                    let flags = 0b100 | if prefetchable { 0b1000 } else { 0 };
                    let implemented = (!(size - 1) & (u64::MAX >> (64 - address_bits))) & !0xF;
                    function.registers[slot] = (address as u32 & !0xF) | flags;
                    function.registers[slot + 1] = (address >> 32) as u32;
                    function.writable.insert(slot, implemented as u32);
                    function.writable.insert(slot + 1, (implemented >> 32) as u32);
                    slot += 2;
                }
                BarSpec::Io { size, address } => {
                    function.registers[slot] = address | 1;
                    function.writable.insert(slot, !(size - 1) & !3);
                    slot += 1;
                }
            }
        }
        self.functions.borrow_mut().insert((bus, devfn), function);
        self
    }

    fn set(&self, bus: u8, devfn: u8, offset: usize, value: u32) {
        self.functions.borrow_mut().get_mut(&(bus, devfn)).unwrap().registers[offset / 4] = value;
    }

    /// Let writes change `mask` of the dword at `offset` (capability registers).
    fn make_writable(&self, bus: u8, devfn: u8, offset: usize, mask: u32) {
        self.functions.borrow_mut().get_mut(&(bus, devfn)).unwrap().writable.insert(offset / 4, mask);
    }

    fn get(&self, bus: u8, devfn: u8, offset: usize) -> u32 {
        self.functions.borrow()[&(bus, devfn)].registers[offset / 4]
    }
}

impl ConfigSpace for Fake {
    fn read32(&self, bus: u8, devfn: u8, offset: u16) -> u32 {
        assert_eq!(offset % 4, 0);
        self.functions.borrow().get(&(bus, devfn)).map_or(u32::MAX, |function| function.registers[offset as usize / 4])
    }

    fn write32(&self, bus: u8, devfn: u8, offset: u16, value: u32) {
        self.writes.borrow_mut().push((bus, devfn, offset, value));
        if let Some(function) = self.functions.borrow_mut().get_mut(&(bus, devfn)) {
            let index = offset as usize / 4;
            match function.writable.get(&index) {
                Some(&mask) => function.registers[index] = function.registers[index] & !mask | value & mask,
                None if index == 1 => function.registers[1] = value,
                None => {}
            }
        }
    }
}

const WINDOW: EcamWindow = EcamWindow { segment: 0, first_bus: 0, last_bus: 255, base: 0x10_0000_0000 };
const ENDPOINT: u8 = 0;
const BRIDGE: u8 = 1;
const MULTIFUNCTION: u8 = 0x80;
const OTHER_CLASS: u32 = 0x00ff00;

fn found(fake: &Fake, window: &EcamWindow, ranges: &[PciRange]) -> Vec<Function> {
    let mut functions = Vec::new();
    enumerate(fake, window, ranges, |function| functions.push(function));
    functions
}

#[test]
fn bars_are_sized_and_read_as_firmware_placed_them() {
    let fake = Fake::default();
    fake.add(0, 3 << 3, 0x1044, OTHER_CLASS, ENDPOINT, &[
        BarSpec::Io { size: 0x20, address: 0x1000 },
        BarSpec::Mem32 { size: 0x1000, address: 0x1064_2000 },
        BarSpec::Mem64 { size: 0x4000, address: 0x80_0020_0000, prefetchable: true, address_bits: 64 },
    ]);
    let functions = found(&fake, &WINDOW, &[]);
    assert_eq!(functions.len(), 1);
    let function = functions[0];
    assert_eq!((function.vendor_id, function.device_id), (VENDOR, 0x1044));
    assert_eq!((function.class_base, function.class_sub, function.class_interface), (0, 0xff, 0));
    assert_eq!(function.revision, 1);
    assert_eq!(function.location.device(), 3);
    assert_eq!(function.config_address, WINDOW.base + (3 << 15));
    assert_eq!(function.bars, [
        Bar::Io { address: 0x1000, size: 0x20 },
        Bar::Memory { address: 0x1064_2000, size: 0x1000, prefetchable: false, is_64bit: false },
        Bar::Memory { address: 0x80_0020_0000, size: 0x4000, prefetchable: true, is_64bit: true },
        Bar::Absent,
        Bar::Absent,
        Bar::Absent,
    ]);
    assert!(function.first_unusable_bar().is_none());
    // Sizing left the device as firmware had it: BARs and Command restored,
    // decode turned off in between.
    assert_eq!(fake.get(0, 3 << 3, 0x10), 0x1001);
    assert_eq!(fake.get(0, 3 << 3, 0x14), 0x1064_2000);
    assert_eq!(fake.get(0, 3 << 3, 0x18), 0x0020_0000 | 0b1100);
    assert_eq!(fake.get(0, 3 << 3, 0x1c), 0x80);
    assert_eq!(fake.get(0, 3 << 3, 0x04), 0x0006);
    let command_writes: Vec<u32> = fake.writes.borrow().iter().filter(|write| write.2 == 4).map(|write| write.3).collect();
    assert_eq!(command_writes, [0x0004, 0x0006]);
}

#[test]
fn a_64_bit_bar_with_fewer_address_bits_is_sized_by_its_lowest_set_bit() {
    let fake = Fake::default();
    fake.add(0, 0, 1, OTHER_CLASS, ENDPOINT, &[
        BarSpec::Mem64 { size: 0x10_0000, address: 0x20_0010_0000, prefetchable: false, address_bits: 40 },
    ]);
    assert_eq!(
        found(&fake, &WINDOW, &[])[0].bars[0],
        Bar::Memory { address: 0x20_0010_0000, size: 0x10_0000, prefetchable: false, is_64bit: true }
    );
}

#[test]
fn a_bar_firmware_left_at_zero_is_unassigned() {
    let fake = Fake::default();
    fake.add(0, 8, 1, OTHER_CLASS, ENDPOINT, &[
        BarSpec::Mem32 { size: 0x1000, address: 0x1000_0000 },
        BarSpec::Io { size: 0x20, address: 0 },
    ]);
    let function = found(&fake, &WINDOW, &[])[0];
    assert_eq!(function.bars[1], Bar::Unassigned { size: 0x20 });
    assert_eq!(function.first_unusable_bar(), Some((1, Bar::Unassigned { size: 0x20 })));

    let memory = Fake::default();
    memory.add(0, 8, 1, OTHER_CLASS, ENDPOINT, &[BarSpec::Mem64 { size: 0x4000, address: 0, prefetchable: true, address_bits: 64 }]);
    assert_eq!(found(&memory, &WINDOW, &[])[0].first_unusable_bar(), Some((0, Bar::Unassigned { size: 0x4000 })));
}

#[test]
fn bars_are_checked_against_the_host_bridge_windows_of_their_segment() {
    let range = |segment, space, pci_address, size| PciRange { segment, space, pci_address, cpu_address: pci_address, size };
    let ranges = [
        range(0, PciSpace::Memory32, 0x1000_0000, 0x2eff_0000),
        range(0, PciSpace::Memory64, 0x80_0000_0000, 0x80_0000_0000),
        range(0, PciSpace::Io, 0, 0x1_0000),
        // Another segment's windows say nothing about this one.
        range(1, PciSpace::Memory32, 0x5000_0000, 0x1000),
    ];
    let fake = Fake::default();
    fake.add(0, 0, 1, OTHER_CLASS, ENDPOINT, &[
        BarSpec::Mem32 { size: 0x1000, address: 0x1000_0000 },       // first byte of the window
        BarSpec::Mem32 { size: 0x1000, address: 0x3eff_f000 },       // runs past the window's end
        BarSpec::Mem64 { size: 0x4000, address: 0x80_0010_0000, prefetchable: true, address_bits: 64 },
        BarSpec::Mem32 { size: 0x1000, address: 0x5000_0000 },       // another segment's window
        BarSpec::Io { size: 0x20, address: 0x1000 },
    ]);
    let bars = found(&fake, &WINDOW, &ranges)[0].bars;
    assert!(matches!(bars[0], Bar::Memory { .. }));
    assert_eq!(bars[1], Bar::OutsideWindows { address: 0x3eff_f000, size: 0x1000 });
    assert!(matches!(bars[2], Bar::Memory { is_64bit: true, .. }));
    // The 64-bit BAR 2 takes slot 3 as its upper half.
    assert_eq!(bars[3], Bar::Absent);
    assert_eq!(bars[4], Bar::OutsideWindows { address: 0x5000_0000, size: 0x1000 });
    assert_eq!(bars[5], Bar::Io { address: 0x1000, size: 0x20 });
}

#[test]
fn a_bridge_has_two_bars_and_a_bus_range() {
    let fake = Fake::default();
    fake.add(0, 2 << 3, 0x000c, 0x060400, BRIDGE, &[BarSpec::Mem32 { size: 0x1000, address: 0x1064_1000 }]);
    fake.set(0, 2 << 3, 0x18, 0x0000_0100 | 0x0003_0000); // primary 0, secondary 1, subordinate 3
    // Type 1 BARs end at 0x14: whatever sits at 0x18 and up is not a BAR.
    let function = found(&fake, &WINDOW, &[])[0];
    assert_eq!(function.bridge, Some(BridgeBuses { primary: 0, secondary: 1, subordinate: 3 }));
    assert!(matches!(function.bars[0], Bar::Memory { .. }));
    assert_eq!(&function.bars[2..], &[Bar::Absent; 4]);
    assert_eq!(function.class_name(), "PCI-PCI bridge");
}

#[test]
fn functions_one_to_seven_exist_only_for_a_multi_function_device() {
    let fake = Fake::default();
    fake.add(0, 0, 1, OTHER_CLASS, ENDPOINT | MULTIFUNCTION, &[]);
    fake.add(0, 3, 2, OTHER_CLASS, ENDPOINT, &[]);
    // A single-function device that answers for function 1 as well: ignored.
    fake.add(0, 8, 3, OTHER_CLASS, ENDPOINT, &[]);
    fake.add(0, 9, 4, OTHER_CLASS, ENDPOINT, &[]);
    let ids: Vec<u16> = found(&fake, &WINDOW, &[]).iter().map(|function| function.device_id).collect();
    assert_eq!(ids, [1, 2, 3]);
}

#[test]
fn absent_and_not_ready_functions_are_skipped() {
    let fake = Fake::default();
    fake.add(0, 0, 1, OTHER_CLASS, ENDPOINT, &[]);
    fake.set(0, 0, 0, 0xFFFF_FFFF);
    fake.add(0, 8, 0xFFFF, OTHER_CLASS, ENDPOINT, &[]);
    fake.set(0, 8, 0, 0xFFFF_0001); // Configuration Request Retry Status value
    fake.add(0, 16, 0x1234, OTHER_CLASS, ENDPOINT, &[]);
    let found = found(&fake, &WINDOW, &[]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].device_id, 0x1234);
}

#[test]
fn only_the_buses_of_the_window_are_read() {
    let fake = Fake::default();
    fake.add(63, 0, 1, OTHER_CLASS, ENDPOINT, &[]);
    fake.add(64, 0, 2, OTHER_CLASS, ENDPOINT, &[]);
    fake.add(65, 1 << 3, 3, OTHER_CLASS, ENDPOINT, &[]);
    fake.add(66, 0, 4, OTHER_CLASS, ENDPOINT, &[]);
    let window = EcamWindow { segment: 7, first_bus: 64, last_bus: 65, base: 0x4000_0000 };
    let functions = found(&fake, &window, &[]);
    assert_eq!(functions.iter().map(|function| function.device_id).collect::<Vec<_>>(), [2, 3]);
    // `base` is where `first_bus` starts: bus 65, device 1 is 1 MiB + 32 KiB in.
    assert_eq!(functions[1].config_address, 0x4000_0000 + (1 << 20) + (1 << 15));
    assert_eq!(functions[1].location.segment, 7);
}

#[test]
fn the_capability_list_is_walked_and_bounded() {
    let fake = Fake::default();
    fake.add(0, 0, 1, OTHER_CLASS, ENDPOINT, &[]);
    fake.set(0, 0, 0x04, 0x0006 | 1 << 20); // Status: capabilities list
    fake.set(0, 0, 0x34, 0x40);
    fake.set(0, 0, 0x40, 0x11 | 0x50 << 8);
    fake.set(0, 0, 0x50, 0x09 | 0x60 << 8);
    fake.set(0, 0, 0x60, 0x05); // next 0: end
    let ids = |fake: &Fake| {
        let function = found(fake, &WINDOW, &[])[0];
        function.capabilities(fake).map(|capability| (capability.id, capability.offset)).collect::<Vec<_>>()
    };
    assert_eq!(ids(&fake), [(0x11, 0x40), (0x09, 0x50), (0x05, 0x60)]);

    // A list that loops stops after at most 48 entries.
    fake.set(0, 0, 0x60, 0x05 | 0x40 << 8);
    assert_eq!(ids(&fake).len(), 48);
    // A pointer into the header, or past the space, ends the list.
    fake.set(0, 0, 0x60, 0x05 | 0x10 << 8);
    assert_eq!(ids(&fake).len(), 3);
    // Without the Status bit there is no list.
    fake.set(0, 0, 0x04, 0x0006);
    assert!(ids(&fake).is_empty());
}

#[test]
fn ari_functions_beyond_seven_are_found_by_following_next_function() {
    let fake = Fake::default();
    // Device 0 function 0 with the ARI extended capability (ID 0xE) at
    // 0x100: Next Function Number 0x10; function 0x10's points to 0x28.
    fake.add(0, 0, 1, OTHER_CLASS, ENDPOINT, &[]);
    fake.set(0, 0, 0x100, 0x000E | 1 << 16);
    fake.set(0, 0, 0x104, 0x10 << 8);
    fake.add(0, 0x10, 2, OTHER_CLASS, ENDPOINT, &[]);
    fake.set(0, 0x10, 0x100, 0x000E | 1 << 16);
    fake.set(0, 0x10, 0x104, 0x28 << 8);
    fake.add(0, 0x28, 3, OTHER_CLASS, ENDPOINT, &[]);
    fake.set(0, 0x28, 0x100, 0x000E | 1 << 16);
    fake.set(0, 0x28, 0x104, 0); // end of the chain
    // devfn 8 is an ordinary device 1 on this bus in a non-ARI reading, but
    // with ARI it is function 8 and only the chain names functions.
    let ids: Vec<u16> = found(&fake, &WINDOW, &[]).iter().map(|function| function.device_id).collect();
    assert_eq!(ids, [1, 2, 3]);

    // A chain that does not rise ends instead of looping.
    fake.set(0, 0x28, 0x104, 0x10 << 8);
    assert_eq!(found(&fake, &WINDOW, &[]).len(), 3);
}

#[test]
fn extended_capabilities_without_ari_do_not_change_enumeration() {
    let fake = Fake::default();
    fake.add(0, 0, 1, OTHER_CLASS, ENDPOINT | MULTIFUNCTION, &[]);
    fake.set(0, 0, 0x100, 0x0001 | 0x140 << 20); // AER, then a loop-free end
    fake.set(0, 0, 0x140, 0x0003);
    fake.add(0, 1, 2, OTHER_CLASS, ENDPOINT, &[]);
    assert_eq!(found(&fake, &WINDOW, &[]).len(), 2);
}

#[test]
fn windows_conflict_when_they_share_buses_of_a_segment_or_memory() {
    let window = |segment, first_bus, last_bus, base| EcamWindow { segment, first_bus, last_bus, base };
    let a = window(0, 0, 15, 0x1000_0000);
    assert!(a.conflicts_with(&window(0, 15, 20, 0x8000_0000)), "bus 15 twice");
    assert!(a.conflicts_with(&window(1, 0, 15, 0x1000_0000 + (1 << 20))), "same memory");
    assert!(!a.conflicts_with(&window(1, 0, 15, 0x2000_0000)), "another segment elsewhere");
    assert!(!a.conflicts_with(&window(0, 16, 31, 0x2000_0000)), "the next buses");
    assert_eq!(a.region().size, 16 << 20);
}

// ---------------------------------------------------------------------------
// MSI and MSI-X capabilities (release 1.1 phase P5)
// ---------------------------------------------------------------------------

use msi::{MsiError, MsixTable};

/// A function at 00:03.0 with a capability list holding `build`'s capabilities.
fn function_with_capabilities(fake: &Fake) -> Function {
    fake.add(0, 3 << 3, 0x1044, OTHER_CLASS, ENDPOINT, &[]);
    fake.set(0, 3 << 3, 0x04, 0x0006 | 1 << 20);
    fake.set(0, 3 << 3, 0x34, 0x40);
    found(fake, &WINDOW, &[])[0]
}

const LOCATION: config::Location = config::Location { segment: 0, bus: 0, devfn: 3 << 3 };

#[test]
fn an_msi_capability_is_found_and_programmed_with_a_64_bit_address() {
    let fake = Fake::default();
    // MSI at 0x40, next 0: control 64-bit capable + per-vector masking + 8 vectors capable.
    let function = function_with_capabilities(&fake);
    fake.set(0, 3 << 3, 0x40, 0x05 | (1 << 7 | 1 << 8 | 3 << 1) << 16);
    fake.make_writable(0, 3 << 3, 0x40, 0xFFFF_0000);
    for offset in [0x44, 0x48, 0x4C, 0x50] {
        fake.make_writable(0, 3 << 3, offset, u32::MAX);
    }
    let capability = msi::find_msi(&fake, &function).expect("an MSI capability");
    assert!(capability.is_64bit && capability.per_vector_masking);
    assert_eq!(capability.max_vectors, 8);
    assert!(msi::find_msix(&fake, &function).is_none());

    // Four vectors; data 0x20 has its low two bits clear.
    capability.enable(&fake, LOCATION, 0x8_0802_0040, 0x20, 4).unwrap();
    assert_eq!(fake.get(0, 3 << 3, 0x44), 0x0802_0040);
    assert_eq!(fake.get(0, 3 << 3, 0x48), 0x8);
    assert_eq!(fake.get(0, 3 << 3, 0x4C), 0x20);
    // Mask bits cleared, Multiple Message Enable = 2, MSI Enable = 1, ID and next untouched.
    assert_eq!(fake.get(0, 3 << 3, 0x50), 0);
    assert_eq!(fake.get(0, 3 << 3, 0x40) >> 16, (1 << 7 | 1 << 8 | 3 << 1) | 2 << 4 | 1);
    assert_eq!(fake.get(0, 3 << 3, 0x40) & 0xFFFF, 0x05);
    // The capability was disabled before the message changed: the first control write has Enable clear.
    let control_writes: Vec<u32> =
        fake.writes.borrow().iter().filter(|write| write.2 == 0x40).map(|write| write.3 >> 16 & 1).collect();
    assert_eq!(control_writes, [0, 1]);

    capability.set_masked(&fake, LOCATION, 2, true).unwrap();
    assert_eq!(fake.get(0, 3 << 3, 0x50), 0b100);
    capability.set_masked(&fake, LOCATION, 2, false).unwrap();
    assert_eq!(fake.get(0, 3 << 3, 0x50), 0);

    // More vectors than offered, and a count that is not a power of two.
    assert_eq!(capability.enable(&fake, LOCATION, 0x1000, 0, 16), Err(MsiError::TooManyVectors { available: 8 }));
    assert_eq!(capability.enable(&fake, LOCATION, 0x1000, 0, 3), Err(MsiError::TooManyVectors { available: 8 }));
}

#[test]
fn a_32_bit_msi_capability_takes_a_low_address_only_and_cannot_mask() {
    let fake = Fake::default();
    let function = function_with_capabilities(&fake);
    // 32-bit address, no masking, one vector: data at +8.
    fake.set(0, 3 << 3, 0x40, 0x05);
    fake.make_writable(0, 3 << 3, 0x40, 0xFFFF_0000);
    fake.make_writable(0, 3 << 3, 0x44, u32::MAX);
    fake.make_writable(0, 3 << 3, 0x48, u32::MAX);
    let capability = msi::find_msi(&fake, &function).unwrap();
    assert!(!capability.is_64bit && !capability.per_vector_masking);
    assert_eq!(capability.max_vectors, 1);
    assert_eq!(capability.enable(&fake, LOCATION, 0x1_0000_0000, 0, 1), Err(MsiError::AddressTooWide));
    capability.enable(&fake, LOCATION, 0x0900_0040, 0x51, 1).unwrap();
    assert_eq!(fake.get(0, 3 << 3, 0x44), 0x0900_0040);
    assert_eq!(fake.get(0, 3 << 3, 0x48), 0x51);
    assert_eq!(fake.get(0, 3 << 3, 0x40) >> 16, 1);
    assert_eq!(capability.set_masked(&fake, LOCATION, 0, true), Err(MsiError::CannotMask));
}

/// An MSI-X table in memory.
struct FakeTable(RefCell<[u32; 64]>);

impl MsixTable for FakeTable {
    fn read32(&self, byte_offset: usize) -> u32 {
        self.0.borrow()[byte_offset / 4]
    }

    fn write32(&self, byte_offset: usize, value: u32) {
        self.0.borrow_mut()[byte_offset / 4] = value;
    }
}

#[test]
fn an_msix_table_is_programmed_masked_then_unmasked() {
    let fake = Fake::default();
    let function = function_with_capabilities(&fake);
    // MSI-X: table of 4 entries, table in BAR 4 at 0x2000, PBA in BAR 4 at 0x3000.
    fake.set(0, 3 << 3, 0x40, 0x11 | 3 << 16);
    fake.set(0, 3 << 3, 0x44, 0x2000 | 4);
    fake.set(0, 3 << 3, 0x48, 0x3000 | 4);
    fake.make_writable(0, 3 << 3, 0x40, 0xFFFF_0000);
    let capability = msi::find_msix(&fake, &function).expect("an MSI-X capability");
    assert_eq!(capability.table_size, 4);
    assert_eq!((capability.table_bar, capability.table_offset), (4, 0x2000));
    assert_eq!((capability.pba_bar, capability.pba_offset), (4, 0x3000));
    assert!(msi::find_msi(&fake, &function).is_none());

    let table = FakeTable(RefCell::new([0xDEAD_BEEF; 64]));
    capability.enable(&fake, &table, LOCATION, &[(0x0808_0000_0040, 0), (0x0808_0000_0040, 1)]).unwrap();
    {
        let entries = table.0.borrow();
        assert_eq!(&entries[0..4], &[0x0000_0040, 0x0808, 0, 0], "entry 0: address low, high, data, unmasked");
        assert_eq!(&entries[4..8], &[0x0000_0040, 0x0808, 1, 0], "entry 1");
        // Entries past the ones programmed are not touched.
        assert_eq!(entries[8], 0xDEAD_BEEF);
    }
    // MSI-X enabled, function mask cleared at the end; the control wrote Enable and
    // Function Mask together first so nothing fired mid-table.
    assert_eq!(fake.get(0, 3 << 3, 0x40) >> 16, 3 | 1 << 15);
    let control_writes: Vec<u32> = fake.writes.borrow().iter().filter(|write| write.2 == 0x40).map(|write| write.3 >> 16).collect();
    assert_eq!(control_writes, [3 | 1 << 15 | 1 << 14, 3 | 1 << 15]);

    capability.set_masked(&table, 1, true);
    assert_eq!(table.0.borrow()[7], 1);
    capability.set_masked(&table, 1, false);
    assert_eq!(table.0.borrow()[7], 0);

    assert_eq!(capability.enable(&fake, &table, LOCATION, &[(0, 0); 5]), Err(MsiError::TooManyVectors { available: 4 }));
    assert_eq!(capability.enable(&fake, &table, LOCATION, &[]), Err(MsiError::TooManyVectors { available: 4 }));
}

#[test]
fn preparing_a_function_enables_memory_and_bus_master_and_disables_intx_without_touching_status() {
    let fake = Fake::default();
    function_with_capabilities(&fake);
    // Status bits (upper half) are write-1-to-clear: they must be written as 0.
    fake.set(0, 3 << 3, 0x04, 0x0000 | 1 << 20 | 1 << 31);
    msi::prepare_function(&fake, LOCATION);
    let command_write = fake.writes.borrow().iter().rev().find(|write| write.2 == 4).unwrap().3;
    assert_eq!(command_write, 0x0006 | 1 << 10);
}

#[test]
fn a_function_with_neither_capability_has_none() {
    let fake = Fake::default();
    fake.add(0, 3 << 3, 0x1044, OTHER_CLASS, ENDPOINT, &[]);
    let function = found(&fake, &WINDOW, &[])[0];
    assert!(msi::find_msi(&fake, &function).is_none());
    assert!(msi::find_msix(&fake, &function).is_none());
}

// ---------------------------------------------------------------------------
// virtio-pci capabilities (release 1.1 phase P6, virtio spec 1.2 §4.1.4)
// ---------------------------------------------------------------------------

/// One vendor capability: `(cfg_type, bar, offset, length, cap_len, notify multiplier)`.
type Cap = (u8, u8, u32, u32, u8, u32);

/// A modern virtio function with a 16 KiB memory BAR 0 and the given
/// capabilities chained from 0x40, 0x14 bytes apart.
fn virtio_function(fake: &Fake, caps: &[Cap]) -> Function {
    fake.add(0, 4 << 3, 0x1042, OTHER_CLASS, ENDPOINT, &[BarSpec::Mem32 { size: 0x4000, address: 0x1000_0000 }]);
    fake.set(0, 4 << 3, 0x04, 0x0010_0006); // Status: capabilities list
    fake.set(0, 4 << 3, 0x34, 0x40);
    for (index, &(cfg_type, bar, offset, length, cap_len, multiplier)) in caps.iter().enumerate() {
        let at = 0x40 + index * 0x14;
        let next = if index + 1 < caps.len() { (at + 0x14) as u32 } else { 0 };
        fake.set(0, 4 << 3, at, 0x09 | next << 8 | (cap_len as u32) << 16 | (cfg_type as u32) << 24);
        fake.set(0, 4 << 3, at + 4, bar as u32);
        fake.set(0, 4 << 3, at + 8, offset);
        fake.set(0, 4 << 3, at + 12, length);
        fake.set(0, 4 << 3, at + 16, multiplier);
    }
    found(fake, &WINDOW, &[])[0]
}

const COMMON: u8 = 1;
const NOTIFY: u8 = 2;
const DEVICE: u8 = 4;

fn layout_of(caps: &[Cap]) -> Result<Layout, Refusal> {
    let fake = Fake::default();
    let function = virtio_function(&fake, caps);
    capability::parse(&fake, &function)
}

#[test]
fn a_modern_virtio_function_has_common_notify_and_device_structures() {
    let layout = layout_of(&[
        (COMMON, 0, 0x0, 0x38, 16, 0),
        (NOTIFY, 0, 0x1000, 0x100, 20, 4),
        (3, 0, 0x2000, 4, 16, 0),
        (DEVICE, 0, 0x3000, 0x40, 16, 0),
    ])
    .expect("a valid layout");
    assert_eq!(layout.common, Structure { bar: 0, offset: 0, length: 0x38 });
    assert_eq!(layout.notify, Structure { bar: 0, offset: 0x1000, length: 0x100 });
    assert_eq!(layout.notify_multiplier, 4);
    assert_eq!(layout.device, Some(Structure { bar: 0, offset: 0x3000, length: 0x40 }));
}

#[test]
fn a_function_without_virtio_capabilities_is_legacy_only() {
    assert_eq!(layout_of(&[]), Err(Refusal::NoCommonConfiguration));
    assert_eq!(layout_of(&[(NOTIFY, 0, 0x1000, 0x100, 20, 4)]), Err(Refusal::NoCommonConfiguration));
    assert_eq!(layout_of(&[(COMMON, 0, 0, 0x38, 16, 0)]), Err(Refusal::NoNotification));
}

#[test]
fn malformed_virtio_capabilities_are_refused() {
    let good_notify: Cap = (NOTIFY, 0, 0x1000, 0x100, 20, 4);
    let malformed = |caps: &[Cap]| matches!(layout_of(caps), Err(Refusal::Malformed(_)));
    // Common configuration shorter than virtio_pci_common_cfg.
    assert!(malformed(&[(COMMON, 0, 0, 0x30, 16, 0), good_notify]));
    // Capability shorter than a virtio_pci_cap, and a notify one without its multiplier.
    assert!(malformed(&[(COMMON, 0, 0, 0x38, 12, 0), good_notify]));
    assert!(malformed(&[(COMMON, 0, 0, 0x38, 16, 0), (NOTIFY, 0, 0x1000, 0x100, 16, 4)]));
    // BAR out of range, absent, or too small for the structure.
    assert!(malformed(&[(COMMON, 6, 0, 0x38, 16, 0), good_notify]));
    assert!(malformed(&[(COMMON, 3, 0, 0x38, 16, 0), good_notify]));
    assert!(malformed(&[(COMMON, 0, 0x3FF0, 0x38, 16, 0), good_notify]));
    assert!(malformed(&[(COMMON, 0, u32::MAX - 3, 0x38, 16, 0), good_notify]));
    // Misaligned offset, odd notify_off_multiplier.
    assert!(malformed(&[(COMMON, 0, 2, 0x38, 16, 0), good_notify]));
    assert!(malformed(&[(COMMON, 0, 0, 0x38, 16, 0), (NOTIFY, 0, 0x1000, 0x100, 20, 3)]));
}

#[test]
fn the_first_valid_capability_of_a_type_wins() {
    let layout = layout_of(&[
        (COMMON, 0, 0x0, 0x38, 16, 0),
        (COMMON, 0, 0x100, 0x38, 16, 0),
        (NOTIFY, 0, 0x1000, 0x100, 20, 0),
    ])
    .unwrap();
    assert_eq!(layout.common.offset, 0);
    // A multiplier of 0 puts every queue's doorbell at the same address (§4.1.4).
    assert_eq!(layout.notify_multiplier, 0);
    assert_eq!(layout.device, None);
}
