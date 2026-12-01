// platform/mod.rs — Platform abstraction layer.
//
// The `qemu_virt` module is the only supported platform for now.
// Future platforms (e.g. Raspberry Pi) would add a sibling module and
// be selected via a cargo feature or build-time configuration.

pub mod dtb;
pub mod platform_trait;
pub mod qemu_virt;

pub use platform_trait::{
    DetectedPlatform, Platform, platform_get, platform_set,
};

/// Transitional: forwards to `hal::irq::dispatch` until the exception
/// handlers call it directly.
pub fn irq_dispatch() {
    crate::hal::irq::dispatch();
}
