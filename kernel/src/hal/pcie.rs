// hal/pcie.rs - The PCIe functions the machine has, and their interrupts.
//
// `platform::init` enumerates the ECAM windows the firmware described
// (`drivers::pcie`); a driver asks for its functions here by neutral
// values (class, vendor and device ID, BARs, capabilities) and never
// names a window or a host bridge. It then asks for "an interrupt for this
// device" with `enable_interrupts` and never learns whether the machine
// delivers it through a GICv3 ITS or a GICv2m frame, nor which DeviceID the
// ITS knows the function by (`drivers::pcie::interrupt`). virtio-pci (phase
// P6), NVMe, AHCI and xHCI start from these two functions.

pub use crate::drivers::pcie::interrupt::DeviceInterrupts;
pub use crate::drivers::pcie::Device;
pub use crate::hal::irq::InterruptHandler;

/// Every function whose BARs firmware assigned.
pub fn devices() -> &'static [Device] {
    crate::drivers::pcie::devices()
}

/// Message-signalled interrupts for `device`, one vector per entry of
/// `handlers` (vector `i` calls `handlers[i].0` with `handlers[i].1`):
/// MSI-X when the function has it, else MSI. Refuses, with a
/// `[msi] <function>: <reason>: device refused` line, a function that has
/// neither capability or that the firmware routes to no controller.
///
/// # Safety
/// Boot context, before the scheduler runs; once per function.
pub unsafe fn enable_interrupts(device: &Device, handlers: &[(InterruptHandler, usize)]) -> Result<DeviceInterrupts, &'static str> {
    crate::drivers::pcie::interrupt::enable(device, handlers)
}
