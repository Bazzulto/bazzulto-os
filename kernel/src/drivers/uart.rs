// drivers/uart.rs - The serial console: PL011 / Arm Generic UART and 16550.
//
// Which UART the machine has, where its registers are and which interrupt
// it raises come from the firmware (the ACPI SPCR or the devicetree
// `/chosen` `stdout-path` node, read by `platform::discover`);
// `hal::uart::init` passes them to `init`. Arm BSA DEN0094 RB_PER_05 allows
// two console UART families, and both are supported (baseline §7, owner decision D11):
//
// - PL011 (PL011 TRM DDI 0183G) and the Arm Generic UART, a register
//   subset of the PL011 r1p5 (BSA Appendix B). Only that subset is used:
//   UARTDR, UARTFR, UARTIMSC, UARTICR.
// - 16550-compatible (the National Semiconductor 16550 register set, as
//   the Linux binding `serial/8250.yaml` describes it): register n sits at
//   `n << reg-shift` and is accessed `reg-io-width` bytes wide.
//
// **The kernel never configures the line.** Firmware has set the baud rate,
// the word length and the FIFOs; the kernel only moves bytes. It never
// writes the PL011 UARTIBRD, UARTFBRD, UARTLCR_H or UARTCR (the Generic
// UART does not even have them, BSA Appendix B), nor the 16550 LCR or
// divisor latch. A wrong guess of the reference clock would garble every
// byte, and on the Generic UART the writes would hit nothing.
//
// Output is polled: `putc` spins until the transmitter has room, so it works
// from exception handlers and before the GIC exists. Before `init` (and on
// a machine without a console UART) `putc` does nothing.
//
// Input is interrupt driven when the firmware gave the UART an interrupt.
// `enable_receive_interrupt` unmasks the receive interrupt; the GIC
// delivers it to `receive_interrupt`, which drains every received byte into
// the terminal line discipline (`tty::tty_receive_char`). Without an
// interrupt the platform layer calls `receive_interrupt` from every timer
// tick instead (polled input).
//
// ```mermaid
// sequenceDiagram
//     participant U as UART (PL011 RXINTR/RTINTR or 16550 RDA)
//     participant G as GIC
//     participant K as hal::irq::dispatch
//     participant T as tty_receive_char
//     U->>G: receive interrupt (level)
//     G->>K: acknowledge the UART's INTID
//     K->>T: receive_interrupt: one call per received byte
//     T->>T: line discipline, then TTY readiness changed(POLLIN)
//     K->>G: end of interrupt (line already low: nothing left to read)
// ```

use core::ptr::{read_volatile, write_volatile};

// PL011 register offsets and bits, DDI 0183G §3.3 (all in the BSA
// Appendix B subset).
const PL011_UARTDR: usize = 0x000;
const PL011_UARTFR: usize = 0x018;
const PL011_UARTIMSC: usize = 0x038;
const PL011_UARTICR: usize = 0x044;
/// UARTFR bit 5, TXFF: transmit FIFO full (§3.3.3).
const PL011_FR_TXFF: u32 = 1 << 5;
/// UARTFR bit 4, RXFE: receive FIFO empty (§3.3.3).
const PL011_FR_RXFE: u32 = 1 << 4;
/// UARTIMSC / UARTICR bit 4 is the receive interrupt (RXIM / RXIC), raised
/// at the receive FIFO trigger level; bit 6 the receive timeout (RTIM /
/// RTIC), raised when bytes wait and no more arrived for 32 bit periods.
/// Together they report every byte, the lone keystroke included
/// (§3.3.10, §3.3.13).
const PL011_INTERRUPT_RECEIVE: u32 = 1 << 4;
const PL011_INTERRUPT_RECEIVE_TIMEOUT: u32 = 1 << 6;

