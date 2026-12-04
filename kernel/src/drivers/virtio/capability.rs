// drivers/virtio/capability.rs - Where a virtio PCI function keeps its
// registers.
//
// A virtio 1.x PCI function has no fixed register block. Its configuration
// space holds a list of vendor-specific capabilities (PCI capability ID
// 0x09), and each one names a structure the driver needs: which BAR it is
// in, at which offset, how long it is (virtio spec 1.2 §4.1.4, "Virtio
// Structure PCI Capabilities"). The layout of one capability, from §4.1.4
// (struct virtio_pci_cap):
//
// | Offset | Size | Field |
// |---|---|---|
// | 0 | 1 | `cap_vndr`, 0x09 |
// | 1 | 1 | `cap_next` |
// | 2 | 1 | `cap_len`: this capability's length, 16 or more |
// | 3 | 1 | `cfg_type`: 1 common, 2 notify, 3 ISR, 4 device-specific, 5 PCI config access |
// | 4 | 1 | `bar`: which BAR (0 to 5) holds the structure |
// | 5 | 1 | `id`: tells apart several capabilities of the same type |
// | 6 | 2 | padding |
// | 8 | 4 | `offset` of the structure inside the BAR |
// | 12 | 4 | `length` of the structure |
// | 16 | 4 | notify capability only: `notify_off_multiplier` |
//
// This file is pure: it reads configuration space through `ConfigSpace`
// and the BARs from the `Function` the enumeration produced, so a host test
// can run it on a fake function (`bsl-tests/tests/virtio_pci.rs`). It checks
// every value before the driver turns it into an address: a BAR that is not
// a memory BAR, a structure that does not fit inside its BAR, a misaligned
// offset or a capability too short for its type is refused.
//
// A transitional or legacy-only device has no common configuration
// capability (its registers are in an I/O BAR, §4.1.4 "Legacy Interfaces");
// `parse` then fails and the driver says so.
//
// When a type appears more than once the first one that is valid is used,
// as the spec lets a driver do (§4.1.4: capabilities of one type are
// alternatives, `id` tells them apart for the device).

use crate::drivers::pcie::config::{Bar, ConfigSpace, Function};

const CAPABILITY_VENDOR_SPECIFIC: u8 = 0x09;

pub const CONFIG_COMMON: u8 = 1;
pub const CONFIG_NOTIFY: u8 = 2;
pub const CONFIG_DEVICE: u8 = 4;

/// `sizeof(struct virtio_pci_cap)` (§4.1.4).
const CAPABILITY_MIN_LENGTH: u8 = 16;
/// `sizeof(struct virtio_pci_notify_cap)`: the capability plus
/// `notify_off_multiplier`.
const NOTIFY_CAPABILITY_MIN_LENGTH: u8 = 20;
/// `sizeof(struct virtio_pci_common_cfg)` (§4.1.4 "Common configuration
/// structure layout"): the last field, `queue_device`, ends at 56.
pub const COMMON_CONFIG_LENGTH: u32 = 56;
/// Structures are 4-byte aligned inside their BAR (§4.1.4, `offset`).
const STRUCTURE_ALIGNMENT: u32 = 4;
/// Memory space offsets in PCI configuration space are dwords.
const BARS: u8 = 6;

/// One structure: BAR index, offset inside the BAR and length.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Structure {
    pub bar: u8,
    pub offset: u32,
    pub length: u32,
}

/// Every structure a driver of this kernel uses, validated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
    pub common: Structure,
    pub notify: Structure,
    /// A queue's doorbell is `notify` + `queue_notify_off * notify_multiplier`.
    pub notify_multiplier: u32,
    pub device: Option<Structure>,
}

/// Why a function has no usable virtio 1.x layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// No (valid) common configuration capability: a legacy or transitional
    /// device that only offers the I/O-BAR interface.
    NoCommonConfiguration,
    NoNotification,
    /// A capability of the wanted type exists but is malformed.
    Malformed(&'static str),
}

