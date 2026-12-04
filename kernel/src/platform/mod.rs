// platform/mod.rs - Learn the machine from the firmware, then bring it up.
//
// There is no board module: the kernel knows no machine. At boot it reads
// the firmware's description of the machine it runs on (ADR 0011, the
// "Arm generic platform" rule in CLAUDE.md) and brings up what that
// description names. Two steps, because the device registers must be
// mapped in between:
//
// ```mermaid
// sequenceDiagram
//     participant K as kernel_main
//     participant P as platform
//     participant A as firmware::acpi
//     participant DT as firmware::devicetree
//     participant M as memory_init
//     K->>P: discover(RSDP?, DTB?, memory map)
//     alt Limine gave an RSDP
//         P->>A: describe(map, RSDP, boot CPU affinity)
//         A-->>P: MachineDescription, or a refusal
//     else only a DTB
//         P->>DT: Fdt::from_address, describe(boot CPU affinity)
//         DT-->>P: MachineDescription, or a refusal
//     end
//     P->>P: check timer interrupt, CNTFRQ_EL0, store MACHINE
//     K->>M: memory_init maps for_each_device_region
//     K->>P: init(boot time)
//     P->>P: GIC, timer, PSCI version, wall clock, UART interrupt, virtio, VBAR
// ```
//
// Discovery follows docs/specs/arm-platform-baseline.md §1: ACPI first, the
// devicetree only without ACPI, never both. Both readers give the values of
// `firmware::description`; `Machine` keeps whichever description was read
// and answers the questions `init` and the HAL ask, so nothing after this
// file knows which firmware language the machine spoke. Every refusal
// prints `[platform] refused: <what> (<citation>)` (or `[acpi] refused:`,
// `[dt] refused:`) on every console the kernel has and stops the CPU
// (`refuse`).

use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::fmt::Write;

use crate::arch::arm64::{cpu, gic, psci, timer};
use crate::drivers::{pl031, uart};
use crate::firmware::acpi;
use crate::firmware::description::{ConsoleUart, EcamWindow, Interrupt, MsiFrame, MsiRoute, PciRange, PsciConduit, Region, TimerInterrupts, UartKind};
use crate::firmware::devicetree::fdt::Fdt;
use crate::firmware::devicetree::machine as devicetree;
use crate::limine::{MemmapResponse, MEMMAP_ACPI_NVS, MEMMAP_ACPI_RECLAIMABLE, MEMMAP_RESERVED_MAPPED};

