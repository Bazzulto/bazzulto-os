// hal/uart.rs — UART HAL. Delegates to platform/qemu_virt/pl011.rs.

pub fn init(hhdm_offset: u64) {
    crate::drivers::uart::early_init(hhdm_offset);
}

pub fn putc(byte: u8) {
    crate::drivers::uart::putc(byte);
}

pub fn puts(string: &str) {
    crate::drivers::uart::puts(string);
}
