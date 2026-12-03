// hal/keyboard.rs - Keyboard HAL: the virtio-input keyboard, when the
// firmware described one (`drivers/virtio/keyboard.rs`).

pub fn init(hhdm_offset: u64) {
    unsafe { crate::drivers::virtio::keyboard::keyboard_init(hhdm_offset) };
}
