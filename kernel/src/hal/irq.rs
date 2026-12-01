// hal/irq.rs — IRQ controller HAL. Delegates to platform/qemu_virt.

/// Enable interrupt `intid` in the GIC distributor.
///
/// # Safety
/// Must be called after GIC init, from EL1.
pub unsafe fn enable(intid: u32) {
    crate::platform::qemu_virt::gic_enable_interrupt(intid);
}

/// Acknowledge the highest-priority pending interrupt. Returns its INTID.
///
/// # Safety
/// Must be called from an IRQ handler.
pub unsafe fn acknowledge() -> u32 {
    crate::platform::qemu_virt::gic_acknowledge()
}

/// Signal end-of-interrupt for `intid`.
///
/// # Safety
/// Must be called after handling the interrupt.
pub unsafe fn end(intid: u32) {
    crate::platform::qemu_virt::gic_end_of_interrupt(intid);
}
