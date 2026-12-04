// drivers/nvme/format.rs - The bytes NVMe puts on the wire, as pure code.
//
// Everything here turns numbers into numbers: no register is touched and no
// memory is allocated, so the host tests (`bsl-tests/tests/nvme.rs`) run
// this very file against hand-built controller registers, IDENTIFY buffers
// and transfers. `controller.rs` does the touching.
//
// Sources, and what was and was not checked against them:
//
// - "Base" is NVM Express Base Specification 2.0c. The section and figure
//   numbers below were read in that document.
// - "NVM" is the NVM Command Set Specification. It defines the Identify
//   Namespace data structure and the Read and Write commands. It was NOT
//   available while this was written: what is taken from it is marked
//   "NVM (section not verified)" and follows the structure layout as other
//   drivers and QEMU's `hw/nvme` implement it.
// - "PCIe transport" is the NVMe over PCIe Transport Specification. It
//   defines the BAR and the place of the doorbell registers. It was NOT
//   available either; Base 5.8 (Doorbell Buffer Config) quotes the doorbell
//   layout, which is what is cited for it.

// ---------------------------------------------------------------------------
// Controller registers (Base 3.1.3, "Property Definition"; offsets in Figure 35)
// ---------------------------------------------------------------------------

/// Offset 0h, CAP, 64 bits (Base 3.1.3.1).
pub const REGISTER_CAP: usize = 0x00;
/// Offset 14h, CC, 32 bits (Base 3.1.3.5).
pub const REGISTER_CC: usize = 0x14;
/// Offset 1Ch, CSTS, 32 bits (Base 3.1.3.6).
pub const REGISTER_CSTS: usize = 0x1C;
/// Offset 24h, AQA, 32 bits (Base 3.1.3.8).
pub const REGISTER_AQA: usize = 0x24;
/// Offset 28h, ASQ, 64 bits (Base 3.1.3.9).
pub const REGISTER_ASQ: usize = 0x28;
/// Offset 30h, ACQ, 64 bits (Base 3.1.3.10).
pub const REGISTER_ACQ: usize = 0x30;
/// The doorbells start at 1000h (Base Figure 35, "Transport Specific"; the
/// layout is quoted in Base 5.8).
pub const REGISTER_DOORBELLS: usize = 0x1000;

/// CC.EN, bit 0 (Base 3.1.3.5): 1 enables the controller, 1 to 0 resets it.
pub const CC_ENABLE: u32 = 1 << 0;
/// CC.CSS, bits 6:4 (Base Figure 46): 000b selects the NVM command set when
/// CAP.CSS bit 0 is set.
pub const CC_CSS_NVM: u32 = 0b000 << 4;
/// CC.MPS, bits 10:7 (Base Figure 46): the memory page size is 2^(12 + MPS).
pub const CC_MPS_SHIFT: u32 = 7;
/// CC.AMS, bits 13:11 = 000b: round robin (Base Figure 46). Every
/// controller supports it (Base Figure 36, CAP.AMS).
pub const CC_AMS_ROUND_ROBIN: u32 = 0b000 << 11;
/// CC.IOSQES, bits 19:16: log2 of the I/O submission queue entry size (Base
/// Figure 46). It must be set before an I/O queue is created (Base 3.1.3.5).
pub const CC_IOSQES: u32 = SUBMISSION_ENTRY_LOG2 << 16;
/// CC.IOCQES, bits 23:20: log2 of the I/O completion queue entry size (Base
/// Figure 46).
pub const CC_IOCQES: u32 = COMPLETION_ENTRY_LOG2 << 20;

/// CC.SHN, bits 15:14 (Base Figure 46): 01b asks for a normal shutdown.
pub const CC_SHN_MASK: u32 = 0b11 << 14;
pub const CC_SHN_NORMAL: u32 = 0b01 << 14;

/// CSTS.SHST, bits 3:2 (Base Figure 47): 10b is "shutdown processing
/// complete", after which it is safe to remove power (Base 3.6).
pub const CSTS_SHST_MASK: u32 = 0b11 << 2;
pub const CSTS_SHST_COMPLETE: u32 = 0b10 << 2;

/// CSTS.RDY, bit 0 (Base 3.1.3.6): the controller is ready for commands.
pub const CSTS_READY: u32 = 1 << 0;
/// CSTS.CFS, bit 1 (Base 3.1.3.6): Controller Fatal Status.
pub const CSTS_FATAL: u32 = 1 << 1;

