// firmware/description.rs - The values both firmware readers produce.
//
// ACPI (`firmware::acpi`) and the devicetree (`firmware::devicetree`) are
// two languages for the same facts: where a register block is, which
// interrupt a device raises and how, which UART is the console, how to
// call PSCI. Both readers give those facts as the types below, so the
// platform layer and the drivers never know which language the firmware
// spoke (docs/specs/arm-platform-baseline.md §1: "Both feed the same
// machine description").
//
// Like the readers, this file uses only `core`, so the host tests compile
// it next to them.

/// A physical register range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Region {
    pub base: u64,
    pub size: u64,
}

/// How a GIC interrupt is signalled. The GIC programs only this; it has
/// no polarity control (IHI 0048B §4.3.13, IHI 0069 §12.9.12 GICD_ICFGR).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trigger {
    Edge,
    Level,
}

/// An interrupt as the GIC sees it. An ACPI table names it by GSIV, which
/// on Arm is the GIC INTID itself (baseline "Terms").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interrupt {
    pub intid: u32,
    pub trigger: Trigger,
}

/// The two Generic Timer interrupts the kernel may use: the EL1 virtual
/// timer (CNTV) when it runs at EL1, the EL2 physical timer (CNTHP) at EL2
/// (baseline §6, owner decision D9).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimerInterrupts {
    pub virtual_el1: Option<Interrupt>,
    pub physical_el2: Option<Interrupt>,
}

/// The register interface of the console UART.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UartKind {
    /// The PL011 or the Arm Generic UART, a PL011 register subset (BSA
    /// DEN0094 Appendix B).
    Pl011,
    /// A 16550: register `n` is at `n << reg_shift`, accessed
    /// `reg_io_width` bytes wide.
    Ns16550 { reg_shift: u32, reg_io_width: u32 },
}

/// The console UART the firmware names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConsoleUart {
    pub kind: UartKind,
    pub registers: Region,
    /// `None`: no usable interrupt is described; the UART is polled.
    pub interrupt: Option<Interrupt>,
}

/// The instruction that reaches the PSCI firmware (PSCI DEN0022 §5, the
/// "conduit"): devicetree `/psci` `method`, ACPI FADT `ARM_BOOT_ARCH`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PsciConduit {
    Hvc,
    Smc,
}