impl Refusal {
    pub fn describe(&self) -> &'static str {
        match self {
            Refusal::NoCommonConfiguration => {
                "no virtio 1.x common configuration capability (legacy or transitional-only device; virtio 1.2 §4.1.4)"
            }
            Refusal::NoNotification => "no virtio 1.x notification capability (virtio 1.2 §4.1.4)",
            Refusal::Malformed(what) => what,
        }
    }
}

/// Check one capability against the BARs of `function`.
fn structure<C: ConfigSpace>(space: &C, function: &Function, capability_offset: u16, minimum_length: u8) -> Result<Structure, &'static str> {
    let location = function.location;
    let read = |offset: u16| space.read32(location.bus, location.devfn, capability_offset + offset);
    let capability_length = (read(0) >> 16) as u8;
    if capability_length < minimum_length {
        return Err("virtio capability shorter than its type needs (virtio 1.2 §4.1.4)");
    }
    let bar = read(4) as u8;
    let offset = read(8);
    let length = read(12);
    if bar >= BARS {
        return Err("virtio capability names a BAR above 5 (virtio 1.2 §4.1.4)");
    }
    let Bar::Memory { size, .. } = function.bars[bar as usize] else {
        return Err("virtio structure is not in a memory BAR the firmware assigned (virtio 1.2 §4.1.4)");
    };
    if offset % STRUCTURE_ALIGNMENT != 0 {
        return Err("virtio structure offset is not 4-byte aligned (virtio 1.2 §4.1.4)");
    }
    match (offset as u64).checked_add(length as u64) {
        Some(end) if end <= size => Ok(Structure { bar, offset, length }),
        _ => Err("virtio structure does not fit inside its BAR (virtio 1.2 §4.1.4)"),
    }
}

/// Read the layout of a virtio 1.x function, or say why it has none.
pub fn parse<C: ConfigSpace>(space: &C, function: &Function) -> Result<Layout, Refusal> {
    let location = function.location;
    let mut common = None;
    let mut notify = None;
    let mut device = None;
    let mut malformed = None;
    for capability in function.capabilities(space).filter(|capability| capability.id == CAPABILITY_VENDOR_SPECIFIC) {
        let cfg_type = (space.read32(location.bus, location.devfn, capability.offset) >> 24) as u8;
        match cfg_type {
            CONFIG_COMMON if common.is_none() => match structure(space, function, capability.offset, CAPABILITY_MIN_LENGTH) {
                Ok(found) if found.length >= COMMON_CONFIG_LENGTH => common = Some(found),
                Ok(_) => malformed = Some("virtio common configuration shorter than 56 bytes (virtio 1.2 §4.1.4)"),
                Err(reason) => malformed = Some(reason),
            },
            CONFIG_NOTIFY if notify.is_none() => match structure(space, function, capability.offset, NOTIFY_CAPABILITY_MIN_LENGTH) {
                Ok(found) => {
                    let multiplier = space.read32(location.bus, location.devfn, capability.offset + 16);
                    // §4.1.4: the multiplier is a multiple of 2 (a doorbell is 16 bits).
                    if multiplier % 2 == 0 {
                        notify = Some((found, multiplier));
                    } else {
                        malformed = Some("virtio notify_off_multiplier is odd (virtio 1.2 §4.1.4)");
                    }
                }
                Err(reason) => malformed = Some(reason),
            },
            CONFIG_DEVICE if device.is_none() => {
                if let Ok(found) = structure(space, function, capability.offset, CAPABILITY_MIN_LENGTH) {
                    device = Some(found);
                }
            }
            _ => {}
        }
    }
    let Some(common) = common else {
        return Err(malformed.map_or(Refusal::NoCommonConfiguration, Refusal::Malformed));
    };
    let Some((notify, notify_multiplier)) = notify else {
        return Err(malformed.map_or(Refusal::NoNotification, Refusal::Malformed));
    };
    Ok(Layout { common, notify, notify_multiplier, device })
}
