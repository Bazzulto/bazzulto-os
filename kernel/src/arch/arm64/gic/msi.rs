// arch/arm64/gic/msi.rs - The message-signalled interrupt targets of the GIC.
//
// A PCIe function interrupts by writing a value to an address (PCIe Base,
// "Message Signaled Interrupts"). What that address and value mean is the
// interrupt controller's business, and a GIC has two ways to receive them
// (BSA DEN0094 lists both):
//
// - **GICv2m frames** (`v2m.rs`): the write is "make SPI n pending".
// - **A GICv3 ITS** (`its.rs`): the write is "event e of this device", which
//   the ITS translates through tables into an LPI.
//
// This file picks one for a function (from the firmware's `MsiRoute`), hands
// out vectors, and gives the caller what it must program into the device:
// the address, the data, and the INTID the CPU will see. The driver never
// learns which controller it got (`hal::pcie::enable_interrupts`).
//
// ```mermaid
// flowchart TD
//     R["MsiRoute for the function (IORT or msi-map)"] --> Q{"which controller?"}
//     Q -- "Its { registers, device_id }" --> I["ITS: map_device(device_id, count, first LPI), message = (GITS_TRANSLATER, event)"]
//     Q -- "Frame { registers }" --> V["v2m: allocate(count) SPIs, message = (MSI_SETSPI_NS, INTID)"]
//     I --> B["VectorBlock"]
//     V --> B
// ```
//
// `init` runs once at boot, after the PCIe functions are known: it sets up
// only the controllers some function routes to (an ITS costs tables and the
// LPI memory, so a machine without PCIe devices pays nothing). Vectors of one
// function are a block of consecutive INTIDs and consecutive data values
// (`data + i` for vector `i`), which is what multiple-message MSI needs and
// costs MSI-X nothing.
//
// LPI INTIDs start at 8192 (IHI 0069 §2.2.1). The kernel uses the first
// `LPI_COUNT` of them: a capacity of its own handler table, not a hardware
// limit; the configuration table the hardware reads is sized for 14 INTID
// bits, the smallest an LPI-capable GIC must implement.

use alloc::vec::Vec;
use core::arch::asm;
use core::cell::UnsafeCell;
use core::fmt::Write;
use core::ptr::write_volatile;

use super::its::Its;
use super::v2m::V2mFrame;
use super::{gicv3, InterruptPriority, LPI_COUNT, LPI_FIRST};
use crate::drivers::uart;
use crate::firmware::description::{MsiFrame, MsiRoute, Region, Trigger};

/// INTID bits the LPI tables are sized for: INTIDs 0 to 2^14 - 1, so LPIs
/// 8192 to 16383. GICD_TYPER.IDbits must be at least this (IHI 0069 says an
/// LPI-capable GIC implements at least 14 bits).
const LPI_INTERRUPT_ID_BITS: u32 = 14;
/// The configuration table has one byte per LPI from 8192 up:
/// `2^bits - 8192` bytes (IHI 0069, GICR_PROPBASER).
const PROPERTY_TABLE_BYTES: usize = (1 << LPI_INTERRUPT_ID_BITS) - LPI_FIRST as usize;
/// The pending table holds one bit per INTID and is 64 KiB aligned
/// (IHI 0069, GICR_PENDBASER); one page of it is enough for 2^14 INTIDs.
const PENDING_TABLE_ALIGNMENT_PAGES: usize = 16;

/// An LPI configuration byte (IHI 0069, "LPI configuration tables"): bit 0
/// Enable, bit 1 RES1, bits [7:2] priority: the peripheral priority every
/// device interrupt has.
const LPI_CONFIGURATION_RES1: u8 = 1 << 1;
const LPI_CONFIGURATION_ENABLE: u8 = 1 << 0;
const LPI_CONFIGURATION_PRIORITY: u8 = gicv3::PRIORITY_PERIPHERAL & 0xFC;

/// What the caller programs into a function, plus what it needs to enable
/// the vectors.
#[derive(Clone, Copy, Debug)]
pub struct VectorBlock {
    /// The address the function writes.
    pub address: u64,
    /// The data of vector 0; vector `i` writes `data + i`.
    pub data: u32,
    /// The INTID of vector 0; vector `i` is `intid + i`.
    pub intid: u32,
    pub count: u32,
    source: Source,
}

