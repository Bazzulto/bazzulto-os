// firmware/acpi/tables.rs - The ACPI table directory: RSDP, XSDT, headers.
//
// ACPI hands the OS a tree of tables in memory (ACPI 6.6 §5.2):
//
// ```mermaid
// flowchart LR
//     L["Limine RSDP response"] --> R["RSDP (§5.2.5): 'RSD PTR ', XsdtAddress"]
//     R --> X["XSDT (§5.2.8): header + 64-bit table addresses"]
//     X --> F["FACP: the FADT"]
//     X --> M["APIC: the MADT"]
//     X --> G["GTDT"]
//     X --> S["SPCR"]
//     X --> O["... (DSDT AML, MCFG, IORT, PPTT: not read here)"]
// ```
//
// Every table but the RSDP starts with the same 36-byte System Description
// Table header (ACPI 6.6 §5.2.6):
//
// | Offset | Size | Field |
// |---|---|---|
// | 0 | 4 | Signature, four ASCII characters (`FACP`, `APIC`, ...) |
// | 4 | 4 | Length of the whole table in bytes, header included |
// | 8 | 1 | Revision of the table's own layout |
// | 9 | 1 | Checksum: all `Length` bytes sum to 0 modulo 256 |
// | 10 | 6 | OEMID |
// | 16 | 8 | OEM Table ID |
// | 24 | 4 | OEM Revision |
// | 28 | 4 | Creator ID |
// | 32 | 4 | Creator Revision |
//
// All fields are little-endian (ACPI 6.6 §5.2: "All numeric values in ACPI
// tables are little-endian") and need not be aligned, so they are read byte
// by byte (`read_u16`, `read_u32`, `read_u64`).
//
// The tables live in physical memory. This file never makes a pointer: the
// caller passes `map`, which turns a physical range into a byte slice or
// says it is not ACPI memory. The kernel's `map` checks the range against
// the Limine memory map and reads it through the HHDM; the host tests'
// `map` reads a buffer. So a wrong address in a table is a refusal, never a
// fault, and the same code runs in both places.

/// Why the ACPI tables cannot boot the kernel. `platform::discover` prints
/// each with the message form of docs/specs/arm-platform-baseline.md §13.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// `[acpi] refused: no <SIG> table (BBR DEN0044 §7.3.1)`.
    MissingTable(&'static str),
    /// `[acpi] refused: <SIG> checksum invalid (ACPI 6.6 §5.2)`.
    Checksum(&'static str),
    /// `[acpi] refused: <SIG> <what is wrong> (<citation>)`.
    Malformed(&'static str, &'static str),
    /// `[platform] refused: no GIC distributor described (BSA DEN0094 RB_GIC_01)`.
    NoGic,
    /// `[platform] refused: GIC version <n> not supported (BSA DEN0094 RB_GIC_01)`.
    GicVersion(u8),
    /// `[platform] refused: boot CPU MPIDR <x> is not in the firmware CPU list (BBR DEN0044 §5)`.
    BootCpuNotListed(u32),
}

/// Size of the System Description Table header (ACPI 6.6 §5.2.6).
pub const HEADER_LENGTH: usize = 36;

/// Read a little-endian unsigned integer of `N` bytes at `offset`.
fn read_le<const N: usize>(bytes: &[u8], offset: usize) -> Option<u64> {
    let field = bytes.get(offset..offset.checked_add(N)?)?;
    Some(field.iter().rev().fold(0u64, |value, &byte| (value << 8) | byte as u64))
}

pub fn read_u8(bytes: &[u8], offset: usize) -> Option<u8> {
    bytes.get(offset).copied()
}

pub fn read_u16(bytes: &[u8], offset: usize) -> Option<u16> {
    read_le::<2>(bytes, offset).map(|value| value as u16)
}

pub fn read_u32(bytes: &[u8], offset: usize) -> Option<u32> {
    read_le::<4>(bytes, offset).map(|value| value as u32)
}

pub fn read_u64(bytes: &[u8], offset: usize) -> Option<u64> {
    read_le::<8>(bytes, offset)
}

/// True when `bytes` sum to 0 modulo 256, the rule of every ACPI checksum
/// (ACPI 6.6 §5.2.5.3 for the RSDP, §5.2.6 for every other table).
pub fn checksum_is_valid(bytes: &[u8]) -> bool {
    bytes.iter().fold(0u8, |sum, &byte| sum.wrapping_add(byte)) == 0
}

/// One table whose header has been checked: its signature, a `Length` of
/// at least the header that fits in `bytes`. `bytes` is exactly `Length`
/// long, so a field past the end reads as `None`, never as another table.
#[derive(Clone, Copy)]
pub struct Table<'a> {
    pub bytes: &'a [u8],
}

