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
//     participant DT as firmware::devicetree
//     participant M as memory_init
//     K->>P: discover(RSDP?, DTB?)
//     P->>DT: Fdt::from_address, describe(boot CPU affinity)
//     DT-->>P: MachineDescription, or a refusal
//     P->>P: check timer interrupt, CNTFRQ_EL0, store MACHINE
//     K->>M: memory_init maps for_each_device_region
//     K->>P: init(boot time)
//     P->>P: GIC, timer, PSCI version, wall clock, UART interrupt, virtio, VBAR
// ```
//
// Discovery follows docs/specs/arm-platform-baseline.md §1: ACPI first, the
// devicetree only without ACPI, never both. Release 1.1 reads ACPI from
// phase P3 on; until then a machine described by ACPI is refused with a
// message that says so. Every refusal prints
// `[platform] refused: <what> (<citation>)` (or `[dt] refused: ...`) on
// every console the kernel has and stops the CPU (`refuse`).

use core::cell::UnsafeCell;
use core::fmt::Write;

use crate::arch::arm64::{cpu, gic, psci, timer};
use crate::drivers::{pl031, uart};
use crate::firmware::devicetree::fdt::Fdt;
use crate::firmware::devicetree::machine::{
    self, Console, ConsoleUart, Interrupt, InterruptController, MachineDescription, PsciConduit, Region, Refusal,
};

struct SyncCell<T>(UnsafeCell<T>);
// SAFETY: written once by `discover` during single-threaded boot, before
// any reader; read-only afterwards.
unsafe impl<T> Sync for SyncCell<T> {}

/// The machine as the firmware described it. `'static`: the devicetree
/// lives in bootloader-reclaimable memory, which the kernel never reclaims.
static MACHINE: SyncCell<Option<MachineDescription<'static>>> = SyncCell(UnsafeCell::new(None));