/// The machine, described by exactly one of the two firmware languages.
#[derive(Clone, Copy)]
enum Machine {
    Acpi(acpi::machine::MachineDescription<'static>),
    Devicetree(devicetree::MachineDescription<'static>),
}

impl Machine {
    fn timer(&self) -> TimerInterrupts {
        match self {
            Machine::Acpi(machine) => machine.timer,
            Machine::Devicetree(machine) => machine.timer,
        }
    }

    fn console_uart(&self) -> Option<ConsoleUart> {
        match self {
            Machine::Acpi(machine) => match machine.console {
                acpi::spcr::Console::Uart(uart) => Some(uart),
                _ => None,
            },
            Machine::Devicetree(machine) => match machine.console {
                devicetree::Console::Uart(uart) => Some(uart),
                _ => None,
            },
        }
    }

    fn psci(&self) -> Option<PsciConduit> {
        match self {
            Machine::Acpi(machine) => machine.psci,
            Machine::Devicetree(machine) => machine.psci,
        }
    }

    fn for_each_device_region(&self, visit: impl FnMut(Region)) {
        match self {
            Machine::Acpi(machine) => machine.for_each_device_region(visit),
            Machine::Devicetree(machine) => machine.for_each_device_region(visit),
        }
    }

    /// The ECAM windows of the machine's PCIe host bridges (none without
    /// MCFG or a `pci-host-ecam-generic` node).
    fn ecam_windows(&self) -> Vec<EcamWindow> {
        match self {
            Machine::Acpi(machine) => machine.pcie.iter().flat_map(|mcfg| mcfg.windows()).collect(),
            Machine::Devicetree(machine) => machine.ecam_windows().collect(),
        }
    }

    /// The host bridge windows; only a devicetree has them (ACPI keeps
    /// them in AML).
    fn pci_ranges(&self) -> Vec<PciRange> {
        match self {
            Machine::Acpi(_) => Vec::new(),
            Machine::Devicetree(machine) => machine.pci_ranges().collect(),
        }
    }

    /// Where the MSIs of requester ID `requester_id` on PCI segment
    /// `segment` go (ACPI IORT or MADT, devicetree `msi-map` or `msi-parent`).
    fn msi_route(&self, segment: u16, requester_id: u32) -> Option<MsiRoute> {
        match self {
            Machine::Acpi(machine) => machine.msi_route(segment, requester_id),
            Machine::Devicetree(machine) => machine.msi_route(segment, requester_id),
        }
    }

    /// Whether the firmware says the PCIe functions of `segment` do
    /// cache-coherent DMA (ACPI IORT root complex, devicetree host bridge
    /// `dma-coherent`); silence means no.
    fn pci_dma_coherent(&self, segment: u16) -> bool {
        match self {
            Machine::Acpi(machine) => machine.pci_dma_coherent(segment),
            Machine::Devicetree(machine) => machine.pci_dma_coherent(segment),
        }
    }

    fn its_frames(&self) -> Vec<Region> {
        match self {
            Machine::Acpi(machine) => machine.its_frames().collect(),
            Machine::Devicetree(machine) => machine.its_frames().collect(),
        }
    }

    fn msi_frames(&self) -> Vec<MsiFrame> {
        match self {
            Machine::Acpi(machine) => machine.msi_frames().collect(),
            Machine::Devicetree(machine) => machine.msi_frames().collect(),
        }
    }

    /// Bring up the described GIC (see `gic::init`).
    unsafe fn init_interrupt_controller(&self, hhdm_offset: u64, at_el2: bool) -> Result<(), &'static str> {
        let affinity = cpu::affinity();
        match self {
            Machine::Acpi(machine) => match machine.interrupt_controller {
                acpi::machine::InterruptController::GicV2 { distributor, cpu_interface } => {
                    let controller = gic::Controller::<core::iter::Empty<Region>>::Version2 { distributor, cpu_interface };
                    gic::init(controller, hhdm_offset, affinity, at_el2)
                }
                acpi::machine::InterruptController::GicV3 { distributor, redistributors } => {
                    let controller = gic::Controller::Version3 { distributor, redistributors: redistributors.iter(), stride: None };
                    gic::init(controller, hhdm_offset, affinity, at_el2)
                }
            },
            Machine::Devicetree(machine) => match machine.interrupt_controller {
                devicetree::InterruptController::GicV2 { distributor, cpu_interface } => {
                    let controller = gic::Controller::<core::iter::Empty<Region>>::Version2 { distributor, cpu_interface };
                    gic::init(controller, hhdm_offset, affinity, at_el2)
                }
                devicetree::InterruptController::GicV3 { distributor, redistributors } => {
                    let controller = gic::Controller::Version3 {
                        distributor,
                        redistributors: redistributors.iter(),
                        stride: redistributors.stride,
                    };
                    gic::init(controller, hhdm_offset, affinity, at_el2)
                }
            },
        }
    }
}

struct SyncCell<T>(UnsafeCell<T>);
// SAFETY: written once by `discover` during single-threaded boot, before
// any reader; read-only afterwards.
unsafe impl<T> Sync for SyncCell<T> {}

/// The machine as the firmware described it. `'static`: the devicetree
/// lives in bootloader-reclaimable memory and the ACPI tables in ACPI
/// memory, neither of which the kernel ever reclaims.
static MACHINE: SyncCell<Option<Machine>> = SyncCell(UnsafeCell::new(None));

fn machine() -> &'static Machine {
    // SAFETY: see `SyncCell`.
    unsafe { (*MACHINE.0.get()).as_ref().expect("platform used before platform::discover") }
}

/// A fixed buffer for refusal texts that contain a number (no heap yet).
struct StackText {
    bytes: [u8; 160],
    length: usize,
}

impl Write for StackText {
    fn write_str(&mut self, text: &str) -> core::fmt::Result {
        for byte in text.bytes() {
            if self.length < self.bytes.len() {
                self.bytes[self.length] = byte;
                self.length += 1;
            }
        }
        Ok(())
    }
}

impl StackText {
    fn new() -> Self {
        StackText { bytes: [0; 160], length: 0 }
    }

