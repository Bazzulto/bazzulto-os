// hal/power.rs - Power the machine off or reset it.
//
// Both go through PSCI (Arm DEN0022), which Arm BBR DEN0044 §4 requires of
// the firmware. Which instruction reaches PSCI (HVC or SMC, the
// "conduit") is a fact of the machine: the ACPI FADT `ARM_BOOT_ARCH`
// flags or the devicetree `/psci` `method` (`platform::psci_conduit`).
// Before either, every NVMe controller is told to shut down
// (`drivers::nvme::shutdown_all`, NVMe Base 3.6). Without a usable PSCI the CPU halts with the baseline's message
// (docs/specs/arm-platform-baseline.md §9).

use crate::arch::arm64::psci;

fn halt_without_psci() -> ! {
    crate::drivers::uart::puts("[power] no PSCI: cannot power off or reset; halting (BBR DEN0044 §4)\r\n");
    loop {
        // SAFETY: IRQs may still arrive; the loop never ends either way.
        unsafe { core::arch::asm!("wfi", options(nomem, nostack)) };
    }
}

/// Power the machine off (PSCI SYSTEM_OFF). Does not return.
///
/// # Safety
/// Ends all execution; the caller must have written back what must survive.
pub unsafe fn power_off() -> ! {
    crate::drivers::nvme::shutdown_all();
    match crate::platform::psci_conduit() {
        Some(conduit) => psci::system_off(conduit),
        None => halt_without_psci(),
    }
}

/// Reset the machine (PSCI SYSTEM_RESET). Does not return.
///
/// # Safety
/// Ends all execution; the caller must have written back what must survive.
pub unsafe fn reset() -> ! {
    crate::drivers::nvme::shutdown_all();
    match crate::platform::psci_conduit() {
        Some(conduit) => psci::system_reset(conduit),
        None => halt_without_psci(),
    }
}
