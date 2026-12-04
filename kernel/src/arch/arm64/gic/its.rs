// arch/arm64/gic/its.rs - The GICv3 Interrupt Translation Service.
//
// A PCIe device raises an MSI by writing a 32-bit value to an address. With
// a GICv3 that address is the ITS's `GITS_TRANSLATER` register and the value
// is the EventID the device chose. The ITS turns "which device wrote which
// EventID" into "raise LPI n on redistributor r" by looking in tables that
// live in ordinary memory and that software fills with commands. Nothing
// here is board specific: the ITS register frame comes from the firmware
// (ACPI MADT GIC ITS, devicetree `arm,gic-v3-its`) and every size from
// `GITS_TYPER` and `GITS_BASER` (GIC Architecture Specification IHI 0069,
// "The ITS").
//
// The tables, from the device's write to the CPU:
//
// ```mermaid
// flowchart LR
//     W["device writes EventID e to GITS_TRANSLATER, tagged with its DeviceID d"] --> DT["Device table[d]: where d's ITT is, how many EventID bits"]
//     DT --> ITT["ITT of d [e]: LPI number p, collection ICID c"]
//     ITT --> CT["Collection table[c]: which redistributor"]
//     CT --> R["that redistributor sets the pending bit of LPI p"]
//     P["LPI configuration table [p - 8192]: enabled? priority"] -.-> R
//     R --> CPU["CPU interface: ICC_IAR1_EL1 returns p"]
// ```
//
// - **DeviceID** is not in the write itself: the PCIe host bridge attaches
//   the requester ID of the function that wrote and the platform maps it to
//   a DeviceID (ACPI IORT, devicetree `msi-map`; `firmware/`). That is why
//   a device cannot pretend to be another one.
// - **Device table** (`GITS_BASER<n>`, type 1): one entry per DeviceID, the
//   address of that device's ITT. Hardware indexes it by DeviceID, so it
//   must be as long as the largest DeviceID in use; it is allocated for the
//   DeviceIDs the enumerated devices map to, no more.
// - **ITT** (Interrupt Translation Table), one per device: one entry per
//   EventID, each holding the LPI number and the collection. Created by
//   `MAPD` (the table) and `MAPTI` (an entry).
// - **Collection table** (`GITS_BASER<n>`, type 4): collection ICID to
//   redistributor. Bazzulto uses one collection, 0, whose target is the
//   boot PE's redistributor (`MAPC`).
// - **Command queue** (`GITS_CBASER`, `GITS_CWRITER`, `GITS_CREADR`): a ring
//   of 32-byte commands. Software writes commands at CWRITER and moves
//   CWRITER past them; the ITS reads them and moves CREADR. The kernel waits
//   for CREADR to catch up after every batch (`submit`).
// - **LPI tables** (the redistributor's, `gicv3.rs`): the configuration
//   table says whether LPI p is enabled and its priority; changing a byte
//   there only takes effect once an `INV` command makes the ITS re-read it.
//
// The ITS and the redistributor read all these tables through their own
// memory interface. They are allocated as Normal write-back memory and
// programmed Inner Shareable, so the hardware snoops the CPU caches; an ITS
// that does not accept that would need cache maintenance after every write,
// which is not implemented and is refused (`the shareability fields read
// back 0`).
//
// A PCIe device's MSI-X table and PBA are not here: they are the device's.

use core::arch::asm;
use core::ptr::{read_volatile, write_volatile};

use super::gicv3::RedistributorTarget;
use super::its_command::{self as command, Command};

// ITS control frame registers (IHI 0069, "The ITS register map").
const GITS_CTLR: usize = 0x0000;
const GITS_TYPER: usize = 0x0008;
const GITS_CBASER: usize = 0x0080;
const GITS_CWRITER: usize = 0x0088;
const GITS_CREADR: usize = 0x0090;
const GITS_BASER: usize = 0x0100;

/// The translation frame follows the control frame; `GITS_TRANSLATER` is at
/// 0x40 in it (IHI 0069, "GITS_TRANSLATER"). Its address is the MSI address.
const TRANSLATION_FRAME_OFFSET: u64 = 0x10000;
const GITS_TRANSLATER_OFFSET: u64 = 0x40;

