// arch/arm64/gic/gicv3.rs - Arm GICv3 (and GICv4) interrupt controller driver.
//
// A GICv3 has three parts (GIC Architecture Specification IHI 0069,
// "GIC Partitioning"):
//
//   - the Distributor (GICD, MMIO): one per system; owns the SPIs.
//   - one Redistributor (GICR, MMIO) per PE: owns that PE's SGIs and PPIs.
//     Each is two 64 KiB frames, RD_base then SGI_base (four frames with
//     GICv4 virtual LPIs), packed in one or more redistributor regions.
//   - the CPU interface: system registers ICC_*_EL1, not MMIO.
//
// Nothing about the machine is assumed. The distributor and the
// redistributor regions come from the firmware (ACPI MADT GICD and GICR
// structures or GICC `GICR Base Address` fields, or devicetree
// `arm,gic-v3` `reg`); the PE's own redistributor is found by walking the regions and
// matching GICR_TYPER.Affinity_Value against this PE's MPIDR affinity,
// stopping at GICR_TYPER.Last; the number of SPIs is GICD_TYPER's; the
// architecture revision is checked in GICD_PIDR2.
//
// Bazzulto uses Non-secure Group 1 interrupts only (baseline §5), with
// affinity routing (GICD_CTLR.ARE_NS): every SPI is put in Group 1 and
// routed to the boot PE through GICD_IROUTER<n>, every SGI and PPI in
// Group 1 in the PE's redistributor, and only ICC_IGRPEN1_EL1 is enabled.
//
// ```mermaid
// flowchart LR
//     D["GICD: SPIs 32+, IGROUPR, IROUTER, ICFGR, ISENABLER"] --> C["CPU interface ICC_IAR1_EL1 / ICC_EOIR1_EL1"]
//     R["this PE's GICR SGI frame: PPIs 16-31, IGROUPR0, ICFGR1, ISENABLER0"] --> C
// ```
//
// LPIs (message-signalled interrupts through an ITS, `its.rs`) need two
// more things from the redistributor: the LPI configuration table
// (GICR_PROPBASER, one byte per LPI: enable bit and priority) and the pending
// table (GICR_PENDBASER). `enable_lpis` gives them to this PE's
// redistributor and switches LPIs on (GICR_CTLR.EnableLPIs).
//
// At EL2 (VHE) the kernel's own system register interface is enabled by
// ICC_SRE_EL2; the ICC_*_EL1 registers it then uses are the same ones
// (they are not redirected by HCR_EL2.E2H).

use core::arch::asm;
use core::ptr::{read_volatile, write_volatile};

use crate::firmware::description::{Region, Trigger};

// GICD registers (IHI 0069, "The GIC Distributor register map").
const GICD_CTLR: usize = 0x0000;
const GICD_TYPER: usize = 0x0004;
const GICD_IGROUPR: usize = 0x0080;
const GICD_ISENABLER: usize = 0x0100;
const GICD_ICENABLER: usize = 0x0180;
const GICD_IPRIORITYR: usize = 0x0400;
const GICD_ICFGR: usize = 0x0C00;
const GICD_IROUTER: usize = 0x6000;
const GICD_PIDR2: usize = 0xFFE8;
/// GICD_TYPER bit 17 LPIS: the GIC supports LPIs. Bits [23:19] IDbits: the
/// number of INTID bits the GIC supports, minus one.
const GICD_TYPER_LPIS: u32 = 1 << 17;
const GICD_TYPER_ID_BITS_SHIFT: u32 = 19;

/// GICD_CTLR bit 31, RWP: a write to GICD_CTLR or GICD_ICENABLER is still
/// taking effect.
const GICD_CTLR_RWP: u32 = 1 << 31;
/// GICD_CTLR as written from the Non-secure state: bit 4 ARE_NS (affinity
/// routing), bit 1 EnableGrp1A, bit 0 EnableGrp1 (with GICD_CTLR.DS = 1,
/// one Security state, the same bits are ARE, EnableGrp1 and EnableGrp0;
/// no interrupt is left in Group 0, so enabling it changes nothing).
const GICD_CTLR_ARE_AND_GROUP1: u32 = (1 << 4) | (1 << 1) | (1 << 0);

