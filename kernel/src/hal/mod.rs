// hal/mod.rs - Hardware Abstraction Layer for Bazzulto OS.
//
// The rest of the kernel reaches hardware only through these modules
// (checked by tools/check_hardware_boundary.py in `make test`). Each is a
// set of free functions that forward to the driver for the hardware the
// machine has: the Arm-architected drivers in `arch/arm64/` (GIC, Generic
// Timer, PSCI), the UART, PL031 and virtio drivers in `drivers/`, and the
// discovery and bring-up in `platform/`. Static dispatch: no trait objects on these
// paths, so the forwarding costs nothing.

pub mod block_translate;
pub mod clock;
pub mod dma;
pub mod disk;
pub mod irq;
pub mod keyboard;
pub mod pcie;
pub mod platform;
pub mod power;
pub mod timer;
pub mod uart;
