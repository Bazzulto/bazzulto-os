// drivers/pcie/msi.rs - Program a PCIe function's MSI and MSI-X
// capabilities.
//
// A PCIe function that wants the CPU's attention does not raise a wire: it
// writes a message, a 32-bit value to an address, as an ordinary memory
// write on the bus (PCIe Base, "Message Signaled Interrupts"). Software
// tells each function which address and value to use by writing them into
// the function's MSI or MSI-X capability, found in the capability list
// (config.rs). This file knows those two layouts and nothing else: where
// the address and value come from (the interrupt controller) is
// `arch::arm64::gic::msi`, and the glue is `interrupt.rs`.
//
// Why MSI replaces the old INTx wires: a legacy interrupt is one of four
// shared lines (INTA to INTD) per slot, swizzled across bridges, so the
// kernel has to know the board's wiring (a devicetree `interrupt-map`, AML
// `_PRT`) and a handler has to ask every device on the line whether it was
// the one. A message needs no wiring, is never shared unless software wants
// that, and each vector can go to its own handler. Bazzulto uses no INTx
// (docs/releases/1.1.md, "Not in 1.1").
//
// The two capabilities, offsets from the capability header:
//
// MSI (capability ID 0x05, PCIe Base §7.7.1):
//
// | Offset | Field |
// |---|---|
// | +2 | Message Control: bit 0 MSI Enable, bits [3:1] Multiple Message Capable (log2 of the vectors it can use), bits [6:4] Multiple Message Enable (log2 of the vectors software enables), bit 7 64-bit Address Capable, bit 8 Per-Vector Masking Capable |
// | +4 | Message Address (low 32 bits) |
// | +8 | Message Address upper 32 bits, only with the 64-bit bit |
// | +8 or +12 | Message Data (16 bits): +12 with a 64-bit address, else +8 |
// | +12 or +16 | Mask Bits (32 bits, only with per-vector masking): +16 with a 64-bit address, else +12 |
//
// With Multiple Message Enable = n the function uses 2^n vectors and picks
// vector i by putting i in the low n bits of the data it writes: the data
// software programs must have those bits zero, and the interrupt controller
// must deliver `data | i` as consecutive interrupts.
//
// MSI-X (capability ID 0x11, PCIe Base §7.7.2):
//
// | Offset | Field |
// |---|---|
// | +2 | Message Control: bits [10:0] Table Size (entries minus one), bit 14 Function Mask, bit 15 MSI-X Enable |
// | +4 | Table Offset (bits [31:3]) and Table BIR (bits [2:0]): which BAR holds the table and where |
// | +8 | PBA Offset and PBA BIR: the Pending Bit Array |
//
// The MSI-X table is memory in one of the function's BARs: 16 bytes per
// vector, (address low, address high, data, vector control); bit 0 of the
// vector control masks that vector. The PBA is where the function records
// vectors that fired while masked; software here never needs to read it.
//
// The enable sequence follows PCIe Base §6.1.4 (MSI and MSI-X operation; the
// numbers of its sub-sections are not verified here) and what Linux does
// (`drivers/pci/msi/msi.c`): the function's own interrupt wire is switched
// off (Command.Interrupt Disable), bus mastering is on (an MSI is a memory
// write the function itself issues, so without Bus Master Enable it never
// arrives), vectors are programmed masked, and only then is the capability
// enabled and the vectors unmasked.
//
// Like config.rs this file uses only `core`, so the host tests
// (`bsl-tests/tests/msi.rs`) run it on a fake configuration space.

use super::config::{Capability, ConfigSpace, Function, Location};

pub const CAPABILITY_MSI: u8 = 0x05;
pub const CAPABILITY_MSIX: u8 = 0x11;

/// Command register (offset 0x04, PCIe Base §7.5.1.1.3): bit 1 Memory Space
/// Enable, bit 2 Bus Master Enable, bit 10 Interrupt Disable. The upper
/// half of the dword is Status, whose bits are write-1-to-clear: it is
/// written as 0 so nothing is cleared.
const COMMAND_OFFSET: u16 = 0x04;
const COMMAND_MEMORY_SPACE: u32 = 1 << 1;
const COMMAND_BUS_MASTER: u32 = 1 << 2;
const COMMAND_INTERRUPT_DISABLE: u32 = 1 << 10;

const MSI_CONTROL_ENABLE: u16 = 1 << 0;
const MSI_CONTROL_MULTIPLE_CAPABLE_SHIFT: u32 = 1;
const MSI_CONTROL_MULTIPLE_ENABLE_SHIFT: u32 = 4;
const MSI_CONTROL_64_BIT: u16 = 1 << 7;
const MSI_CONTROL_PER_VECTOR_MASKING: u16 = 1 << 8;

