// firmware/acpi/mcfg.rs - The MCFG: where PCIe configuration space is.
//
// The Memory mapped ConFiGuration table (signature `MCFG`) is defined by
// the PCI Firmware Specification 3.3 §4.1.2 and required by BBR DEN0044
// §7.3.1.9 when the machine has PCIe. After the 36-byte header come 8
// reserved bytes, then one 16-byte entry per ECAM window:
//
// | Offset | Size | Field |
// |---|---|---|
// | 0 | 8 | Base Address of the enhanced configuration mechanism space |
// | 8 | 2 | PCI Segment Group Number |
// | 10 | 1 | Start Bus Number |
// | 11 | 1 | End Bus Number |
// | 12 | 4 | Reserved |
//
// The window holds 1 MiB for every bus from Start to End (PCIe Base §7.2.2).
// `Base Address` is the address of bus 0's configuration space even when
// Start is not 0 (Linux reads it so, `pci_mcfg.c`), so the window the
// kernel uses begins at `Base Address + Start << 20`. QEMU `virt` gives one
// entry for segment 0, buses 0 to 255.
//
// `Mcfg::new` checks every entry once, so the iterator never fails: End is
// not below Start, the window fits in the 64-bit address space, and no two
// windows share a segment's buses or physical memory.

use super::description::EcamWindow;
use super::tables::{read_u16, read_u64, read_u8, Refusal, Table, HEADER_LENGTH};

/// The entries start after the header and 8 reserved bytes.
const ENTRIES_OFFSET: usize = HEADER_LENGTH + 8;
const ENTRY_LENGTH: usize = 16;

#[derive(Clone, Copy)]
pub struct Mcfg<'a> {
    table: Table<'a>,
}

impl<'a> Mcfg<'a> {
    pub fn new(table: Table<'a>) -> Result<Mcfg<'a>, Refusal> {
        let length = table.bytes.len();
        if length < ENTRIES_OFFSET || (length - ENTRIES_OFFSET) % ENTRY_LENGTH != 0 {
            return Err(Refusal::Malformed("MCFG", "Length is not the header, 8 reserved bytes and 16-byte entries (PCI Firmware Specification 3.3 §4.1.2)"));
        }
        let mcfg = Mcfg { table };
        for index in 0..mcfg.entry_count() {
            let window = mcfg.window(index).ok_or(Refusal::Malformed(
                "MCFG",
                "an entry has End Bus Number below Start Bus Number or a window beyond the address space (PCI Firmware Specification 3.3 §4.1.2)",
            ))?;
            if (0..index).any(|earlier| mcfg.window(earlier).is_some_and(|other| other.conflicts_with(&window))) {
                return Err(Refusal::Malformed("MCFG", "two entries share buses of a segment or physical memory (PCI Firmware Specification 3.3 §4.1.2)"));
            }
        }
        Ok(mcfg)
    }

    fn entry_count(&self) -> usize {
        (self.table.bytes.len() - ENTRIES_OFFSET) / ENTRY_LENGTH
    }

    fn window(&self, index: usize) -> Option<EcamWindow> {
        let entry = ENTRIES_OFFSET + index * ENTRY_LENGTH;
        let bytes = self.table.bytes;
        let first_bus = read_u8(bytes, entry + 10)?;
        let last_bus = read_u8(bytes, entry + 11)?;
        if last_bus < first_bus {
            return None;
        }
        let base = read_u64(bytes, entry)?.checked_add((first_bus as u64) << 20)?;
        let window = EcamWindow { segment: read_u16(bytes, entry + 8)?, first_bus, last_bus, base };
        base.checked_add(window.region().size)?;
        Some(window)
    }

    /// Every ECAM window, in table order.
    pub fn windows(&self) -> impl Iterator<Item = EcamWindow> + 'a {
        let mcfg = *self;
        (0..mcfg.entry_count()).filter_map(move |index| mcfg.window(index))
    }
}