impl<'a> Table<'a> {
    /// Check the header of `bytes` against `signature` and cut `bytes` to
    /// the table's `Length`. The checksum is a separate step
    /// (`verify_checksum`) because the Raspberry Pi 4 fixtures are templates
    /// whose checksums the firmware computes only at install time.
    pub fn new(bytes: &'a [u8], signature: &'static str) -> Result<Table<'a>, Refusal> {
        if bytes.get(0..4) != Some(signature.as_bytes()) {
            return Err(Refusal::Malformed(signature, "signature does not match (ACPI 6.6 §5.2.6)"));
        }
        let length = read_u32(bytes, 4).ok_or(Refusal::Malformed(signature, "header truncated (ACPI 6.6 §5.2.6)"))?
            as usize;
        if length < HEADER_LENGTH || length > bytes.len() {
            return Err(Refusal::Malformed(signature, "Length outside the table (ACPI 6.6 §5.2.6)"));
        }
        Ok(Table { bytes: &bytes[..length] })
    }

    /// The table checksum (ACPI 6.6 §5.2.6 `Checksum`).
    pub fn verify_checksum(self, signature: &'static str) -> Result<Table<'a>, Refusal> {
        if checksum_is_valid(self.bytes) { Ok(self) } else { Err(Refusal::Checksum(signature)) }
    }

    /// Header `Revision` (offset 8).
    pub fn revision(&self) -> u8 {
        self.bytes[8]
    }

    /// Header `OEMID` (offset 10, six ASCII characters).
    pub fn oem_id(&self) -> [u8; 6] {
        let mut oem_id = [0u8; 6];
        oem_id.copy_from_slice(&self.bytes[10..16]);
        oem_id
    }
}

// ---------------------------------------------------------------------------
// RSDP and XSDT
// ---------------------------------------------------------------------------

/// The RSDP signature (ACPI 6.6 §5.2.5.3): "RSD PTR ", with the
/// trailing space.
const RSDP_SIGNATURE: &[u8; 8] = b"RSD PTR ";
/// The ACPI 1.0 part of the RSDP, covered by `Checksum` (offset 8).
const RSDP_V1_LENGTH: usize = 20;
/// The ACPI 2.0 and later RSDP, covered by `Extended Checksum` (offset 32).
pub const RSDP_LENGTH: usize = 36;

/// Check the RSDP at physical `rsdp_address` and return the physical
/// address of the XSDT.
///
/// RSDP layout (ACPI 6.6 §5.2.5.3): Signature [0..8], Checksum
/// [8] over bytes 0..20, OEMID [9..15], Revision [15] (0 = ACPI 1.0 with an
/// RSDT only, 2 = ACPI 2.0 and later), RsdtAddress [16..20], Length
/// [20..24], XsdtAddress [24..32], Extended Checksum [32] over `Length`
/// bytes. BBR DEN0044 §7.3.1.1 requires revision 2 and a valid XSDT; the
/// 32-bit RSDT is never read.
pub fn xsdt_address<'a>(map: &impl Fn(u64, usize) -> Option<&'a [u8]>, rsdp_address: u64) -> Result<u64, Refusal> {
    let rsdp = map(rsdp_address, RSDP_V1_LENGTH)
        .ok_or(Refusal::Malformed("RSDP", "not in the firmware's ACPI memory (Limine base revision 4)"))?;
    if rsdp.get(0..8) != Some(&RSDP_SIGNATURE[..]) {
        return Err(Refusal::Malformed("RSDP", "signature is not \"RSD PTR \" (ACPI 6.6 §5.2.5.3)"));
    }
    if !checksum_is_valid(rsdp) {
        return Err(Refusal::Checksum("RSDP"));
    }
    if rsdp[15] < 2 {
        return Err(Refusal::Malformed("RSDP", "revision before ACPI 2.0, no XSDT (BBR DEN0044 §7.3.1.1)"));
    }
    let rsdp = map(rsdp_address, RSDP_LENGTH)
        .ok_or(Refusal::Malformed("RSDP", "not in the firmware's ACPI memory (Limine base revision 4)"))?;
    let length = read_u32(rsdp, 20).unwrap_or(0) as usize;
    if length < RSDP_LENGTH {
        return Err(Refusal::Malformed("RSDP", "Length shorter than an ACPI 2.0 RSDP (ACPI 6.6 §5.2.5.3)"));
    }
    let rsdp = map(rsdp_address, length)
        .ok_or(Refusal::Malformed("RSDP", "not in the firmware's ACPI memory (Limine base revision 4)"))?;
    if !checksum_is_valid(rsdp) {
        return Err(Refusal::Checksum("RSDP"));
    }
    match read_u64(rsdp, 24) {
        Some(0) | None => Err(Refusal::Malformed("RSDP", "XsdtAddress is 0 (BBR DEN0044 §7.3.1.1)")),
        Some(address) => Ok(address),
    }
}