    fn as_str(&self) -> &str {
        // A cut in the middle of a character keeps the whole ones before it.
        match core::str::from_utf8(&self.bytes[..self.length]) {
            Ok(text) => text,
            Err(error) => core::str::from_utf8(&self.bytes[..error.valid_up_to()]).unwrap_or(""),
        }
    }
}

/// Read the firmware's description of the machine, refuse the machine if
/// it lacks what the baseline requires, and keep the description.
///
/// `rsdp`: the HHDM address of the ACPI RSDP Limine returned, if any
/// (Limine "RSDP Feature": an HHDM address from base revision 4 on).
/// `devicetree`: the HHDM address of the devicetree blob, if any.
/// `memory_map`: the Limine memory map, which says where ACPI tables may be.
///
/// # Safety
/// Once, from single-threaded boot, before `memory_init` (which maps the
/// device regions this finds). The tables or the blob must stay mapped
/// and unchanged.
pub unsafe fn discover(
    rsdp: Option<*const u8>,
    devicetree: Option<*const u8>,
    hhdm_offset: u64,
    memory_map: &'static MemmapResponse,
) {
    let description = match (rsdp, devicetree) {
        // An RSDP below the HHDM wraps to an address `map` rejects.
        (Some(rsdp), _) => Machine::Acpi(describe_acpi((rsdp as u64).wrapping_sub(hhdm_offset), hhdm_offset, memory_map)),
        (None, Some(address)) => Machine::Devicetree(describe_devicetree(address)),
        (None, None) => refuse("firmware gave neither ACPI nor a devicetree (BBR DEN0044 §6.4.3, EBBR §2.4)"),
    };
    let timer_interrupts = description.timer();

    // The timer the kernel will use must have an interrupt (baseline §6).
    if cpu::kernel_runs_at_el2() {
        if timer_interrupts.physical_el2.is_none() {
            refuse("no interrupt for the EL2 physical timer (BSA DEN0094 RB_PPI_01)");
        }
    } else if timer_interrupts.virtual_el1.is_none() {
        refuse("no interrupt for the EL1 virtual timer (BSA DEN0094 RB_PPI_01)");
    }
    if timer::read_counter_frequency() == 0 {
        refuse("CNTFRQ_EL0 is 0, firmware did not program the counter frequency (BSA DEN0094 RB_TIME_02)");
    }
    *MACHINE.0.get() = Some(description);
}

/// The ACPI path (baseline §1 rule 1). The tables are read through the
/// HHDM, and only where the memory map says the firmware put ACPI data:
/// Limine base revision 4 and later guarantee that every table is in an
/// ACPI reclaimable, ACPI NVS or reserved-mapped region, all of which the
/// HHDM maps (Limine "Base Revision 4"). An address outside them is a
/// broken table, refused instead of dereferenced.
unsafe fn describe_acpi(
    rsdp_address: u64,
    hhdm_offset: u64,
    memory_map: &'static MemmapResponse,
) -> acpi::machine::MachineDescription<'static> {
    let entries = core::slice::from_raw_parts(memory_map.entries, memory_map.entry_count as usize);
    let map = move |physical: u64, length: usize| -> Option<&'static [u8]> {
        let end = physical.checked_add(length as u64)?;
        let in_acpi_memory = entries.iter().any(|&entry| {
            let entry = &*entry;
            matches!(entry.entry_type, MEMMAP_ACPI_RECLAIMABLE | MEMMAP_ACPI_NVS | MEMMAP_RESERVED_MAPPED)
                && physical >= entry.base
                && end <= entry.base + entry.length
        });
        // SAFETY: the range is in a region the HHDM maps (see above), and
        // the firmware's tables are never written after boot.
        in_acpi_memory.then(|| core::slice::from_raw_parts((physical + hhdm_offset) as *const u8, length))
    };
    match acpi::machine::describe(map, rsdp_address, cpu::affinity()) {
        Ok(description) => description,
        Err(refusal) => refuse_acpi(refusal),
    }
}

