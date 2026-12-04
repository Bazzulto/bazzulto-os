#![allow(dead_code)] // the kernel uses parts of format.rs these tests do not.

// Host tests of the NVMe wire formats (release 1.1 phase P7): CAP decoding
// and the memory page size choice, the command encodings, completion
// decoding, IDENTIFY parsing and LBA format selection (decision D12), and
// PRP construction. The kernel file is included with #[path], so the code
// tested here is the code that boots. Field positions are those of NVM
// Express Base Specification 2.0c, cited in format.rs.

#[path = "../../../../../kernel/src/drivers/nvme/format.rs"]
mod format;

use format::*;

/// CAP built field by field, so a test names what it sets.
fn cap(mqes: u64, cqr: bool, timeout: u64, dstrd: u64, css: u64, mpsmin: u64, mpsmax: u64) -> u64 {
    mqes | (cqr as u64) << 16 | timeout << 24 | dstrd << 32 | css << 37 | mpsmin << 48 | mpsmax << 52
}

#[test]
fn cap_fields_are_decoded() {
    let capabilities = Capabilities::from_register(cap(1023, true, 20, 2, 0x01, 0, 4));
    assert_eq!(capabilities.max_queue_entries, 1024);
    assert!(capabilities.contiguous_queues_required);
    assert_eq!(capabilities.ready_timeout_ms, 10_000);
    assert_eq!(capabilities.doorbell_stride, 16);
    assert!(capabilities.supports_nvm_command_set());
    assert_eq!(capabilities.page_size_min(), 4096);
    assert_eq!(capabilities.page_size_max_field, 4);
}

#[test]
fn the_minimum_queue_has_two_entries() {
    assert_eq!(Capabilities::from_register(cap(1, false, 0, 0, 1, 0, 0)).max_queue_entries, 2);
}

#[test]
fn a_controller_without_the_nvm_command_set_is_noticed() {
    // CAP.CSS bit 7 only: admin command set only (Base Figure 36).
    assert!(!Capabilities::from_register(cap(63, false, 1, 0, 0x80, 0, 0)).supports_nvm_command_set());
}

#[test]
fn the_page_size_is_the_controllers_minimum_not_an_assumed_4k() {
    let default = Capabilities::from_register(cap(63, false, 1, 0, 1, 0, 0));
    assert_eq!(choose_page_size(&default), Ok((0, 4096)));
    let sixteen_k = Capabilities::from_register(cap(63, false, 1, 0, 1, 2, 4));
    assert_eq!(choose_page_size(&sixteen_k), Ok((2, 16384)));
}

#[test]
fn a_page_size_range_that_is_empty_or_too_large_is_refused() {
    let backwards = Capabilities::from_register(cap(63, false, 1, 0, 1, 3, 1));
    assert_eq!(choose_page_size(&backwards), Err(Refusal::PageSizeRange));
    // MPSMIN 5 is 128 KiB, above what this driver allocates per queue.
    let huge = Capabilities::from_register(cap(63, false, 1, 0, 1, 5, 6));
    assert_eq!(choose_page_size(&huge), Err(Refusal::PageSizeTooLarge));
}

#[test]
fn cc_enable_carries_page_size_command_set_and_entry_sizes() {
    let value = enable_value(2);
    assert_eq!(value & 1, 1, "EN");
    assert_eq!(value >> 7 & 0xF, 2, "MPS");
    assert_eq!(value >> 4 & 0x7, 0, "CSS: NVM command set");
    assert_eq!(value >> 11 & 0x7, 0, "AMS: round robin");
    assert_eq!(value >> 16 & 0xF, 6, "IOSQES: 64 bytes");
    assert_eq!(value >> 20 & 0xF, 4, "IOCQES: 16 bytes");
}

#[test]
fn aqa_is_zero_based_in_both_halves() {
    assert_eq!(admin_queue_attributes(16), 15 << 16 | 15);
}