/// Map the whole table at physical `address`: its header first, to learn
/// `Length`, then all of it.
pub fn map_table<'a>(
    map: &impl Fn(u64, usize) -> Option<&'a [u8]>,
    address: u64,
    signature: &'static str,
) -> Result<Table<'a>, Refusal> {
    let outside = Refusal::Malformed(signature, "not in the firmware's ACPI memory (Limine base revision 4)");
    let header = map(address, HEADER_LENGTH).ok_or(outside)?;
    let length = read_u32(header, 4).unwrap_or(0) as usize;
    if length < HEADER_LENGTH {
        return Err(Refusal::Malformed(signature, "Length outside the table (ACPI 6.6 §5.2.6)"));
    }
    Table::new(map(address, length).ok_or(outside)?, signature)
}

/// The XSDT (ACPI 6.6 §5.2.8): the header, then `Entry` [36..],
/// one 64-bit physical address per table.
#[derive(Clone, Copy)]
pub struct Xsdt<'a> {
    table: Table<'a>,
}

impl<'a> Xsdt<'a> {
    /// Map and check the XSDT, checksum included (BBR DEN0044 §7.3.1.2).
    pub fn new(map: &impl Fn(u64, usize) -> Option<&'a [u8]>, address: u64) -> Result<Xsdt<'a>, Refusal> {
        let table = map_table(map, address, "XSDT")?.verify_checksum("XSDT")?;
        if (table.bytes.len() - HEADER_LENGTH) % 8 != 0 {
            return Err(Refusal::Malformed("XSDT", "Length is not the header plus 8-byte entries (ACPI 6.6 §5.2.8)"));
        }
        Ok(Xsdt { table })
    }

    pub fn oem_id(&self) -> [u8; 6] {
        self.table.oem_id()
    }

    /// The physical address of every table the XSDT lists.
    pub fn entries(&self) -> impl Iterator<Item = u64> + 'a {
        let bytes = self.table.bytes;
        (HEADER_LENGTH..bytes.len()).step_by(8).filter_map(move |offset| read_u64(bytes, offset))
    }

    /// The first table with `signature`, its checksum checked; `None` when
    /// the XSDT lists none. A listed table that cannot be mapped, or whose
    /// header or checksum is wrong, is a refusal: the firmware promised it.
    pub fn find(
        &self,
        map: &impl Fn(u64, usize) -> Option<&'a [u8]>,
        signature: &'static str,
    ) -> Result<Option<Table<'a>>, Refusal> {
        for address in self.entries() {
            let header = map(address, HEADER_LENGTH)
                .ok_or(Refusal::Malformed("XSDT", "entry not in the firmware's ACPI memory (Limine base revision 4)"))?;
            if header.get(0..4) == Some(signature.as_bytes()) {
                return map_table(map, address, signature)?.verify_checksum(signature).map(Some);
            }
        }
        Ok(None)
    }

    /// `find`, for a table BBR requires: absent is a refusal
    /// (`[acpi] refused: no <SIG> table (BBR DEN0044 §7.3.1)`).
    pub fn require(
        &self,
        map: &impl Fn(u64, usize) -> Option<&'a [u8]>,
        signature: &'static str,
    ) -> Result<Table<'a>, Refusal> {
        self.find(map, signature)?.ok_or(Refusal::MissingTable(signature))
    }
}
