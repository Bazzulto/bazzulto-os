// firmware/acpi/machine.rs - What the ACPI tables say the machine is.
//
// `describe` follows the table directory from the RSDP and builds the
// facts the kernel boots from, the same ones the devicetree reader gives
// (`firmware/description.rs`): CPUs, interrupt controller, timer
// interrupts, console UART, PSCI conduit.
//
// ```mermaid
// flowchart LR
//     R["RSDP"] --> X["XSDT"]
//     X --> F["FACP: ARM_BOOT_ARCH -> PSCI conduit"]
//     X --> M["APIC: GICC -> CPUs, boot CPU listed; GICD -> version, base; GICR or GICC -> redistributors"]
//     X --> G["GTDT: Virtual EL1 and EL2 timer GSIVs and flags"]
//     X --> S["SPCR (optional): console UART"]
//     X --> P["MCFG (optional): ECAM windows"]
// ```
//
// FADT, MADT and GTDT are mandatory (BBR DEN0044 §7.3.1.3, §7.3.1.5,
// §7.3.1.6) and checked against their checksums; SPCR is optional (BBR
// §7.3.1.8); MCFG is required only when the machine has PCIe (BBR §7.3.1.9),
// so its absence means no PCIe. No AML is read (decision D4): the DSDT's
// devices, among them QEMU's virtio-mmio disks, are invisible on this path.

use super::description::{PsciConduit, Region, TimerInterrupts};
use super::fadt;
use super::gtdt;
use super::madt::{Madt, Redistributors};
use super::mcfg::Mcfg;
use super::spcr::{self, Console};
use super::tables::{xsdt_address, Refusal, Xsdt};

/// The distributor's register frame: 4 KiB on a GICv2 (IHI 0048B §4.1.2,
/// "Distributor register map", offsets up to 0xFFC), 64 KiB on a GICv3
/// (IHI 0069, "The GIC Distributor register map", up to `GICD_PIDR2` at
/// 0xFFE8).
const GICV2_DISTRIBUTOR_SIZE: u64 = 0x1000;
const GICV3_DISTRIBUTOR_SIZE: u64 = 0x10000;
/// The GICv2 CPU interface frame: 8 KiB, `GICC_DIR` at 0x1000 being its
/// last register (IHI 0048B §4.1.3, "CPU interface register map").
const GICV2_CPU_INTERFACE_SIZE: u64 = 0x2000;

/// The interrupt controller the MADT describes.
#[derive(Clone, Copy)]
pub enum InterruptController<'a> {
    /// GICD `GIC version` 2: the distributor, and the boot PE's GICC
    /// `Physical Base Address`.
    GicV2 { distributor: Region, cpu_interface: Region },
    /// GICD `GIC version` 3, 4, or 0 ("not specified", then the driver
    /// checks `GICD_PIDR2.ArchRev`, baseline §5).
    GicV3 { distributor: Region, redistributors: Redistributors<'a> },
}

/// The machine, as far as booting needs it.
#[derive(Clone, Copy)]
pub struct MachineDescription<'a> {
    /// The XSDT `OEMID`, for the boot log.
    pub oem_id: [u8; 6],
    /// The FADT's ACPI version, for the boot log.
    pub fadt_version: (u8, u8),
    /// GICC structures with `Enabled` set.
    pub cpu_count: u32,
    pub interrupt_controller: InterruptController<'a>,
    /// The GICD `GIC version` as written (0 = not specified).
    pub gic_version: u8,
    /// The MADT, for the ITS and MSI frame structures (phase P5).
    pub madt: Madt<'a>,
    pub timer: TimerInterrupts,
    pub console: Console,
    /// The ECAM windows; `None` without an MCFG (no PCIe).
    pub pcie: Option<Mcfg<'a>>,
    pub psci: Option<PsciConduit>,
}

