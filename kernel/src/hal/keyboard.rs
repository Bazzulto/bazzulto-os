// hal/keyboard.rs - Keyboard HAL. Delegates to platform/qemu_virt/keyboard_virtio.rs.

pub fn init(hhdm_offset: u64) {
    unsafe { crate::platform::qemu_virt::keyboard_virtio::keyboard_init(hhdm_offset) };
}
