// firmware/devicetree/mod.rs - The flattened devicetree reader (`fdt`) and
// the machine description built from it (`machine`). See README.md.

pub mod fdt;
pub mod machine;

// `machine.rs` reaches the shared value types as `super::description`.
use super::description;
