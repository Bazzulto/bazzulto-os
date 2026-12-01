// arch/arm64/gic/mod.rs - The Arm Generic Interrupt Controller, either version.
//
// Arm BSA DEN0094 lets a generic system have a GICv2 or a GICv3; which one
// is a fact of the machine, read from the firmware description by the
// platform layer and passed to `init`. This module keeps the one active
// controller and hides the version from everyone else: callers enable,
// acknowledge and end interrupts by INTID and never see `GicV2` or `GicV3`.
//
// ```mermaid
// flowchart LR
//     P["platform_init"] -->|"init(version, bases)"| G["gic::ACTIVE_GIC"]
//     H["hal::irq"] -->|"enable_interrupt, acknowledge, end_of_interrupt"| G
//     G --> V2["GicV2 (GICD + GICC MMIO)"]
//     G --> V3["GicV3 (GICD + GICR MMIO, ICC_* system registers)"]
// ```
//
// The choice is a run-time `enum`, not a trait object: two variants, one
// `match` per call, no allocation (ADR 0011 decision D1).

pub mod gicv2;
pub mod gicv3;

use core::cell::UnsafeCell;

use crate::drivers::uart;

/// INTID the CPU interface returns when no interrupt is pending. It is the
/// same value in both versions (IHI 0048B §3.3, IHI 0069 §2.2.1), so callers
/// can test for it without knowing the version.
pub const INTID_SPURIOUS: u32 = gicv2::INTID_SPURIOUS;

/// How urgent an interrupt is. The timer is the most urgent, so preemption
/// works while a device interrupt is pending; every device shares one
/// lower priority. Each driver maps these to its own register values.
#[derive(Clone, Copy)]
pub enum InterruptPriority {
    Timer,
    Peripheral,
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

/// Bring up the interrupt controller the firmware described.
///
/// `version` is 2 or 3. A GICv3 needs its redistributor base
/// (`redistributor_phys`); a GICv2 its CPU interface base
/// (`cpu_interface_phys`). A version 3 without a redistributor address
/// falls back to the GICv2 programming model, as before 1.1.
///
/// # Safety
/// Must be called once, from EL1 on the boot CPU, with IRQs masked, after
/// the controller's MMIO frames are mapped in the HHDM.
pub unsafe fn init(
    version: u8,
    distributor_phys: u64,
    cpu_interface_phys: u64,
    redistributor_phys: u64,
    hhdm_offset: u64,
) {
    let gic = if version == 3 && redistributor_phys != 0 {
        uart::puts("GIC: GICv3 detected\r\n");
        let gic = gicv3::GicV3::new(distributor_phys, redistributor_phys, hhdm_offset);
        gic.init();
        ActiveGic::Version3(gic)
    } else {
        uart::puts("GIC: GICv2 detected\r\n");
        let gic = gicv2::GicV2::new(distributor_phys, cpu_interface_phys, hhdm_offset);
        gic.init();
        ActiveGic::Version2(gic)
    };
    *ACTIVE_GIC.0.get() = Some(gic);
}

/// Enable interrupt `intid` at `priority`.
///
/// # Safety
/// Must be called after `init`, from EL1.
pub unsafe fn enable_interrupt(intid: u32, priority: InterruptPriority) {
    match active_gic() {
        ActiveGic::Version2(gic) => gic.enable_interrupt(intid, match priority {
            InterruptPriority::Timer => gicv2::PRIORITY_TIMER,
            InterruptPriority::Peripheral => gicv2::PRIORITY_PERIPHERAL,
        }),
        ActiveGic::Version3(gic) => gic.enable_interrupt(intid, match priority {
            InterruptPriority::Timer => gicv3::PRIORITY_TIMER,
            InterruptPriority::Peripheral => gicv3::PRIORITY_PERIPHERAL,
        }),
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

/// Initialise the GIC CPU interface of the calling secondary core.
///
/// The distributor is already configured by `init` on the boot CPU; only
/// the per-CPU part (GICC_PMR and GICC_CTLR on a GICv2) runs here.
///
/// # Safety
/// Must be called on the secondary core, after `init` ran on the boot CPU.
pub unsafe fn secondary_cpu_interface_init() {
    match active_gic() {
        ActiveGic::Version2(gic) => gic.cpu_interface_init(),
        ActiveGic::Version3(_gic) => {
            // GICv3 redistributor initialisation for APs would go here.
            // Not yet implemented; GICv3 requires per-CPU GICR configuration.
            uart::puts("SMP: GICv3 AP CPU interface init not yet implemented\r\n");
        }
    }
}