fn refuse_acpi(refusal: acpi::tables::Refusal) -> ! {
    use acpi::tables::Refusal;
    let mut text = StackText::new();
    let prefix = match refusal {
        Refusal::MissingTable(signature) => {
            let _ = write!(text, "no {} table (BBR DEN0044 §7.3.1)", signature);
            "[acpi] refused: "
        }
        Refusal::Checksum(signature) => {
            let _ = write!(text, "{} checksum invalid (ACPI 6.6 §5.2)", signature);
            "[acpi] refused: "
        }
        Refusal::Malformed(signature, what) => {
            let _ = write!(text, "{} {}", signature, what);
            "[acpi] refused: "
        }
        Refusal::NoGic => refuse("no GIC distributor described (BSA DEN0094 RB_GIC_01)"),
        Refusal::GicVersion(version) => {
            let _ = write!(text, "GIC version {} not supported (BSA DEN0094 RB_GIC_01)", version);
            "[platform] refused: "
        }
        Refusal::BootCpuNotListed(affinity) => {
            let _ = write!(text, "boot CPU MPIDR {:#x} is not in the firmware CPU list (BBR DEN0044 §5)", affinity);
            "[platform] refused: "
        }
    };
    refuse_with_prefix(prefix, text.as_str())
}

/// The devicetree path (baseline §1 rule 2).
unsafe fn describe_devicetree(address: *const u8) -> devicetree::MachineDescription<'static> {
    let tree = match Fdt::from_address(address) {
        Ok(tree) => tree,
        Err(error) => refuse_with_prefix("[dt] refused: ", error.describe()),
    };
    match devicetree::describe(tree, cpu::affinity()) {
        Ok(description) => description,
        Err(devicetree::Refusal::Devicetree(what)) => refuse_with_prefix("[dt] refused: ", what),
        Err(devicetree::Refusal::NoGic) => refuse("no GIC distributor described (BSA DEN0094 RB_GIC_01)"),
        Err(devicetree::Refusal::BootCpuNotListed(affinity)) => {
            let mut text = StackText::new();
            let _ = write!(text, "boot CPU MPIDR {:#x} is not in the firmware CPU list (BBR DEN0044 §5)", affinity);
            refuse(text.as_str())
        }
    }
}

/// Call `visit` with every device register range the machine has, so the
/// kernel page table can map it (`memory_init`).
pub fn for_each_device_region(visit: impl FnMut(Region)) {
    machine().for_each_device_region(visit);
}

/// Where the MSIs of requester ID `requester_id` on PCI segment `segment`
/// go, or `None` when the firmware names no controller for it.
pub fn msi_route(segment: u16, requester_id: u32) -> Option<MsiRoute> {
    machine().msi_route(segment, requester_id)
}

/// Set by `main` when the kernel command line says `dma=noncoherent`: every
/// device is then given cache maintenance whatever the firmware says. A
/// test knob (QEMU's devices are all coherent, so the maintenance code
/// would otherwise never run) and an escape hatch for firmware that claims
/// coherence it does not have.
static ASSUME_NON_COHERENT_DMA: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

pub fn assume_non_coherent_dma() {
    ASSUME_NON_COHERENT_DMA.store(true, core::sync::atomic::Ordering::Relaxed);
    uart::puts("DMA: dma=noncoherent on the command line: every device gets cache maintenance\r\n");
}

/// Whether DMA of a device the firmware described as `described_coherent`
/// is coherent for the kernel's purposes (decision D14).
pub fn dma_is_coherent(described_coherent: bool) -> bool {
    described_coherent && !ASSUME_NON_COHERENT_DMA.load(core::sync::atomic::Ordering::Relaxed)
}

/// Whether the PCIe functions of `segment` do cache-coherent DMA, as the
/// firmware says (decision D14: silence means non-coherent).
pub fn pci_dma_coherent(segment: u16) -> bool {
    dma_is_coherent(machine().pci_dma_coherent(segment))
}

/// The console UART the firmware names (ACPI SPCR, devicetree `/chosen`
/// `stdout-path`), if the kernel has a driver for it.
pub fn console_uart() -> Option<ConsoleUart> {
    machine().console_uart()
}

/// The PSCI conduit, when the firmware has PSCI 0.2 or later and the
/// kernel can reach it: an HVC from EL2 would trap to the kernel itself.
pub fn psci_conduit() -> Option<psci::Conduit> {
    match machine().psci()? {
        PsciConduit::Smc => Some(psci::Conduit::Smc),
        PsciConduit::Hvc if !cpu::kernel_runs_at_el2() => Some(psci::Conduit::Hvc),
        PsciConduit::Hvc => None,
    }
}