/// GITS_CTLR bit 0 Enabled, bit 31 Quiescent.
const GITS_CTLR_ENABLED: u32 = 1 << 0;
const GITS_CTLR_QUIESCENT: u32 = 1 << 31;

/// GITS_TYPER: bit 0 Physical (physical LPIs), bits [7:4] ITT_entry_size
/// (bytes per ITT entry, minus one), bits [12:8] ID_bits (EventID bits
/// minus one), bits [17:13] Devbits (DeviceID bits minus one), bit 19 PTA
/// (targets are physical addresses), bits [31:24] HCC (collections the ITS
/// keeps in registers).
const GITS_TYPER_PHYSICAL: u64 = 1 << 0;
const GITS_TYPER_ITT_ENTRY_SIZE_SHIFT: u32 = 4;
const GITS_TYPER_ID_BITS_SHIFT: u32 = 8;
const GITS_TYPER_DEVICE_BITS_SHIFT: u32 = 13;
const GITS_TYPER_PTA: u64 = 1 << 19;
const GITS_TYPER_HCC_SHIFT: u32 = 24;

/// GITS_BASER<n>: Size [7:0] (pages minus one), Page_Size [9:8], Shareability
/// [11:10], Physical_Address [47:12], Entry_Size [52:48] (bytes minus one),
/// OuterCache [55:53], Type [58:56] (1 devices, 2 virtual PEs, 4 interrupt
/// collections; 0 unimplemented), InnerCache [61:59], Indirect 62, Valid 63.
const GITS_BASER_COUNT: usize = 8;
const GITS_BASER_PAGE_SIZE_SHIFT: u32 = 8;
const GITS_BASER_SHAREABILITY_SHIFT: u32 = 10;
const GITS_BASER_ENTRY_SIZE_SHIFT: u32 = 48;
const GITS_BASER_OUTER_CACHE_SHIFT: u32 = 53;
const GITS_BASER_TYPE_SHIFT: u32 = 56;
const GITS_BASER_INNER_CACHE_SHIFT: u32 = 59;
const GITS_BASER_VALID: u64 = 1 << 63;
const GITS_BASER_ADDRESS_MASK: u64 = 0x0000_FFFF_FFFF_F000;
const GITS_BASER_TYPE_DEVICES: u64 = 1;
const GITS_BASER_TYPE_COLLECTIONS: u64 = 4;
/// Page_Size encodings, tried largest first like Linux does: an ITS must
/// implement at least one and reads back the one it uses.
const GITS_BASER_PAGE_SIZES: [(u64, u64); 3] = [(2, 65536), (1, 16384), (0, 4096)];
/// Size is 8 bits: at most 256 pages.
const GITS_BASER_MAX_PAGES: u64 = 256;

/// GITS_CBASER: Size [7:0] (4 KiB pages minus one), Shareability [11:10],
/// Physical_Address [51:12], OuterCache [55:53], InnerCache [61:59], Valid 63.
const GITS_CBASER_SHAREABILITY_SHIFT: u32 = 10;
const GITS_CBASER_OUTER_CACHE_SHIFT: u32 = 53;
const GITS_CBASER_INNER_CACHE_SHIFT: u32 = 59;
const GITS_CBASER_VALID: u64 = 1 << 63;

/// Cacheability 0b111: Normal write-back read- and write-allocate.
/// Shareability 0b01: Inner Shareable.
const CACHE_WRITE_BACK: u64 = 0b111;
const INNER_SHAREABLE: u64 = 0b01;
const SHAREABILITY_MASK: u64 = 0b11 << 10;

/// The command queue is one 4 KiB page of 32-byte commands: 128 slots. A
/// batch is far shorter and `submit` drains the queue, so it never fills.
const QUEUE_BYTES: usize = 4096;
const COMMAND_BYTES: usize = 32;
/// GITS_CREADR and GITS_CWRITER hold the byte offset in bits [19:5].
const QUEUE_OFFSET_MASK: u64 = 0xF_FFE0;
/// How many reads of GITS_CREADR `submit` makes before it calls the ITS
/// stuck: a bound on the wait, long next to any real ITS (QEMU's finishes
/// a command before the write to GITS_CWRITER returns).
const QUEUE_WAIT_LIMIT: u32 = 50_000_000;

