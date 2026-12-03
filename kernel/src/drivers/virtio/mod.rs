// drivers/virtio/mod.rs - The virtio-mmio devices the firmware described.
//
// A virtio-mmio device is a 0x200-byte register window plus one interrupt
// (virtio spec 1.1 §4.2.2). On a devicetree machine each one is a
// `virtio,mmio` node (Linux binding `virtio/mmio.yaml`); ACPI describes
// them only in AML, which is not read (decision D4), so an ACPI boot has
// none. The platform layer
// reads them all (`platform::init`) and hands each one
// to `register`. There is no fixed window, slot count or device limit: the
// list is as long as the devicetree's.
//
// `register` reads the window's magic, version and DeviceID registers
// (§4.2.2): a node whose window holds no device (QEMU describes 32 windows
// and fills only those with a `-device`) reads DeviceID 0 and is skipped.
// The block and keyboard drivers then ask for the n-th device of their
// type with `find_device_by_index`.
//
// Devices are kept in devicetree order, which is the disk order (diska,
// diskb, ...). Nothing depends on it: the root volume is found by its
// Btrfs label (baseline §11). On QEMU `virt` the windows are listed from
// the lowest address up and `-device` options fill them from the highest.

pub mod block;
pub mod keyboard;

use alloc::vec::Vec;
use core::ptr::read_volatile;

use crate::firmware::description::Interrupt;

// VirtIO MMIO register offsets, virtio spec 1.1 §4.2.2.
const REG_MAGIC: u64 = 0x000;
const REG_VERSION: u64 = 0x004;
const REG_DEVICE_ID: u64 = 0x008;

/// "virt" in little-endian, the value of the MagicValue register (§4.2.2).
const VIRTIO_MAGIC: u32 = 0x7472_6976;

/// DeviceID of a block device (§5.2).
pub const DEVICE_ID_BLOCK: u32 = 2;
/// DeviceID of an input device (§5.8).
pub const DEVICE_ID_INPUT: u32 = 18;

/// One device found in a described window.
#[derive(Clone, Copy)]
pub struct VirtioMmioDevice {
    pub physical_base: u64,
    pub interrupt: Interrupt,
    pub device_id: u32,
}

struct SyncCell<T>(core::cell::UnsafeCell<T>);
// SAFETY: written only during single-threaded boot (`register`), then read.
unsafe impl<T> Sync for SyncCell<T> {}

static DEVICES: SyncCell<Vec<VirtioMmioDevice>> = SyncCell(core::cell::UnsafeCell::new(Vec::new()));

/// Probe the window at `physical_base` and remember the device in it, if
/// any. The window must already be mapped (`memory_init` maps every
/// device region of the machine description).
///
/// # Safety
/// Single-threaded boot, after the heap and the kernel page table are up.
pub unsafe fn register(hhdm_offset: u64, physical_base: u64, interrupt: Interrupt) {
    let read = |offset: u64| read_volatile((hhdm_offset + physical_base + offset) as *const u32);
    let magic = read(REG_MAGIC);
    let version = read(REG_VERSION);
    let device_id = read(REG_DEVICE_ID);
    // DeviceID 0 marks an empty window (§4.2.3.1.1).
    if magic != VIRTIO_MAGIC || device_id == 0 {
        return;
    }
    // Version 1 is the legacy interface (§4.2.4), the one the block and
    // keyboard drivers program; version 2 (virtio 1.x, §4.2.2) has other
    // queue registers and is phase P6's.
    if version != 1 {
        crate::drivers::uart::puts("[virtio] device at ");
        crate::drivers::uart::put_hex(physical_base);
        crate::drivers::uart::puts(" uses MMIO version ");
        crate::drivers::uart::put_dec(version as u64);
        crate::drivers::uart::puts(", only the legacy version 1 is driven: skipped\r\n");
        return;
    }
    (&mut *DEVICES.0.get()).push(VirtioMmioDevice { physical_base, interrupt, device_id });
    crate::drivers::uart::puts("[virtio] device_id=");
    crate::drivers::uart::put_dec(device_id as u64);
    crate::drivers::uart::puts(" at ");
    crate::drivers::uart::put_hex(physical_base);
    crate::drivers::uart::puts(" INTID ");
    crate::drivers::uart::put_dec(interrupt.intid as u64);
    crate::drivers::uart::puts("\r\n");
}

/// The `instance`-th device (from 0) with `device_id`, in devicetree order.
pub fn find_device_by_index(device_id: u32, instance: usize) -> Option<VirtioMmioDevice> {
    // SAFETY: see `SyncCell`.
    let devices = unsafe { &*DEVICES.0.get() };
    devices.iter().filter(|device| device.device_id == device_id).nth(instance).copied()
}
