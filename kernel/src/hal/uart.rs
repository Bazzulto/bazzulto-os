// hal/uart.rs - The early serial console: where its registers are.
//
// The PL011 driver (`drivers/uart.rs`, PL011 TRM DDI 0183) knows no
// address; this passes it the board's. P2 reads it from the firmware
// description (SPCR or `stdout-path`).

/// Point the PL011 driver at the board's UART and program it.
pub fn init(hhdm_offset: u64) {
    crate::drivers::uart::early_init(hhdm_offset, crate::platform::qemu_virt::UART_PHYS_BASE);
}