/// A submission queue entry is 64 bytes (Base 3.3.3.1: "Each Common Command
/// Format command is 64 bytes in size").
pub const SUBMISSION_ENTRY_LOG2: u32 = 6;
pub const SUBMISSION_ENTRY_BYTES: usize = 1 << SUBMISSION_ENTRY_LOG2;
/// A completion queue entry is 16 bytes (Base 3.3.3.2, Figure 89: four
/// dwords).
pub const COMPLETION_ENTRY_LOG2: u32 = 4;
pub const COMPLETION_ENTRY_BYTES: usize = 1 << COMPLETION_ENTRY_LOG2;

/// The smallest memory page size NVMe has: 2^12 (Base Figure 46, CC.MPS).
pub const MIN_PAGE_SIZE: usize = 4096;
/// The largest page size this driver accepts. The specification allows up
/// to 128 MiB (Base Figure 46); a controller whose minimum is above this is
/// refused rather than given megabytes per queue.
pub const MAX_PAGE_SIZE: usize = 64 * 1024;

/// What CAP says (Base 3.1.3.1, Figure 36).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    /// CAP.MQES, bits 15:0, plus one: the entries of the largest queue.
    pub max_queue_entries: u32,
    /// CAP.CQR, bit 16: queues must be physically contiguous.
    pub contiguous_queues_required: bool,
    /// CAP.TO, bits 31:24, in milliseconds (the field counts 500 ms units).
    pub ready_timeout_ms: u64,
    /// CAP.DSTRD, bits 35:32: doorbell stride in bytes, `4 << DSTRD`.
    pub doorbell_stride: usize,
    /// CAP.CSS, bits 44:37.
    pub command_sets: u8,
    /// CAP.MPSMIN, bits 51:48.
    pub page_size_min_field: u32,
    /// CAP.MPSMAX, bits 55:52.
    pub page_size_max_field: u32,
}

impl Capabilities {
    pub fn from_register(cap: u64) -> Self {
        Self {
            // MQES is 0's based; the minimum value 1 means two entries.
            max_queue_entries: (cap & 0xFFFF) as u32 + 1,
            contiguous_queues_required: cap >> 16 & 1 != 0,
            ready_timeout_ms: (cap >> 24 & 0xFF) * 500,
            doorbell_stride: 4usize << (cap >> 32 & 0xF),
            command_sets: (cap >> 37 & 0xFF) as u8,
            page_size_min_field: (cap >> 48 & 0xF) as u32,
            page_size_max_field: (cap >> 52 & 0xF) as u32,
        }
    }

    /// CAP.CSS bit 0: the NVM command set (Base Figure 36).
    pub fn supports_nvm_command_set(&self) -> bool {
        self.command_sets & 1 != 0
    }

    /// The memory page size, in bytes, of CAP.MPSMIN.
    pub fn page_size_min(&self) -> usize {
        MIN_PAGE_SIZE << self.page_size_min_field
    }
}

/// Why a controller or namespace was not driven. `describe` is what the boot
/// log says after "device refused".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    NoNvmCommandSet,
    PageSizeRange,
    PageSizeTooLarge,
    EntrySizes,
    NoNamespace,
    UnsupportedBlockSize(u32),
    Metadata,
    ProtectionInformation,
    NamespaceEmpty,
    BadFormatIndex,
    /// A transfer that needs more than one PRP list page.
    TransferTooLarge,
}

impl Refusal {
    pub fn describe(&self) -> &'static str {
        match self {
            Refusal::NoNvmCommandSet => "the controller does not offer the NVM command set (CAP.CSS bit 0 clear, NVMe Base 3.1.3.1)",
            Refusal::PageSizeRange => "CAP.MPSMIN is above CAP.MPSMAX: no memory page size the controller supports (NVMe Base 3.1.3.1)",
            Refusal::PageSizeTooLarge => "the controller's smallest memory page size is above 64 KiB, more than this driver allocates per queue",
            Refusal::EntrySizes => "the controller does not accept 64-byte submission and 16-byte completion entries (Identify Controller SQES and CQES, NVMe Base Figure 275)",
            Refusal::NoNamespace => "the controller has no active namespace (Identify CNS 02h, NVMe Base 5.17.2.2)",
            Refusal::UnsupportedBlockSize(_) => "the namespace's logical block size is not a power of two from 512 to 4096 bytes (release 1.1 decision D12)",
            Refusal::Metadata => "the namespace's LBA format carries per-block metadata (LBAF.MS not 0), which is not supported (NVM Command Set, LBA Format)",
            Refusal::ProtectionInformation => "the namespace has end-to-end protection information enabled (DPS.PIT not 0), which is not supported (NVM Command Set, Identify Namespace)",
            Refusal::NamespaceEmpty => "the namespace has no capacity (NSZE is 0)",
            Refusal::BadFormatIndex => "the namespace's formatted LBA size names an LBA format the namespace does not list (NVM Command Set, FLBAS)",
            Refusal::TransferTooLarge => "a transfer needs more than one PRP list page",
        }
    }
}