/// The collection every device's events go to.
const COLLECTION: u16 = 0;

pub struct Its {
    registers: usize,
    hhdm_offset: u64,
    /// Physical address of `GITS_TRANSLATER`: the address devices write.
    doorbell: u64,
    /// The RDbase field of `MAPC` and `SYNC` for the boot PE.
    target: u64,
    queue: usize,
    write_offset: usize,
    itt_entry_bytes: u64,
    event_id_bits: u32,
    device_id_limit: u32,
}

/// Round `value` up to a multiple of `unit`.
fn round_up(value: u64, unit: u64) -> u64 {
    value.div_ceil(unit) * unit
}

impl Its {
    /// The address a device writes to raise an MSI through this ITS.
    pub fn doorbell(&self) -> u64 {
        self.doorbell
    }

    /// Bring up the ITS whose control frame is at physical `base`: tables,
    /// command queue, collection 0. `device_id_limit` is one more than the
    /// largest DeviceID a function will use.
    ///
    /// # Safety
    /// Once per ITS, on the boot PE, after the redistributor has LPIs on
    /// (`GicV3::enable_lpis`), with the ITS frames mapped and the physical
    /// allocator usable.
    pub unsafe fn new(base: u64, hhdm_offset: u64, redistributor: RedistributorTarget, device_id_limit: u32) -> Result<Its, &'static str> {
        let registers = (base + hhdm_offset) as usize;
        let typer = read_volatile((registers + GITS_TYPER) as *const u64);
        if typer & GITS_TYPER_PHYSICAL == 0 {
            return Err("GITS_TYPER.Physical is 0: no physical LPIs (GIC IHI 0069 GITS_TYPER)");
        }
        let device_bits = ((typer >> GITS_TYPER_DEVICE_BITS_SHIFT) & 0x1F) as u32 + 1;
        if u64::from(device_id_limit) > 1u64 << device_bits {
            return Err("a DeviceID is beyond GITS_TYPER.Devbits (GIC IHI 0069 GITS_TYPER)");
        }
        let pta = typer & GITS_TYPER_PTA != 0;
        let mut its = Its {
            registers,
            hhdm_offset,
            doorbell: base + TRANSLATION_FRAME_OFFSET + GITS_TRANSLATER_OFFSET,
            target: command::target_field(pta, redistributor.physical_base, redistributor.processor_number),
            queue: 0,
            write_offset: 0,
            itt_entry_bytes: ((typer >> GITS_TYPER_ITT_ENTRY_SIZE_SHIFT) & 0xF) + 1,
            event_id_bits: ((typer >> GITS_TYPER_ID_BITS_SHIFT) & 0x1F) as u32 + 1,
            device_id_limit,
        };

        // 1. Stop the ITS and wait until it is quiescent: its tables may
        //    only be changed while it is disabled (IHI 0069, GITS_CTLR).
        its.write_control(0);
        its.wait_quiescent()?;

        // 2. The device table and the collection table.
        let mut collections_table = false;
        for index in 0..GITS_BASER_COUNT {
            let register = registers + GITS_BASER + index * 8;
            let baser = read_volatile(register as *const u64);
            let entry_bytes = ((baser >> GITS_BASER_ENTRY_SIZE_SHIFT) & 0x1F) + 1;
            let entries = match (baser >> GITS_BASER_TYPE_SHIFT) & 0x7 {
                GITS_BASER_TYPE_DEVICES => u64::from(device_id_limit),
                GITS_BASER_TYPE_COLLECTIONS => {
                    collections_table = true;
                    u64::from(COLLECTION) + 1
                }
                // 0 is unimplemented; the others (virtual PEs) are for virtualization.
                _ => continue,
            };
            its.setup_table(register, entries * entry_bytes)?;
        }
        let hardware_collections = (typer >> GITS_TYPER_HCC_SHIFT) & 0xFF;
        if !collections_table && hardware_collections == 0 {
            return Err("the ITS keeps no collections in registers and has no collection table (GIC IHI 0069 GITS_TYPER.HCC)");
        }

