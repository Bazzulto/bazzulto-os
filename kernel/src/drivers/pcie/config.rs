// drivers/pcie/config.rs - Walk PCIe configuration space and read what
// firmware left in it.
//
// Every PCIe function has 4 KiB of configuration space, reached through
// ECAM (`firmware::description::EcamWindow`). The first 64 bytes are the
// header (PCIe Base §7.5.1), the same layout PCI had since 1992:
//
// | Offset | Size | Type 0 (endpoint) and Type 1 (PCI-PCI bridge) |
// |---|---|---|
// | 0x00 | 2 + 2 | Vendor ID, Device ID (Vendor ID 0xFFFF: no function here) |
// | 0x04 | 2 + 2 | Command, Status |
// | 0x08 | 1 + 3 | Revision ID, Class Code (base, sub-class, interface) |
// | 0x0C | 4 | Cache Line Size, Latency Timer, Header Type, BIST |
// | 0x10 | 4 x 6 | Base Address Registers (type 1: two, 0x10 and 0x14) |
// | 0x18 | 3 | type 1 only: Primary, Secondary, Subordinate Bus Number |
// | 0x34 | 1 | Capabilities Pointer |
//
// What this file does, in order (`enumerate`):
//
// ```mermaid
// flowchart TD
//     A["bus in first_bus..=last_bus"] --> B["device 0..32: read Vendor ID of function 0"]
//     B -- "0xFFFF" --> A
//     B --> C["read the header, size the BARs, check what firmware assigned"]
//     C --> D{"function 0 has the ARI capability?"}
//     D -- yes --> E["follow Next Function Number"]
//     D -- no --> F{"Header Type bit 7 (multi-function)?"}
//     F -- yes --> G["functions 1..8"]
//     F -- no --> A
// ```
//
// Every bus of the window is read, not only those behind the root bus's
// bridges: a machine may have several root buses in one window (QEMU's
// `pxb-pcie`), and MCFG does not say which buses are roots (the root
// bridge's `_CRS` does, in AML, which Bazzulto does not read). A read of a
// function that does not exist returns all ones (PCIe Base §2.3.1: the
// Root Complex returns 0xFFFFFFFF to a configuration read that completes
// with Unsupported Request), which is how absence is detected.
//
// BARs are only read, never assigned: firmware (UEFI, BBR DEN0044 §6.3.5)
// has already placed every device it found. A BAR a device implements but
// firmware left at 0 is reported as `Bar::Unassigned` and the platform
// refuses to use that device (baseline §8); this kernel has no allocator
// for PCI address space.
//
// Like the firmware readers this file uses only `core`, so the host tests
// (`bsl-tests/tests/pcie.rs`) run it on a fake configuration space.

use super::description::{EcamWindow, PciRange, PciSpace};

/// Access to configuration space: 32-bit reads and writes of the register
/// at `offset` (a multiple of 4, below 4096) of function `devfn` (device
/// << 3 | function) of `bus`. Dword accesses only: some host bridges
/// mishandle narrower ones. A bus outside the window reads as all ones.
pub trait ConfigSpace {
    fn read32(&self, bus: u8, devfn: u8, offset: u16) -> u32;
    fn write32(&self, bus: u8, devfn: u8, offset: u16, value: u32);
}

const VENDOR_AND_DEVICE: u16 = 0x00;
const COMMAND_AND_STATUS: u16 = 0x04;
const REVISION_AND_CLASS: u16 = 0x08;
const HEADER_TYPE_WORD: u16 = 0x0C;
const FIRST_BAR: u16 = 0x10;
const BRIDGE_BUSES: u16 = 0x18;
const CAPABILITIES_POINTER: u16 = 0x34;

/// Command bit 0: respond to I/O space accesses; bit 1: respond to memory
/// space accesses (PCIe Base §7.5.1.1.3). Both are cleared while a BAR is
/// sized, so the device never decodes the all-ones address.
const COMMAND_DECODE_BITS: u32 = 0b11;
/// Status bit 4: the Capabilities Pointer is valid (PCIe Base §7.5.1.1.4).
const STATUS_CAPABILITIES_LIST: u32 = 1 << 20;

const HEADER_TYPE_ENDPOINT: u8 = 0;
const HEADER_TYPE_BRIDGE: u8 = 1;
const HEADER_TYPE_MULTIFUNCTION: u8 = 0x80;

/// Where the PCIe extended capabilities begin (PCIe Base §7.6).
const EXTENDED_CAPABILITIES: u16 = 0x100;
const EXTENDED_CAPABILITY_ARI: u16 = 0x000E;
/// Extended capability headers are at least 8 bytes in the 3840 bytes that
/// follow 0x100: no list is longer than 480 entries.
const MAX_EXTENDED_CAPABILITIES: usize = 480;
/// Classic capabilities are dword aligned in the 192 bytes after the
/// header: no list is longer than 48 entries.
const MAX_CAPABILITIES: usize = 48;