fn machine() -> &'static MachineDescription<'static> {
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
/// `acpi_present`: Limine returned an RSDP. `devicetree`: the HHDM address
/// of the devicetree blob Limine passed, if any.
///
/// # Safety
/// Once, from single-threaded boot, before `memory_init` (which maps the
/// device regions this finds). The blob must stay mapped and unchanged.
pub unsafe fn discover(acpi_present: bool, devicetree: Option<*const u8>) {
    if acpi_present {
        refuse("ACPI is read only from release 1.1 phase P3; boot with a devicetree, QEMU -machine virt,acpi=off (BBR DEN0044 §6.4.3)");
    }
    let Some(address) = devicetree else {
        refuse("firmware gave neither ACPI nor a devicetree (BBR DEN0044 §6.4.3, EBBR §2.4)");
    };
    let tree = match Fdt::from_address(address) {
        Ok(tree) => tree,
        Err(error) => refuse_with_prefix("[dt] refused: ", error.describe()),
    };
    let description = match machine::describe(tree, cpu::affinity()) {
        Ok(description) => description,
        Err(Refusal::Devicetree(what)) => refuse_with_prefix("[dt] refused: ", what),
        Err(Refusal::NoGic) => refuse("no GIC distributor described (BSA DEN0094 RB_GIC_01)"),
        Err(Refusal::BootCpuNotListed(affinity)) => {
            let mut text = StackText::new();
            let _ = write!(text, "boot CPU MPIDR {:#x} is not in the firmware CPU list (BBR DEN0044 §5)", affinity);
            refuse(text.as_str())
        }
    };

    // The timer the kernel will use must have an interrupt (baseline §6).
    if cpu::kernel_runs_at_el2() {
        if description.timer.physical_el2.is_none() {
            refuse("no interrupt for the EL2 physical timer (BSA DEN0094 RB_PPI_01)");
        }
    } else if description.timer.virtual_el1.is_none() {
        refuse("no interrupt for the EL1 virtual timer (BSA DEN0094 RB_PPI_01)");
    }
    if timer::read_counter_frequency() == 0 {
        refuse("CNTFRQ_EL0 is 0, firmware did not program the counter frequency (BSA DEN0094 RB_TIME_02)");
    }
    *MACHINE.0.get() = Some(description);
}

/// Call `visit` with every device register range the machine has, so the
/// kernel page table can map it (`memory_init`).
pub fn for_each_device_region(visit: impl FnMut(Region)) {
    machine().for_each_device_region(visit);
}

/// The console UART `/chosen` `stdout-path` names, if the kernel has a
/// driver for it.
pub fn console_uart() -> Option<ConsoleUart> {
    match machine().console {
        Console::Uart(uart) => Some(uart),
        Console::None | Console::Unsupported(_) => None,
    }
}

/// The PSCI conduit, when the firmware has PSCI 0.2 or later and the
/// kernel can reach it: an HVC from EL2 would trap to the kernel itself.
pub fn psci_conduit() -> Option<psci::Conduit> {
    match machine().psci? {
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
    if let Err(reason) = gic::init(&machine.interrupt_controller, hhdm_offset, cpu::affinity(), at_el2) {
        refuse(reason);
    }

    // Timer: CNTHP at EL2, CNTV at EL1; `discover` checked the interrupt.
    let timer_interrupt = if at_el2 { machine.timer.physical_el2 } else { machine.timer.virtual_el1 };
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
    // describes, else the epoch (baseline §10, owner decision D15).
    let boot_seconds = match (boot_time, machine.real_time_clock) {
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
    // `hal::keyboard`).
    for node in machine.virtio_mmio_nodes() {
        match node.interrupt {
            Some(interrupt) => crate::drivers::virtio::register(hhdm_offset, node.registers.base, interrupt),
            None => {
                uart::puts("[virtio] node without a usable interrupt skipped at ");
                uart::put_hex(node.registers.base);
                uart::puts("\r\n");
            }
        }
    }

    crate::arch::arm64::exceptions::exceptions_init();
    uart::puts("Exceptions: vectors set, IRQs unmasked\r\n");
}

/// Log what the firmware described: the lines a reader checks first when
/// a machine misbehaves.
fn print_machine(machine: &MachineDescription, at_el2: bool) {
    let mut out = uart::UartWriter;
    let _ = write!(out, "Machine (devicetree): {} CPU(s), boot CPU MPIDR affinity {:#x}, kernel at EL{}\r\n",
                   machine.cpu_count, cpu::affinity(), if at_el2 { 2 } else { 1 });
    match machine.interrupt_controller {
        InterruptController::GicV2 { distributor, cpu_interface } => {
            let _ = write!(out, "  GICv2: GICD {:#x}, GICC {:#x}\r\n", distributor.base, cpu_interface.base);
        }
        InterruptController::GicV3 { distributor, redistributors } => {
            let _ = write!(out, "  GICv3: GICD {:#x}, GICR regions:", distributor.base);
            for region in redistributors.iter() {
                let _ = write!(out, " {:#x}+{:#x}", region.base, region.size);
            }
            let _ = write!(out, "\r\n");
        }
    }
    let describe = |interrupt: Option<Interrupt>| interrupt.map(|interrupt| interrupt.intid).unwrap_or(0);
    let _ = write!(out, "  Timer: CNTV INTID {}, CNTHP INTID {} (0 = none); using {}\r\n",
                   describe(machine.timer.virtual_el1), describe(machine.timer.physical_el2),
                   if at_el2 { "CNTHP" } else { "CNTV" });
    match machine.console {
        Console::Uart(uart) => {
            let _ = write!(out, "  Console UART: {} at {:#x}, INTID {}\r\n",
                           match uart.kind { machine::UartKind::Pl011 => "PL011", machine::UartKind::Ns16550 { .. } => "16550" },
                           uart.registers.base, describe(uart.interrupt));
        }
        Console::None => {
            let _ = write!(out, "  Console UART: none (no /chosen stdout-path)\r\n");
        }
        Console::Unsupported(compatible) => {
            let _ = write!(out, "[console] {} not supported: no serial console (BSA DEN0094 RB_PER_05)\r\n", compatible);
        }
    }
    let _ = write!(out, "  PSCI: {}\r\n", match machine.psci {
        Some(PsciConduit::Hvc) => "hvc",
        Some(PsciConduit::Smc) => "smc",
        None => "none",
    });
    if let Some(rtc) = machine.real_time_clock {
        let _ = write!(out, "  PL031 RTC at {:#x}\r\n", rtc.base);
    }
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
        // SAFETY: waiting for an interrupt has no other effect; IRQs are
        // masked at this point of the boot, so the loop never ends.
        unsafe { core::arch::asm!("wfi", options(nomem, nostack)) };
    }
}
