// hal/uart.rs - The serial console: which UART, and where.
//
// The UART driver (`drivers/uart.rs`) knows no address and no type; this
// passes it the console UART the firmware named (the ACPI SPCR, BBR
// DEN0044 §7.3.1.8, or the devicetree `/chosen` `stdout-path`, EBBR
// Table 2.7). Without one, serial output is dropped
// and the console is the framebuffer only.

use crate::drivers::uart;
use crate::firmware::description::UartKind;

/// Point the UART driver at the console UART, if the machine has one the
/// kernel can drive.
///
/// # Safety
/// Once, after `hal::platform::discover` and after `memory_init` mapped
/// the UART's registers.
pub unsafe fn init(hhdm_offset: u64) {
    if let Some(console) = crate::platform::console_uart() {
        let kind = match console.kind {
            UartKind::Pl011 => uart::UartKind::Pl011,
            UartKind::Ns16550 { reg_shift, reg_io_width } => uart::UartKind::Ns16550 { reg_shift, reg_io_width },
        };
        uart::init(hhdm_offset, console.registers.base, kind);
    }
}