/// One Base Address Register, as sized and as firmware left it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Bar {
    /// Not implemented (reads back 0 after sizing), or the upper half of the
    /// 64-bit BAR before it.
    Absent,
    /// An I/O space BAR (bit 0 set). Arm machines reach I/O space only
    /// through a host bridge window; nothing here uses it.
    Io { address: u64, size: u64 },
    /// A memory BAR the firmware placed inside a host bridge window (or the
    /// description has no windows to check against).
    Memory { address: u64, size: u64, prefetchable: bool, is_64bit: bool },
    /// Implemented, but firmware left it at 0.
    Unassigned { size: u64 },
    /// Placed outside every window of the host bridge: not reachable from
    /// the CPU.
    OutsideWindows { address: u64, size: u64 },
}

/// Where a function is, in configuration space terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Location {
    pub segment: u16,
    pub bus: u8,
    pub devfn: u8,
}

impl Location {
    pub fn device(&self) -> u8 {
        self.devfn >> 3
    }

    pub fn function(&self) -> u8 {
        self.devfn & 7
    }
}

/// The bus numbers a bridge forwards (PCIe Base §7.5.1.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BridgeBuses {
    pub primary: u8,
    pub secondary: u8,
    pub subordinate: u8,
}

/// A function found in configuration space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Function {
    pub location: Location,
    /// Physical address of the function's 4 KiB of configuration space.
    pub config_address: u64,
    pub vendor_id: u16,
    pub device_id: u16,
    pub revision: u8,
    pub class_base: u8,
    pub class_sub: u8,
    pub class_interface: u8,
    /// Header Type bits [6:0]: 0 endpoint, 1 PCI-PCI bridge, 2 CardBus.
    pub header_type: u8,
    pub multifunction: bool,
    /// Command register as firmware left it (bit 0 I/O, bit 1 memory decode).
    pub command: u16,
    pub bars: [Bar; 6],
    pub bridge: Option<BridgeBuses>,
    has_capabilities: bool,
}

impl Function {
    /// The first BAR firmware left unusable, with its index.
    pub fn first_unusable_bar(&self) -> Option<(usize, Bar)> {
        self.bars
            .iter()
            .copied()
            .enumerate()
            .find(|(_, bar)| matches!(bar, Bar::Unassigned { .. } | Bar::OutsideWindows { .. }))
    }

    /// A short name for the class, for the boot log.
    pub fn class_name(&self) -> &'static str {
        match (self.class_base, self.class_sub) {
            (0x06, 0x00) => "host bridge",
            (0x06, 0x04) => "PCI-PCI bridge",
            (0x06, _) => "bridge",
            (0x01, 0x08) => "NVM controller",
            (0x01, 0x06) => "SATA controller",
            (0x01, _) => "storage controller",
            (0x02, _) => "network controller",
            (0x03, _) => "display controller",
            (0x09, _) => "input device",
            (0x0C, 0x03) => "USB controller",
            (0x00, 0xFF) | (0xFF, _) => "other device",
            _ => "device",
        }
    }

    /// The capabilities in the function's classic list, in list order.
    pub fn capabilities<'a, C: ConfigSpace>(&self, space: &'a C) -> Capabilities<'a, C> {
        let start = if self.has_capabilities && self.header_type <= HEADER_TYPE_BRIDGE {
            (space.read32(self.location.bus, self.location.devfn, CAPABILITIES_POINTER) & 0xFC) as u16
        } else {
            0
        };
        Capabilities { space, bus: self.location.bus, devfn: self.location.devfn, next: start, remaining: MAX_CAPABILITIES }
    }
}

/// One entry of the capability list: `id` (PCI Code and ID Assignment
/// Specification: 0x05 MSI, 0x09 vendor-specific, which virtio-pci uses,
/// 0x10 PCI Express, 0x11 MSI-X) and the offset of its header in
/// configuration space.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capability {
    pub id: u8,
    pub offset: u16,
}

/// The capability list: each entry is `id` at +0 and the offset of the
/// next at +1 (PCIe Base §7.5.2), ending at offset 0. A pointer into the
/// header, past the space, or a list longer than it can be ends the walk,
/// so a loop in a broken device cannot hang the kernel.
pub struct Capabilities<'a, C: ConfigSpace> {
    space: &'a C,
    bus: u8,
    devfn: u8,
    next: u16,
    remaining: usize,
}

impl<'a, C: ConfigSpace> Iterator for Capabilities<'a, C> {
    type Item = Capability;