#[test]
fn doorbells_follow_the_stride() {
    assert_eq!(submission_doorbell(0, 4), 0x1000);
    assert_eq!(completion_doorbell(0, 4), 0x1004);
    assert_eq!(submission_doorbell(1, 4), 0x1008);
    assert_eq!(completion_doorbell(1, 4), 0x100C);
    assert_eq!(submission_doorbell(1, 16), 0x1020);
    assert_eq!(completion_doorbell(1, 16), 0x1030);
}

#[test]
fn mdts_is_in_units_of_the_minimum_page_size() {
    let default = Capabilities::from_register(cap(63, false, 1, 0, 1, 0, 0));
    assert_eq!(max_transfer_bytes(0, &default), None);
    assert_eq!(max_transfer_bytes(5, &default), Some(128 * 1024));
    let sixteen_k = Capabilities::from_register(cap(63, false, 1, 0, 1, 2, 4));
    assert_eq!(max_transfer_bytes(1, &sixteen_k), Some(32 * 1024));
    // An absurd value does not overflow.
    assert!(max_transfer_bytes(255, &default).unwrap() >= 1 << 40);
}

#[test]
fn a_command_puts_every_field_where_the_specification_says() {
    let dwords = command(0x02, 0xBEEF, 7, 0x1122_3344_5566_7788, 0x99AA_BBCC_DDEE_FF00, [1, 2, 3, 4, 5, 6]);
    assert_eq!(dwords[0], 0xBEEF_0002, "CDW0: CID 31:16, PSDT 00b, opcode 7:0");
    assert_eq!(dwords[1], 7, "NSID");
    assert_eq!((dwords[6], dwords[7]), (0x5566_7788, 0x1122_3344), "PRP1 bytes 31:24");
    assert_eq!((dwords[8], dwords[9]), (0xDDEE_FF00, 0x99AA_BBCC), "PRP2 bytes 39:32");
    assert_eq!(&dwords[10..16], &[1, 2, 3, 4, 5, 6], "CDW10 to CDW15");
    assert_eq!((dwords[2], dwords[3], dwords[4], dwords[5]), (0, 0, 0, 0));
}

#[test]
fn identify_names_its_structure_in_cdw10() {
    let dwords = identify(3, CNS_ACTIVE_NAMESPACES, 0, 0x4000);
    assert_eq!(dwords[0] & 0xFF, 0x06);
    assert_eq!(dwords[10], 2);
    assert_eq!((dwords[6], dwords[7]), (0x4000, 0));
}

#[test]
fn create_queue_commands_carry_size_id_vector_and_contiguity() {
    let completion = create_io_completion_queue(4, 1, 16, 0, 0x8000);
    assert_eq!(completion[0] & 0xFF, 0x05);
    assert_eq!(completion[10], 15 << 16 | 1, "QSIZE 0's based, QID");
    assert_eq!(completion[11], 0b11, "IV 0, IEN, PC");
    assert_eq!(completion[6], 0x8000);
    let submission = create_io_submission_queue(5, 1, 16, 1, 0x9000);
    assert_eq!(submission[0] & 0xFF, 0x01);
    assert_eq!(submission[10], 15 << 16 | 1);
    assert_eq!(submission[11], 1 << 16 | 1, "CQID 1, PC");
}

#[test]
fn read_and_write_encode_lba_and_zero_based_block_count() {
    let dwords = read_write(IO_READ, 9, 1, 0x1_0000_0002, 8, 0x5000, 0);
    assert_eq!(dwords[0] & 0xFF, 0x02);
    assert_eq!((dwords[10], dwords[11]), (2, 1), "SLBA low and high");
    assert_eq!(dwords[12], 7, "NLB is 0's based");
    assert_eq!(read_write(IO_WRITE, 9, 1, 0, 1, 0, 0)[0] & 0xFF, 0x01);
    assert_eq!(flush(2, 1)[0] & 0xFF, 0x00);
}

#[test]
fn a_completion_is_decoded_from_dword_3() {
    // CID 0x1234, phase 1, status code type 0 code 0.
    let done = Completion::from_dwords([0xCAFE, 0, 0x0001_0005, 1 << 16 | 0x1234]);
    assert_eq!(done.result, 0xCAFE);
    assert_eq!(done.identifier, 0x1234);
    assert!(done.phase);
    assert!(done.succeeded());
    // Phase 0, status code type 1 (command specific), code 2, DNR set.
    let failed = Completion::from_dwords([0, 0, 0, (1 << 31) | (1 << 25) | (2 << 17) | 7]);
    assert!(!failed.phase);
    assert!(!failed.succeeded());
    assert_eq!(failed.code(), (1, 2));
}

