// drivers/nvme/mod.rs - NVMe disks on PCIe.
//
// An NVM Express controller is a PCIe function of class 01h (mass storage),
// subclass 08h (non-volatile memory), programming interface 02h (NVM Express)
// (PCI Code and ID Assignment Specification; the same triple NVMe over PCIe
// names). `init_all` looks through the functions `drivers::pcie` found for
// that class, brings each one up (`controller.rs`) and returns one disk per
// controller, which `hal::disk::init` registers like a virtio-blk one. The
// volume on it is then found by label, like on any other disk.
//
// - `format.rs`: the registers, commands, completions, IDENTIFY structures
//   and PRP entries as pure code, run by the host tests.
// - `controller.rs`: the sequence that resets, enables and identifies a
//   controller and creates its I/O queue pair, and the read, write and
//   flush path with MSI-X completion.
//
// What is served: the first active namespace of each controller, one I/O
// submission and completion queue pair, PRP data transfers (no SGLs), a
// logical block of 512 to 4096 bytes without metadata or protection
// information. What is refused is logged as
// `[nvme] <ssss:bb:dd.f>: <reason>: device refused` (baseline section 8).

pub mod controller;
pub mod format;

use alloc::vec::Vec;
use core::cell::UnsafeCell;

use controller::{Controller, NvmeDisk};

/// PCI class code of an NVM Express controller: base 01h, sub 08h,
/// programming interface 02h.
const CLASS_BASE_MASS_STORAGE: u8 = 0x01;
const CLASS_SUB_NON_VOLATILE_MEMORY: u8 = 0x08;
const CLASS_INTERFACE_NVM_EXPRESS: u8 = 0x02;

struct SyncCell<T>(UnsafeCell<T>);
// SAFETY: written only during single-threaded boot, then read.
unsafe impl<T> Sync for SyncCell<T> {}

/// The controllers that are up, for `shutdown_all`.
static CONTROLLERS: SyncCell<Vec<&'static Controller>> = SyncCell(UnsafeCell::new(Vec::new()));

/// Ask every controller that is up for a normal shutdown (NVMe Base 3.6):
/// called before the machine is powered off or reset.
pub fn shutdown_all() {
    // SAFETY: see `SyncCell`.
    for controller in unsafe { &*CONTROLLERS.0.get() } {
        controller.shutdown();
    }
}

/// Bring up every NVMe controller the PCIe enumeration found, in bus,
/// device, function order, and return their disks. A controller that is
/// refused or fails is logged and skipped.
///
/// # Safety
/// Single-threaded boot, after `drivers::pcie::init`, the heap, the
/// scheduler and the interrupt controller; once.
pub unsafe fn init_all(hhdm_offset: u64) -> Vec<NvmeDisk> {
    let mut disks = Vec::new();
    for device in crate::hal::pcie::devices() {
        let function = &device.function;
        if (function.class_base, function.class_sub, function.class_interface)
            != (CLASS_BASE_MASS_STORAGE, CLASS_SUB_NON_VOLATILE_MEMORY, CLASS_INTERFACE_NVM_EXPRESS)
        {
            continue;
        }
        if let Some(controller) = Controller::bring_up(device, hhdm_offset) {
            (&mut *CONTROLLERS.0.get()).push(controller);
            disks.push(NvmeDisk { controller });
        }
    }
    disks
}
