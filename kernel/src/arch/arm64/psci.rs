// arch/arm64/psci.rs - Power State Coordination Interface calls.
//
// PSCI (Arm DEN0022) is the firmware interface for powering cores and the
// machine on and off. A call puts the function ID in x0 and executes HVC
// (when the firmware runs at EL2) or SMC (EL3), the "conduit". Which one
// is given by the firmware: the devicetree `/psci` node `method` property,
// or the ACPI FADT `ARM_BOOT_ARCH` flags.

use core::arch::asm;

/// The instruction that reaches the PSCI firmware.
#[derive(Clone, Copy)]
pub enum Conduit {
    Hvc,
    Smc,
}

/// SYSTEM_OFF, SMC32 function ID (DEN0022D §5.15).
const PSCI_SYSTEM_OFF: u64 = 0x8400_0008;

/// SYSTEM_RESET, SMC32 function ID (DEN0022D §5.16).
const PSCI_SYSTEM_RESET: u64 = 0x8400_0009;

/// Call a PSCI function that does not return.
unsafe fn call_no_return(conduit: Conduit, function_id: u64) -> ! {
    match conduit {
        Conduit::Hvc => asm!("hvc #0", in("x0") function_id, options(nostack, noreturn)),
        Conduit::Smc => asm!("smc #0", in("x0") function_id, options(nostack, noreturn)),
    }
}

/// Power the machine off.
///
/// # Safety
/// Ends all execution.
pub unsafe fn system_off(conduit: Conduit) -> ! {
    call_no_return(conduit, PSCI_SYSTEM_OFF)
}

/// Reset the machine.
///
/// # Safety
/// Ends all execution.
pub unsafe fn system_reset(conduit: Conduit) -> ! {
    call_no_return(conduit, PSCI_SYSTEM_RESET)
}