    fn next(&mut self) -> Option<Capability> {
        if self.next < 0x40 || self.next > 0xFC || self.remaining == 0 {
            return None;
        }
        self.remaining -= 1;
        let header = self.space.read32(self.bus, self.devfn, self.next & !3);
        let entry = Capability { id: header as u8, offset: self.next };
        self.next = ((header >> 8) & 0xFC) as u16;
        Some(entry)
    }
}

/// The Next Function Number of function `devfn`'s ARI capability (ARI
/// Extended Capability, ID 000Eh, PCIe Base §7.8.8: register at +4, bits
/// [15:8]), or `None` when the function has none. With ARI the eight bits
/// of `devfn` are one function number, so a device can have up to 256
/// functions instead of eight (BSA asks the OS to enumerate them).
fn ari_next_function<C: ConfigSpace>(space: &C, bus: u8, devfn: u8) -> Option<u8> {
    let mut offset = EXTENDED_CAPABILITIES;
    for _ in 0..MAX_EXTENDED_CAPABILITIES {
        // The header is 0 when there is no extended capability at all, and
        // all ones when the space cannot be read.
        let header = space.read32(bus, devfn, offset);
        if header == 0 || header == u32::MAX {
            return None;
        }
        if (header & 0xFFFF) as u16 == EXTENDED_CAPABILITY_ARI {
            return Some((space.read32(bus, devfn, offset + 4) >> 8) as u8);
        }
        offset = ((header >> 20) & 0xFFC) as u16;
        if offset < EXTENDED_CAPABILITIES {
            return None;
        }
    }
    None
}

/// Size and place the `count` BARs of a function whose BARs start at 0x10
/// (PCIe Base §7.5.1.2.1).
///
/// A BAR's low bits say what it is: bit 0 set, an I/O BAR (address in bits
/// [31:2]); otherwise a memory BAR with type in bits [2:1] (0 32-bit, 2
/// 64-bit, using the next BAR as the upper half), prefetchable in bit 3
/// and the address in bits [31:4]. To size it, write all ones and read
/// back: the bits the device implements stay one, so the lowest set bit
/// of the address part is the size. Command decode is off meanwhile and
/// every register is restored, so firmware's assignment is untouched.
fn size_bars<C: ConfigSpace>(
    space: &C,
    window: &EcamWindow,
    ranges: &[PciRange],
    bus: u8,
    devfn: u8,
    count: usize,
) -> [Bar; 6] {
    let command_and_status = space.read32(bus, devfn, COMMAND_AND_STATUS);
    space.write32(bus, devfn, COMMAND_AND_STATUS, command_and_status & !COMMAND_DECODE_BITS);
    let mut bars = [Bar::Absent; 6];
    let mut index = 0;
    while index < count {
        let offset = FIRST_BAR + 4 * index as u16;
        let original = space.read32(bus, devfn, offset);
        let probe = |offset: u16, original: u32| {
            space.write32(bus, devfn, offset, u32::MAX);
            let readback = space.read32(bus, devfn, offset);
            space.write32(bus, devfn, offset, original);
            readback
        };
        let low_readback = probe(offset, original);
        if original & 1 == 1 {
            let mask = low_readback & !3;
            bars[index] = place_io(window, ranges, (original & !3) as u64, (mask & mask.wrapping_neg()) as u64);
            index += 1;
            continue;
        }
        let is_64bit = (original >> 1) & 3 == 2;
        let prefetchable = original & 8 != 0;
        let mut address = (original & !0xF) as u64;
        let mut mask = (low_readback & !0xF) as u64;
        if is_64bit && index + 1 < count {
            let upper_original = space.read32(bus, devfn, offset + 4);
            let upper_readback = probe(offset + 4, upper_original);
            address |= (upper_original as u64) << 32;
            mask |= (upper_readback as u64) << 32;
        } else if is_64bit {
            // The upper half would be past the last BAR: malformed.
            index += 1;
            continue;
        }
        let size = mask & mask.wrapping_neg();
        bars[index] = if size == 0 { Bar::Absent } else { place_memory(window, ranges, address, size, prefetchable, is_64bit) };
        index += if is_64bit { 2 } else { 1 };
    }
    space.write32(bus, devfn, COMMAND_AND_STATUS, command_and_status);
    bars
}

/// Is `address..+size` inside an I/O (`io`) or memory window of this segment?
/// With no windows described for the segment (ACPI) every address passes.
fn inside_windows(window: &EcamWindow, ranges: &[PciRange], io: bool, address: u64, size: u64) -> bool {
    let mut windows = ranges.iter().filter(|range| range.segment == window.segment).peekable();
    if windows.peek().is_none() {
        return true;
    }
    windows.any(|range| {
        let kind_matches = (range.space == PciSpace::Io) == io;
        kind_matches && address >= range.pci_address && address - range.pci_address <= range.size.saturating_sub(size)
            && size <= range.size
    })
}

