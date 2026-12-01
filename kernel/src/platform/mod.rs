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