#[derive(Clone, Copy, Debug)]
enum Source {
    Its { index: usize, device_id: u32 },
    Frame,
}

impl VectorBlock {
    pub fn controller_name(&self) -> &'static str {
        match self.source {
            Source::Its { .. } => "ITS",
            Source::Frame => "GICv2m",
        }
    }
}

struct ItsEntry {
    base: u64,
    its: Its,
    /// DeviceIDs already mapped: a second `MAPD` would orphan the first ITT.
    mapped: Vec<u32>,
}

struct State {
    frames: Vec<V2mFrame>,
    itses: Vec<ItsEntry>,
    /// Virtual address of the LPI configuration table, 0 without LPIs.
    property_table: usize,
    next_lpi: u32,
}

struct SyncCell<T>(UnsafeCell<T>);
// SAFETY: written during single-threaded boot (`init`, then the drivers'
// `allocate` and `enable`, before the scheduler runs), read-only after.
unsafe impl<T> Sync for SyncCell<T> {}

static STATE: SyncCell<State> =
    SyncCell(UnsafeCell::new(State { frames: Vec::new(), itses: Vec::new(), property_table: 0, next_lpi: LPI_FIRST }));

fn state() -> &'static mut State {
    // SAFETY: see `SyncCell`.
    unsafe { &mut *STATE.0.get() }
}

/// Set up the controllers some function routes to.
///
/// `its_frames` and `frames` are every ITS and v2m frame the firmware
/// listed; `routes` has one entry per usable function. A frame is read for
/// its SPI range whether or not a route names it (reading it is harmless);
/// an ITS is brought up only when some route names it, with a device table
/// as long as its largest DeviceID needs.
///
/// A controller that cannot be brought up is logged and left out: the
/// functions routed to it are refused at `allocate`, with the reason.
///
/// # Safety
/// Once, on the boot PE, after `gic::init` and `pcie::init`, with the
/// frames mapped and the heap and physical allocator usable.
pub unsafe fn init(hhdm_offset: u64, its_frames: &[Region], frames: &[MsiFrame], routes: &[MsiRoute]) {
    let mut out = uart::UartWriter;
    let state = state();

    for frame in frames {
        match V2mFrame::new(frame, hhdm_offset) {
            Ok(v2m) => {
                state.frames.push(v2m);
            }
            Err(reason) => {
                let _ = write!(out, "[msi] GICv2m frame at {:#x}: {}\r\n", frame.registers.base, reason);
            }
        }
    }

    // The ITSes some function routes to, each with the DeviceID limit.
    let mut wanted: Vec<(u64, u32)> = Vec::new();
    for route in routes {
        if let MsiRoute::Its { registers, device_id } = *route {
            match wanted.iter_mut().find(|(base, _)| *base == registers) {
                Some((_, limit)) => *limit = (*limit).max(device_id + 1),
                None => wanted.push((registers, device_id + 1)),
            }
        }
    }
    if wanted.is_empty() {
        return;
    }
    let Some(gic) = super::gicv3() else {
        let _ = write!(out, "[msi] an ITS is described but the interrupt controller is not a GICv3: ITS unused (GIC IHI 0069)\r\n");
        return;
    };
    if let Err(reason) = enable_lpis(gic, hhdm_offset) {
        let _ = write!(out, "[msi] LPIs unavailable: {}\r\n", reason);
        return;
    }
    for (base, device_id_limit) in wanted {
        if !its_frames.iter().any(|frame| frame.base == base) {
            let _ = write!(out, "[msi] the firmware routes to an ITS at {:#x} that it does not list\r\n", base);
            continue;
        }
        match Its::new(base, hhdm_offset, gic.redistributor_target(), device_id_limit) {
            Ok(its) => {
                let _ = write!(out, "[msi] ITS at {:#x}: tables for DeviceIDs below {:#x}, LPIs {}-{}\r\n", base, device_id_limit,
                               LPI_FIRST, LPI_FIRST + LPI_COUNT - 1);
                state.itses.push(ItsEntry { base, its, mapped: Vec::new() });
            }
            Err(reason) => {
                let _ = write!(out, "[msi] ITS at {:#x}: {}\r\n", base, reason);
            }
        }
    }
}

