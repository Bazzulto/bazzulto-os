// platform/mod.rs — Platform abstraction layer.
//
// The `qemu_virt` module is the only board module, reached only through
// `hal/`. ADR 0011 replaces per-board modules with run-time discovery:
// from P2 on, the facts it holds come from the devicetree or ACPI.

pub mod dtb;
pub mod platform_trait;
pub mod qemu_virt;

pub use platform_trait::{
    DetectedPlatform, Platform, platform_get, platform_set,
};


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
    crate::drivers::uart::puts(prefix);
    crate::drivers::uart::puts(reason);
    crate::drivers::uart::puts("\r\n");
    // The screen gets prefix and reason as one text; 160 bytes hold every
    // refusal message of the baseline.
    let mut text = [0u8; 160];
    let mut length = 0;
    for byte in prefix.bytes().chain(reason.bytes()) {
        if length == text.len() {
            break;
        }
        text[length] = byte;
        length += 1;
    }
    crate::drivers::console::console_refusal_screen(core::str::from_utf8(&text[..length]).unwrap_or(reason));
    loop {
        // SAFETY: waiting for an interrupt has no other effect; IRQs are
        // masked at this point of the boot, so the loop never ends.
        unsafe { core::arch::asm!("wfi", options(nomem, nostack)) };
    }
}