/// The memory page size to program into CC.MPS, as `(field value, bytes)`.
///
/// The host never assumes 4 KiB: it takes the controller's own minimum
/// (CAP.MPSMIN, Base 3.1.3.1). Every value from MPSMIN to MPSMAX is
/// supported (CC.MPS "shall be a supported value as indicated by the
/// CAP.MPSMAX and CAP.MPSMIN fields", Base Figure 46), and the minimum is the
/// cheapest in memory. The kernel's own pages are 4 KiB, so a larger
/// controller page is served by allocating physically contiguous,
/// page-aligned runs.
pub fn choose_page_size(capabilities: &Capabilities) -> Result<(u32, usize), Refusal> {
    if capabilities.page_size_min_field > capabilities.page_size_max_field {
        return Err(Refusal::PageSizeRange);
    }
    let bytes = capabilities.page_size_min();
    if bytes > MAX_PAGE_SIZE {
        return Err(Refusal::PageSizeTooLarge);
    }
    Ok((capabilities.page_size_min_field, bytes))
}

/// The CC value that enables the controller with the settings chosen (Base
/// 3.5.1 step 3 to 5: command set, arbitration, page size, then EN).
pub fn enable_value(page_size_field: u32) -> u32 {
    CC_ENABLE | CC_CSS_NVM | CC_AMS_ROUND_ROBIN | page_size_field << CC_MPS_SHIFT | CC_IOSQES | CC_IOCQES
}

/// AQA (Base 3.1.3.8): both admin queue sizes, 0's based, ACQS in bits 27:16
/// and ASQS in bits 11:0.
pub fn admin_queue_attributes(entries: u32) -> u32 {
    (entries - 1) << 16 | (entries - 1)
}

/// The register offset of the tail doorbell of submission queue `queue`:
/// `1000h + (2y * stride)`; and of the head doorbell of completion queue
/// `queue`: `1000h + ((2y + 1) * stride)`. Base 5.8 quotes the layout; the
/// PCIe transport specification defines it.
pub fn submission_doorbell(queue: usize, stride: usize) -> usize {
    REGISTER_DOORBELLS + 2 * queue * stride
}

pub fn completion_doorbell(queue: usize, stride: usize) -> usize {
    REGISTER_DOORBELLS + (2 * queue + 1) * stride
}

/// The largest transfer, in bytes, one command may move (Identify Controller
/// MDTS, byte 77, Base Figure 275): a power of two in units of the minimum
/// memory page size CAP.MPSMIN. 0 means no limit, returned as `None`.
pub fn max_transfer_bytes(mdts: u8, capabilities: &Capabilities) -> Option<usize> {
    if mdts == 0 {
        return None;
    }
    // Capped at a shift of 32: a limit above 2^44 bytes is none any buffer of
    // this driver reaches, and the shift cannot overflow a u64.
    Some(((capabilities.page_size_min() as u64) << mdts.min(32)).min(usize::MAX as u64) as usize)
}

// ---------------------------------------------------------------------------
// Commands (Base 3.3.3.1, Figures 86 and 87)
// ---------------------------------------------------------------------------

/// Admin opcodes (Base Figure 139).
pub const ADMIN_CREATE_IO_SUBMISSION_QUEUE: u8 = 0x01;
pub const ADMIN_CREATE_IO_COMPLETION_QUEUE: u8 = 0x05;
pub const ADMIN_IDENTIFY: u8 = 0x06;
pub const ADMIN_SET_FEATURES: u8 = 0x09;
/// I/O opcodes: Flush is 00h (Base Figure 390, section 7.1); Write 01h and
/// Read 02h are defined by the NVM Command Set Specification (section not
/// verified).
pub const IO_FLUSH: u8 = 0x00;
pub const IO_WRITE: u8 = 0x01;
pub const IO_READ: u8 = 0x02;