fn place_io(window: &EcamWindow, ranges: &[PciRange], address: u64, size: u64) -> Bar {
    if size == 0 {
        Bar::Absent
    } else if address == 0 {
        Bar::Unassigned { size }
    } else if !inside_windows(window, ranges, true, address, size) {
        Bar::OutsideWindows { address, size }
    } else {
        Bar::Io { address, size }
    }
}

fn place_memory(window: &EcamWindow, ranges: &[PciRange], address: u64, size: u64, prefetchable: bool, is_64bit: bool) -> Bar {
    if address == 0 {
        Bar::Unassigned { size }
    } else if !inside_windows(window, ranges, false, address, size) {
        Bar::OutsideWindows { address, size }
    } else {
        Bar::Memory { address, size, prefetchable, is_64bit }
    }
}

/// Read function `devfn` of `bus`, or `None` when there is none.
fn read_function<C: ConfigSpace>(space: &C, window: &EcamWindow, ranges: &[PciRange], bus: u8, devfn: u8) -> Option<Function> {
    let ids = space.read32(bus, devfn, VENDOR_AND_DEVICE);
    let (vendor_id, device_id) = (ids as u16, (ids >> 16) as u16);
    // 0xFFFF: nothing answered. Vendor ID 0x0001 with Device ID 0xFFFF is
    // the value a device returns while it is not ready (PCIe Base §2.3.1,
    // Configuration Request Retry Status): firmware had its chance, so it
    // counts as absent.
    if vendor_id == 0xFFFF || (vendor_id == 0x0001 && device_id == 0xFFFF) {
        return None;
    }
    let command_and_status = space.read32(bus, devfn, COMMAND_AND_STATUS);
    let revision_and_class = space.read32(bus, devfn, REVISION_AND_CLASS);
    let header_word = space.read32(bus, devfn, HEADER_TYPE_WORD);
    let header_type_raw = (header_word >> 16) as u8;
    let header_type = header_type_raw & !HEADER_TYPE_MULTIFUNCTION;
    let bar_count = match header_type {
        HEADER_TYPE_ENDPOINT => 6,
        HEADER_TYPE_BRIDGE => 2,
        _ => 0,
    };
    let bridge = (header_type == HEADER_TYPE_BRIDGE).then(|| {
        let buses = space.read32(bus, devfn, BRIDGE_BUSES);
        BridgeBuses { primary: buses as u8, secondary: (buses >> 8) as u8, subordinate: (buses >> 16) as u8 }
    });
    let offset_in_window = ((bus - window.first_bus) as u64) << 20 | (devfn as u64) << 12;
    Some(Function {
        location: Location { segment: window.segment, bus, devfn },
        config_address: window.base + offset_in_window,
        vendor_id,
        device_id,
        revision: revision_and_class as u8,
        class_base: (revision_and_class >> 24) as u8,
        class_sub: (revision_and_class >> 16) as u8,
        class_interface: (revision_and_class >> 8) as u8,
        header_type,
        multifunction: header_type_raw & HEADER_TYPE_MULTIFUNCTION != 0,
        command: command_and_status as u16,
        bars: size_bars(space, window, ranges, bus, devfn, bar_count),
        bridge,
        has_capabilities: command_and_status & STATUS_CAPABILITIES_LIST != 0,
    })
}

/// Call `visit` with every function on every bus of `window`.
/// `ranges` are the host bridge windows of the whole machine; BARs are
/// checked against those of the window's segment.
pub fn enumerate<C: ConfigSpace>(space: &C, window: &EcamWindow, ranges: &[PciRange], mut visit: impl FnMut(Function)) {
    for bus in window.first_bus..=window.last_bus {
        for device in 0..32u8 {
            let Some(first) = read_function(space, window, ranges, bus, device << 3) else { continue };
            visit(first);
            // ARI is carried by function 0 of device 0 (PCIe Base §7.8.8);
            // its functions are numbered by all eight bits of `devfn`.
            let ari_next = if device == 0 { ari_next_function(space, bus, 0) } else { None };
            if let Some(mut next) = ari_next {
                let mut previous = 0u8;
                // Function numbers rise along the chain; stopping when they
                // do not ends a loop.
                while next > previous {
                    if let Some(function) = read_function(space, window, ranges, bus, next) {
                        visit(function);
                    }
                    previous = next;
                    next = ari_next_function(space, bus, next).unwrap_or(0);
                }
                // Past function 7 the other "devices" of this bus are the
                // same device's functions, already visited.
                if previous >= 8 {
                    break;
                }
            } else if first.multifunction {
                for function in 1..8u8 {
                    if let Some(function) = read_function(space, window, ranges, bus, device << 3 | function) {
                        visit(function);
                    }
                }
            }
        }
    }
}
