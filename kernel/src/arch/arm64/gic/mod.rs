// arch/arm64/gic/mod.rs - The Arm Generic Interrupt Controller, either version.
//
// Arm BSA DEN0094 lets a generic system have a GICv2 or a GICv3; which one
// is a fact of the machine, read from the firmware description (ACPI
// MADT or devicetree, both turned into a `Controller` by `platform::init`)
// and passed to `init`. This module keeps the one active
// controller and hides the version from everyone else: callers enable,
// acknowledge and end interrupts by INTID and never see `GicV2` or `GicV3`.
//
// ```mermaid
// flowchart LR
//     P["platform::init"] -->|"init(Controller)"| G["gic::ACTIVE_GIC"]
//     H["hal::irq"] -->|"enable_interrupt, acknowledge, end_of_interrupt"| G
//     G --> V2["GicV2 (GICD + GICC MMIO)"]
//     G --> V3["GicV3 (GICD + GICR MMIO, ICC_* system registers)"]
// ```
//
// The choice is a run-time `enum`, not a trait object: two variants, one
// `match` per call, no allocation (ADR 0011 decision D1).

pub mod gicv2;
pub mod gicv3;
mod its;
mod its_command;
pub mod msi;
mod v2m;

use core::cell::UnsafeCell;

use crate::drivers::uart;
use crate::firmware::description::{Region, Trigger};

/// INTID the CPU interface returns when no interrupt is pending. It is the
/// same value in both versions (IHI 0048B §3.3, IHI 0069 §2.2.1), so callers
/// can test for it without knowing the version.
pub const INTID_SPURIOUS: u32 = gicv2::INTID_SPURIOUS;

/// LPIs, the interrupts an ITS raises for message-signalled interrupts,
/// start at INTID 8192 (IHI 0069 §2.2.1). The kernel hands out the first
/// `LPI_COUNT` of them: the size of its own handler table, not a hardware
/// limit (`msi.rs`).
pub const LPI_FIRST: u32 = 8192;
pub const LPI_COUNT: u32 = 256;

/// How urgent an interrupt is. The timer is the most urgent, so preemption
/// works while a device interrupt is pending; every device shares one
/// lower priority. Each driver maps these to its own register values.
#[derive(Clone, Copy)]
pub enum InterruptPriority {
    Timer,
    Peripheral,
}

/// The interrupt controller as the firmware described it, in a form that
/// does not depend on ACPI or the devicetree.
pub enum Controller<Redistributors: Iterator<Item = Region>> {
    /// GICv2: the distributor and the boot PE's CPU interface.
    Version2 { distributor: Region, cpu_interface: Region },
    /// GICv3 (or v4): the distributor and the regions holding the
    /// redistributors, each walked until `GICR_TYPER.Last`. `stride` is a
    /// devicetree `redistributor-stride`; ACPI has none.
    Version3 { distributor: Region, redistributors: Redistributors, stride: Option<u64> },
}

/// Which GIC variant is active.
enum ActiveGic {
    Version2(gicv2::GicV2),
    Version3(gicv3::GicV3),
}

struct SyncCell<T>(UnsafeCell<T>);
// SAFETY: written once by `init` on the boot CPU with IRQs masked, then
// only read. The drivers' register accesses are per-call MMIO or system
// register operations with no shared Rust state.
unsafe impl<T> Sync for SyncCell<T> {}

static ACTIVE_GIC: SyncCell<Option<ActiveGic>> = SyncCell(UnsafeCell::new(None));

fn active_gic() -> &'static ActiveGic {
    // SAFETY: see `SyncCell`; `init` runs before any caller.
    unsafe {
        (*ACTIVE_GIC.0.get())
            .as_ref()
            .expect("GIC used before gic::init")
    }
}

/// Bring up the interrupt controller the firmware described, for the
/// boot PE whose MPIDR affinity is `affinity`. A GICv3 must pass the
/// checks of `GicV3::new` and `GicV3::init`; the error is the refusal text.
///
/// # Safety
/// Must be called once, on the boot PE, with IRQs masked, after the
/// controller's registers are mapped in the HHDM.
pub unsafe fn init(
    controller: Controller<impl Iterator<Item = Region>>,
    hhdm_offset: u64,
    affinity: u32,
    kernel_at_el2: bool,
) -> Result<(), &'static str> {
    let gic = match controller {
        Controller::Version2 { distributor, cpu_interface } => {
            uart::puts("GIC: GICv2\r\n");
            let mut gic = gicv2::GicV2::new(distributor.base, cpu_interface.base, hhdm_offset);
            gic.init();
            ActiveGic::Version2(gic)
        }
        Controller::Version3 { distributor, redistributors, stride } => {
            uart::puts("GIC: GICv3\r\n");
            let gic = gicv3::GicV3::new(distributor, redistributors, stride, hhdm_offset, affinity)?;
            gic.init(kernel_at_el2)?;
            ActiveGic::Version3(gic)
        }
    };
    *ACTIVE_GIC.0.get() = Some(gic);
    Ok(())
}

/// The GICv3 driver, when the machine has a GICv3 (an ITS needs it).
pub(crate) fn gicv3() -> Option<&'static gicv3::GicV3> {
    match active_gic() {
        ActiveGic::Version3(gic) => Some(gic),
        ActiveGic::Version2(_) => None,
    }
}

/// Enable interrupt `intid` at `priority`, edge- or level-triggered as
/// the firmware described it.
///
/// # Safety
/// Must be called after `init`.
pub unsafe fn enable_interrupt(intid: u32, priority: InterruptPriority, trigger: Trigger) {
    match active_gic() {
        ActiveGic::Version2(gic) => gic.enable_interrupt(intid, match priority {
            InterruptPriority::Timer => gicv2::PRIORITY_TIMER,
            InterruptPriority::Peripheral => gicv2::PRIORITY_PERIPHERAL,
        }, trigger),
        ActiveGic::Version3(gic) => gic.enable_interrupt(intid, match priority {
            InterruptPriority::Timer => gicv3::PRIORITY_TIMER,
            InterruptPriority::Peripheral => gicv3::PRIORITY_PERIPHERAL,
        }, trigger),
    }
}

/// Acknowledge the highest-priority pending interrupt and return its INTID
/// (`INTID_SPURIOUS` when none is pending).
///
/// # Safety
/// Must be called from an EL1 IRQ handler.
pub unsafe fn acknowledge() -> u32 {
    match active_gic() {
        ActiveGic::Version2(gic) => gic.acknowledge(),
        ActiveGic::Version3(gic) => gic.acknowledge(),
    }
}

/// Signal end of interrupt for `intid`. Never for `INTID_SPURIOUS`.
///
/// # Safety
/// Must be called from the IRQ handler that acknowledged `intid`.
pub unsafe fn end_of_interrupt(intid: u32) {
    match active_gic() {
        ActiveGic::Version2(gic) => gic.end_of_interrupt(intid),
        ActiveGic::Version3(gic) => gic.end_of_interrupt(intid),
    }
}

