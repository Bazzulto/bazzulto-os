// firmware/acpi/mod.rs - The ACPI table reader (static tables only, no AML).
// See README.md.

pub mod fadt;
pub mod gtdt;
pub mod iort;
pub mod machine;
pub mod madt;
pub mod mcfg;
pub mod spcr;
pub mod tables;

// The submodules reach the shared value types as `super::description`.
use super::description;