// GICR registers, RD_base frame (IHI 0069, "The GIC Redistributor register map").
const GICR_CTLR: usize = 0x0000;
const GICR_TYPER: usize = 0x0008;
const GICR_WAKER: usize = 0x0014;
const GICR_PROPBASER: usize = 0x0070;
const GICR_PENDBASER: usize = 0x0078;
/// GICR_CTLR bit 0 EnableLPIs: the redistributor forwards LPIs.
const GICR_CTLR_ENABLE_LPIS: u32 = 1 << 0;
/// GICR_TYPER bit 0 PLPIS: physical LPIs are supported. Bits [23:8]
/// Processor_Number: the number an ITS without PTA names this PE by.
const GICR_TYPER_PLPIS: u64 = 1 << 0;
const GICR_TYPER_PROCESSOR_NUMBER_SHIFT: u32 = 8;
/// GICR_PROPBASER / GICR_PENDBASER fields (IHI 0069): InnerCache [9:7],
/// Shareability [11:10], OuterCache [58:56], the property table's
/// IDbits [4:0], the pending table's PTZ (pending table is zero) bit 62.
/// Cacheability 0b111 is Normal write-back read- and write-allocate;
/// shareability 0b01 is Inner Shareable.
const GICR_BASER_INNER_CACHE_SHIFT: u32 = 7;
const GICR_BASER_SHAREABILITY_SHIFT: u32 = 10;
const GICR_BASER_OUTER_CACHE_SHIFT: u32 = 56;
const GICR_BASER_CACHE_WRITE_BACK: u64 = 0b111;
const GICR_BASER_INNER_SHAREABLE: u64 = 0b01;
const GICR_BASER_SHAREABILITY_MASK: u64 = 0b11 << GICR_BASER_SHAREABILITY_SHIFT;
const GICR_PENDBASER_PTZ: u64 = 1 << 62;
/// A table base address is bits [51:12] (property) or [51:16] (pending);
/// the tables are page-aligned and below 2^48 here.
const GICR_PROPBASER_ADDRESS_MASK: u64 = 0xF_FFFF_FFFF_F000;
const GICR_PENDBASER_ADDRESS_MASK: u64 = 0xF_FFFF_FFFF_0000;
/// GICR_CTLR bit 3, RWP: a write to GICR_ICENABLER0 is still taking effect.
const GICR_CTLR_RWP: u32 = 1 << 3;
/// GICR_TYPER bit 4, Last: the last redistributor of its region.
const GICR_TYPER_LAST: u64 = 1 << 4;
/// GICR_TYPER bit 1, VLPIS: GICv4 virtual LPIs, so each redistributor has
/// four 64 KiB frames instead of two.
const GICR_TYPER_VLPIS: u64 = 1 << 1;
/// GICR_WAKER bit 1 ProcessorSleep, bit 2 ChildrenAsleep.
const GICR_WAKER_PROCESSOR_SLEEP: u32 = 1 << 1;
const GICR_WAKER_CHILDREN_ASLEEP: u32 = 1 << 2;
/// Size of one redistributor without and with virtual LPI frames.
const REDISTRIBUTOR_STRIDE_GICV3: u64 = 2 * 0x10000;
const REDISTRIBUTOR_STRIDE_GICV4: u64 = 4 * 0x10000;

// GICR registers, SGI_base frame (the second 64 KiB frame).
const GICR_SGI_FRAME: usize = 0x10000;
const GICR_IGROUPR0: usize = 0x0080;
const GICR_ISENABLER0: usize = 0x0100;
const GICR_ICENABLER0: usize = 0x0180;
const GICR_IPRIORITYR: usize = 0x0400;
const GICR_ICFGR1: usize = 0x0C04;

