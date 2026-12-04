// drivers/virtio/transport.rs - How a driver talks to a virtio device,
// whichever bus the device is on.
//
// virtio separates WHAT a device does (block, input: the queues and their
// buffers, `block.rs`, `keyboard.rs`) from HOW the driver reaches it (a
// transport: virtio spec 1.2 §4). Two transports exist here:
//
//   - virtio-mmio, the legacy interface (version 1, §4.2.4), for the
//     `virtio,mmio` devices a devicetree lists;
//   - virtio over PCI, the 1.x "modern" interface (§4.1, `pci.rs`), for
//     functions found on PCIe, which is what an ACPI machine has.
//
// The drivers call the same eight steps on either, in this order:
//
// ```mermaid
// sequenceDiagram
//     participant D as driver (block, keyboard)
//     participant T as Transport
//     participant V as the device
//     D->>T: attach_interrupt(handler, argument)
//     T->>V: PCI: MSI-X on, vector programmed. mmio: handler on the described INTID
//     D->>T: negotiate(wanted features)
//     T->>V: reset, ACKNOWLEDGE, DRIVER, features (VERSION_1 and FEATURES_OK on PCI)
//     D->>T: device_config_u64(0)
//     T->>V: read the device-specific configuration (the capacity)
//     D->>T: setup_queue(0, size, descriptors, available, used)
//     T->>V: tell the device where the three rings are
//     D->>T: start()
//     T->>V: DRIVER_OK
//     D->>T: notify(queue)
//     T->>V: the doorbell
//     V-->>D: interrupt: acknowledge_interrupt() says whether a queue has work
// ```
//
// `attach_interrupt` comes first because on PCI it also turns the function's
// memory decode and bus mastering on (`hal::pcie::enable_interrupts`), and
// a queue can only be given an MSI-X vector once MSI-X is enabled.
//
// Every fallible step returns a reason the driver prints with the device's
// name; nothing is guessed (CLAUDE.md "Hardware target").

use core::fmt;
use core::ptr::{read_volatile, write_volatile};

use super::pci::PciTransport;
use crate::firmware::description::Interrupt;
use crate::hal::irq::InterruptHandler;

// Device status bits (virtio spec 1.2 §2.1).
pub const STATUS_ACKNOWLEDGE: u32 = 1 << 0;
pub const STATUS_DRIVER: u32 = 1 << 1;
pub const STATUS_DRIVER_OK: u32 = 1 << 2;
pub const STATUS_FEATURES_OK: u32 = 1 << 3;
pub const STATUS_FAILED: u32 = 1 << 7;

/// A queue that was set up: its index and, on PCI, the address of its
/// doorbell (`queue_notify_off`, read once at setup so that notifying needs
/// no register selection that another context could disturb).
#[derive(Clone, Copy)]
pub struct Queue {
    pub index: u16,
    pub(super) doorbell: usize,
}

/// A virtio-mmio device the devicetree described.
#[derive(Clone, Copy)]
pub struct MmioTransport {
    pub(super) virtual_base: u64,
    pub(super) physical_base: u64,
    pub(super) interrupt: Interrupt,
    pub(super) coherent: bool,
    pub(super) device_id: u32,
}

// virtio-mmio register offsets, legacy interface (spec 1.1 §4.2.4).
const MMIO_HOST_FEATURES: u64 = 0x010;
const MMIO_HOST_FEATURES_SEL: u64 = 0x014;
const MMIO_GUEST_FEATURES: u64 = 0x020;
const MMIO_GUEST_FEATURES_SEL: u64 = 0x024;
const MMIO_GUEST_PAGE_SIZE: u64 = 0x028;
const MMIO_QUEUE_SEL: u64 = 0x030;
const MMIO_QUEUE_NUM_MAX: u64 = 0x034;
const MMIO_QUEUE_NUM: u64 = 0x038;
const MMIO_QUEUE_ALIGN: u64 = 0x03C;
const MMIO_QUEUE_PFN: u64 = 0x040;
const MMIO_QUEUE_NOTIFY: u64 = 0x050;
const MMIO_INTERRUPT_STATUS: u64 = 0x060;
const MMIO_INTERRUPT_ACK: u64 = 0x064;
const MMIO_STATUS: u64 = 0x070;
/// The device-specific configuration starts here (§4.2.4).
const MMIO_CONFIG: u64 = 0x100;

