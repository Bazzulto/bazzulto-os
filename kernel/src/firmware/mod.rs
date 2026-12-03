// firmware/mod.rs - Readers for the firmware's description of the machine.
//
// Arm BBR DEN0044 gives the OS one of two descriptions: ACPI tables (the
// SBBR recipe) or a devicetree (the EBBR recipe). Release 1.1 phase P2
// reads the devicetree; the ACPI reader is phase P3. The parsers use only
// `core`, so they are tested on the host against tests/firmware/.

pub mod devicetree;