fn identify_controller(mdts: u8, sqes: u8, cqes: u8, vwc: u8) -> Vec<u8> {
    let mut bytes = vec![0u8; IDENTIFY_BYTES];
    bytes[77] = mdts;
    bytes[512] = sqes;
    bytes[513] = cqes;
    bytes[525] = vwc;
    bytes
}

#[test]
fn identify_controller_fields_are_read_at_their_offsets() {
    let identity = ControllerIdentity::parse(&identify_controller(5, 0x66, 0x44, 1));
    assert_eq!(identity.mdts, 5);
    assert!(identity.volatile_write_cache);
    assert_eq!(identity.check_entry_sizes(), Ok(()));
    assert!(!ControllerIdentity::parse(&identify_controller(0, 0x66, 0x44, 0)).volatile_write_cache);
}

#[test]
fn entry_sizes_must_include_64_and_16_bytes() {
    // Required 6, maximum 6: fine. Required 7: the controller insists on
    // 128-byte entries. Maximum 5: it cannot take 64.
    assert_eq!(ControllerIdentity::parse(&identify_controller(0, 0x77, 0x44, 0)).check_entry_sizes(), Err(Refusal::EntrySizes));
    assert_eq!(ControllerIdentity::parse(&identify_controller(0, 0x55, 0x44, 0)).check_entry_sizes(), Err(Refusal::EntrySizes));
    assert_eq!(ControllerIdentity::parse(&identify_controller(0, 0x66, 0x55, 0)).check_entry_sizes(), Err(Refusal::EntrySizes));
}

#[test]
fn the_active_namespace_list_gives_the_first_id() {
    let mut list = vec![0u8; IDENTIFY_BYTES];
    assert_eq!(first_active_namespace(&list), None);
    list[0..4].copy_from_slice(&3u32.to_le_bytes());
    list[4..8].copy_from_slice(&9u32.to_le_bytes());
    assert_eq!(first_active_namespace(&list), Some(3));
}

/// An Identify Namespace buffer with the LBA formats given as
/// `(metadata bytes, log2 data size)`, the one in use chosen by `flbas`.
fn namespace(blocks: u64, formats: &[(u16, u8)], flbas: u8, dps: u8) -> Vec<u8> {
    let mut bytes = vec![0u8; IDENTIFY_BYTES];
    bytes[0..8].copy_from_slice(&blocks.to_le_bytes());
    bytes[25] = formats.len() as u8 - 1;
    bytes[26] = flbas;
    bytes[29] = dps;
    for (index, (metadata, log2)) in formats.iter().enumerate() {
        let entry = *metadata as u32 | (*log2 as u32) << 16;
        bytes[128 + 4 * index..132 + 4 * index].copy_from_slice(&entry.to_le_bytes());
    }
    bytes
}

#[test]
fn every_power_of_two_block_from_512_to_4096_is_accepted() {
    for log2 in 9..=12u8 {
        let format = select_format(&namespace(1000, &[(0, log2)], 0, 0)).unwrap();
        assert_eq!(format.block_size(), 1 << log2);
        assert_eq!(format.blocks, 1000);
    }
}

#[test]
fn the_format_in_use_is_the_one_flbas_names() {
    // The namespace is formatted with the third of four formats (index 2).
    let bytes = namespace(64, &[(0, 9), (8, 9), (0, 12), (0, 13)], 2, 0);
    assert_eq!(select_format(&bytes).unwrap().block_size(), 4096);
    // The upper two index bits live in FLBAS bits 6:5.
    let mut many: Vec<(u16, u8)> = vec![(0, 9); 20];
    many[17] = (0, 12);
    assert_eq!(select_format(&namespace(64, &many, 1 | 1 << 5, 0)).unwrap().block_size(), 4096);
}

