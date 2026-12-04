// Host tests of the ITS command encoders (release 1.1 phase P5). The kernel
// file is included with #[path], so the code tested here is the code that
// boots. The expected words are written out by hand from the bit positions
// of the GIC Architecture Specification (IHI 0069, "ITS commands"), as
// listed in the table at the top of its_command.rs: DeviceID in DW0 [63:32],
// EventID in DW1 [31:0], pINTID in DW1 [63:32], ITT address in DW2 [51:8],
// ICID in DW2 [15:0], RDbase in DW2 [51:16], Valid in DW2 [63], Size in DW1
// [4:0].

#[path = "../../../../../kernel/src/arch/arm64/gic/its_command.rs"]
mod command;

#[test]
fn mapd_names_the_device_its_table_and_size() {
    // Device 0x0108, 16 events (4 EventID bits), ITT at 0x4_0000_1000.
    assert_eq!(command::mapd(0x0108, 4, 0x4_0000_1000, true), [0x0000_0108_0000_0008, 3, 0x8000_0004_0000_1000, 0]);
    // Unmapping clears Valid; the ITT address bits below 256 bytes are not part of the field.
    assert_eq!(command::mapd(0x0108, 1, 0x4_0000_10FF, false), [0x0000_0108_0000_0008, 0, 0x0000_0004_0000_1000, 0]);
}

#[test]
fn mapti_ties_an_event_to_an_lpi_and_a_collection() {
    assert_eq!(command::mapti(0x0108, 2, 8193, 0), [0x0000_0108_0000_000A, 0x0000_2001_0000_0002, 0, 0]);
    assert_eq!(command::mapti(0x4100, 0, 8192, 7), [0x0000_4100_0000_000A, 0x0000_2000_0000_0000, 7, 0]);
}

#[test]
fn mapc_and_sync_name_a_redistributor_by_physical_address_or_processor_number() {
    // PTA = 1: the redistributor's physical address, bits [51:16].
    let by_address = command::target_field(true, 0x080A_0000, 3);
    assert_eq!(by_address, 0x080A_0000);
    assert_eq!(command::mapc(0, by_address, true), [0x09, 0, 0x8000_0000_080A_0000, 0]);
    assert_eq!(command::sync(by_address), [0x05, 0, 0x080A_0000, 0]);
    // PTA = 0: the processor number, in the same bits.
    let by_number = command::target_field(false, 0x080A_0000, 3);
    assert_eq!(by_number, 0x3_0000);
    assert_eq!(command::mapc(5, by_number, true), [0x09, 0, 0x8000_0000_0003_0005, 0]);
    // Bits below 16 of a physical address are not part of the field.
    assert_eq!(command::target_field(true, 0x080A_1234, 0), 0x080A_0000);
    assert_eq!(command::mapc(1, 0, false), [0x09, 0, 1, 0]);
}

#[test]
fn invalidate_commands() {
    assert_eq!(command::invall(5), [0x0D, 0, 5, 0]);
    assert_eq!(command::inv(0x0108, 1), [0x0000_0108_0000_000C, 1, 0, 0]);
}