/// Identify CNS values (Base Figure 273): 00h Identify Namespace, 01h
/// Identify Controller, 02h Active Namespace ID list.
pub const CNS_NAMESPACE: u32 = 0x00;
pub const CNS_CONTROLLER: u32 = 0x01;
pub const CNS_ACTIVE_NAMESPACES: u32 = 0x02;
/// Set Features, Feature Identifier 07h: Number of Queues (Base 5.27.1.5).
pub const FEATURE_NUMBER_OF_QUEUES: u32 = 0x07;

/// A 64-byte submission queue entry as sixteen dwords.
pub type Command = [u32; 16];

/// The fields every command has (Base Figures 86 and 87): CDW0 holds the
/// opcode in bits 7:0 and the command identifier in 31:16 (PSDT, bits 15:14,
/// is 00b: PRPs); the NSID is bytes 7:4 (dword 1); PRP1 is bytes 31:24
/// (dwords 6 and 7) and PRP2 bytes 39:32 (dwords 8 and 9); command dwords
/// 10 to 15 follow.
pub fn command(opcode: u8, identifier: u16, namespace: u32, prp1: u64, prp2: u64, cdw10_15: [u32; 6]) -> Command {
    let mut dwords = [0u32; 16];
    dwords[0] = opcode as u32 | (identifier as u32) << 16;
    dwords[1] = namespace;
    dwords[6] = prp1 as u32;
    dwords[7] = (prp1 >> 32) as u32;
    dwords[8] = prp2 as u32;
    dwords[9] = (prp2 >> 32) as u32;
    dwords[10..16].copy_from_slice(&cdw10_15);
    dwords
}

/// Identify (Base 5.17): CDW10 bits 7:0 are the CNS (Figure 270). `namespace`
/// is the NSID for CNS 00h and, for CNS 02h, the value the listed IDs must
/// exceed (Base 5.17.2.2). The buffer is one page, so PRP1 alone (Figure
/// 269: it "shall not be a pointer to a PRP List").
pub fn identify(identifier: u16, cns: u32, namespace: u32, buffer: u64) -> Command {
    command(ADMIN_IDENTIFY, identifier, namespace, buffer, 0, [cns, 0, 0, 0, 0, 0])
}

/// Set Features, Number of Queues (Base 5.27.1.5, Figure 322): ask for one
/// I/O submission and one completion queue (both fields are 0's based, so
/// CDW11 is 0).
pub fn set_one_io_queue_pair(identifier: u16) -> Command {
    command(ADMIN_SET_FEATURES, identifier, 0, 0, 0, [FEATURE_NUMBER_OF_QUEUES, 0, 0, 0, 0, 0])
}

/// Create I/O Completion Queue (Base 5.4): CDW10 has QSIZE (0's based) in
/// bits 31:16 and QID in 15:0 (Figure 156); CDW11 has the interrupt vector
/// in 31:16, IEN in bit 1 and PC (physically contiguous) in bit 0 (Figure
/// 157); PRP1 is the queue's address (Figure 155).
pub fn create_io_completion_queue(identifier: u16, queue_id: u16, entries: u32, vector: u16, queue: u64) -> Command {
    let cdw10 = (entries - 1) << 16 | queue_id as u32;
    let cdw11 = (vector as u32) << 16 | 1 << 1 | 1;
    command(ADMIN_CREATE_IO_COMPLETION_QUEUE, identifier, 0, queue, 0, [cdw10, cdw11, 0, 0, 0, 0])
}

/// Create I/O Submission Queue (Base 5.5): CDW10 as for the completion
/// queue (Figure 160); CDW11 has the completion queue to report to (CQID) in
/// bits 31:16, the priority in 2:1 (0, urgent, matters only with weighted
/// round robin) and PC in bit 0 (Figure 161).
pub fn create_io_submission_queue(identifier: u16, queue_id: u16, entries: u32, completion_queue: u16, queue: u64) -> Command {
    let cdw10 = (entries - 1) << 16 | queue_id as u32;
    let cdw11 = (completion_queue as u32) << 16 | 1;
    command(ADMIN_CREATE_IO_SUBMISSION_QUEUE, identifier, 0, queue, 0, [cdw10, cdw11, 0, 0, 0, 0])
}

