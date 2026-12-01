// hal/power.rs - Power the machine off or reset it.
//
// Both go through PSCI (Arm DEN0022), which Arm BBR DEN0044 requires of
// the firmware. Which instruction reaches PSCI (HVC or SMC, the
// "conduit") is a fact of the machine; the platform layer supplies it.

use crate::arch::arm64::psci;

/// Power the machine off (PSCI SYSTEM_OFF). Does not return.
///
/// # Safety
/// Ends all execution; the caller must have written back what must survive.
pub unsafe fn power_off() -> ! {
    psci::system_off(crate::platform::qemu_virt::PSCI_CONDUIT)
}

/// Reset the machine (PSCI SYSTEM_RESET). Does not return.
///
/// # Safety
/// Ends all execution; the caller must have written back what must survive.
pub unsafe fn reset() -> ! {
    psci::system_reset(crate::platform::qemu_virt::PSCI_CONDUIT)
}