/// `InterruptStatus` bit 0: a used buffer notification (§4.2.4).
const MMIO_INTERRUPT_USED_BUFFER: u32 = 1 << 0;

/// The legacy queue page size and alignment: a queue is one page, the used
/// ring at the next 256-byte boundary (§2.7.2; `queue.rs`).
const MMIO_PAGE_SIZE: u64 = 4096;
const MMIO_QUEUE_ALIGNMENT: u32 = 256;

impl MmioTransport {
    unsafe fn read(&self, offset: u64) -> u32 {
        read_volatile((self.virtual_base + offset) as *const u32)
    }

    unsafe fn write(&self, offset: u64, value: u32) {
        write_volatile((self.virtual_base + offset) as *mut u32, value);
    }

    unsafe fn negotiate(&self, wanted: u64) -> Result<u64, &'static str> {
        // Reset, then acknowledge the device and announce a driver (§3.1.1).
        self.write(MMIO_STATUS, 0);
        self.write(MMIO_STATUS, STATUS_ACKNOWLEDGE);
        self.write(MMIO_STATUS, STATUS_ACKNOWLEDGE | STATUS_DRIVER);
        // The legacy interface has one 32-bit feature word per selector
        // value (§4.2.4); the drivers only want bits of word 0.
        self.write(MMIO_HOST_FEATURES_SEL, 0);
        let accepted = (self.read(MMIO_HOST_FEATURES) as u64) & wanted & u32::MAX as u64;
        self.write(MMIO_GUEST_FEATURES_SEL, 0);
        self.write(MMIO_GUEST_FEATURES, accepted as u32);
        Ok(accepted)
    }

    unsafe fn setup_queue(&self, index: u16, size: u16, descriptors: u64) -> Result<Queue, &'static str> {
        self.write(MMIO_GUEST_PAGE_SIZE, MMIO_PAGE_SIZE as u32);
        self.write(MMIO_QUEUE_SEL, index as u32);
        if self.read(MMIO_QUEUE_NUM_MAX) < size as u32 {
            return Err("the device's queue is smaller than the driver's");
        }
        self.write(MMIO_QUEUE_NUM, size as u32);
        self.write(MMIO_QUEUE_ALIGN, MMIO_QUEUE_ALIGNMENT);
        // The legacy interface is told the page frame number only: the
        // available and used rings are where `queue.rs` put them.
        let frame = descriptors / MMIO_PAGE_SIZE;
        if frame > u32::MAX as u64 {
            return Err("the queue page is above the 16 TiB the legacy PFN register reaches");
        }
        self.write(MMIO_QUEUE_PFN, frame as u32);
        Ok(Queue { index, doorbell: 0 })
    }
}

/// The device a driver was handed, on whichever transport it lives.
#[derive(Clone, Copy)]
pub enum Transport {
    Mmio(MmioTransport),
    Pci(PciTransport),
}

impl Transport {
    /// virtio DeviceID (§5: 2 block, 18 input).
    pub fn device_id(&self) -> u32 {
        match self {
            Transport::Mmio(device) => device.device_id,
            Transport::Pci(device) => device.device_id,
        }
    }

    /// Whether the device's DMA is cache-coherent (decision D14); `false`
    /// makes the driver call `hal::dma` around every transfer.
    pub fn dma_coherent(&self) -> bool {
        match self {
            Transport::Mmio(device) => device.coherent,
            Transport::Pci(device) => device.coherent,
        }
    }

