// firmware/acpi/gtdt.rs - The GTDT: which PPIs the Generic Timer raises.
//
// The Generic Timer Description Table (signature `GTDT`, ACPI 6.6
// §5.2.25) gives, for each per-PE timer, its interrupt (a GSIV, which on
// Arm is the INTID of a PPI) and its flags. Layout after the header:
//
// | Offset | Size | Field |
// |---|---|---|
// | 36 | 8 | CntControlBase Physical Address (memory-mapped counter; not used) |
// | 44 | 4 | Reserved |
// | 48 | 4 + 4 | Secure EL1 Timer GSIV, Flags |
// | 56 | 4 + 4 | Non-Secure EL1 Timer GSIV, Flags |
// | 64 | 4 + 4 | Virtual EL1 Timer GSIV, Flags |
// | 72 | 4 + 4 | EL2 Timer GSIV, Flags (the Non-secure EL2 physical timer) |
// | 80 | 8 | CntReadBase Physical Address |
// | 88 | 4 + 4 | Platform Timer Count, Offset (memory-mapped timers, watchdogs) |
// | 96 | 4 + 4 | Virtual EL2 Timer GSIV, Flags (revision 3 and later) |
//
// Timer flags (ACPI 6.6 §5.2.25, "GTDT Flag Definitions"): bit 0 mode, 1 =
// edge, 0 = level; bit 1 polarity, 1 = active low; bit 2 always-on. The GIC
// programs only edge or level, so polarity is read but cannot be applied
// (baseline §5).
//
// This layout is GTDT revision 2 (ACPI 5.1); the revision 1 table of ACPI
// 5.0 put other fields at these offsets and is refused. The kernel uses
// the Virtual EL1 timer at EL1 and the EL2 timer at EL2 (baseline §6,
// decision D9); a GSIV of 0 means "not provided".

use super::description::{Interrupt, TimerInterrupts, Trigger};
use super::tables::{read_u32, Refusal, Table};

/// GTDT revision 2 is 96 bytes: everything up to the platform timers.
const REVISION_2_LENGTH: usize = 96;
const VIRTUAL_EL1_OFFSET: usize = 64;
const EL2_OFFSET: usize = 72;
/// Flags bit 0: edge-triggered.
const FLAG_EDGE: u32 = 1 << 0;

/// The timer at `offset` (GSIV, then flags). Only a PPI (INTID 16 to 31,
/// GIC IHI 0069 §2.2.1) can be a per-PE timer interrupt (BSA DEN0094
/// RB_PPI_01); anything else is treated as not provided.
fn timer(table: &Table, offset: usize) -> Option<Interrupt> {
    let gsiv = read_u32(table.bytes, offset)?;
    let flags = read_u32(table.bytes, offset + 4)?;
    if !(16..32).contains(&gsiv) {
        return None;
    }
    let trigger = if flags & FLAG_EDGE != 0 { Trigger::Edge } else { Trigger::Level };
    Some(Interrupt { intid: gsiv, trigger })
}

pub fn parse(table: Table) -> Result<TimerInterrupts, Refusal> {
    if table.revision() < 2 || table.bytes.len() < REVISION_2_LENGTH {
        return Err(Refusal::Malformed("GTDT", "older than revision 2, the ACPI 5.1 layout (ACPI 6.6 §5.2.25)"));
    }
    Ok(TimerInterrupts { virtual_el1: timer(&table, VIRTUAL_EL1_OFFSET), physical_el2: timer(&table, EL2_OFFSET) })
}