/// Read the tables from the RSDP at physical `rsdp_address`.
///
/// `map(physical, length)` returns the `length` bytes at `physical`, or
/// `None` when they are not memory the firmware gave to ACPI.
/// `boot_cpu_affinity` is the boot PE's MPIDR affinity packed as
/// `arch::arm64::cpu::affinity` packs it.
pub fn describe<'a>(
    map: impl Fn(u64, usize) -> Option<&'a [u8]>,
    rsdp_address: u64,
    boot_cpu_affinity: u32,
) -> Result<MachineDescription<'a>, Refusal> {
    let xsdt = Xsdt::new(&map, xsdt_address(&map, rsdp_address)?)?;
    let fadt = fadt::parse(xsdt.require(&map, "FACP")?)?;
    let madt = Madt::new(xsdt.require(&map, "APIC")?)?;
    let timer = gtdt::parse(xsdt.require(&map, "GTDT")?)?;
    let console = match xsdt.find(&map, "SPCR")? {
        Some(table) => spcr::parse(table),
        None => Console::None,
    };

    let pcie = match xsdt.find(&map, "MCFG")? {
        Some(table) => Some(Mcfg::new(table)?),
        None => None,
    };

    // CPUs: every enabled GICC; the boot PE must be one of them (BBR §5).
    let cpu_count = madt.gicc().filter(|gicc| gicc.enabled).count() as u32;
    let boot_gicc = madt
        .gicc()
        .find(|gicc| gicc.enabled && gicc.affinity == boot_cpu_affinity)
        .ok_or(Refusal::BootCpuNotListed(boot_cpu_affinity))?;

    // Interrupt controller: exactly one GICD (ACPI 6.6 §5.2.12.15).
    let mut distributors = madt.gicd();
    let gicd = distributors.next().ok_or(Refusal::NoGic)?;
    if distributors.next().is_some() {
        return Err(Refusal::Malformed("APIC", "more than one GICD structure (ACPI 6.6 §5.2.12.15)"));
    }
    let interrupt_controller = match gicd.version {
        2 => {
            if boot_gicc.cpu_interface_base == 0 {
                return Err(Refusal::Malformed("APIC", "GICv2 without a GICC Physical Base Address (ACPI 6.6 §5.2.12.14)"));
            }
            InterruptController::GicV2 {
                distributor: Region { base: gicd.base, size: GICV2_DISTRIBUTOR_SIZE },
                cpu_interface: Region { base: boot_gicc.cpu_interface_base, size: GICV2_CPU_INTERFACE_SIZE },
            }
        }
        0 | 3 | 4 => InterruptController::GicV3 {
            distributor: Region { base: gicd.base, size: GICV3_DISTRIBUTOR_SIZE },
            redistributors: Redistributors::new(madt).ok_or(Refusal::Malformed(
                "APIC",
                "GICv3 with neither GICR structures nor GICC GICR Base Addresses (ACPI 6.6 §5.2.12.17)",
            ))?,
        },
        other => return Err(Refusal::GicVersion(other)),
    };

    Ok(MachineDescription {
        oem_id: xsdt.oem_id(),
        fadt_version: fadt.version,
        cpu_count,
        interrupt_controller,
        gic_version: gicd.version,
        madt,
        timer,
        console,
        pcie,
        psci: fadt.psci,
    })
}

impl<'a> MachineDescription<'a> {
    /// Call `visit` with every device register range the kernel uses, so
    /// the kernel page table can map them. The tables themselves are in
    /// ACPI memory, which the HHDM already maps.
    pub fn for_each_device_region(&self, mut visit: impl FnMut(Region)) {
        match self.interrupt_controller {
            InterruptController::GicV2 { distributor, cpu_interface } => {
                visit(distributor);
                visit(cpu_interface);
            }
            InterruptController::GicV3 { distributor, redistributors } => {
                visit(distributor);
                redistributors.iter().for_each(&mut visit);
            }
        }
        if let Console::Uart(uart) = self.console {
            visit(uart.registers);
        }
        if let Some(mcfg) = self.pcie {
            mcfg.windows().for_each(|window| visit(window.region()));
        }
    }
}
