// arch/arm64/gic/its_command.rs - The ITS command encodings.
//
// Software drives an ITS (GICv3 Interrupt Translation Service) by writing
// 32-byte commands into a ring in memory, the command queue (IHI 0069,
// "ITS commands"). A command is four 64-bit doublewords; doubleword 0 bits
// [7:0] hold the command number, and each command puts its parameters at
// fixed bit positions of doublewords 0 to 2 (doubleword 3 is reserved).
//
// The six commands the kernel sends, and what each does to the ITS tables
// (`its.rs` explains the tables):
//
// | Command | Number | DW0 | DW1 | DW2 | Effect |
// |---|---|---|---|---|---|
// | MAPD | 0x08 | DeviceID [63:32] | Size [4:0] | ITT address [51:8], Valid [63] | the device table entry for DeviceID points at its interrupt translation table (ITT) of 2^(Size+1) events, or is cleared |
// | MAPC | 0x09 | - | - | ICID [15:0], RDbase [51:16], Valid [63] | the collection table entry ICID names the redistributor that receives its interrupts |
// | MAPTI | 0x0A | DeviceID [63:32] | EventID [31:0], pINTID [63:32] | ICID [15:0] | the ITT entry for EventID of that device: deliver LPI pINTID to collection ICID |
// | INVALL | 0x0D | - | - | ICID [15:0] | re-read the LPI configuration of every LPI of the collection |
// | INV | 0x0C | DeviceID [63:32] | EventID [31:0] | - | re-read the LPI configuration of one event's LPI |
// | SYNC | 0x05 | - | - | RDbase [51:16] | the effects of earlier commands for that redistributor are visible once CREADR passes it |
//
// The bit positions are the architecture's (IHI 0069 command descriptions);
// they match the encoders in Linux `drivers/irqchip/irq-gic-v3-its.c`
// (`its_encode_*`), which the host tests compare against hand-written
// values. Like the firmware readers this file uses only `core`, so the
// host tests (`bsl-tests/tests/its.rs`) run the encoders that boot.

/// One command: four little-endian doublewords.
pub type Command = [u64; 4];

const MAPD: u64 = 0x08;
const MAPC: u64 = 0x09;
const MAPTI: u64 = 0x0A;
const INV: u64 = 0x0C;
const INVALL: u64 = 0x0D;
const SYNC: u64 = 0x05;

/// The ITT address is bits [51:8] of its physical address (256-byte
/// aligned); the redistributor target (RDbase) is bits [51:16].
const ITT_ADDRESS_MASK: u64 = 0x000F_FFFF_FFFF_FF00;
const TARGET_MASK: u64 = 0x000F_FFFF_FFFF_0000;
const VALID: u64 = 1 << 63;

/// MAPD: map `device_id` to the ITT at physical `itt_address`, which holds
/// `2^event_id_bits` events, or unmap it when `valid` is false.
pub fn mapd(device_id: u32, event_id_bits: u32, itt_address: u64, valid: bool) -> Command {
    // Size is the number of EventID bits minus one.
    [MAPD | (device_id as u64) << 32, (event_id_bits as u64 - 1) & 0x1F, (itt_address & ITT_ADDRESS_MASK) | if valid { VALID } else { 0 }, 0]
}

/// MAPC: collection `collection` is served by the redistributor `target`
/// (a physical address or a processor number already shifted into bits
/// [51:16] by `target_field`).
pub fn mapc(collection: u16, target: u64, valid: bool) -> Command {
    [MAPC, 0, (collection as u64) | (target & TARGET_MASK) | if valid { VALID } else { 0 }, 0]
}

/// MAPTI: event `event_id` of `device_id` raises LPI `interrupt_id` on
/// `collection`.
pub fn mapti(device_id: u32, event_id: u32, interrupt_id: u32, collection: u16) -> Command {
    [MAPTI | (device_id as u64) << 32, event_id as u64 | (interrupt_id as u64) << 32, collection as u64, 0]
}

pub fn invall(collection: u16) -> Command {
    [INVALL, 0, collection as u64, 0]
}

pub fn inv(device_id: u32, event_id: u32) -> Command {
    [INV | (device_id as u64) << 32, event_id as u64, 0, 0]
}

pub fn sync(target: u64) -> Command {
    [SYNC, 0, target & TARGET_MASK, 0]
}

/// The RDbase field value for a redistributor, given how the ITS names it:
/// GITS_TYPER.PTA = 1 means the redistributor's physical address (a 64 KiB
/// aligned address, so its bits [15:0] are 0), PTA = 0 its processor
/// number, which goes in the same bits [51:16] (`value << 16`).
pub fn target_field(pta: bool, physical_base: u64, processor_number: u32) -> u64 {
    if pta { physical_base & TARGET_MASK } else { (processor_number as u64) << 16 }
}