/// Bring up what `discover` found: the interrupt controller, the timer,
/// the wall clock, the console's receive interrupt and the virtio-mmio
/// devices, then install the exception vectors and unmask IRQs.
///
/// `boot_time`: the Limine "Date at Boot" UNIX time, if Limine gave one.
///
/// # Safety
/// Once, on the boot CPU, after `discover`, `memory_init` (registers
/// mapped, heap up) and the boot CPU's per-CPU block.
pub unsafe fn init(hhdm_offset: u64, boot_time: Option<i64>) {
    let machine = machine();
    let at_el2 = cpu::kernel_runs_at_el2();
    print_machine(machine, at_el2);

    // Interrupt controller.
    if let Err(reason) = machine.init_interrupt_controller(hhdm_offset, at_el2) {
        refuse(reason);
    }

    // Timer: CNTHP at EL2, CNTV at EL1; `discover` checked the interrupt.
    let timer_interrupts = machine.timer();
    let timer_interrupt = if at_el2 { timer_interrupts.physical_el2 } else { timer_interrupts.virtual_el1 };
    let timer_interrupt = timer_interrupt.expect("checked by discover");
    crate::hal::irq::set_handler(timer_interrupt.intid, timer_tick, 0);
    gic::enable_interrupt(timer_interrupt.intid, gic::InterruptPriority::Timer, timer_interrupt.trigger);
    timer::init(at_el2);

    // PSCI: the version first, before any other call (baseline §9).
    match psci_conduit() {
        Some(conduit) => {
            let (major, minor) = psci::version(conduit);
            let _ = write!(uart::UartWriter, "PSCI: version {}.{}\r\n", major, minor);
        }
        None => uart::puts("PSCI: none usable: poweroff and reboot will halt\r\n"),
    }

    // Wall clock: the bootloader's boot time, else a PL031 the devicetree
    // describes, else the epoch (baseline §10, owner decision D15). ACPI
    // describes an RTC only in AML (BBR DEN0044 §7.6.2), so it has none here.
    let real_time_clock = match machine {
        Machine::Devicetree(description) => description.real_time_clock,
        Machine::Acpi(_) => None,
    };
    let boot_seconds = match (boot_time, real_time_clock) {
        (Some(timestamp), _) if timestamp >= 0 => {
            uart::puts("Clock: boot time from the bootloader (Limine Date at Boot)\r\n");
            timestamp as u64
        }
        (_, Some(rtc)) => {
            let clock = pl031::Pl031Rtc::new(hhdm_offset, rtc.base);
            clock.enable();
            uart::puts("Clock: boot time from the PL031 RTC\r\n");
            clock.read_seconds() as u64
        }
        _ => {
            uart::puts("[time] firmware gave no boot time: clock starts at 1970-01-01T00:00:00Z\r\n");
            0
        }
    };
    crate::hal::clock::set_boot_time(boot_seconds);

    // Serial input by interrupt when the UART has one; otherwise the timer
    // tick polls it (baseline §7: polled operation is allowed).
    match console_uart() {
        Some(ConsoleUart { interrupt: Some(interrupt), .. }) => {
            crate::hal::irq::set_handler(interrupt.intid, uart_interrupt, 0);
            crate::hal::irq::enable(interrupt);
            uart::enable_receive_interrupt();
        }
        Some(ConsoleUart { interrupt: None, .. }) => {
            UART_INPUT_POLLED.store(true, core::sync::atomic::Ordering::Relaxed);
            uart::puts("UART: no interrupt described: input polled every tick\r\n");
        }
        None => {}
    }

    // The virtio-mmio devices; their drivers start later (`hal::disk`,
    // `hal::keyboard`). Only a devicetree lists them: QEMU describes them
    // to ACPI only in the DSDT's AML, which Bazzulto does not interpret
    // (decision D4), so under ACPI the virtio devices are the PCIe ones
    // (`register_pci` below).
    match machine {
        Machine::Devicetree(description) => {
            for node in description.virtio_mmio_nodes() {
                match node.interrupt {
                    Some(interrupt) => {
                        crate::drivers::virtio::register_mmio(hhdm_offset, node.registers.base, interrupt, dma_is_coherent(node.dma_coherent))
                    }
                    None => {
                        uart::puts("[virtio] node without a usable interrupt skipped at ");
                        uart::put_hex(node.registers.base);
                        uart::puts("\r\n");
                    }
                }
            }
        }
        Machine::Acpi(_) => {
            uart::puts("[virtio] no virtio-mmio devices: ACPI describes them only in AML (decision D4); virtio-pci only\r\n");
        }
    }

    // PCIe: every function behind the described ECAM windows (P4), then the
    // message-signalled interrupt targets they route to (P5). Their drivers
    // come in later phases.
    crate::drivers::pcie::init(hhdm_offset, &machine.ecam_windows(), &machine.pci_ranges());
    let routes: Vec<MsiRoute> = crate::drivers::pcie::devices()
        .iter()
        .filter_map(|device| machine.msi_route(device.function.location.segment, device.requester_id()))
        .collect();
    gic::msi::init(hhdm_offset, &machine.its_frames(), &machine.msi_frames(), &routes);
    // The virtio functions among them (P6); the drivers start later, with
    // the disk and keyboard (`hal::disk`, `hal::keyboard`).
    crate::drivers::virtio::register_pci();

    crate::arch::arm64::exceptions::exceptions_init();
    uart::puts("Exceptions: vectors set, IRQs unmasked\r\n");

    // The MSI and MSI-X self-tests need IRQs on.
    crate::drivers::pcie::run_selftests();
}