#[test]
fn block_sizes_outside_d12_are_refused() {
    for log2 in [0u8, 8, 13, 16, 31, 32, 255] {
        assert_eq!(select_format(&namespace(64, &[(0, log2)], 0, 0)), Err(Refusal::UnsupportedBlockSize(log2 as u32)));
    }
}

#[test]
fn metadata_and_protection_information_are_refused() {
    assert_eq!(select_format(&namespace(64, &[(8, 9)], 0, 0)), Err(Refusal::Metadata));
    assert_eq!(select_format(&namespace(64, &[(0, 9)], 0, 1)), Err(Refusal::ProtectionInformation));
}

#[test]
fn an_empty_namespace_or_a_bad_format_index_is_refused() {
    assert_eq!(select_format(&namespace(0, &[(0, 9)], 0, 0)), Err(Refusal::NamespaceEmpty));
    assert_eq!(select_format(&namespace(64, &[(0, 9)], 1, 0)), Err(Refusal::BadFormatIndex));
}

fn lists(address: u64, length: usize, page: usize) -> (Result<Prps, Refusal>, Vec<u64>) {
    let mut list = vec![0u64; 64];
    let prps = build_prps(address, length, page, 0x7000_0000, &mut list);
    (prps, list)
}

#[test]
fn one_page_needs_prp1_only() {
    let (prps, _) = lists(0x4000, 4096, 4096);
    assert_eq!(prps, Ok(Prps { prp1: 0x4000, prp2: 0, list_entries: 0 }));
    let (prps, _) = lists(0x4000, 512, 4096);
    assert_eq!(prps, Ok(Prps { prp1: 0x4000, prp2: 0, list_entries: 0 }));
}

#[test]
fn two_pages_put_the_second_in_prp2() {
    let (prps, _) = lists(0x4000, 8192, 4096);
    assert_eq!(prps, Ok(Prps { prp1: 0x4000, prp2: 0x5000, list_entries: 0 }));
}

#[test]
fn more_pages_use_a_list_of_the_pages_after_the_first() {
    let (prps, list) = lists(0x4000, 5 * 4096, 4096);
    assert_eq!(prps, Ok(Prps { prp1: 0x4000, prp2: 0x7000_0000, list_entries: 4 }));
    assert_eq!(&list[..5], &[0x5000, 0x6000, 0x7000, 0x8000, 0]);
}

#[test]
fn an_offset_first_page_counts_only_its_tail() {
    // 0x4800 leaves 0x800 bytes in the first page; 0x800 + 4096 ends in the
    // second page, so PRP2 is the next page boundary.
    let (prps, _) = lists(0x4800, 0x800 + 4096, 4096);
    assert_eq!(prps, Ok(Prps { prp1: 0x4800, prp2: 0x5000, list_entries: 0 }));
    // One byte more reaches a third page: a list of two.
    let (prps, list) = lists(0x4800, 0x800 + 4096 + 1, 4096);
    assert_eq!(prps.unwrap().list_entries, 2);
    assert_eq!(&list[..2], &[0x5000, 0x6000]);
}

#[test]
fn larger_controller_pages_scale_the_list() {
    // 16 KiB pages, a 128 KiB buffer: eight pages, seven list entries.
    let (prps, list) = lists(0x10_0000, 128 * 1024, 16384);
    assert_eq!(prps.unwrap().list_entries, 7);
    assert_eq!(list[0], 0x10_4000);
    assert_eq!(list[6], 0x10_0000 + 7 * 16384);
}

#[test]
fn a_transfer_that_would_need_a_chained_list_is_refused() {
    let mut list = vec![0u64; 1024];
    // 4 KiB pages hold 512 entries per list page: 513 pages after the first
    // does not fit.
    assert_eq!(build_prps(0x4000, 4096 * 514, 4096, 0x7000_0000, &mut list), Err(Refusal::TransferTooLarge));
    // A caller whose list slice is too short is refused too.
    let mut short = vec![0u64; 2];
    assert_eq!(build_prps(0x4000, 4096 * 8, 4096, 0x7000_0000, &mut short), Err(Refusal::TransferTooLarge));
}