/// Read or Write (NVM Command Set, section not verified): CDW10 and CDW11
/// are the starting LBA, low and high; CDW12 bits 15:0 are NLB, the number
/// of logical blocks, 0's based. Everything else (FUA, protection
/// information) is 0.
pub fn read_write(opcode: u8, identifier: u16, namespace: u32, lba: u64, blocks: u32, prp1: u64, prp2: u64) -> Command {
    command(opcode, identifier, namespace, prp1, prp2, [lba as u32, (lba >> 32) as u32, blocks - 1, 0, 0, 0])
}

/// Flush (Base 7.1): it uses the NSID and nothing else.
pub fn flush(identifier: u16, namespace: u32) -> Command {
    command(IO_FLUSH, identifier, namespace, 0, 0, [0; 6])
}

// ---------------------------------------------------------------------------
// Completions (Base 3.3.3.2, Figures 89 to 92)
// ---------------------------------------------------------------------------

/// The part of a completion queue entry the driver looks at.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Completion {
    /// Dword 0: command specific (Set Features returns the queue counts).
    pub result: u32,
    /// Dword 3, bits 15:0 (Figure 91).
    pub identifier: u16,
    /// Dword 3, bit 16: the Phase Tag (Base 3.3.3.2.2).
    pub phase: bool,
    /// Dword 3, bits 31:17: the Status field (Figure 92). Its low 8 bits are
    /// the Status Code and the next 3 the Status Code Type.
    pub status: u16,
}

impl Completion {
    pub fn from_dwords(dwords: [u32; 4]) -> Self {
        Self {
            result: dwords[0],
            identifier: dwords[3] as u16,
            phase: dwords[3] >> 16 & 1 != 0,
            status: (dwords[3] >> 17) as u16,
        }
    }

    /// Success is Status Code Type 0 and Status Code 0 (Base 3.3.3.2.1: "A
    /// value of 0h for the Status field indicates a successful command
    /// completion"). The More and Do Not Retry bits are ignored.
    pub fn succeeded(&self) -> bool {
        self.status & 0x7FF == 0
    }

    /// Status Code Type and Status Code, for the log.
    pub fn code(&self) -> (u8, u8) {
        ((self.status >> 8 & 0x7) as u8, (self.status & 0xFF) as u8)
    }
}

// ---------------------------------------------------------------------------
// Identify data structures
// ---------------------------------------------------------------------------

/// Every Identify buffer is 4096 bytes (Base 5.17.1).
pub const IDENTIFY_BYTES: usize = 4096;

fn le32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
fn le64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

/// What Identify Controller (CNS 01h, Base 5.17.2.1, Figure 275) gives the
/// driver: MDTS at byte 77, SQES at 512, CQES at 513, VWC at 525.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControllerIdentity {
    pub mdts: u8,
    pub submission_entry_sizes: u8,
    pub completion_entry_sizes: u8,
    /// VWC bit 0 (Figure 275): the controller has a volatile write cache, so
    /// only Flush makes a completed write durable.
    pub volatile_write_cache: bool,
}

impl ControllerIdentity {
    pub fn parse(bytes: &[u8]) -> Self {
        Self {
            mdts: bytes[77],
            submission_entry_sizes: bytes[512],
            completion_entry_sizes: bytes[513],
            volatile_write_cache: bytes[525] & 1 != 0,
        }
    }

    /// SQES and CQES (Figure 275) hold the required (minimum) size in bits
    /// 3:0 and the maximum in 7:4, as log2 of bytes. The driver needs 64 and
    /// 16 bytes to lie in both ranges.
    pub fn check_entry_sizes(&self) -> Result<(), Refusal> {
        let allows = |field: u8, wanted: u32| (field & 0xF) as u32 <= wanted && wanted <= (field >> 4) as u32;
        if allows(self.submission_entry_sizes, SUBMISSION_ENTRY_LOG2) && allows(self.completion_entry_sizes, COMPLETION_ENTRY_LOG2) {
            Ok(())
        } else {
            Err(Refusal::EntrySizes)
        }
    }
}

/// The first namespace ID of an Active Namespace ID list (CNS 02h, Base
/// 5.17.2.2; list layout Base 4.4.2): up to 1024 little-endian dwords in
/// increasing order, 0 marking the unused rest. `None` when the list is
/// empty.
pub fn first_active_namespace(bytes: &[u8]) -> Option<u32> {
    match le32(bytes, 0) {
        0 => None,
        id => Some(id),
    }
}

/// How blocks are laid out on a namespace.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NamespaceFormat {
    /// NSZE: logical blocks in the namespace.
    pub blocks: u64,
    /// log2 of the logical block size (LBADS).
    pub block_size_log2: u32,
}

