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

/// One ECAM window: the memory-mapped configuration space of the buses
/// `first_bus..=last_bus` of PCI segment `segment`.
///
/// ECAM gives every function 4 KiB of configuration space at
/// `base + (bus - first_bus) << 20 | device << 15 | function << 12`
/// (PCIe Base §7.2.2, "PCI Express Enhanced Configuration Access
/// Mechanism"), so a bus takes 1 MiB. `base` is where `first_bus` starts:
/// the devicetree's `reg` is already that address, and the MCFG's base
/// address is the one of bus 0, so the MCFG reader adds `first_bus << 20`
/// (the reading Linux gives both, `drivers/acpi/pci_mcfg.c` and
/// `drivers/pci/ecam.c`; the MCFG text itself, PCI Firmware Specification
/// 3.3 §4.1.2, only says "base address").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EcamWindow {
    pub segment: u16,
    pub first_bus: u8,
    pub last_bus: u8,
    pub base: u64,
}

/// Configuration space of one bus: 32 devices x 8 functions x 4 KiB.
pub const ECAM_BYTES_PER_BUS: u64 = 1 << 20;

impl EcamWindow {
    /// The physical range the window occupies.
    pub fn region(&self) -> Region {
        Region { base: self.base, size: (self.last_bus as u64 - self.first_bus as u64 + 1) * ECAM_BYTES_PER_BUS }
    }

    /// True when the two windows describe the same buses of a segment or
    /// the same physical memory: the firmware then contradicts itself.
    pub fn conflicts_with(&self, other: &EcamWindow) -> bool {
        let (mine, theirs) = (self.region(), other.region());
        let buses_overlap = self.segment == other.segment && self.first_bus <= other.last_bus && other.first_bus <= self.last_bus;
        let memory_overlaps = mine.base < theirs.base.saturating_add(theirs.size) && theirs.base < mine.base.saturating_add(mine.size);
        buses_overlap || memory_overlaps
    }
}

/// Which PCI address space a host bridge window forwards.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PciSpace {
    Io,
    Memory32,
    Memory64,
}

/// A host bridge window: PCI bus addresses `pci_address..+size` of
/// `space` are the CPU physical addresses `cpu_address..`. Only the
/// devicetree describes them (`ranges`); ACPI keeps them in the root
/// bridge's `_CRS`, which is AML (decision D4), so under ACPI there are
/// none and BAR values are taken as CPU addresses (baseline §8).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PciRange {
    pub segment: u16,
    pub space: PciSpace,
    pub pci_address: u64,
    pub cpu_address: u64,
    pub size: u64,
}

/// A GICv2m MSI frame (the register block of the GICv2m extension, BSA
/// DEN0094 Appendix I): a 4 KiB frame whose `MSI_SETSPI_NS` register turns
/// a write into a Shared Peripheral Interrupt. `spis` is the `(first INTID,
/// count)` of the SPIs the frame owns when the firmware states them (MADT
/// `SPI Base`/`SPI Count` with flag bit 0, devicetree `arm,msi-base-spi` and
/// `arm,msi-num-spis`); `None` means "read `MSI_TYPER`".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MsiFrame {
    pub registers: Region,
    pub spis: Option<(u32, u32)>,
}

/// Where a PCIe function's message-signalled interrupts go, and how the
/// controller names the function. The firmware gives this per requester ID
/// (`bus << 8 | device << 3 | function`, PCIe Base §2.2.6.2): ACPI through
/// the IORT, a devicetree through `msi-map` or `msi-parent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MsiRoute {
    /// A GICv3 ITS (its control frame at `registers`); `device_id` is the
    /// DeviceID the ITS sees for this function.
    Its { registers: u64, device_id: u32 },
    /// A GICv2m frame at `registers`; it needs no DeviceID.
    Frame { registers: u64 },
}