/// Allocate and fill the LPI configuration and pending tables and give them
/// to the boot PE's redistributor.
unsafe fn enable_lpis(gic: &gicv3::GicV3, hhdm_offset: u64) -> Result<(), &'static str> {
    if gic.lpi_interrupt_id_bits() < LPI_INTERRUPT_ID_BITS {
        return Err("GICD_TYPER has no LPI support or fewer than 14 INTID bits (GIC IHI 0069 GICD_TYPER)");
    }
    let property_pages = PROPERTY_TABLE_BYTES / 4096;
    let (property, pending) = crate::memory::with_physical_allocator(|physical| {
        let property = physical.alloc_contiguous(property_pages, 1)?;
        let pending = physical.alloc_contiguous(1, PENDING_TABLE_ALIGNMENT_PAGES)?;
        Some((property, pending))
    })
    .ok_or("no memory for the LPI tables")?;
    let property_virtual = (property.as_u64() + hhdm_offset) as *mut u8;
    // Every LPI starts disabled, at the peripheral priority.
    core::ptr::write_bytes(property_virtual, LPI_CONFIGURATION_PRIORITY | LPI_CONFIGURATION_RES1, PROPERTY_TABLE_BYTES);
    // The pending table must be zero before LPIs are enabled.
    core::ptr::write_bytes((pending.as_u64() + hhdm_offset) as *mut u8, 0, 4096);
    gic.enable_lpis(property.as_u64(), pending.as_u64(), LPI_INTERRUPT_ID_BITS)?;
    state().property_table = property_virtual as usize;
    Ok(())
}

/// Give `count` vectors (a power of two for multiple-message MSI; MSI-X
/// callers may pass any) to the function `route` names.
pub fn allocate(route: MsiRoute, count: u32) -> Result<VectorBlock, &'static str> {
    let state = state();
    match route {
        MsiRoute::Frame { registers } => {
            let frame = state
                .frames
                .iter_mut()
                .find(|frame| frame.base == registers)
                .ok_or("the GICv2m frame the firmware names is unusable")?;
            let intid = frame.allocate(count.next_power_of_two()).ok_or("the GICv2m frame has no SPIs left")?;
            Ok(VectorBlock { address: frame.doorbell(), data: intid, intid, count, source: Source::Frame })
        }
        MsiRoute::Its { registers, device_id } => {
            let index = state
                .itses
                .iter()
                .position(|entry| entry.base == registers)
                .ok_or("the ITS the firmware names could not be brought up")?;
            let entry = &mut state.itses[index];
            if entry.mapped.contains(&device_id) {
                return Err("interrupts already enabled for this DeviceID");
            }
            if state.next_lpi + count > LPI_FIRST + LPI_COUNT {
                return Err("no LPIs left");
            }
            let first_lpi = state.next_lpi;
            // SAFETY: boot context, ITS initialised, DeviceID below the
            // limit `init` sized the device table for (the routes it was
            // given are the functions that call this).
            unsafe { entry.its.map_device(device_id, count, first_lpi)? };
            entry.mapped.push(device_id);
            state.next_lpi += count;
            Ok(VectorBlock { address: entry.its.doorbell(), data: 0, intid: first_lpi, count, source: Source::Its { index, device_id } })
        }
    }
}

/// Let vector `index` of `block` reach the CPU: an SPI is enabled in the
/// distributor (edge, as the GICv2m spec makes it), an LPI in the
/// configuration table followed by an `INV`.
pub fn enable(block: &VectorBlock, index: u32) -> Result<(), &'static str> {
    let intid = block.intid + index;
    match block.source {
        Source::Frame => {
            // SAFETY: the GIC is up (`gic::init`).
            unsafe { super::enable_interrupt(intid, InterruptPriority::Peripheral, Trigger::Edge) };
            Ok(())
        }
        Source::Its { index: its_index, device_id } => {
            let state = state();
            let byte = (state.property_table + (intid - LPI_FIRST) as usize) as *mut u8;
            // SAFETY: inside the configuration table `init` allocated (the
            // LPI was handed out by `allocate`, below `LPI_COUNT`).
            unsafe {
                write_volatile(byte, LPI_CONFIGURATION_PRIORITY | LPI_CONFIGURATION_RES1 | LPI_CONFIGURATION_ENABLE);
                // The byte is in memory before the ITS is told to re-read it.
                asm!("dsb sy");
                state.itses[its_index].its.invalidate(device_id, index)
            }
        }
    }
}
