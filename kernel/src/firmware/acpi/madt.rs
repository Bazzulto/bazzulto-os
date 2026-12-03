// firmware/acpi/madt.rs - The MADT: the CPUs and the interrupt controller.
//
// The Multiple APIC Description Table (signature `APIC`, ACPI 6.6 §5.2.12)
// is a header, two 32-bit fields (`Local Interrupt Controller Address` at
// 36 and `Flags` at 40, both for x86), then from offset 44 a list of
// "interrupt controller structures". Each structure starts with `Type`
// (one byte) and `Length` (one byte, the whole structure). On Arm five
// types matter:
//
// | Type | Structure | ACPI 6.6 | Gives |
// |---|---|---|---|
// | 0xB | GICC, GIC CPU interface | §5.2.12.14 | one PE: MPIDR, flags, GICv2 CPU interface base, GICv3 redistributor base |
// | 0xC | GICD, GIC distributor | §5.2.12.15 | distributor base, GIC version |
// | 0xD | GIC MSI frame (GICv2m) | §5.2.12.16 | frame base, SPI base and count |
// | 0xE | GICR, redistributor discovery range | §5.2.12.17 | a region holding several redistributors |
// | 0xF | GIC ITS | §5.2.12.18 | ITS base |
//
// GICC layout (offsets inside the structure): `CPU Interface Number` 4,
// `ACPI Processor UID` 8, `Flags` 12 (bit 0 Enabled, bit 3 Online Capable),
// `Physical Base Address` 32 (GICv2 CPU interface), `GICR Base Address`
// 60, `MPIDR` 68 (Aff3 in bits [39:32], Aff2:Aff1:Aff0 in [23:0]). ACPI 5.1
// defined 76 bytes; 6.0 grew it to 80 and 6.5 to 82, so only the first 76
// are required here.
//
// A GICv3's redistributors are described one of two ways (ACPI 6.6
// §5.2.12.17): GICR structures, each a range the OS walks until
// `GICR_TYPER.Last`, or, when there are none, each GICC's `GICR Base
// Address`, one redistributor per PE. QEMU uses the first form, other
// firmware the second; `Redistributors` hides the difference.
//
// `Madt::new` checks every structure once (its `Length` covers the fields
// read from it and stays inside the table), like `Fdt::new`, so the
// iterators below never fail.

use super::description::Region;
use super::tables::{read_u16, read_u32, read_u64, read_u8, Refusal, Table, HEADER_LENGTH};

/// The structures start after the header and the two 32-bit MADT fields.
const STRUCTURES_OFFSET: usize = HEADER_LENGTH + 8;

pub const TYPE_GICC: u8 = 0x0B;
pub const TYPE_GICD: u8 = 0x0C;
pub const TYPE_GIC_MSI_FRAME: u8 = 0x0D;
pub const TYPE_GICR: u8 = 0x0E;
pub const TYPE_GIC_ITS: u8 = 0x0F;

/// The shortest valid length of each structure: the end of the last field
/// Bazzulto reads (ACPI 5.1 lengths; later revisions only add fields).
fn minimum_length(structure_type: u8) -> Option<(usize, &'static str)> {
    match structure_type {
        TYPE_GICC => Some((76, "GICC structure shorter than ACPI 5.1's 76 bytes (ACPI 6.6 §5.2.12.14)")),
        TYPE_GICD => Some((24, "GICD structure shorter than 24 bytes (ACPI 6.6 §5.2.12.15)")),
        TYPE_GIC_MSI_FRAME => Some((24, "GIC MSI frame structure shorter than 24 bytes (ACPI 6.6 §5.2.12.16)")),
        TYPE_GICR => Some((16, "GICR structure shorter than 16 bytes (ACPI 6.6 §5.2.12.17)")),
        TYPE_GIC_ITS => Some((20, "GIC ITS structure shorter than 20 bytes (ACPI 6.6 §5.2.12.18)")),
        _ => None,
    }
}

