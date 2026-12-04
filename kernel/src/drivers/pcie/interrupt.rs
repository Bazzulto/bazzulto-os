// drivers/pcie/interrupt.rs - "An interrupt for this device".
//
// A driver that has found its PCIe function (`hal::pcie::devices`) asks
// here for interrupts, with one handler per vector, and gets them without
// knowing the interrupt controller. This file is the glue between three
// things that each know one part:
//
// - the firmware says where the function's message goes and under which
//   DeviceID (`hal::platform::msi_route`: ACPI IORT or devicetree `msi-map`);
// - the interrupt controller hands out vectors and says which address and
//   data make each one fire (`arch::arm64::gic::msi`: GICv2m or ITS);
// - the function itself is told those values in its MSI or MSI-X capability
//   (`msi.rs`).
//
// ```mermaid
// sequenceDiagram
//     participant Drv as driver
//     participant I as interrupt::enable
//     participant F as firmware (route)
//     participant G as gic::msi
//     participant Irq as hal::irq
//     participant Dev as the PCIe function
//     Drv->>I: enable(device, [(handler, argument); n])
//     I->>F: msi_route(segment, requester ID)
//     F-->>I: Its { DeviceID } or Frame
//     I->>G: allocate(route, n)
//     G-->>I: VectorBlock { address, data, first INTID }
//     I->>Irq: set_handler(INTID + i, handler_i)
//     I->>G: enable(vector i) for each i
//     I->>Dev: MSI-X table or MSI capability := (address, data + i), enable
//     Dev-->>Drv: later: a write to the address, the CPU takes INTID + i, handler_i runs
// ```
//
// MSI-X is preferred when the function has it (any vector count up to its
// table, vectors maskable one by one in the table); MSI is the fallback
// (a power-of-two count up to what the function offers, masking only when
// it implements per-vector masking). A function with neither gets no
// interrupts: INTx is not used (docs/releases/1.1.md, "Not in 1.1").
//
// Every refusal prints `[msi] <ssss:bb:dd.f>: <reason>: device refused`,
// the form baseline §8 gives for devices the kernel cannot serve, and is
// returned to the driver; nothing is guessed.

use alloc::vec::Vec;
use core::fmt::Write;
use core::ptr::{read_volatile, write_volatile};

use super::msi::{self, Msi, MsiError, Msix, MsixTable};
use super::{Address, Device};
use crate::arch::arm64::gic::msi as controller;
use crate::drivers::uart;
use crate::hal::irq::InterruptHandler;

/// The MSI-X table of a function, reached through its mapped BAR.
struct MappedMsixTable {
    base: usize,
}

impl MsixTable for MappedMsixTable {
    fn read32(&self, byte_offset: usize) -> u32 {
        // SAFETY: `enable` checked that the table lies inside a BAR the
        // kernel mapped (`Device::bar_virtual_address`).
        unsafe { read_volatile((self.base + byte_offset) as *const u32) }
    }

    fn write32(&self, byte_offset: usize, value: u32) {
        // SAFETY: as `read32`.
        unsafe { write_volatile((self.base + byte_offset) as *mut u32, value) }
    }
}

#[derive(Clone, Copy)]
enum Capability {
    Msi(Msi),
    Msix { capability: Msix, table: usize },
}

/// The interrupts of one function: `count` consecutive vectors, vector `i`
/// arriving as `intid() + i`.
pub struct DeviceInterrupts {
    device: Device,
    block: controller::VectorBlock,
    capability: Capability,
    count: u32,
}

impl DeviceInterrupts {
    /// The INTID of vector `index`, as `hal::irq` knows it.
    pub fn intid(&self, index: u32) -> u32 {
        self.block.intid + index
    }

    pub fn count(&self) -> u32 {
        self.count
    }

