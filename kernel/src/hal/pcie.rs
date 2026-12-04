// hal/pcie.rs - The PCIe functions the machine has.
//
// `platform::init` enumerates the ECAM windows the firmware described
// (`drivers::pcie`); a driver asks for its functions here by neutral
// values (class, vendor and device ID, BARs, capabilities) and never
// names a window or a host bridge. MSI and MSI-X (phase P5) and virtio-pci
// (phase P6) start from `devices`.

pub use crate::drivers::pcie::Device;

/// Every function whose BARs firmware assigned.
pub fn devices() -> &'static [Device] {
    crate::drivers::pcie::devices()
}
