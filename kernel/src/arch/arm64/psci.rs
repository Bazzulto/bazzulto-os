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

/// PSCI_VERSION, SMC32 function ID (DEN0022E §5.1.1): returns the major
/// version in bits [30:16] and the minor in bits [15:0].
const PSCI_VERSION: u64 = 0x8400_0000;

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

/// Ask the firmware which PSCI version it implements, as (major, minor).
/// The first call the kernel makes (baseline §9). Under SMCCC (Arm DEN0028)
/// a call clobbers x0-x17 at most; x0 holds the result.
///
/// # Safety
/// `conduit` must be the one the firmware described.
pub unsafe fn version(conduit: Conduit) -> (u32, u32) {
    let result: u64;
    match conduit {
        Conduit::Hvc => asm!("hvc #0", inout("x0") PSCI_VERSION => result,
            out("x1") _, out("x2") _, out("x3") _, out("x4") _, out("x5") _, out("x6") _, out("x7") _,
            out("x8") _, out("x9") _, out("x10") _, out("x11") _, out("x12") _, out("x13") _,
            out("x14") _, out("x15") _, out("x16") _, out("x17") _, options(nostack)),
        Conduit::Smc => asm!("smc #0", inout("x0") PSCI_VERSION => result,
            out("x1") _, out("x2") _, out("x3") _, out("x4") _, out("x5") _, out("x6") _, out("x7") _,
            out("x8") _, out("x9") _, out("x10") _, out("x11") _, out("x12") _, out("x13") _,
            out("x14") _, out("x15") _, out("x16") _, out("x17") _, options(nostack)),
    }
    (((result >> 16) & 0x7FFF) as u32, (result & 0xFFFF) as u32)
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