// Priorities: lower is more urgent. The timer must preempt a pending
// device interrupt, so it gets the highest.
const PRIORITY_HIGHEST: u8 = 0x00;
const PRIORITY_DEFAULT: u8 = 0xA0;
/// ICC_PMR_EL1 = 0xFF lets every priority through.
const PRIORITY_MASK_ALL: u64 = 0xFF;
pub const PRIORITY_TIMER: u8 = PRIORITY_HIGHEST;
pub const PRIORITY_PERIPHERAL: u8 = PRIORITY_DEFAULT;

/// ICC_SRE_ELx bit 0 SRE (use the system register interface) and, in
/// ICC_SRE_EL2, bit 3 Enable (let EL1 use it too).
const ICC_SRE_SRE: u64 = 1 << 0;
const ICC_SRE_EL2_ENABLE: u64 = 1 << 3;

pub struct GicV3 {
    /// HHDM address of the distributor.
    gicd: usize,
    /// HHDM address of this PE's redistributor (its RD_base frame).
    gicr: usize,
    /// GICD_IROUTER value that routes an SPI to this PE.
    route_to_this_pe: u64,
    hhdm_offset: u64,
}

/// How an ITS names this PE's redistributor in `MAPC` and `SYNC`
/// (IHI 0069, ITS command encodings): by the redistributor's physical
/// address when GITS_TYPER.PTA is 1, else by processor number.
#[derive(Clone, Copy)]
pub struct RedistributorTarget {
    pub physical_base: u64,
    pub processor_number: u32,
}