/// Log what the firmware described: the lines a reader checks first when
/// a machine misbehaves (the P3 exit criterion: CPUs, GIC, timer, UART).
fn print_machine(machine: &Machine, at_el2: bool) {
    let mut out = uart::UartWriter;
    let intid = |interrupt: Option<Interrupt>| interrupt.map(|interrupt| interrupt.intid).unwrap_or(0);
    let uart_name = |kind: UartKind| match kind {
        UartKind::Pl011 => "PL011",
        UartKind::Ns16550 { .. } => "16550",
    };
    match machine {
        Machine::Acpi(description) => {
            let oem_id = core::str::from_utf8(&description.oem_id).unwrap_or("?");
            let _ = write!(out, "Machine (ACPI, OEM {}, FADT {}.{}): {} CPU(s), boot CPU MPIDR affinity {:#x}, kernel at EL{}\r\n",
                           oem_id.trim_end(), description.fadt_version.0, description.fadt_version.1,
                           description.cpu_count, cpu::affinity(), if at_el2 { 2 } else { 1 });
            match description.interrupt_controller {
                acpi::machine::InterruptController::GicV2 { distributor, cpu_interface } => {
                    let _ = write!(out, "  GICv2: GICD {:#x}, GICC {:#x}", distributor.base, cpu_interface.base);
                }
                acpi::machine::InterruptController::GicV3 { distributor, redistributors } => {
                    let _ = write!(out, "  GICv{}: GICD {:#x}, redistributors from {}:", description.gic_version,
                                   distributor.base,
                                   if redistributors.from_discovery_ranges() { "GICR structures" } else { "GICC GICR Base Address" });
                    for region in redistributors.iter() {
                        let _ = write!(out, " {:#x}+{:#x}", region.base, region.size);
                    }
                }
            }
            let _ = write!(out, "; {} ITS, {} MSI frame(s)\r\n",
                           description.madt.its().count(), description.madt.msi_frames().count());
            let timer = description.timer;
            let _ = write!(out, "  Timer (GTDT): virtual EL1 INTID {}, EL2 INTID {} (0 = none); using {}\r\n",
                           intid(timer.virtual_el1), intid(timer.physical_el2), if at_el2 { "CNTHP" } else { "CNTV" });
            match description.console {
                acpi::spcr::Console::Uart(uart) => {
                    let _ = write!(out, "  Console UART (SPCR): {} at {:#x}, INTID {}\r\n",
                                   uart_name(uart.kind), uart.registers.base, intid(uart.interrupt));
                }
                acpi::spcr::Console::None => {
                    let _ = write!(out, "  Console UART: none (no SPCR)\r\n");
                }
                acpi::spcr::Console::UnsupportedInterface(interface_type) => {
                    let _ = write!(out, "[console] SPCR interface type {:#04x} not supported: no serial console (BSA DEN0094 RB_PER_05)\r\n",
                                   interface_type);
                }
                acpi::spcr::Console::Unusable(reason) => {
                    let _ = write!(out, "[console] SPCR {}: no serial console\r\n", reason);
                }
            }
        }
        Machine::Devicetree(description) => {
            let _ = write!(out, "Machine (devicetree): {} CPU(s), boot CPU MPIDR affinity {:#x}, kernel at EL{}\r\n",
                           description.cpu_count, cpu::affinity(), if at_el2 { 2 } else { 1 });
            match description.interrupt_controller {
                devicetree::InterruptController::GicV2 { distributor, cpu_interface } => {
                    let _ = write!(out, "  GICv2: GICD {:#x}, GICC {:#x}\r\n", distributor.base, cpu_interface.base);
                }
                devicetree::InterruptController::GicV3 { distributor, redistributors } => {
                    let _ = write!(out, "  GICv3: GICD {:#x}, GICR regions:", distributor.base);
                    for region in redistributors.iter() {
                        let _ = write!(out, " {:#x}+{:#x}", region.base, region.size);
                    }
                    let _ = write!(out, "\r\n");
                }
            }
            let timer = description.timer;
            let _ = write!(out, "  Timer: CNTV INTID {}, CNTHP INTID {} (0 = none); using {}\r\n",
                           intid(timer.virtual_el1), intid(timer.physical_el2), if at_el2 { "CNTHP" } else { "CNTV" });
            match description.console {
                devicetree::Console::Uart(uart) => {
                    let _ = write!(out, "  Console UART: {} at {:#x}, INTID {}\r\n",
                                   uart_name(uart.kind), uart.registers.base, intid(uart.interrupt));
                }
                devicetree::Console::None => {
                    let _ = write!(out, "  Console UART: none (no /chosen stdout-path)\r\n");
                }
                devicetree::Console::Unsupported(compatible) => {
                    let _ = write!(out, "[console] {} not supported: no serial console (BSA DEN0094 RB_PER_05)\r\n", compatible);
                }
            }
            if let Some(rtc) = description.real_time_clock {
                let _ = write!(out, "  PL031 RTC at {:#x}\r\n", rtc.base);
            }
        }
    }
    let _ = write!(out, "  PSCI: {}\r\n", match machine.psci() {
        Some(PsciConduit::Hvc) => "hvc",
        Some(PsciConduit::Smc) => "smc",
        None => "none",
    });
}