const MSIX_CONTROL_TABLE_SIZE_MASK: u16 = 0x7FF;
const MSIX_CONTROL_FUNCTION_MASK: u16 = 1 << 14;
const MSIX_CONTROL_ENABLE: u16 = 1 << 15;
const MSIX_BIR_MASK: u32 = 0x7;
const MSIX_ENTRY_BYTES: usize = 16;
const MSIX_ENTRY_ADDRESS_LOW: usize = 0;
const MSIX_ENTRY_ADDRESS_HIGH: usize = 4;
const MSIX_ENTRY_DATA: usize = 8;
const MSIX_ENTRY_VECTOR_CONTROL: usize = 12;
const MSIX_VECTOR_MASKED: u32 = 1;

/// Why a function's interrupts could not be programmed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MsiError {
    /// The function has neither the MSI nor the MSI-X capability.
    NoCapability,
    /// More vectors than the capability offers.
    TooManyVectors { available: u32 },
    /// The message address needs 64 bits and the MSI capability has 32.
    AddressTooWide,
    /// The MSI-X table BAR is not a memory BAR the kernel mapped.
    TableNotMapped,
    /// MSI cannot mask this vector (no per-vector masking).
    CannotMask,
}

/// Access to the MSI-X table in the function's BAR, 32 bits at a time.
pub trait MsixTable {
    fn read32(&self, byte_offset: usize) -> u32;
    fn write32(&self, byte_offset: usize, value: u32);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Msi {
    offset: u16,
    pub is_64bit: bool,
    pub per_vector_masking: bool,
    /// The most vectors the function can use (Multiple Message Capable).
    pub max_vectors: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Msix {
    offset: u16,
    /// Number of table entries.
    pub table_size: u32,
    /// The BAR index and the byte offset of the table in it.
    pub table_bar: u8,
    pub table_offset: u32,
    pub pba_bar: u8,
    pub pba_offset: u32,
}

fn find<C: ConfigSpace>(space: &C, function: &Function, id: u8) -> Option<Capability> {
    function.capabilities(space).find(|capability| capability.id == id)
}

fn read_control<C: ConfigSpace>(space: &C, location: Location, offset: u16) -> u16 {
    (space.read32(location.bus, location.devfn, offset) >> 16) as u16
}

/// Write Message Control: the dword's low half (ID and next pointer) is
/// read-only, so writing it back as read is harmless.
fn write_control<C: ConfigSpace>(space: &C, location: Location, offset: u16, control: u16) {
    let header = space.read32(location.bus, location.devfn, offset) & 0xFFFF;
    space.write32(location.bus, location.devfn, offset, header | (control as u32) << 16);
}

/// Switch on what an MSI needs from the function itself: memory decode (the
/// MSI-X table is in a BAR), bus mastering (the message is a write the
/// function issues) and off the legacy interrupt wire.
pub fn prepare_function<C: ConfigSpace>(space: &C, location: Location) {
    let command = space.read32(location.bus, location.devfn, COMMAND_OFFSET) & 0xFFFF;
    space.write32(
        location.bus,
        location.devfn,
        COMMAND_OFFSET,
        command | COMMAND_MEMORY_SPACE | COMMAND_BUS_MASTER | COMMAND_INTERRUPT_DISABLE,
    );
}

pub fn find_msi<C: ConfigSpace>(space: &C, function: &Function) -> Option<Msi> {
    let capability = find(space, function, CAPABILITY_MSI)?;
    let control = read_control(space, function.location, capability.offset);
    Some(Msi {
        offset: capability.offset,
        is_64bit: control & MSI_CONTROL_64_BIT != 0,
        per_vector_masking: control & MSI_CONTROL_PER_VECTOR_MASKING != 0,
        max_vectors: 1 << ((control >> MSI_CONTROL_MULTIPLE_CAPABLE_SHIFT) & 0x7),
    })
}

pub fn find_msix<C: ConfigSpace>(space: &C, function: &Function) -> Option<Msix> {
    let capability = find(space, function, CAPABILITY_MSIX)?;
    let location = function.location;
    let control = read_control(space, location, capability.offset);
    let table = space.read32(location.bus, location.devfn, capability.offset + 4);
    let pba = space.read32(location.bus, location.devfn, capability.offset + 8);
    Some(Msix {
        offset: capability.offset,
        table_size: (control & MSIX_CONTROL_TABLE_SIZE_MASK) as u32 + 1,
        table_bar: (table & MSIX_BIR_MASK) as u8,
        table_offset: table & !MSIX_BIR_MASK,
        pba_bar: (pba & MSIX_BIR_MASK) as u8,
        pba_offset: pba & !MSIX_BIR_MASK,
    })
}

impl Msi {
    fn data_offset(&self) -> u16 {
        self.offset + if self.is_64bit { 12 } else { 8 }
    }

    fn mask_offset(&self) -> u16 {
        self.offset + if self.is_64bit { 16 } else { 12 }
    }

    /// Program the message and enable `count` vectors (a power of two, at
    /// most `max_vectors`): vector `i` is written as `data + i`, so `data`
    /// has its low `log2(count)` bits clear. Every vector starts unmasked
    /// when the function can mask, and the capability is enabled last.
    pub fn enable<C: ConfigSpace>(&self, space: &C, location: Location, address: u64, data: u32, count: u32) -> Result<(), MsiError> {
        if count == 0 || count > self.max_vectors || !count.is_power_of_two() {
            return Err(MsiError::TooManyVectors { available: self.max_vectors });
        }
        if !self.is_64bit && address >> 32 != 0 {
            return Err(MsiError::AddressTooWide);
        }
        let (bus, devfn) = (location.bus, location.devfn);
        // Disabled while it is programmed.
        let mut control = read_control(space, location, self.offset) & !MSI_CONTROL_ENABLE;
        write_control(space, location, self.offset, control);
        space.write32(bus, devfn, self.offset + 4, address as u32);
        if self.is_64bit {
            space.write32(bus, devfn, self.offset + 8, (address >> 32) as u32);
        }
        // Data is 16 bits; the reserved half of the dword is written as 0.
        space.write32(bus, devfn, self.data_offset(), data & 0xFFFF);
        if self.per_vector_masking {
            space.write32(bus, devfn, self.mask_offset(), 0);
        }
        control = (control & !(0x7 << MSI_CONTROL_MULTIPLE_ENABLE_SHIFT))
            | (count.trailing_zeros() as u16) << MSI_CONTROL_MULTIPLE_ENABLE_SHIFT
            | MSI_CONTROL_ENABLE;
        write_control(space, location, self.offset, control);
        Ok(())
    }

    /// Mask or unmask vector `vector` in the function (Mask Bits).
    pub fn set_masked<C: ConfigSpace>(&self, space: &C, location: Location, vector: u32, masked: bool) -> Result<(), MsiError> {
        if !self.per_vector_masking {
            return Err(MsiError::CannotMask);
        }
        let bits = space.read32(location.bus, location.devfn, self.mask_offset());
        let bit = 1u32 << vector;
        space.write32(location.bus, location.devfn, self.mask_offset(), if masked { bits | bit } else { bits & !bit });
        Ok(())
    }
}

impl Msix {
    /// Program `messages` (address, data) into the first table entries and
    /// enable MSI-X. Entries start masked, the function is masked as a whole
    /// while the table changes, and the vectors are unmasked at the end;
    /// callers that want a vector masked mask it after.
    pub fn enable<C: ConfigSpace, T: MsixTable>(
        &self,
        space: &C,
        table: &T,
        location: Location,
        messages: &[(u64, u32)],
    ) -> Result<(), MsiError> {
        if messages.is_empty() || messages.len() as u32 > self.table_size {
            return Err(MsiError::TooManyVectors { available: self.table_size });
        }
        // Enabled with the whole function masked, so nothing fires while the
        // table is half written (PCIe Base §7.7.2, Message Control: Function Mask).
        let mut control = read_control(space, location, self.offset);
        control |= MSIX_CONTROL_ENABLE | MSIX_CONTROL_FUNCTION_MASK;
        write_control(space, location, self.offset, control);
        for (index, &(address, data)) in messages.iter().enumerate() {
            let entry = index * MSIX_ENTRY_BYTES;
            table.write32(entry + MSIX_ENTRY_VECTOR_CONTROL, MSIX_VECTOR_MASKED);
            table.write32(entry + MSIX_ENTRY_ADDRESS_LOW, address as u32);
            table.write32(entry + MSIX_ENTRY_ADDRESS_HIGH, (address >> 32) as u32);
            table.write32(entry + MSIX_ENTRY_DATA, data);
            table.write32(entry + MSIX_ENTRY_VECTOR_CONTROL, 0);
        }
        // A read of the table flushes the posted writes before the mask goes.
        let _ = table.read32(MSIX_ENTRY_VECTOR_CONTROL);
        write_control(space, location, self.offset, control & !MSIX_CONTROL_FUNCTION_MASK);
        Ok(())
    }

    /// Mask or unmask one vector in its table entry (Vector Control bit 0).
    pub fn set_masked<T: MsixTable>(&self, table: &T, vector: u32, masked: bool) {
        let offset = vector as usize * MSIX_ENTRY_BYTES + MSIX_ENTRY_VECTOR_CONTROL;
        let control = table.read32(offset);
        table.write32(offset, if masked { control | MSIX_VECTOR_MASKED } else { control & !MSIX_VECTOR_MASKED });
    }
}