    /// `"MSI-X"` or `"MSI"`.
    pub fn kind(&self) -> &'static str {
        match self.capability {
            Capability::Msi(_) => "MSI",
            Capability::Msix { .. } => "MSI-X",
        }
    }

    /// `"ITS"` or `"GICv2m"`, for the log.
    pub fn controller_name(&self) -> &'static str {
        self.block.controller_name()
    }

    /// Mask or unmask vector `index` in the function. MSI-X always can; MSI
    /// only when the function implements per-vector masking.
    pub fn set_masked(&self, index: u32, masked: bool) -> Result<(), &'static str> {
        match self.capability {
            Capability::Msix { capability, table } => {
                capability.set_masked(&MappedMsixTable { base: table }, index, masked);
                Ok(())
            }
            Capability::Msi(capability) => capability
                .set_masked(&self.device.ecam, self.device.function.location, index, masked)
                .map_err(|_| "this MSI function has no per-vector masking (PCIe Base §7.7.1)"),
        }
    }
}

fn refuse<T>(device: &Device, reason: &'static str) -> Result<T, &'static str> {
    let mut out = uart::UartWriter;
    let _ = write!(out, "[msi] {}: {}: device refused\r\n", Address(device.function.location), reason);
    Err(reason)
}

/// Enable message-signalled interrupts for `device`, one vector per entry
/// of `handlers`: vector `i` calls `handlers[i].0` with `handlers[i].1`.
///
/// # Safety
/// Boot context (before the scheduler runs): this allocates controller
/// memory and writes the interrupt tables. Each function is enabled once.
pub unsafe fn enable(device: &Device, handlers: &[(InterruptHandler, usize)]) -> Result<DeviceInterrupts, &'static str> {
    let count = handlers.len() as u32;
    if count == 0 {
        return refuse(device, "no handler given");
    }
    let space = &device.ecam;
    let location = device.function.location;

    // MSI-X first, then MSI (docs/releases/1.1.md P5).
    let msix = msi::find_msix(space, &device.function).filter(|capability| capability.table_size >= count);
    let msi_capability = msi::find_msi(space, &device.function);
    let (capability, vectors) = match (msix, msi_capability) {
        (Some(capability), _) => {
            let Some(base) = device.bar_virtual_address(capability.table_bar as usize) else {
                return refuse(device, "the MSI-X table is not in a memory BAR the kernel mapped (PCIe Base §7.7.2)");
            };
            (Capability::Msix { capability, table: base + capability.table_offset as usize }, count)
        }
        (None, Some(capability)) if count.next_power_of_two() <= capability.max_vectors => {
            (Capability::Msi(capability), count.next_power_of_two())
        }
        (None, Some(capability)) => {
            return refuse(device, if capability.max_vectors < count { "MSI offers fewer vectors than asked" } else { "too many vectors" })
        }
        (None, None) => return refuse(device, "function has neither MSI nor MSI-X: INTx is not supported (docs/releases/1.1.md)"),
    };

    let Some(route) = crate::hal::platform::msi_route(location.segment, device.requester_id()) else {
        return refuse(device, "the firmware names no MSI controller for this function (IORT or msi-map; ADR 0011)");
    };
    let block = match controller::allocate(route, vectors) {
        Ok(block) => block,
        Err(reason) => return refuse(device, reason),
    };

    // Handlers before the vectors are enabled, the vectors before the
    // function is told to use them: the first interrupt finds its handler.
    for (index, &(handler, argument)) in handlers.iter().enumerate() {
        crate::hal::irq::set_handler(block.intid + index as u32, handler, argument);
    }
    for index in 0..vectors {
        if let Err(reason) = controller::enable(&block, index) {
            return refuse(device, reason);
        }
    }

    msi::prepare_function(space, location);
    let programmed = match capability {
        Capability::Msix { capability, table } => {
            let messages: Vec<(u64, u32)> = (0..count).map(|index| (block.address, block.data + index)).collect();
            capability.enable(space, &MappedMsixTable { base: table }, location, &messages)
        }
        Capability::Msi(capability) => capability.enable(space, location, block.address, block.data, vectors),
    };
    if let Err(error) = programmed {
        return refuse(device, match error {
            MsiError::AddressTooWide => "the MSI doorbell is above 4 GiB and the function's MSI address is 32 bits (PCIe Base §7.7.1)",
            _ => "the capability refused the vectors",
        });
    }
    Ok(DeviceInterrupts { device: *device, block, capability, count })
}
