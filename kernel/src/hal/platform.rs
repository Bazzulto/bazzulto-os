// hal/platform.rs - Bring-up of the machine.
//
// `init` runs the board's bring-up order once, on the boot CPU (the only
// CPU that runs in release 1.1). Until P2 it forwards to
// `platform::qemu_virt`, the only board module.

use super::MmioRegion;

/// Device register ranges the kernel page table must map, because the
/// firmware memory map does not list them.
pub fn mmio_regions() -> &'static [MmioRegion] {
    crate::platform::qemu_virt::platform_mmio_regions()
}

/// Initialise the interrupt controller, the timer, the wall clock and the
/// console's receive interrupt, then unmask IRQs.
///
/// `devicetree_phys` is the physical address of the devicetree blob Limine
/// passed, or 0 when there is none.
///
/// # Safety
/// Must be called once, from a single-threaded EL1 context after memory
/// init and after the boot CPU's per-CPU block is set.
pub unsafe fn init(hhdm_offset: u64, devicetree_phys: u64) {
    crate::platform::qemu_virt::platform_init(hhdm_offset, devicetree_phys);
}