// 16550 register numbers (before `reg-shift`) and bits, from the
// National Semiconductor PC16550D data sheet, "Register Summary".
/// RBR on read, THR on write (with DLAB = 0, which firmware leaves).
const NS16550_DATA: usize = 0;
/// IER, Interrupt Enable Register; bit 0 ERBFI, "received data available".
const NS16550_IER: usize = 1;
const NS16550_IER_RECEIVED_DATA: u32 = 1 << 0;
/// MCR, Modem Control Register; bit 3 OUT2 gates the interrupt line to the
/// interrupt controller on PC-style wiring (the Linux 8250 driver sets it).
const NS16550_MCR: usize = 4;
const NS16550_MCR_OUT2: u32 = 1 << 3;
/// LSR, Line Status Register; bit 0 DR (data ready), bit 5 THRE (transmit
/// holding register empty).
const NS16550_LSR: usize = 5;
const NS16550_LSR_DATA_READY: u32 = 1 << 0;
const NS16550_LSR_TRANSMIT_EMPTY: u32 = 1 << 5;

/// The register interface of the console UART.
#[derive(Clone, Copy)]
pub enum UartKind {
    Pl011,
    Ns16550 { reg_shift: u32, reg_io_width: u32 },
}

#[derive(Clone, Copy)]
struct Uart {
    kind: UartKind,
    /// HHDM virtual address of the first register; 0 while there is no UART.
    base: usize,
}

static mut UART: Uart = Uart { kind: UartKind::Pl011, base: 0 };

/// Use the UART of `kind` whose registers start at physical
/// `physical_base`. Programs nothing: firmware configured the line
/// (see the header).
///
/// # Safety
/// Once, from single-threaded boot, after the registers are mapped.
pub unsafe fn init(hhdm_offset: u64, physical_base: u64, kind: UartKind) {
    UART = Uart { kind, base: (hhdm_offset + physical_base) as usize };
    if let UartKind::Ns16550 { reg_io_width, .. } = kind {
        if reg_io_width != 1 && reg_io_width != 4 {
            // Only byte and word access are implemented; anything else
            // would be a guess. Stay silent rather than corrupt the line.
            UART.base = 0;
        }
    }
}

unsafe fn ns16550_read(uart: Uart, register: usize, reg_shift: u32, reg_io_width: u32) -> u32 {
    let address = uart.base + (register << reg_shift);
    if reg_io_width == 4 { read_volatile(address as *const u32) } else { read_volatile(address as *const u8) as u32 }
}

unsafe fn ns16550_write(uart: Uart, register: usize, reg_shift: u32, reg_io_width: u32, value: u32) {
    let address = uart.base + (register << reg_shift);
    if reg_io_width == 4 {
        write_volatile(address as *mut u32, value)
    } else {
        write_volatile(address as *mut u8, value as u8)
    }
}

unsafe fn pl011_read(uart: Uart, offset: usize) -> u32 {
    read_volatile((uart.base + offset) as *const u32)
}

unsafe fn pl011_write(uart: Uart, offset: usize, value: u32) {
    write_volatile((uart.base + offset) as *mut u32, value)
}

// ---------------------------------------------------------------------------
// Input: the receive interrupt
// ---------------------------------------------------------------------------

/// Unmask the receive interrupt. Called by `platform::init` once the
/// UART's INTID has a handler and is enabled in the GIC; a byte that
/// arrived earlier is still waiting and raises the interrupt now.
///
/// # Safety
/// After `init`, with the GIC interrupt enabled.
pub unsafe fn enable_receive_interrupt() {
    let uart = UART;
    if uart.base == 0 {
        return;
    }
    match uart.kind {
        UartKind::Pl011 => {
            let bits = PL011_INTERRUPT_RECEIVE | PL011_INTERRUPT_RECEIVE_TIMEOUT;
            pl011_write(uart, PL011_UARTICR, bits);
            pl011_write(uart, PL011_UARTIMSC, bits);
        }
        UartKind::Ns16550 { reg_shift, reg_io_width } => {
            let mcr = ns16550_read(uart, NS16550_MCR, reg_shift, reg_io_width);
            ns16550_write(uart, NS16550_MCR, reg_shift, reg_io_width, mcr | NS16550_MCR_OUT2);
            ns16550_write(uart, NS16550_IER, reg_shift, reg_io_width, NS16550_IER_RECEIVED_DATA);
        }
    }
}