    /// Register `handler` for the device's interrupt and enable it: the
    /// devicetree's INTID for virtio-mmio, an MSI-X vector for PCI.
    ///
    /// # Safety
    /// Boot context, once per device, before `start`.
    pub unsafe fn attach_interrupt(&self, handler: InterruptHandler, argument: usize) -> Result<(), &'static str> {
        match self {
            Transport::Mmio(device) => {
                // Handler before enable, so the first interrupt finds it.
                crate::hal::irq::set_handler(device.interrupt.intid, handler, argument);
                crate::hal::irq::enable(device.interrupt);
                Ok(())
            }
            Transport::Pci(device) => device.attach_interrupt(handler, argument),
        }
    }

    /// Reset the device and negotiate features: accept the bits of
    /// `wanted` the device offers, and on PCI also `VIRTIO_F_VERSION_1`
    /// (refusing a device without it). Returns the accepted bits.
    ///
    /// # Safety
    /// After `attach_interrupt`; the device is in no other driver's hands.
    pub unsafe fn negotiate(&self, wanted: u64) -> Result<u64, &'static str> {
        match self {
            Transport::Mmio(device) => device.negotiate(wanted),
            Transport::Pci(device) => device.negotiate(wanted),
        }
    }

    /// Read the 64-bit little-endian field at `offset` of the
    /// device-specific configuration (for virtio-blk: the capacity at 0).
    ///
    /// # Safety
    /// After `negotiate`.
    pub unsafe fn device_config_u64(&self, offset: usize) -> Result<u64, &'static str> {
        match self {
            Transport::Mmio(device) => {
                let low = device.read(MMIO_CONFIG + offset as u64) as u64;
                let high = device.read(MMIO_CONFIG + offset as u64 + 4) as u64;
                Ok(high << 32 | low)
            }
            Transport::Pci(device) => device.device_config_u64(offset),
        }
    }

    /// Give the device queue `index` of `size` entries whose three rings
    /// are at the given physical addresses (`queue.rs` lays them out).
    ///
    /// # Safety
    /// After `negotiate` and `attach_interrupt`; the memory is zeroed and
    /// visible to the device (`hal::dma::sync_for_device`).
    pub unsafe fn setup_queue(&self, index: u16, size: u16, descriptors: u64, available: u64, used: u64) -> Result<Queue, &'static str> {
        match self {
            Transport::Mmio(device) => device.setup_queue(index, size, descriptors),
            Transport::Pci(device) => device.setup_queue(index, size, descriptors, available, used),
        }
    }

    /// Set `DRIVER_OK`: the device may start (§3.1.1).
    ///
    /// # Safety
    /// After every queue is set up.
    pub unsafe fn start(&self) {
        match self {
            Transport::Mmio(device) => {
                device.write(MMIO_STATUS, STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_DRIVER_OK);
            }
            Transport::Pci(device) => device.start(),
        }
    }

    /// Tell the device initialisation failed (`FAILED`, §2.1) so it stops
    /// waiting for the driver.
    ///
    /// # Safety
    /// Any time after `negotiate` started.
    pub unsafe fn fail(&self) {
        match self {
            Transport::Mmio(device) => device.write(MMIO_STATUS, STATUS_FAILED),
            Transport::Pci(device) => device.fail(),
        }
    }

    /// Ring the doorbell of `queue`: the driver has added buffers. The
    /// caller has already written the rings and, for a non-coherent device,
    /// cleaned them; the `DSB` here orders those writes before the doorbell.
    ///
    /// # Safety
    /// After `start`.
    pub unsafe fn notify(&self, queue: Queue) {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
        match self {
            Transport::Mmio(device) => device.write(MMIO_QUEUE_NOTIFY, queue.index as u32),
            // §4.1.4.4: write the queue index (16 bits) to the doorbell.
            Transport::Pci(_) => write_volatile(queue.doorbell as *mut u16, queue.index),
        }
    }

    /// Called first in the interrupt handler. virtio-mmio: read and
    /// acknowledge `InterruptStatus`, return whether a used buffer
    /// notification is pending. PCI: an MSI-X vector already means "a queue
    /// has work", and there is no status to clear.
    ///
    /// # Safety
    /// From the device's interrupt handler.
    pub unsafe fn acknowledge_interrupt(&self) -> bool {
        match self {
            Transport::Mmio(device) => {
                let status = device.read(MMIO_INTERRUPT_STATUS);
                device.write(MMIO_INTERRUPT_ACK, status);
                status & MMIO_INTERRUPT_USED_BUFFER != 0
            }
            Transport::Pci(_) => true,
        }
    }
}

impl fmt::Display for Transport {
    fn fmt(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Transport::Mmio(device) => write!(formatter, "virtio-mmio {:#x}", device.physical_base),
            Transport::Pci(device) => write!(formatter, "virtio-pci {}", device.name()),
        }
    }
}