/// A checked MADT.
#[derive(Clone, Copy)]
pub struct Madt<'a> {
    bytes: &'a [u8],
}

/// One PE (GICC structure, ACPI 6.6 §5.2.12.14).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gicc {
    pub processor_uid: u32,
    /// `Flags` bit 0: the PE is usable now.
    pub enabled: bool,
    /// `Flags` bit 3 (ACPI 6.5 and later): disabled now, but may be
    /// brought online. Read, not used: secondary PEs stay off in 1.1.
    pub online_capable: bool,
    /// GICv2: the physical base of this PE's CPU interface.
    pub cpu_interface_base: u64,
    /// GICv3: this PE's redistributor, or 0 when GICR structures describe
    /// the redistributors instead.
    pub redistributor_base: u64,
    /// MPIDR affinity packed as `arch::arm64::cpu::affinity` packs it:
    /// Aff3 in bits [31:24], Aff2:Aff1:Aff0 in [23:0].
    pub affinity: u32,
}

/// The distributor (GICD structure, ACPI 6.6 §5.2.12.15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Gicd {
    pub base: u64,
    /// `GIC version`: 0 not specified, 1 GICv1, 2 GICv2, 3 GICv3, 4 GICv4.
    pub version: u8,
}

/// A GICv2m MSI frame (ACPI 6.6 §5.2.12.16), for PCIe MSIs (phase P5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MsiFrame {
    pub base: u64,
    /// `(SPI Base, SPI Count)` when `Flags` bit 0 says they are valid
    /// here; `None`: read them from the frame's `MSI_TYPER` (BSA Appendix I).
    pub spis: Option<(u16, u16)>,
}

/// A GICv3 ITS (ACPI 6.6 §5.2.12.18), for PCIe MSIs (phase P5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Its {
    pub id: u32,
    pub base: u64,
}

impl<'a> Madt<'a> {
    /// Check every structure's `Length`.
    pub fn new(table: Table<'a>) -> Result<Madt<'a>, Refusal> {
        let bytes = table.bytes;
        if bytes.len() < STRUCTURES_OFFSET {
            return Err(Refusal::Malformed("APIC", "shorter than its fixed fields (ACPI 6.6 §5.2.12)"));
        }
        let mut offset = STRUCTURES_OFFSET;
        while offset < bytes.len() {
            let structure_type = bytes[offset];
            let length = read_u8(bytes, offset + 1)
                .ok_or(Refusal::Malformed("APIC", "structure header past the end (ACPI 6.6 §5.2.12)"))?
                as usize;
            if length < 2 || offset + length > bytes.len() {
                return Err(Refusal::Malformed("APIC", "structure Length outside the table (ACPI 6.6 §5.2.12)"));
            }
            if let Some((minimum, message)) = minimum_length(structure_type) {
                if length < minimum {
                    return Err(Refusal::Malformed("APIC", message));
                }
            }
            offset += length;
        }
        Ok(Madt { bytes })
    }

    /// Every structure of `structure_type`, as its bytes.
    pub fn structures(&self, structure_type: u8) -> impl Iterator<Item = &'a [u8]> + 'a {
        let bytes = self.bytes;
        let mut offset = STRUCTURES_OFFSET;
        core::iter::from_fn(move || {
            while offset < bytes.len() {
                let length = bytes[offset + 1] as usize;
                let structure = &bytes[offset..offset + length];
                offset += length;
                if structure[0] == structure_type {
                    return Some(structure);
                }
            }
            None
        })
    }

    pub fn gicc(&self) -> impl Iterator<Item = Gicc> + 'a {
        self.structures(TYPE_GICC).map(|structure| {
            let flags = read_u32(structure, 12).unwrap_or(0);
            let mpidr = read_u64(structure, 68).unwrap_or(0);
            Gicc {
                processor_uid: read_u32(structure, 8).unwrap_or(0),
                enabled: flags & (1 << 0) != 0,
                online_capable: flags & (1 << 3) != 0,
                cpu_interface_base: read_u64(structure, 32).unwrap_or(0),
                redistributor_base: read_u64(structure, 60).unwrap_or(0),
                affinity: (((mpidr >> 32) & 0xFF) as u32) << 24 | (mpidr & 0x00FF_FFFF) as u32,
            }
        })
    }