/// Set when the console UART has no interrupt: `timer_tick` reads it.
static UART_INPUT_POLLED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// The timer interrupt handler: the tick, and serial input when it is polled.
fn timer_tick(argument: usize) {
    timer::handle_interrupt(argument);
    if UART_INPUT_POLLED.load(core::sync::atomic::Ordering::Relaxed) {
        // SAFETY: IRQ context, after `uart::init`; reading an empty UART is harmless.
        unsafe { uart::receive_interrupt() };
    }
}

/// The console UART's receive interrupt handler.
fn uart_interrupt(_argument: usize) {
    // SAFETY: called from the IRQ handler after `uart::init`.
    unsafe { uart::receive_interrupt() };
}

/// Stop the boot because the machine lacks something the Arm platform
/// baseline requires (docs/specs/arm-platform-baseline.md, "How to read
/// each area"). Prints `[platform] refused: <reason>` on every console the
/// kernel has at this point (the framebuffer first, then the UART once it
/// is discovered) and stops the CPU in a `wfi` loop. Nothing is guessed.
pub fn refuse(reason: &str) -> ! {
    refuse_with_prefix("[platform] refused: ", reason)
}

/// `refuse` with another subsystem's prefix (`[dt] refused: ` and so on).
pub fn refuse_with_prefix(prefix: &str, reason: &str) -> ! {
    uart::puts(prefix);
    uart::puts(reason);
    uart::puts("\r\n");
    let mut text = StackText::new();
    let _ = text.write_str(prefix);
    let _ = text.write_str(reason);
    crate::drivers::console::console_refusal_screen(text.as_str());
    loop {
        // SAFETY: waiting for an interrupt has no other effect. Discovery
        // refusals run with IRQs masked; a later one (the storage refusal)
        // may take timer ticks, which return here: the loop never ends.
        unsafe { core::arch::asm!("wfi", options(nomem, nostack)) };
    }
}