impl GicV3 {
    /// Find this PE's redistributor and check the architecture revision.
    /// `affinity` is this PE's MPIDR affinity packed as GICR_TYPER packs it
    /// (`arch::arm64::cpu::affinity`). `stride` is the devicetree's
    /// `redistributor-stride`, if it has one. A region may hold one
    /// redistributor (an ACPI GICC `GICR Base Address`) or many (a GICR
    /// discovery range, a devicetree region): the walk is the same.
    ///
    /// # Safety
    /// The distributor and every redistributor region must be mapped at
    /// `hhdm_offset + physical address`.
    pub unsafe fn new(
        distributor: Region,
        redistributor_regions: impl Iterator<Item = Region>,
        stride: Option<u64>,
        hhdm_offset: u64,
        affinity: u32,
    ) -> Result<Self, &'static str> {
        let gicd = (distributor.base + hhdm_offset) as usize;
        // GICD_PIDR2 bits [7:4], ArchRev: 3 for GICv3, 4 for GICv4.
        let architecture_revision = (read_volatile((gicd + GICD_PIDR2) as *const u32) >> 4) & 0xF;
        if architecture_revision != 3 && architecture_revision != 4 {
            return Err("GIC version in GICD_PIDR2.ArchRev not 3 or 4 not supported (BSA DEN0094 RB_GIC_01)");
        }
        for region in redistributor_regions {
            let mut frame = region.base;
            while frame + REDISTRIBUTOR_STRIDE_GICV3 <= region.base + region.size {
                let typer = read_volatile((frame + hhdm_offset + GICR_TYPER as u64) as *const u64);
                if (typer >> 32) as u32 == affinity {
                    // GICD_IROUTER: Aff3 in bits [39:32], Aff2:Aff1:Aff0 in
                    // [23:0], bit 31 (IRM) 0 = route to exactly this PE.
                    let route_to_this_pe = (((affinity >> 24) as u64) << 32) | (affinity & 0x00FF_FFFF) as u64;
                    return Ok(GicV3 { gicd, gicr: (frame + hhdm_offset) as usize, route_to_this_pe, hhdm_offset });
                }
                if typer & GICR_TYPER_LAST != 0 {
                    break;
                }
                frame += stride.unwrap_or(if typer & GICR_TYPER_VLPIS != 0 {
                    REDISTRIBUTOR_STRIDE_GICV4
                } else {
                    REDISTRIBUTOR_STRIDE_GICV3
                });
            }
        }
        Err("no GICv3 redistributor for the boot CPU (GIC IHI 0069 GICR_TYPER)")
    }

    /// Initialise the distributor, this PE's redistributor and its CPU
    /// interface; leave every interrupt disabled.
    ///
    /// # Safety
    /// Once, on the boot PE, IRQs masked, before any `enable_interrupt`.
    pub unsafe fn init(&self, kernel_at_el2: bool) -> Result<(), &'static str> {
        // 1. The system register interface. At EL2 ICC_SRE_EL2 controls the
        //    kernel's own access; at EL1 ICC_SRE_EL1. SRE may be fixed to 0
        //    by a higher level: read it back. An ISB makes the change apply
        //    to the ICC_* accesses that follow (IHI 0069 ICC_SRE_EL1, ICC_SRE_EL2).
        let sre: u64;
        if kernel_at_el2 {
            asm!("mrs {0}, ICC_SRE_EL2", "orr {0}, {0}, {1}", "msr ICC_SRE_EL2, {0}", "isb", "mrs {0}, ICC_SRE_EL2",
                 inout(reg) 0u64 => sre, in(reg) ICC_SRE_SRE | ICC_SRE_EL2_ENABLE);
        } else {
            asm!("mrs {0}, ICC_SRE_EL1", "orr {0}, {0}, {1}", "msr ICC_SRE_EL1, {0}", "isb", "mrs {0}, ICC_SRE_EL1",
                 inout(reg) 0u64 => sre, in(reg) ICC_SRE_SRE);
        }
        if sre & ICC_SRE_SRE == 0 {
            return Err("GICv3 system register interface disabled by firmware (GIC IHI 0069 ICC_SRE_EL1)");
        }

        // 2. The distributor: off while it is set up, every SPI disabled,
        //    in Group 1, at the default priority and routed to this PE.
        self.gicd_write(GICD_CTLR, 0);
        self.wait_for_distributor();
        let spi_count = self.spi_count();
        for first in (32..32 + spi_count).step_by(32) {
            self.gicd_write(GICD_ICENABLER + (first / 32) as usize * 4, u32::MAX);
            self.gicd_write(GICD_IGROUPR + (first / 32) as usize * 4, u32::MAX);
        }
        self.wait_for_distributor();
        for intid in 32..32 + spi_count {
            write_volatile((self.gicd + GICD_IPRIORITYR + intid as usize) as *mut u8, PRIORITY_DEFAULT);
            write_volatile((self.gicd + GICD_IROUTER + intid as usize * 8) as *mut u64, self.route_to_this_pe);
        }
        self.gicd_write(GICD_CTLR, GICD_CTLR_ARE_AND_GROUP1);
        self.wait_for_distributor();

        // 3. This PE's redistributor: wake it (clear ProcessorSleep, wait
        //    for ChildrenAsleep to clear), then every SGI and PPI disabled
        //    and in Group 1.
        let waker = (self.gicr + GICR_WAKER) as *mut u32;
        write_volatile(waker, read_volatile(waker) & !GICR_WAKER_PROCESSOR_SLEEP);
        while read_volatile(waker) & GICR_WAKER_CHILDREN_ASLEEP != 0 {}
        let sgi_frame = self.gicr + GICR_SGI_FRAME;
        write_volatile((sgi_frame + GICR_ICENABLER0) as *mut u32, u32::MAX);
        while read_volatile((self.gicr + GICR_CTLR) as *const u32) & GICR_CTLR_RWP != 0 {}
        write_volatile((sgi_frame + GICR_IGROUPR0) as *mut u32, u32::MAX);

        // 4. The CPU interface: let every priority through, use all
        //    priority bits for preemption, enable Group 1.
        asm!("msr ICC_PMR_EL1, {}", in(reg) PRIORITY_MASK_ALL);
        asm!("msr ICC_BPR1_EL1, xzr");
        asm!("msr ICC_IGRPEN1_EL1, {}", in(reg) 1u64);
        asm!("isb");
        Ok(())
    }

    /// Set the trigger and priority of `intid` and enable it: a PPI in this
    /// PE's redistributor, an SPI in the distributor. The configuration is
    /// written while the interrupt is disabled, as the ICFGR rules require.
    ///
    /// # Safety
    /// After `init`.
    pub unsafe fn enable_interrupt(&self, intid: u32, priority: u8, trigger: Trigger) {
        // Two ICFGR bits per INTID; the upper one set means edge-triggered.
        let edge_bit = 2 << ((intid % 16) * 2);
        let bit = 1u32 << (intid % 32);
        if intid < 32 {
            let sgi_frame = self.gicr + GICR_SGI_FRAME;
            write_volatile((sgi_frame + GICR_IPRIORITYR + intid as usize) as *mut u8, priority);
            if intid >= 16 {
                let icfgr = (sgi_frame + GICR_ICFGR1) as *mut u32;
                let value = read_volatile(icfgr);
                write_volatile(icfgr, if trigger == Trigger::Edge { value | edge_bit } else { value & !edge_bit });
            }
            write_volatile((sgi_frame + GICR_ISENABLER0) as *mut u32, bit);
        } else {
            write_volatile((self.gicd + GICD_IPRIORITYR + intid as usize) as *mut u8, priority);
            let icfgr_offset = GICD_ICFGR + (intid / 16) as usize * 4;
            let value = self.gicd_read(icfgr_offset);
            self.gicd_write(icfgr_offset, if trigger == Trigger::Edge { value | edge_bit } else { value & !edge_bit });
            self.gicd_write(GICD_ISENABLER + (intid / 32) as usize * 4, bit);
        }
    }

    /// Acknowledge the highest-priority pending Group 1 interrupt
    /// (ICC_IAR1_EL1 bits [23:0]); 1023 when none is pending.
    ///
    /// # Safety
    /// EL1/EL2 IRQ handler.
    pub unsafe fn acknowledge(&self) -> u32 {
        let intid: u64;
        asm!("mrs {}, ICC_IAR1_EL1", out(reg) intid);
        (intid & 0xFF_FFFF) as u32
    }

    /// End interrupt `intid` (ICC_EOIR1_EL1; ICC_CTLR_EL1.EOImode stays 0,
    /// so this also deactivates it).
    ///
    /// # Safety
    /// After `acknowledge` returned a non-spurious `intid`.
    pub unsafe fn end_of_interrupt(&self, intid: u32) {
        asm!("msr ICC_EOIR1_EL1, {}", in(reg) intid as u64);
    }

    /// This PE's redistributor as an ITS names it.
    pub fn redistributor_target(&self) -> RedistributorTarget {
        // SAFETY: the redistributor is mapped (`new`).
        let typer = unsafe { read_volatile((self.gicr + GICR_TYPER) as *const u64) };
        RedistributorTarget {
            physical_base: self.gicr as u64 - self.hhdm_offset,
            processor_number: ((typer >> GICR_TYPER_PROCESSOR_NUMBER_SHIFT) & 0xFFFF) as u32,
        }
    }

    /// The number of INTID bits this GIC implements (GICD_TYPER.IDbits + 1),
    /// or 0 when it has no LPI support at all.
    pub fn lpi_interrupt_id_bits(&self) -> u32 {
        // SAFETY: the distributor is mapped (`new`).
        let typer = unsafe { self.gicd_read(GICD_TYPER) };
        if typer & GICD_TYPER_LPIS == 0 {
            return 0;
        }
        ((typer >> GICD_TYPER_ID_BITS_SHIFT) & 0x1F) + 1
    }

    /// Give this PE's redistributor its LPI tables and switch LPIs on
    /// (IHI 0069, "LPI configuration": GICR_PROPBASER, GICR_PENDBASER,
    /// GICR_CTLR.EnableLPIs). `property_table` and `pending_table` are
    /// physical addresses: the property table is `2^id_bits - 8192` bytes
    /// of LPI configuration bytes, 4 KiB aligned; the pending table is
    /// `2^id_bits / 8` bytes, 64 KiB aligned, and is zero. Both are normal
    /// memory the redistributor reads through the caches (Inner Shareable,
    /// write-back); a redistributor that does not snoop would need cache
    /// maintenance this kernel does not do, and is refused.
    ///
    /// # Safety
    /// Once, on the boot PE, after `init`, with the tables allocated,
    /// zeroed (the pending table) and written (the property table).
    pub unsafe fn enable_lpis(&self, property_table: u64, pending_table: u64, id_bits: u32) -> Result<(), &'static str> {
        let typer = read_volatile((self.gicr + GICR_TYPER) as *const u64);
        if typer & GICR_TYPER_PLPIS == 0 {
            return Err("redistributor GICR_TYPER.PLPIS is 0: no LPIs (GIC IHI 0069 GICR_TYPER)");
        }
        let control = (self.gicr + GICR_CTLR) as *mut u32;
        if read_volatile(control) & GICR_CTLR_ENABLE_LPIS != 0 {
            return Err("firmware left GICR_CTLR.EnableLPIs set: its LPI tables are not ours (GIC IHI 0069 GICR_PROPBASER)");
        }
        let attributes = (GICR_BASER_CACHE_WRITE_BACK << GICR_BASER_INNER_CACHE_SHIFT)
            | (GICR_BASER_CACHE_WRITE_BACK << GICR_BASER_OUTER_CACHE_SHIFT)
            | (GICR_BASER_INNER_SHAREABLE << GICR_BASER_SHAREABILITY_SHIFT);
        let propbaser = (self.gicr + GICR_PROPBASER) as *mut u64;
        let pendbaser = (self.gicr + GICR_PENDBASER) as *mut u64;
        // IDbits is the number of INTID bits minus one.
        write_volatile(propbaser, (property_table & GICR_PROPBASER_ADDRESS_MASK) | attributes | (id_bits as u64 - 1));
        write_volatile(pendbaser, (pending_table & GICR_PENDBASER_ADDRESS_MASK) | attributes | GICR_PENDBASER_PTZ);
        // The shareability field reads back 0 when the redistributor does
        // not support the attribute we asked for.
        if read_volatile(propbaser) & GICR_BASER_SHAREABILITY_MASK == 0 || read_volatile(pendbaser) & GICR_BASER_SHAREABILITY_MASK == 0 {
            return Err("redistributor does not snoop its LPI tables (Inner Shareable refused); cache maintenance is not implemented");
        }
        // The tables are written before the redistributor may read them.
        asm!("dsb sy");
        write_volatile(control, read_volatile(control) | GICR_CTLR_ENABLE_LPIS);
        Ok(())
    }

    /// GICD_TYPER.ITLinesNumber [4:0]: 32 * (N + 1) INTIDs exist, the first
    /// 32 being SGIs and PPIs, so 32 * N SPIs; INTIDs 1020-1023 are special.
    fn spi_count(&self) -> u32 {
        // SAFETY: the distributor is mapped (`new`).
        let it_lines = unsafe { self.gicd_read(GICD_TYPER) } & 0x1F;
        (it_lines * 32).min(1020 - 32)
    }

    unsafe fn wait_for_distributor(&self) {
        while self.gicd_read(GICD_CTLR) & GICD_CTLR_RWP != 0 {}
    }

    unsafe fn gicd_read(&self, offset: usize) -> u32 {
        read_volatile((self.gicd + offset) as *const u32)
    }

    unsafe fn gicd_write(&self, offset: usize, value: u32) {
        write_volatile((self.gicd + offset) as *mut u32, value);
    }
}
