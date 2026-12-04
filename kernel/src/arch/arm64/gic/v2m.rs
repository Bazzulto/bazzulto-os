// arch/arm64/gic/v2m.rs - GICv2m MSI frames.
//
// The GICv2m extension (GIC Architecture Specification IHI 0048B, "GICv2m
// extension"; BSA DEN0094 Appendix I) is the simple way for PCIe devices to
// interrupt a GICv2 (or a GICv3 whose distributor has SPIs): a frame holds a
// register, `MSI_SETSPI_NS`, and a write of an SPI number to it makes that
// SPI pending, exactly as if the wire of that SPI had been raised. So an MSI
// is "write the INTID to the doorbell": the device is given the doorbell's
// address and the SPI number as the data, and the interrupt arrives like any
// other SPI, with no tables and no DeviceID.
//
// ```mermaid
// sequenceDiagram
//     participant D as PCIe device
//     participant F as v2m frame (MSI_SETSPI_NS)
//     participant G as GIC distributor
//     participant C as CPU interface
//     D->>F: memory write, address = frame + 0x40, data = SPI INTID
//     F->>G: set SPI INTID pending (edge)
//     G->>C: signal the interrupt
//     C-->>D: (nothing: the CPU takes the SPI like a wired one)
// ```
//
// A frame owns a contiguous range of SPIs: `MSI_TYPER` bits [25:16] are the
// first INTID, bits [9:0] the count (IHI 0048B, `MSI_TYPER`). Firmware may
// state the range instead (ACPI MADT, devicetree `arm,msi-base-spi` and
// `arm,msi-num-spis`) and then it wins: some implementations do not report
// a usable `MSI_TYPER`. Which SPIs a frame owns is never assumed.
//
// SPIs allocated here are handed out once and never returned: the kernel
// has no PCIe hot-unplug yet.

use core::ptr::read_volatile;

use crate::firmware::description::MsiFrame;

/// `MSI_TYPER` (IHI 0048B): first SPI in bits [25:16], number of SPIs in
/// bits [9:0]. `MSI_SETSPI_NS`: write the INTID here. Both offsets are
/// from the frame's base.
const MSI_TYPER: usize = 0x008;
const MSI_TYPER_BASE_SHIFT: u32 = 16;
const MSI_TYPER_FIELD_MASK: u32 = 0x3FF;
const MSI_SETSPI_NS: u64 = 0x040;

/// SPIs are INTIDs 32 to 1019 (IHI 0048B §2.2.1, IHI 0069 §2.2.1).
const FIRST_SPI: u32 = 32;
const SPI_LIMIT: u32 = 1020;

pub struct V2mFrame {
    pub base: u64,
    spi_base: u32,
    spi_count: u32,
    next: u32,
}

impl V2mFrame {
    /// Read a frame's SPI range and check it is made of SPIs.
    ///
    /// # Safety
    /// The frame's page is mapped at `hhdm_offset + base`.
    pub unsafe fn new(frame: &MsiFrame, hhdm_offset: u64) -> Result<V2mFrame, &'static str> {
        let (spi_base, spi_count) = match frame.spis {
            Some(range) => range,
            None => {
                let typer = read_volatile((frame.registers.base + hhdm_offset + MSI_TYPER as u64) as *const u32);
                ((typer >> MSI_TYPER_BASE_SHIFT) & MSI_TYPER_FIELD_MASK, typer & MSI_TYPER_FIELD_MASK)
            }
        };
        if spi_count == 0 || spi_base < FIRST_SPI || spi_base + spi_count > SPI_LIMIT {
            return Err("GICv2m frame owns no valid SPI range (IHI 0048B MSI_TYPER)");
        }
        Ok(V2mFrame { base: frame.registers.base, spi_base, spi_count, next: spi_base })
    }

    /// The address a device writes to raise an SPI of this frame.
    pub fn doorbell(&self) -> u64 {
        self.base + MSI_SETSPI_NS
    }

    /// `count` consecutive SPIs whose first INTID is a multiple of `count`
    /// (a power of two): what multiple-message MSI needs, because the device
    /// changes the low bits of the data to pick a vector. Returns the first
    /// INTID, or `None` when the frame has no such run left.
    pub fn allocate(&mut self, count: u32) -> Option<u32> {
        let first = self.next.next_multiple_of(count);
        if first.checked_add(count)? > self.spi_base + self.spi_count {
            return None;
        }
        self.next = first + count;
        Some(first)
    }
}
