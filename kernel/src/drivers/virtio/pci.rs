// drivers/virtio/pci.rs - virtio 1.x over PCIe ("modern" PCI transport).
//
// Finding, negotiating with and driving a virtio function (virtio spec 1.2
// §4.1). The steps, with where each is:
//
// ```mermaid
// flowchart TD
//     A["hal::pcie::devices(): every function firmware placed"] --> B{"vendor 0x1AF4,<br/>device 0x1040-0x107F or 0x1000-0x103F?"}
//     B -- no --> Z["not virtio: ignored"]
//     B -- yes --> C["virtio device type: 0x1040 + type, or the<br/>subsystem ID of a transitional device (4.1.2)"]
//     C --> D{"a driver for this type?<br/>block, input"}
//     D -- no --> Z2["logged, left alone"]
//     D -- yes --> E["capability.rs: common, notify, device structures<br/>(4.1.4); none: legacy-only device refused"]
//     E --> F["register(): the driver finds it with find_device_by_index"]
//     F --> G["attach_interrupt: MSI-X on (no MSI-X: refused)"]
//     G --> H["negotiate: reset, ACKNOWLEDGE, DRIVER, VERSION_1,<br/>FEATURES_OK read back"]
//     H --> I["setup_queue: size, MSI-X vector 0, three ring addresses, enable"]
//     I --> J["start: DRIVER_OK"]
// ```
//
// Register access rules (§4.1.3): each field of the common configuration is
// accessed with its natural width (8, 16 or 32 bits), and a 64-bit field as
// two 32-bit accesses, low half first. The BARs are mapped Device-nGnRE by
// `drivers::pcie` (no write combining or reordering), so a driver's writes
// reach the device in program order.
//
// Interrupts: a virtio-pci device signals through MSI-X vectors it is told
// about in `queue_msix_vector` (§4.1.5), or through INTx. INTx is out of
// scope for release 1.1 (docs/releases/1.1.md), and the virtio spec defines
// no vector assignment for plain MSI, so a function without MSI-X is refused
// with a message. One vector serves every queue of the device; the
// configuration-change vector stays `VIRTIO_MSI_NO_VECTOR` (no driver here
// uses configuration changes).
//
// Everything the driver turns into an address came from the capability
// structures `capability.rs` checked against the BARs firmware assigned.
// The device is reached by physical addresses, with no IOMMU programmed
// (baseline "Not in 1.1"); an `ACCESS_PLATFORM` device is not asked for it.

use alloc::vec::Vec;
use core::fmt::Write;
use core::ptr::{read_volatile, write_volatile};

use super::capability::{self, Layout};
use super::transport::{Queue, Transport, STATUS_ACKNOWLEDGE, STATUS_DRIVER, STATUS_DRIVER_OK, STATUS_FAILED, STATUS_FEATURES_OK};
use crate::drivers::pcie::config::ConfigSpace;
use crate::drivers::pcie::Device;
use crate::drivers::uart;
use crate::hal::irq::InterruptHandler;

/// Red Hat, Inc.: the PCI vendor ID of every virtio device (§4.1.2).
const VIRTIO_VENDOR: u16 = 0x1AF4;
/// Modern device IDs are `0x1040 + virtio device type` (§4.1.2), up to
/// 0x107F.
const MODERN_FIRST: u16 = 0x1040;
const MODERN_LAST: u16 = 0x107F;
/// Transitional device IDs (§4.1.2): 0x1000 to 0x103F. The virtio device
/// type is then the PCI Subsystem Device ID.
const TRANSITIONAL_FIRST: u16 = 0x1000;
const TRANSITIONAL_LAST: u16 = 0x103F;
/// Subsystem Device ID is the upper half of the dword at 0x2C (PCIe Base
/// §7.5.1.2, Type 0 header).
const SUBSYSTEM_DWORD: u16 = 0x2C;

