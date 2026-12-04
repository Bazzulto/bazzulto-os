// hal/platform.rs - Discovery and bring-up of the machine.
//
// `discover` reads the firmware's description of the machine (ACPI
// tables, or a devicetree when there is no ACPI) and refuses a machine the
// Arm platform baseline does not accept; `for_each_device_region` gives
// `memory_init` the device registers to map; `init` brings the devices up
// on the boot CPU (the only CPU that runs in release 1.1). All three
// forward to `platform`.

use crate::firmware::description::{MsiRoute, Region};

/// See `platform::discover`.
///
/// # Safety
/// As `platform::discover`.
pub unsafe fn discover(
    rsdp: Option<*const u8>,
    devicetree: Option<*const u8>,
    hhdm_offset: u64,
    memory_map: &'static crate::limine::MemmapResponse,
) {
    crate::platform::discover(rsdp, devicetree, hhdm_offset, memory_map);
}

/// Device register ranges the kernel page table must map, because the
/// firmware memory map does not list them.
pub fn for_each_device_region(visit: impl FnMut(Region)) {
    crate::platform::for_each_device_region(visit);
}

/// Initialise the interrupt controller, the timer, the wall clock, the
/// console's receive interrupt and the virtio-mmio devices, then unmask
/// IRQs. `boot_time` is the bootloader's UNIX time at boot, if it gave one.
///
/// # Safety
/// Must be called once, from a single-threaded context after memory init
/// and after the boot CPU's per-CPU block is set.
pub unsafe fn init(hhdm_offset: u64, boot_time: Option<i64>) {
    crate::platform::init(hhdm_offset, boot_time);
}

/// Where the message-signalled interrupts of the PCIe function with
/// requester ID `requester_id` on PCI segment `segment` go: an ITS and the
/// DeviceID it knows the function by, or a GICv2m frame. `None`: the
/// firmware names no controller for it (the function gets no interrupts).
pub fn msi_route(segment: u16, requester_id: u32) -> Option<MsiRoute> {
    crate::platform::msi_route(segment, requester_id)
}

/// Whether the PCIe functions of `segment` do cache-coherent DMA: the IORT
/// root complex or the devicetree host bridge says so. Silence means no.
pub fn pci_dma_coherent(segment: u16) -> bool {
    crate::platform::pci_dma_coherent(segment)
}

/// Treat every device as non-coherent (`dma=noncoherent` on the kernel
/// command line).
pub fn assume_non_coherent_dma() {
    crate::platform::assume_non_coherent_dma();
}
