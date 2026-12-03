// firmware/acpi/fadt.rs - The FADT: is there PSCI, and through which conduit.
//
// The Fixed ACPI Description Table (signature `FACP`, ACPI 6.6 §5.2.9) is
// mostly about PC hardware that a hardware-reduced Arm machine does not
// have (BBR DEN0044 §7.3.1.3 requires `HW_REDUCED_ACPI`). Bazzulto reads one
// field from it, `ARM_BOOT_ARCH` (ACPI 6.6 §5.2.9.4), which
// says whether the machine has PSCI and which instruction reaches it:
//
// | Field | Offset | Size | Meaning |
// |---|---|---|---|
// | `ARM_BOOT_ARCH` | 129 | 2 | bit 0 `PSCI_COMPLIANT`, bit 1 `PSCI_USE_HVC` |
// | `FADT Minor Version` | 131 | 1 | the minor of the ACPI version the layout follows |
//
// Both appeared in ACPI 5.1, FADT revision 5 minor 1 (ACPI 6.6 §5.2.9,
// "FADT Minor Version"), so an older FADT has no such field and
// is refused rather than read past its layout. QEMU `virt` gives
// revision 6 minor 3; the Raspberry Pi 4 firmware revision 6 too.

use super::description::PsciConduit;
use super::tables::{read_u16, read_u8, Refusal, Table};

/// `ARM_BOOT_ARCH` offset (ACPI 6.6 §5.2.9).
const ARM_BOOT_ARCH_OFFSET: usize = 129;
/// `FADT Minor Version` offset (ACPI 6.6 §5.2.9).
const MINOR_VERSION_OFFSET: usize = 131;
/// `ARM_BOOT_ARCH` bit 0: PSCI is implemented (ACPI 6.6 §5.2.9.4).
const PSCI_COMPLIANT: u16 = 1 << 0;
/// `ARM_BOOT_ARCH` bit 1: call PSCI with HVC instead of SMC (§5.2.9.4).
const PSCI_USE_HVC: u16 = 1 << 1;

/// What the FADT says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fadt {
    /// Header `Revision` and `FADT Minor Version`: the ACPI version whose
    /// layout this FADT follows (6.3 on QEMU 11).
    pub version: (u8, u8),
    /// `None` when `PSCI_COMPLIANT` is clear: no PSCI (the machine may use
    /// the parking protocol, BBR DEN0044 §7.3.1.5), so no power off or reset.
    pub psci: Option<PsciConduit>,
}

/// Read the FADT. Refuses a FADT older than ACPI 5.1, which has no
/// `ARM_BOOT_ARCH`.
pub fn parse(table: Table) -> Result<Fadt, Refusal> {
    let too_old = Refusal::Malformed("FACP", "older than ACPI 5.1, no ARM_BOOT_ARCH (ACPI 6.6 §5.2.9.4)");
    let revision = table.revision();
    let minor = read_u8(table.bytes, MINOR_VERSION_OFFSET).ok_or(too_old)?;
    if revision < 5 || (revision == 5 && minor < 1) {
        return Err(too_old);
    }
    let arm_boot_arch = read_u16(table.bytes, ARM_BOOT_ARCH_OFFSET).ok_or(too_old)?;
    let psci = if arm_boot_arch & PSCI_COMPLIANT == 0 {
        None
    } else if arm_boot_arch & PSCI_USE_HVC != 0 {
        Some(PsciConduit::Hvc)
    } else {
        Some(PsciConduit::Smc)
    };
    Ok(Fadt { version: (revision, minor), psci })
}
