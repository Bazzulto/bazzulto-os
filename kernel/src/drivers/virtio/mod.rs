// drivers/virtio/mod.rs - The virtio devices of the machine: virtio-mmio
// nodes a devicetree described and virtio functions found on PCIe.
//
// Two transports reach the same devices (`transport.rs`):
//
// - virtio-mmio: a 0x200-byte register window plus one interrupt (virtio spec
//   1.1 §4.2.2). On a devicetree machine each one is a `virtio,mmio` node
//   (Linux binding `virtio/mmio.yaml`); ACPI describes them only in AML,
//   which is not read (decision D4), so an ACPI boot has none. `platform::init`
//   hands each window to `register_mmio`, which reads the window's magic,
//   version and DeviceID registers (§4.2.2): a node whose window holds no
//   device (QEMU describes 32 windows and fills only those with a `-device`)
//   reads DeviceID 0 and is skipped. Only the legacy interface (version 1) is
//   driven.
// - virtio over PCIe (`pci.rs`): `register_pci` looks through the functions
//   `drivers::pcie` found for virtio 1.x block and input devices, which is
//   how an ACPI machine has its disks and keyboard.
//
// The block and keyboard drivers then ask for the n-th device of their type
// with `find_device_by_index`; they neither know nor care which transport
// answers. Devices are kept in discovery order: virtio-mmio nodes in
// devicetree order, then PCIe functions in bus, device, function order. That
// is the disk order (diska, diskb, ...). Nothing depends on it: the root
// volume is found by its Btrfs label (baseline §11).

pub mod block;
pub mod capability;
pub mod keyboard;
pub mod pci;
pub mod queue;
pub mod transport;

use alloc::vec::Vec;
use core::ptr::read_volatile;

use crate::firmware::description::Interrupt;
use transport::{MmioTransport, Transport};

// virtio-mmio register offsets, virtio spec 1.1 §4.2.2.
const REG_MAGIC: u64 = 0x000;
const REG_VERSION: u64 = 0x004;
const REG_DEVICE_ID: u64 = 0x008;

/// "virt" in little-endian, the value of the MagicValue register (§4.2.2).
const VIRTIO_MAGIC: u32 = 0x7472_6976;

/// DeviceID of a block device (§5.2).
pub const DEVICE_ID_BLOCK: u32 = 2;
/// DeviceID of an input device (§5.8).
pub const DEVICE_ID_INPUT: u32 = 18;

struct SyncCell<T>(core::cell::UnsafeCell<T>);
// SAFETY: written only during single-threaded boot (`register_*`), then read.
unsafe impl<T> Sync for SyncCell<T> {}

static DEVICES: SyncCell<Vec<Transport>> = SyncCell(core::cell::UnsafeCell::new(Vec::new()));

/// Probe the virtio-mmio window at `physical_base` and remember the device
/// in it, if any. `coherent`: the node said `dma-coherent`. The window must
/// already be mapped (`memory_init` maps every device region of the machine
/// description).
///
/// # Safety
/// Single-threaded boot, after the heap and the kernel page table are up.
pub unsafe fn register_mmio(hhdm_offset: u64, physical_base: u64, interrupt: Interrupt, coherent: bool) {
    let read = |offset: u64| read_volatile((hhdm_offset + physical_base + offset) as *const u32);
    let magic = read(REG_MAGIC);
    let version = read(REG_VERSION);
    let device_id = read(REG_DEVICE_ID);
    // DeviceID 0 marks an empty window (§4.2.3.1.1).
    if magic != VIRTIO_MAGIC || device_id == 0 {
        return;
    }
    // Version 1 is the legacy interface (§4.2.4), the one `transport.rs`
    // programs; version 2 (virtio 1.x, §4.2.2) has other queue registers and
    // is not driven: virtio 1.x is reached over PCIe.
    if version != 1 {
        crate::drivers::uart::puts("[virtio] device at ");
        crate::drivers::uart::put_hex(physical_base);
        crate::drivers::uart::puts(" uses MMIO version ");
        crate::drivers::uart::put_dec(version as u64);
        crate::drivers::uart::puts(", only the legacy version 1 is driven: skipped\r\n");
        return;
    }
    (&mut *DEVICES.0.get()).push(Transport::Mmio(MmioTransport {
        virtual_base: hhdm_offset + physical_base,
        physical_base,
        interrupt,
        coherent,
        device_id,
    }));
    crate::drivers::uart::puts("[virtio] device_id=");
    crate::drivers::uart::put_dec(device_id as u64);
    crate::drivers::uart::puts(" at ");
    crate::drivers::uart::put_hex(physical_base);
    crate::drivers::uart::puts(" INTID ");
    crate::drivers::uart::put_dec(interrupt.intid as u64);
    crate::drivers::uart::puts(if coherent { ", DMA coherent\r\n" } else { ", DMA non-coherent\r\n" });
}

/// Remember the virtio 1.x PCIe functions the kernel has a driver for
/// (block, input), after `drivers::pcie::init`. A legacy-only function, one
/// whose structures do not check out, or one without MSI-X is logged as
/// refused (`pci.rs`, `capability.rs`).
///
/// # Safety
/// Single-threaded boot, after `drivers::pcie::init`.
pub unsafe fn register_pci() {
    let devices = pci::discover(|device_id| matches!(device_id, DEVICE_ID_BLOCK | DEVICE_ID_INPUT));
    (&mut *DEVICES.0.get()).extend(devices);
}

/// The `instance`-th device (from 0) with `device_id`, in discovery order.
pub fn find_device_by_index(device_id: u32, instance: usize) -> Option<Transport> {
    // SAFETY: see `SyncCell`.
    let devices = unsafe { &*DEVICES.0.get() };
    devices.iter().filter(|device| device.device_id() == device_id).nth(instance).copied()
}
