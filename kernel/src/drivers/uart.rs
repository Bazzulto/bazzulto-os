// PL011 UART driver — ARM DDI 0183G
//
// The driver knows no address: `early_init` takes the physical base from
// `hal::uart::init`, and the registers are reached through the HHDM
// (hhdm_offset + base). kernel_main calls it before any other UART use.
//
// Output is polled: `putc` spins on UARTFR.TXFF, so it works from the first
// line of `kernel_main`, before the GIC or the scheduler exist, and from
// exception handlers.
//
// Input is interrupt driven. Once the GIC is up, `enable_receive_interrupt`
// unmasks the receive (RX) and receive-timeout (RT) interrupts; the PL011
// then raises UARTINTR when a byte arrives; the board says which GIC INTID
// it is wired to (SPI 1, INTID 33 on QEMU virt) and registers
// `receive_interrupt` for it with `hal::irq::set_handler`.
// `receive_interrupt` drains the receive FIFO into the
// terminal line discipline (`tty::tty_receive_char`), which wakes the
// readers and pollers of the terminal. Nothing polls the UART for input.
//
// ```mermaid
// sequenceDiagram
//     participant U as PL011 (UARTINTR)
//     participant G as GIC (INTID 33)
//     participant K as hal::irq::dispatch
//     participant T as tty_receive_char
//     U->>G: RXINTR / RTINTR (level)
//     G->>K: acknowledge 33
//     K->>T: receive_interrupt: one call per byte in the FIFO
//     T->>T: line discipline, then TTY readiness changed(POLLIN)
//     K->>G: end of interrupt (UARTINTR already low: FIFO empty)
// ```

use core::ptr::{read_volatile, write_volatile};

// PL011 register offsets — DDI 0183G Section 3.3
const UARTDR_OFFSET:    usize = 0x000;
const UARTFR_OFFSET:    usize = 0x018;
const UARTIBRD_OFFSET:  usize = 0x024;
const UARTFBRD_OFFSET:  usize = 0x028;
const UARTLCR_H_OFFSET: usize = 0x02C;
const UARTCR_OFFSET:    usize = 0x030;
const UARTIMSC_OFFSET:  usize = 0x038;
const UARTICR_OFFSET:   usize = 0x044;

// UARTFR bits — DDI 0183G Section 3.3.3
const FR_TXFF: u32 = 1 << 5; // TX FIFO full
const FR_RXFE: u32 = 1 << 4; // RX FIFO empty
const FR_BUSY: u32 = 1 << 3; // UART busy

// UARTIMSC (mask set/clear) and UARTICR (clear) bits — DDI 0183G Sections
// 3.3.10 and 3.3.13: bit 4 is the receive interrupt (RXIM / RXIC), raised
// when the receive FIFO reaches its trigger level (UARTIFLS, reset value
// half full); bit 6 is the receive timeout (RTIM / RTIC), raised when the
// FIFO holds data and no more arrived for 32 bit periods. Together they
// report every byte, the lone keystroke included.
const INTERRUPT_RECEIVE: u32 = 1 << 4;
const INTERRUPT_RECEIVE_TIMEOUT: u32 = 1 << 6;

// UARTLCR_H bits — DDI 0183G Section 3.3.7
const LCR_WLEN_8BIT: u32 = 0b11 << 5;
const LCR_FEN: u32 = 1 << 4; // FIFO enable

// UARTCR bits — DDI 0183G Section 3.3.8
const CR_UARTEN: u32 = 1 << 0;
const CR_TXE: u32 = 1 << 8;
const CR_RXE: u32 = 1 << 9;

// ---------------------------------------------------------------------------
// Global UART base address (set once by kernel_main after HHDM is known)
// ---------------------------------------------------------------------------

static mut UART_BASE: usize = 0;