// Common configuration structure fields (§4.1.4, struct virtio_pci_common_cfg).
const COMMON_DEVICE_FEATURE_SELECT: usize = 0;
const COMMON_DEVICE_FEATURE: usize = 4;
const COMMON_DRIVER_FEATURE_SELECT: usize = 8;
const COMMON_DRIVER_FEATURE: usize = 12;
const COMMON_DEVICE_STATUS: usize = 20;
const COMMON_CONFIG_GENERATION: usize = 21;
const COMMON_QUEUE_SELECT: usize = 22;
const COMMON_QUEUE_SIZE: usize = 24;
const COMMON_QUEUE_MSIX_VECTOR: usize = 26;
const COMMON_QUEUE_ENABLE: usize = 28;
const COMMON_QUEUE_NOTIFY_OFF: usize = 30;
const COMMON_QUEUE_DESCRIPTORS: usize = 32;
const COMMON_QUEUE_DRIVER: usize = 40;
const COMMON_QUEUE_DEVICE: usize = 48;

/// `VIRTIO_F_VERSION_1`, feature bit 32 (§6): the device follows the 1.x
/// rules. Word 1, bit 0, of the feature registers.
const FEATURE_VERSION_1: u64 = 1 << 32;
/// `queue_msix_vector` value that means "no vector" (§4.1.4).
const NO_VECTOR: u16 = 0xFFFF;
/// The MSI-X table entry every queue uses: the device has one vector.
const QUEUE_VECTOR: u16 = 0;

/// How many times to read `device_status` waiting for a reset to finish
/// (§2.4.2: reading 0 means the reset completed). A device that takes
/// longer than this many MMIO reads is broken.
const RESET_POLLS: u32 = 100_000;
/// Times to retry a device-specific configuration read that
/// `config_generation` says raced with a change (§4.1.4 "Device-specific
/// configuration").
const CONFIG_READ_RETRIES: u32 = 8;

/// A virtio function, validated and ready for a driver.
#[derive(Clone, Copy)]
pub struct PciTransport {
    device: Device,
    pub(super) device_id: u32,
    pub(super) coherent: bool,
    common: usize,
    notify: usize,
    notify_length: u32,
    notify_multiplier: u32,
    device_config: Option<(usize, u32)>,
}

impl PciTransport {
    pub fn name(&self) -> impl core::fmt::Display {
        crate::drivers::pcie::Address(self.device.function.location)
    }

    unsafe fn read8(&self, offset: usize) -> u8 {
        read_volatile((self.common + offset) as *const u8)
    }
    unsafe fn write8(&self, offset: usize, value: u8) {
        write_volatile((self.common + offset) as *mut u8, value)
    }
    unsafe fn read16(&self, offset: usize) -> u16 {
        read_volatile((self.common + offset) as *const u16)
    }
    unsafe fn write16(&self, offset: usize, value: u16) {
        write_volatile((self.common + offset) as *mut u16, value)
    }
    unsafe fn read32(&self, offset: usize) -> u32 {
        read_volatile((self.common + offset) as *const u32)
    }
    unsafe fn write32(&self, offset: usize, value: u32) {
        write_volatile((self.common + offset) as *mut u32, value)
    }
    /// A 64-bit register as two 32-bit writes, low half first (§4.1.3).
    unsafe fn write64(&self, offset: usize, value: u64) {
        self.write32(offset, value as u32);
        self.write32(offset + 4, (value >> 32) as u32);
    }

    unsafe fn set_status(&self, status: u32) {
        self.write8(COMMON_DEVICE_STATUS, status as u8);
    }

