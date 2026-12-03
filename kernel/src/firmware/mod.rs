// firmware/mod.rs - Readers for the firmware's description of the machine.
//
// Arm BBR DEN0044 gives the OS one of two descriptions: ACPI tables (the
// SBBR recipe) or a devicetree (the EBBR recipe). `acpi` reads the first
// (release 1.1 phase P3), `devicetree` the second (phase P2); both produce
// the values in `description`, so nothing after discovery knows which one
// the firmware used. The readers use only `core`, so they are tested on
// the host against tests/firmware/.

pub mod acpi;
pub mod description;
pub mod devicetree;