impl NamespaceFormat {
    pub fn block_size(&self) -> u32 {
        1 << self.block_size_log2
    }
}

/// Identify Namespace for the NVM command set (CNS 00h; layout from the NVM
/// Command Set Specification, section not verified): NSZE bytes 7:0, NLBAF
/// byte 25 (number of LBA formats, 0's based), FLBAS byte 26 (bits 3:0 and
/// 6:5 are the index of the format in use), DPS byte 29 (bits 2:0 are the
/// protection information type, 0 = none), then the LBA format list from
/// byte 128, four bytes each: MS in bits 15:0 (metadata bytes per block),
/// LBADS in 23:16 (log2 of the data size) and RP in 25:24.
///
/// Applies decision D12 (every power of two from 512 to 4096 bytes) and
/// refuses the formats the block layer cannot serve, with the reason.
pub fn select_format(bytes: &[u8]) -> Result<NamespaceFormat, Refusal> {
    let blocks = le64(bytes, 0);
    if blocks == 0 {
        return Err(Refusal::NamespaceEmpty);
    }
    let formats = bytes[25] as usize + 1;
    let flbas = bytes[26];
    // Bits 6:5 extend the index to six bits for a namespace that lists more
    // than 16 formats.
    let index = (flbas & 0xF) as usize | ((flbas >> 5 & 0x3) as usize) << 4;
    if index >= formats || 128 + 4 * (index + 1) > bytes.len() {
        return Err(Refusal::BadFormatIndex);
    }
    let format = le32(bytes, 128 + 4 * index);
    let metadata_bytes = format & 0xFFFF;
    let data_size_log2 = format >> 16 & 0xFF;
    // 9..=12 are 512 to 4096 bytes; other values are outside D12 (and a
    // shift of 32 or more would overflow, so test before shifting).
    if !(9..=12).contains(&data_size_log2) {
        return Err(Refusal::UnsupportedBlockSize(data_size_log2));
    }
    if metadata_bytes != 0 {
        return Err(Refusal::Metadata);
    }
    if bytes[29] & 0x7 != 0 {
        return Err(Refusal::ProtectionInformation);
    }
    Ok(NamespaceFormat { blocks, block_size_log2: data_size_log2 })
}

// ---------------------------------------------------------------------------
// PRP entries (Base 4.1.1, Figures 109 to 112)
// ---------------------------------------------------------------------------

/// The two PRP fields of a command and how many entries of the PRP list the
/// transfer needs. With `list_entries` 0 no list is used and `prp2` is 0 or
/// the second page itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prps {
    pub prp1: u64,
    pub prp2: u64,
    pub list_entries: usize,
}

/// Describe the physically contiguous buffer `address..address + length` to
/// a controller whose memory pages are `page_size` bytes (Base 4.1.1):
///
/// - PRP1 is the buffer's address, offset inside the page included;
/// - when the data ends in the first page there is no PRP2;
/// - when it ends in the second page, PRP2 is that page's address;
/// - otherwise PRP2 points to a PRP list, one entry per page after the
///   first, written into `list`; `list_physical` is where `list` lives and
///   must be page aligned (a PRP list is "a set of PRP entries in a single
///   page of contiguous memory").
///
/// A transfer needing more entries than one list page holds would need the
/// chained list of Base 4.1.1 (the last entry pointing to the next list
/// page). The buffers of this driver never are that large, so it is refused
/// with `TransferTooLarge` instead.
pub fn build_prps(address: u64, length: usize, page_size: usize, list_physical: u64, list: &mut [u64]) -> Result<Prps, Refusal> {
    let page = page_size as u64;
    let first_page_bytes = (page - address % page).min(length as u64) as usize;
    let remaining = length - first_page_bytes;
    let next_page = address - address % page + page;
    if remaining == 0 {
        return Ok(Prps { prp1: address, prp2: 0, list_entries: 0 });
    }
    if remaining <= page_size {
        return Ok(Prps { prp1: address, prp2: next_page, list_entries: 0 });
    }
    let entries = remaining.div_ceil(page_size);
    if entries > page_size / 8 || entries > list.len() {
        return Err(Refusal::TransferTooLarge);
    }
    for (index, entry) in list.iter_mut().take(entries).enumerate() {
        *entry = next_page + index as u64 * page;
    }
    Ok(Prps { prp1: address, prp2: list_physical, list_entries: entries })
}