    pub(super) unsafe fn attach_interrupt(&self, handler: InterruptHandler, argument: usize) -> Result<(), &'static str> {
        // Also switches on memory decode and bus mastering (`msi::prepare_function`),
        // which the registers below need.
        let interrupts = crate::hal::pcie::enable_interrupts(&self.device, &[(handler, argument)])?;
        if interrupts.kind() != "MSI-X" {
            let mut out = uart::UartWriter;
            let _ = write!(out, "[virtio-pci] {}: the function has MSI but no MSI-X: virtio assigns queue vectors only through MSI-X (virtio 1.2 §4.1.5); device refused\r\n", self.name());
            return Err("no MSI-X");
        }
        Ok(())
    }

    pub(super) unsafe fn negotiate(&self, wanted: u64) -> Result<u64, &'static str> {
        // Reset, and wait for it to finish (§2.4.2).
        self.set_status(0);
        let mut polls = 0;
        while self.read8(COMMON_DEVICE_STATUS) != 0 {
            polls += 1;
            if polls > RESET_POLLS {
                return Err("the device did not finish its reset (virtio 1.2 §2.4)");
            }
        }
        self.set_status(STATUS_ACKNOWLEDGE);
        self.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER);

        // Device features, 32 bits at a time through the select register.
        self.write32(COMMON_DEVICE_FEATURE_SELECT, 0);
        let low = self.read32(COMMON_DEVICE_FEATURE) as u64;
        self.write32(COMMON_DEVICE_FEATURE_SELECT, 1);
        let high = self.read32(COMMON_DEVICE_FEATURE) as u64;
        let offered = high << 32 | low;
        if offered & FEATURE_VERSION_1 == 0 {
            return Err("the device does not offer VIRTIO_F_VERSION_1: a legacy device (virtio 1.2 §6)");
        }
        let accepted = (offered & wanted) | FEATURE_VERSION_1;
        self.write32(COMMON_DRIVER_FEATURE_SELECT, 0);
        self.write32(COMMON_DRIVER_FEATURE, accepted as u32);
        self.write32(COMMON_DRIVER_FEATURE_SELECT, 1);
        self.write32(COMMON_DRIVER_FEATURE, (accepted >> 32) as u32);

        // The device may refuse the set by clearing FEATURES_OK (§3.1.1).
        self.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK);
        if self.read8(COMMON_DEVICE_STATUS) as u32 & STATUS_FEATURES_OK == 0 {
            return Err("the device refused the negotiated features (FEATURES_OK not kept)");
        }
        Ok(accepted)
    }

    pub(super) unsafe fn device_config_u64(&self, offset: usize) -> Result<u64, &'static str> {
        let Some((base, length)) = self.device_config else {
            return Err("no device-specific configuration capability");
        };
        if offset as u32 + 8 > length {
            return Err("device-specific configuration shorter than the field read");
        }
        // The configuration may change while it is read: re-read until the
        // generation counter is the same before and after (§4.1.4).
        for _ in 0..CONFIG_READ_RETRIES {
            let generation = self.read8(COMMON_CONFIG_GENERATION);
            let low = read_volatile((base + offset) as *const u32) as u64;
            let high = read_volatile((base + offset + 4) as *const u32) as u64;
            if self.read8(COMMON_CONFIG_GENERATION) == generation {
                return Ok(high << 32 | low);
            }
        }
        Err("the device-specific configuration kept changing while it was read")
    }

    pub(super) unsafe fn setup_queue(&self, index: u16, size: u16, descriptors: u64, available: u64, used: u64) -> Result<Queue, &'static str> {
        self.write16(COMMON_QUEUE_SELECT, index);
        let offered = self.read16(COMMON_QUEUE_SIZE);
        if offered == 0 {
            return Err("the queue is not available (queue_size 0)");
        }
        if offered < size {
            return Err("the device's queue is smaller than the driver's");
        }
        self.write16(COMMON_QUEUE_SIZE, size);
        // The device accepts a vector only if MSI-X is on and it exists; a
        // refusal reads back as NO_VECTOR (§4.1.5).
        self.write16(COMMON_QUEUE_MSIX_VECTOR, QUEUE_VECTOR);
        if self.read16(COMMON_QUEUE_MSIX_VECTOR) == NO_VECTOR {
            return Err("the device did not accept an MSI-X vector for the queue");
        }
        self.write64(COMMON_QUEUE_DESCRIPTORS, descriptors);
        self.write64(COMMON_QUEUE_DRIVER, available);
        self.write64(COMMON_QUEUE_DEVICE, used);
        // `queue_notify_off` is valid only after the queue is selected; the
        // doorbell is then `notify + off * multiplier` (§4.1.4).
        let doorbell_offset = self.read16(COMMON_QUEUE_NOTIFY_OFF) as u64 * self.notify_multiplier as u64;
        if doorbell_offset + 2 > self.notify_length as u64 {
            return Err("the queue's doorbell lies outside the notification structure (virtio 1.2 §4.1.4)");
        }
        self.write16(COMMON_QUEUE_ENABLE, 1);
        Ok(Queue { index, doorbell: self.notify + doorbell_offset as usize })
    }

    pub(super) unsafe fn start(&self) {
        self.set_status(STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK);
    }

    pub(super) unsafe fn fail(&self) {
        let status = self.read8(COMMON_DEVICE_STATUS) as u32;
        self.set_status(status | STATUS_FAILED);
    }
}