    pub fn gicd(&self) -> impl Iterator<Item = Gicd> + 'a {
        self.structures(TYPE_GICD).map(|structure| Gicd {
            base: read_u64(structure, 8).unwrap_or(0),
            version: structure[20],
        })
    }

    /// The GICR discovery ranges (`Discovery Range Base Address` at 4,
    /// `Discovery Range Length` at 12).
    pub fn gicr(&self) -> impl Iterator<Item = Region> + 'a {
        self.structures(TYPE_GICR).map(|structure| Region {
            base: read_u64(structure, 4).unwrap_or(0),
            size: read_u32(structure, 12).unwrap_or(0) as u64,
        })
    }

    pub fn msi_frames(&self) -> impl Iterator<Item = MsiFrame> + 'a {
        self.structures(TYPE_GIC_MSI_FRAME).map(|structure| MsiFrame {
            base: read_u64(structure, 8).unwrap_or(0),
            spis: if read_u32(structure, 16).unwrap_or(0) & 1 != 0 {
                Some((read_u16(structure, 22).unwrap_or(0), read_u16(structure, 20).unwrap_or(0)))
            } else {
                None
            },
        })
    }

    pub fn its(&self) -> impl Iterator<Item = Its> + 'a {
        self.structures(TYPE_GIC_ITS).map(|structure| Its {
            id: read_u32(structure, 4).unwrap_or(0),
            base: read_u64(structure, 8).unwrap_or(0),
        })
    }
}

/// The size of one GICv3 redistributor's RD_base and SGI_base frames, the
/// two the kernel uses (GIC IHI 0069, "The GIC Redistributor register
/// map": two 64 KiB frames, four with GICv4 virtual LPIs).
const REDISTRIBUTOR_FRAMES_SIZE: u64 = 2 * 0x10000;

/// A GICv3's redistributors, in whichever form the MADT gave them.
#[derive(Clone, Copy)]
pub struct Redistributors<'a> {
    madt: Madt<'a>,
    /// True: GICR structures; false: the GICC `GICR Base Address` fields.
    from_discovery_ranges: bool,
}

impl<'a> Redistributors<'a> {
    /// `None` when the MADT describes no redistributor at all.
    pub fn new(madt: Madt<'a>) -> Option<Redistributors<'a>> {
        let from_discovery_ranges = madt.gicr().next().is_some();
        let redistributors = Redistributors { madt, from_discovery_ranges };
        redistributors.iter().next().map(|_| redistributors)
    }

    /// Regions the GICv3 driver walks with `GICR_TYPER.Last`. A GICC's
    /// `GICR Base Address` is one redistributor: its region is exactly the
    /// two frames the kernel touches, so the walk reads that one
    /// `GICR_TYPER` and moves on (only enabled PEs; a disabled GICC's
    /// redistributor may be powered down, ACPI 6.6 §5.2.12.14).
    pub fn iter(&self) -> impl Iterator<Item = Region> + 'a {
        let from_discovery_ranges = self.from_discovery_ranges;
        let ranges = self.madt.gicr().filter(move |_| from_discovery_ranges);
        let per_cpu = self
            .madt
            .gicc()
            .filter(move |gicc| !from_discovery_ranges && gicc.enabled && gicc.redistributor_base != 0)
            .map(|gicc| Region { base: gicc.redistributor_base, size: REDISTRIBUTOR_FRAMES_SIZE });
        ranges.chain(per_cpu)
    }

    /// Which form the MADT used, for the boot log.
    pub fn from_discovery_ranges(&self) -> bool {
        self.from_discovery_ranges
    }
}