/// Point the driver at the PL011 whose registers start at physical
/// `physical_base` and program it. The caller (`hal::uart::init`) supplies
/// the address; the driver assumes none.
pub fn early_init(hhdm_offset: u64, physical_base: u64) {
    // Safety: called once from kernel_main before any UART use, single-core.
    unsafe {
        UART_BASE = (hhdm_offset + physical_base) as usize;
        uart_hw_init();
    }
}

// ---------------------------------------------------------------------------
// Internal register helpers
// ---------------------------------------------------------------------------

#[inline]
unsafe fn reg_read(offset: usize) -> u32 {
    read_volatile((UART_BASE + offset) as *const u32)
}

#[inline]
unsafe fn reg_write(offset: usize, value: u32) {
    write_volatile((UART_BASE + offset) as *mut u32, value);
}

unsafe fn uart_hw_init() {
    // Disable UART before reconfiguration — DDI 0183G Section 3.3.8.
    reg_write(UARTCR_OFFSET, 0);

    // Wait until any in-flight transmission completes.
    while reg_read(UARTFR_OFFSET) & FR_BUSY != 0 {}

    // Baud 115200 with 24 MHz reference clock.
    // Divisor = 24_000_000 / (16 * 115_200) = 13.020...
    // Integer part = 13, fractional part = 0.020... * 64 ≈ 1.
    reg_write(UARTIBRD_OFFSET, 13);
    reg_write(UARTFBRD_OFFSET, 1);

    // 8N1, FIFOs enabled.
    reg_write(UARTLCR_H_OFFSET, LCR_WLEN_8BIT | LCR_FEN);

    // Clear all pending interrupts.
    reg_write(UARTICR_OFFSET, 0x7FF);

    // Enable UART, TX, RX.
    reg_write(UARTCR_OFFSET, CR_UARTEN | CR_TXE | CR_RXE);
}

// ---------------------------------------------------------------------------
// Input: the receive interrupt
// ---------------------------------------------------------------------------

/// Unmask the receive and receive-timeout interrupts (UARTIMSC). Called by
/// `platform_init` once the GIC distributor routes `INTID_UART`; a byte
/// that arrived earlier is still in the FIFO and raises the interrupt now.
///
/// # Safety
/// After `early_init`, with the GIC interrupt enabled.
pub unsafe fn enable_receive_interrupt() {
    reg_write(UARTICR_OFFSET, INTERRUPT_RECEIVE | INTERRUPT_RECEIVE_TIMEOUT);
    reg_write(UARTIMSC_OFFSET, INTERRUPT_RECEIVE | INTERRUPT_RECEIVE_TIMEOUT);
}

/// The PL011 raised UARTINTR: hand every byte in the receive FIFO to the
/// terminal. Reading UARTDR until UARTFR.RXFE is set empties the FIFO,
/// which drops RXINTR; RTINTR is cleared explicitly through UARTICR
/// (DDI 0183G §3.4.3, "Receive interrupt", "Receive timeout interrupt").
///
/// # Safety
/// IRQ context (`irq_dispatch`), IRQs masked.
pub unsafe fn receive_interrupt() {
    while reg_read(UARTFR_OFFSET) & FR_RXFE == 0 {
        // UARTDR bits 7:0 are the byte; 11:8 its error flags, ignored.
        let byte = (reg_read(UARTDR_OFFSET) & 0xFF) as u8;
        crate::drivers::tty::tty_receive_char(byte);
    }
    reg_write(UARTICR_OFFSET, INTERRUPT_RECEIVE | INTERRUPT_RECEIVE_TIMEOUT);
}

// ---------------------------------------------------------------------------
// Public output API
// ---------------------------------------------------------------------------

pub fn putc(c: u8) {
    unsafe {
        // No serial console (none discovered yet, or the machine has none):
        // output goes to the framebuffer console only.
        if UART_BASE == 0 {
            return;
        }
        // Spin until TX FIFO has space.
        while reg_read(UARTFR_OFFSET) & FR_TXFF != 0 {}
        reg_write(UARTDR_OFFSET, c as u32);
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