/// The virtio device type of `device` if it is a virtio function (§4.1.2).
fn virtio_type(device: &Device) -> Option<u32> {
    let function = &device.function;
    if function.vendor_id != VIRTIO_VENDOR {
        return None;
    }
    match function.device_id {
        MODERN_FIRST..=MODERN_LAST => Some((function.device_id - MODERN_FIRST) as u32),
        TRANSITIONAL_FIRST..=TRANSITIONAL_LAST => {
            let location = function.location;
            Some(device.ecam.read32(location.bus, location.devfn, SUBSYSTEM_DWORD) >> 16)
        }
        _ => None,
    }
}

fn build(device: &Device, device_id: u32, layout: Layout) -> PciTransport {
    // `capability::parse` checked each structure against its BAR; the
    // BAR was mapped by `drivers::pcie::init`.
    let address = |structure: capability::Structure| -> Option<usize> {
        Some(device.bar_virtual_address(structure.bar as usize)? + structure.offset as usize)
    };
    PciTransport {
        device: *device,
        device_id,
        coherent: crate::hal::platform::pci_dma_coherent(device.function.location.segment),
        common: address(layout.common).unwrap_or(0),
        notify: address(layout.notify).unwrap_or(0),
        notify_length: layout.notify.length,
        notify_multiplier: layout.notify_multiplier,
        device_config: layout.device.and_then(|structure| Some((address(structure)?, structure.length))),
    }
}

/// Every virtio function this kernel has a driver for, validated. Refusals
/// and functions without a driver are logged.
pub fn discover(drives: impl Fn(u32) -> bool) -> Vec<Transport> {
    let mut found = Vec::new();
    let mut out = uart::UartWriter;
    for device in crate::hal::pcie::devices() {
        let Some(device_id) = virtio_type(device) else { continue };
        let name = crate::drivers::pcie::Address(device.function.location);
        if !drives(device_id) {
            let _ = write!(out, "[virtio-pci] {}: device type {} has no driver: left alone\r\n", name, device_id);
            continue;
        }
        match capability::parse(&device.ecam, &device.function) {
            Ok(layout) => {
                let transport = build(device, device_id, layout);
                if transport.common == 0 || transport.notify == 0 {
                    let _ = write!(out, "[virtio-pci] {}: a configuration structure is in a BAR the kernel did not map: device refused\r\n", name);
                    continue;
                }
                let _ = write!(
                    out,
                    "[virtio-pci] {}: device type {}, common BAR{}+{:#x}, notify BAR{}+{:#x} x{}, device config {}, DMA {}\r\n",
                    name,
                    device_id,
                    layout.common.bar,
                    layout.common.offset,
                    layout.notify.bar,
                    layout.notify.offset,
                    layout.notify_multiplier,
                    if layout.device.is_some() { "yes" } else { "no" },
                    if transport.coherent { "coherent" } else { "non-coherent" },
                );
                found.push(Transport::Pci(transport));
            }
            Err(refusal) => {
                let _ = write!(out, "[virtio-pci] {}: {}: device refused\r\n", name, refusal.describe());
            }
        }
    }
    found
}
