// firmware/acpi/spcr.rs - The SPCR: which UART is the console.
//
// The Serial Port Console Redirection table (signature `SPCR`, a Microsoft
// specification that ACPI reserves the signature for; BBR DEN0044 §7.3.1.8
// requires revision 2 or later when a serial console is enabled) names the
// UART the firmware itself used. Layout after the header (SPCR revision 2):
//
// | Offset | Size | Field |
// |---|---|---|
// | 36 | 1 | Interface Type (DBG2 Table 3 "Serial Port Subtypes") |
// | 37 | 3 | Reserved |
// | 40 | 12 | Base Address, a Generic Address Structure |
// | 52 | 1 | Interrupt Type: bit 3 = Arm GIC |
// | 53 | 1 | IRQ (PC-AT only) |
// | 54 | 4 | Global System Interrupt (the GIC INTID on Arm) |
// | 58 | 1 | Configured Baud Rate (0 = "as is"; never applied, baseline §7) |
// | 59 .. 79 | | parity, stop bits, flow control, terminal type, PCI location |
//
// The Generic Address Structure (ACPI 6.6 §5.2.3.2): `Address Space ID` at
// 0 (0 = system memory, 1 = system I/O), `Register Bit Width` 1, `Register
// Bit Offset` 2, `Access Size` 3 (0 undefined, 1 byte, 2 word, 3 dword,
// 4 qword), `Address` 4..12.
//
// Interface types Bazzulto drives (baseline §7, DBG2 Table 3):
//
// | Type | UART | Driver |
// |---|---|---|
// | 0x03 | Arm PL011 | `UartKind::Pl011` |
// | 0x0D | Arm SBSA Generic UART, 32-bit accesses only (deprecated) | `UartKind::Pl011` (it uses 32-bit accesses) |
// | 0x0E | Arm SBSA Generic UART | `UartKind::Pl011` (BSA Appendix B subset) |
// | 0x00 | fully 16550-compatible | `UartKind::Ns16550` |
// | 0x01 | 16550 subset (DBGP revision 1) | `UartKind::Ns16550` |
// | 0x12 | 16550-compatible, parameters in the GAS | `UartKind::Ns16550` |
//
// A 16550's registers are `Access Size` bytes wide and that many bytes
// apart (register `n` at `n * width`), the convention Linux's SPCR console
// also follows (`drivers/acpi/spcr.c` picks `mmio`, `mmio16` or `mmio32`);
// an undefined access size means byte registers. The table gives no size
// for the register block, so the kernel maps the PL011's 4 KiB register
// map (PL011 TRM DDI 0183, "Summary of registers": offsets up to 0xFFC) or
// the 16550's eight registers.
//
// SPCR gives no trigger for its interrupt. The PL011's UARTINTR and the
// 16550's INTR are level outputs, held while a condition is pending
// (PL011 TRM DDI 0183, "Interrupts"), so the interrupt is level-triggered.

use super::description::{ConsoleUart, Interrupt, Region, Trigger, UartKind};
use super::tables::{read_u32, read_u64, read_u8, Table};

/// What the SPCR says about the console.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Console {
    /// No SPCR, or one whose base address is 0 (no console redirection).
    None,
    Uart(ConsoleUart),
    /// An interface type the kernel has no driver for, such as 0x10, the
    /// BCM2835 mini UART: `[console] SPCR interface type 0x<t> not
    /// supported: no serial console (BSA DEN0094 RB_PER_05)`.
    UnsupportedInterface(u8),
    /// A table the kernel cannot use, with the reason:
    /// `[console] SPCR <reason>: no serial console`.
    Unusable(&'static str),
}

/// SPCR revision 2 ends at byte 80 (`PCI Segment` and its reserved bytes).
const REVISION_2_LENGTH: usize = 80;
const INTERFACE_TYPE_OFFSET: usize = 36;
const BASE_ADDRESS_OFFSET: usize = 40;
const INTERRUPT_TYPE_OFFSET: usize = 52;
const GLOBAL_SYSTEM_INTERRUPT_OFFSET: usize = 54;
/// Interrupt Type bit 3: the Global System Interrupt is an Arm GIC INTID.
const INTERRUPT_TYPE_ARM_GIC: u8 = 1 << 3;
/// GAS `Address Space ID` 0: system memory (ACPI 6.6 §5.2.3.2).
const ADDRESS_SPACE_SYSTEM_MEMORY: u8 = 0;
/// The PL011 register map (PL011 TRM DDI 0183).
const PL011_REGISTER_MAP_SIZE: u64 = 0x1000;
/// A 16550 has eight registers.
const NS16550_REGISTER_COUNT: u64 = 8;

pub fn parse(table: Table) -> Console {
    if table.revision() < 2 {
        return Console::Unusable("revision before 2 (BBR DEN0044 §7.3.1.8)");
    }
    if table.bytes.len() < REVISION_2_LENGTH {
        return Console::Unusable("shorter than revision 2's 80 bytes (BBR DEN0044 §7.3.1.8)");
    }
    let bytes = table.bytes;
    let interface_type = bytes[INTERFACE_TYPE_OFFSET];
    let address_space = bytes[BASE_ADDRESS_OFFSET];
    let access_size = bytes[BASE_ADDRESS_OFFSET + 3];
    let address = read_u64(bytes, BASE_ADDRESS_OFFSET + 4).unwrap_or(0);
    if address == 0 {
        return Console::None;
    }
    if address_space != ADDRESS_SPACE_SYSTEM_MEMORY {
        return Console::Unusable("base address not in system memory (ACPI 6.6 §5.2.3.2)");
    }
    let (kind, size) = match interface_type {
        0x03 | 0x0D | 0x0E => (UartKind::Pl011, PL011_REGISTER_MAP_SIZE),
        0x00 | 0x01 | 0x12 => {
            let (reg_shift, reg_io_width) = match access_size {
                0 | 1 => (0, 1),
                2 => (1, 2),
                3 => (2, 4),
                _ => return Console::Unusable("16550 access size not 1, 2 or 4 bytes (ACPI 6.6 §5.2.3.2)"),
            };
            (UartKind::Ns16550 { reg_shift, reg_io_width }, NS16550_REGISTER_COUNT << reg_shift)
        }
        other => return Console::UnsupportedInterface(other),
    };
    // The interrupt, when it is a GIC SPI (BSA DEN0094 RB_PER_06); without
    // one the UART is polled (SPCR revision 4 allows Interrupt Type 0).
    let interrupt_type = read_u8(bytes, INTERRUPT_TYPE_OFFSET).unwrap_or(0);
    let gsiv = read_u32(bytes, GLOBAL_SYSTEM_INTERRUPT_OFFSET).unwrap_or(0);
    let interrupt = (interrupt_type & INTERRUPT_TYPE_ARM_GIC != 0 && (32..1020).contains(&gsiv))
        .then_some(Interrupt { intid: gsiv, trigger: Trigger::Level });
    Console::Uart(ConsoleUart { kind, registers: Region { base: address, size }, interrupt })
}