/// The UART raised its receive interrupt: hand every received byte to the
/// terminal. Reading until nothing is left drops the level interrupt (PL011
/// RXINTR, DDI 0183G §3.4.3; 16550 "received data available", cleared by
/// reading RBR); the PL011 receive timeout is cleared through UARTICR.
///
/// # Safety
/// IRQ context (`hal::irq::dispatch`), IRQs masked.
pub unsafe fn receive_interrupt() {
    let uart = UART;
    if uart.base == 0 {
        return;
    }
    match uart.kind {
        UartKind::Pl011 => {
            while pl011_read(uart, PL011_UARTFR) & PL011_FR_RXFE == 0 {
                // UARTDR bits 7:0 are the byte; 11:8 its error flags, ignored.
                let byte = (pl011_read(uart, PL011_UARTDR) & 0xFF) as u8;
                crate::drivers::tty::tty_receive_char(byte);
            }
            pl011_write(uart, PL011_UARTICR, PL011_INTERRUPT_RECEIVE | PL011_INTERRUPT_RECEIVE_TIMEOUT);
        }
        UartKind::Ns16550 { reg_shift, reg_io_width } => {
            while ns16550_read(uart, NS16550_LSR, reg_shift, reg_io_width) & NS16550_LSR_DATA_READY != 0 {
                let byte = (ns16550_read(uart, NS16550_DATA, reg_shift, reg_io_width) & 0xFF) as u8;
                crate::drivers::tty::tty_receive_char(byte);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Public output API
// ---------------------------------------------------------------------------

pub fn putc(c: u8) {
    unsafe {
        let uart = UART;
        // No serial console (none discovered yet, or the machine has none).
        if uart.base == 0 {
            return;
        }
        match uart.kind {
            UartKind::Pl011 => {
                // Spin until the transmit FIFO has room.
                while pl011_read(uart, PL011_UARTFR) & PL011_FR_TXFF != 0 {}
                pl011_write(uart, PL011_UARTDR, c as u32);
            }
            UartKind::Ns16550 { reg_shift, reg_io_width } => {
                while ns16550_read(uart, NS16550_LSR, reg_shift, reg_io_width) & NS16550_LSR_TRANSMIT_EMPTY == 0 {}
                ns16550_write(uart, NS16550_DATA, reg_shift, reg_io_width, c as u32);
            }
        }
    }
}

pub fn puts(s: &str) {
    for b in s.bytes() {
        if b == b'\n' {
            putc(b'\r');
        }
        putc(b);
    }
}

/// Print a 64-bit value as `0x<hex>` without requiring the heap or fmt machinery.
///
/// Used by exception handlers where the allocator may not be safe to call.
pub fn put_hex(value: u64) {
    puts("0x");
    // Emit 16 hex digits, most-significant first.
    for shift in (0..64).step_by(4).rev() {
        let nibble = ((value >> shift) & 0xF) as u8;
        let digit = if nibble < 10 { b'0' + nibble } else { b'a' + nibble - 10 };
        putc(digit);
    }
}

/// Print an unsigned 64-bit integer in decimal.
pub fn put_dec(value: u64) {
    if value == 0 {
        putc(b'0');
        return;
    }
    // Build digits in reverse order into a small stack buffer.
    let mut digits = [0u8; 20]; // max u64 is 18446744073709551615 (20 digits)
    let mut count = 0usize;
    let mut remaining = value;
    while remaining > 0 {
        digits[count] = b'0' + (remaining % 10) as u8;
        count += 1;
        remaining /= 10;
    }
    // Emit most-significant digit first.
    for i in (0..count).rev() {
        putc(digits[i]);
    }
}

// ---------------------------------------------------------------------------
// fmt::Write implementation so we can use write!/writeln! macros on UART
// ---------------------------------------------------------------------------

pub struct UartWriter;

impl core::fmt::Write for UartWriter {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        puts(s);
        Ok(())
    }
}

/// Macro for formatted UART output (early debugging).
#[macro_export]
macro_rules! uart_print {
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let _ = write!($crate::drivers::uart::UartWriter, $($arg)*);
    }};
}

#[macro_export]
macro_rules! uart_println {
    () => { $crate::uart_print!("\n") };
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let _ = write!($crate::drivers::uart::UartWriter, $($arg)*);
        $crate::drivers::uart::putc(b'\r');
        $crate::drivers::uart::putc(b'\n');
    }};
}