        // 3. The command queue: one page.
        let queue_physical = Self::allocate(hhdm_offset, 1, 1)?;
        its.queue = (queue_physical + hhdm_offset) as usize;
        let cbaser = (queue_physical & GITS_BASER_ADDRESS_MASK)
            | (CACHE_WRITE_BACK << GITS_CBASER_INNER_CACHE_SHIFT)
            | (CACHE_WRITE_BACK << GITS_CBASER_OUTER_CACHE_SHIFT)
            | (INNER_SHAREABLE << GITS_CBASER_SHAREABILITY_SHIFT)
            | GITS_CBASER_VALID
            | (QUEUE_BYTES as u64 / 4096 - 1);
        write_volatile((registers + GITS_CBASER) as *mut u64, cbaser);
        if read_volatile((registers + GITS_CBASER) as *const u64) & SHAREABILITY_MASK == 0 {
            return Err("ITS does not snoop its command queue (Inner Shareable refused); cache maintenance is not implemented");
        }
        // Writing GITS_CBASER resets GITS_CREADR to 0; the writer starts there too.
        write_volatile((registers + GITS_CWRITER) as *mut u64, 0);

        // 4. Enable, then give collection 0 the boot PE's redistributor.
        its.write_control(GITS_CTLR_ENABLED);
        its.submit(&[command::mapc(COLLECTION, its.target, true), command::invall(COLLECTION), command::sync(its.target)])?;
        Ok(its)
    }

    /// Allocate `pages` zeroed 4 KiB pages, contiguous in physical memory
    /// and aligned to `alignment` pages; return the physical address.
    unsafe fn allocate(hhdm_offset: u64, pages: usize, alignment: usize) -> Result<u64, &'static str> {
        let physical = crate::memory::with_physical_allocator(|physical| physical.alloc_contiguous(pages, alignment))
            .ok_or("no contiguous physical memory for an ITS table")?;
        core::ptr::write_bytes((physical.as_u64() + hhdm_offset) as *mut u8, 0, pages * 4096);
        Ok(physical.as_u64())
    }

    /// Give one `GITS_BASER<n>` table `bytes` of memory. The page size is
    /// negotiated first (write the encoding, read back which one the ITS
    /// took), because the table must be aligned to it.
    unsafe fn setup_table(&self, register: usize, bytes: u64) -> Result<(), &'static str> {
        let attributes = (CACHE_WRITE_BACK << GITS_BASER_INNER_CACHE_SHIFT)
            | (CACHE_WRITE_BACK << GITS_BASER_OUTER_CACHE_SHIFT)
            | (INNER_SHAREABLE << GITS_BASER_SHAREABILITY_SHIFT);
        let mut chosen = None;
        for (encoding, page_size) in GITS_BASER_PAGE_SIZES {
            write_volatile(register as *mut u64, attributes | encoding << GITS_BASER_PAGE_SIZE_SHIFT);
            let accepted = (read_volatile(register as *const u64) >> GITS_BASER_PAGE_SIZE_SHIFT) & 0x3;
            if accepted == encoding && bytes.div_ceil(page_size) <= GITS_BASER_MAX_PAGES {
                chosen = Some((encoding, page_size));
                break;
            }
        }
        let (encoding, page_size) = chosen.ok_or("no ITS table page size fits the device table (GIC IHI 0069 GITS_BASER)")?;
        let pages = bytes.div_ceil(page_size);
        let physical = Self::allocate(self.hhdm_offset, (pages * page_size / 4096) as usize, (page_size / 4096) as usize)?;
        write_volatile(
            register as *mut u64,
            (physical & GITS_BASER_ADDRESS_MASK) | attributes | encoding << GITS_BASER_PAGE_SIZE_SHIFT | GITS_BASER_VALID | (pages - 1),
        );
        let written = read_volatile(register as *const u64);
        if written & GITS_BASER_VALID == 0 || written & SHAREABILITY_MASK == 0 {
            return Err("ITS table refused (Valid not set or Inner Shareable refused; GIC IHI 0069 GITS_BASER)");
        }
        Ok(())
    }

    unsafe fn write_control(&self, value: u32) {
        write_volatile((self.registers + GITS_CTLR) as *mut u32, value);
    }

    unsafe fn wait_quiescent(&self) -> Result<(), &'static str> {
        for _ in 0..QUEUE_WAIT_LIMIT {
            if read_volatile((self.registers + GITS_CTLR) as *const u32) & GITS_CTLR_QUIESCENT != 0 {
                return Ok(());
            }
        }
        Err("ITS never became quiescent (GIC IHI 0069 GITS_CTLR.Quiescent)")
    }

    /// Write `commands` into the queue, tell the ITS (GITS_CWRITER) and wait
    /// until it has consumed them (GITS_CREADR catches up). A command the
    /// ITS cannot execute stalls the queue, which shows here as a timeout.
    unsafe fn submit(&mut self, commands: &[Command]) -> Result<(), &'static str> {
        assert!(commands.len() * COMMAND_BYTES < QUEUE_BYTES, "ITS command batch larger than the queue");
        for words in commands {
            for (index, word) in words.iter().enumerate() {
                write_volatile((self.queue + self.write_offset + index * 8) as *mut u64, *word);
            }
            self.write_offset = (self.write_offset + COMMAND_BYTES) % QUEUE_BYTES;
        }
        // The commands are in memory before the ITS is told to read them.
        asm!("dsb sy");
        write_volatile((self.registers + GITS_CWRITER) as *mut u64, self.write_offset as u64);
        for _ in 0..QUEUE_WAIT_LIMIT {
            if read_volatile((self.registers + GITS_CREADR) as *const u64) & QUEUE_OFFSET_MASK == self.write_offset as u64 {
                return Ok(());
            }
        }
        Err("ITS command queue stalled (GIC IHI 0069 GITS_CREADR.Stalled)")
    }

    /// Make `device_id` a device with `event_count` events, event `i`
    /// raising LPI `first_lpi + i` on collection 0: a new ITT, `MAPD`, one
    /// `MAPTI` per event. The LPIs stay disabled in the configuration table
    /// until `enable` (the caller owns that table).
    ///
    /// # Safety
    /// Boot context, ITS initialised, `device_id` below the limit given to
    /// `new` and not mapped before.
    pub unsafe fn map_device(&mut self, device_id: u32, event_count: u32, first_lpi: u32) -> Result<(), &'static str> {
        if device_id >= self.device_id_limit {
            return Err("DeviceID beyond the ITS device table");
        }
        let event_id_bits = event_count.next_power_of_two().trailing_zeros().max(1);
        if event_id_bits > self.event_id_bits {
            return Err("more EventIDs than GITS_TYPER.ID_bits allows (GIC IHI 0069 GITS_TYPER)");
        }
        // The ITT is 2^bits entries and 256-byte aligned (MAPD, ITT_addr).
        let itt_bytes = round_up((1u64 << event_id_bits) * self.itt_entry_bytes, 256);
        let itt = Self::allocate(self.hhdm_offset, itt_bytes.div_ceil(4096) as usize, 1)?;
        let mut batch = alloc::vec::Vec::with_capacity(event_count as usize + 2);
        batch.push(command::mapd(device_id, event_id_bits, itt, true));
        for event in 0..event_count {
            batch.push(command::mapti(device_id, event, first_lpi + event, COLLECTION));
        }
        batch.push(command::sync(self.target));
        self.submit(&batch)
    }

    /// Make the ITS re-read the configuration byte of the LPI that event
    /// `event_id` of `device_id` raises, after the caller changed it.
    ///
    /// # Safety
    /// Boot context, `device_id` mapped.
    pub unsafe fn invalidate(&mut self, device_id: u32, event_id: u32) -> Result<(), &'static str> {
        self.submit(&[command::inv(device_id, event_id), command::sync(self.target)])
    }
}
