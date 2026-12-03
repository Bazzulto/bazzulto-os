// Limine boot protocol bindings, base revision 6.
// Source: the Limine protocol specification, PROTOCOL.md, and
// include/limine.h (codeberg.org/Limine/limine-protocol, 0BSD licence).
//
// All structs are #[repr(C)] to match the layout that Limine writes into memory.
// Requests are placed in .limine_requests via #[link_section] so Limine can find them.

// ---------------------------------------------------------------------------
// Base revision tag (PROTOCOL.md "Base Revisions")
//
// Three 64-bit words: two magic values and the requested base revision.
// A bootloader that supports the requested revision sets the third word to
// 0 (`LIMINE_BASE_REVISION_SUPPORTED`); one that does not leaves it as it
// is. Bootloaders that implement base revision 3 or later also write the
// revision they actually used into the second word.
// ---------------------------------------------------------------------------

/// The base revision this kernel is written for. Revision 6 fixes the
/// whole AArch64 register state at entry, EL2 with VHE included, leaves
/// FP/SIMD disabled (`CPACR_EL1` = 0), maps only RAM-like regions in the
/// HHDM, and puts the framebuffer's memory type in `MAIR_EL1.Attr1`
/// (PROTOCOL.md "Base Revision 4" and "Base Revision 6").
pub const REQUESTED_BASE_REVISION: u64 = 6;

/// `LIMINE_BASE_REVISION(N)`.
pub const fn base_revision_tag(revision: u64) -> [u64; 3] {
    [0xf9562b2d5c95a6c8, 0x6a7b384944536bdc, revision]
}

/// `LIMINE_BASE_REVISION_SUPPORTED`: true when the bootloader honoured the
/// requested revision (it zeroed the third word).
pub fn base_revision_supported(tag: &[u64; 3]) -> bool {
    tag[2] == 0
}

// ---------------------------------------------------------------------------
// Magic numbers
// ---------------------------------------------------------------------------

const COMMON_MAGIC_0: u64 = 0xc7b1dd30df4c8b88;
const COMMON_MAGIC_1: u64 = 0x0a82e883a194f07b;

// ---------------------------------------------------------------------------
// Framebuffer request
// ---------------------------------------------------------------------------

pub const FRAMEBUFFER_REQUEST_ID: [u64; 4] = [
    COMMON_MAGIC_0,
    COMMON_MAGIC_1,
    0x9d5827dcd881dd75,
    0xa3148604f6fab11b,
];

/// `memory_model` of an RGB framebuffer (`LIMINE_FRAMEBUFFER_RGB`), the
/// only model the protocol defines.
pub const FRAMEBUFFER_MEMORY_MODEL_RGB: u8 = 1;

#[repr(C)]
pub struct Framebuffer {
    pub address: *mut u32,
    pub width: u64,
    pub height: u64,
    pub pitch: u64,
    pub bpp: u16,
    pub memory_model: u8,
    pub red_mask_size: u8,
    pub red_mask_shift: u8,
    pub green_mask_size: u8,
    pub green_mask_shift: u8,
    pub blue_mask_size: u8,
    pub blue_mask_shift: u8,
    pub _unused: [u8; 7],
    pub edid_size: u64,
    pub edid: *mut u8,
    pub mode_count: u64,
    pub modes: *mut *mut u8,
}

#[repr(C)]
pub struct FramebufferResponse {
    pub revision: u64,
    pub framebuffer_count: u64,
    pub framebuffers: *mut *mut Framebuffer,
}

#[repr(C)]
pub struct FramebufferRequest {
    pub id: [u64; 4],
    pub revision: u64,
    pub response: *mut FramebufferResponse,
}

unsafe impl Sync for FramebufferRequest {}
unsafe impl Sync for FramebufferResponse {}
unsafe impl Sync for Framebuffer {}

// ---------------------------------------------------------------------------
// HHDM request
// ---------------------------------------------------------------------------

pub const HHDM_REQUEST_ID: [u64; 4] = [
    COMMON_MAGIC_0,
    COMMON_MAGIC_1,
    0x48dcf1cb8ad2b852,
    0x63984e959a98244b,
];

#[repr(C)]
pub struct HhdmResponse {
    pub revision: u64,
    pub offset: u64,
}

#[repr(C)]
pub struct HhdmRequest {
    pub id: [u64; 4],
    pub revision: u64,
    pub response: *mut HhdmResponse,
}

unsafe impl Sync for HhdmRequest {}

// ---------------------------------------------------------------------------
// Memory map request
// ---------------------------------------------------------------------------

pub const MEMMAP_REQUEST_ID: [u64; 4] = [
    COMMON_MAGIC_0,
    COMMON_MAGIC_1,
    0x67cf3d9d378a806f,
    0xe304acdfc50c3c62,
];

pub const MEMMAP_USABLE: u64 = 0;
pub const MEMMAP_RESERVED: u64 = 1;
pub const MEMMAP_ACPI_RECLAIMABLE: u64 = 2;
pub const MEMMAP_ACPI_NVS: u64 = 3;
pub const MEMMAP_BAD_MEMORY: u64 = 4;
pub const MEMMAP_BOOTLOADER_RECLAIMABLE: u64 = 5;
pub const MEMMAP_KERNEL_AND_MODULES: u64 = 6;
pub const MEMMAP_FRAMEBUFFER: u64 = 7;
/// Base revision 4 and later: ACPI tables (and, from revision 5, SMBIOS and
/// the EFI runtime regions) outside an ACPI region, mapped in the HHDM.
pub const MEMMAP_RESERVED_MAPPED: u64 = 8;

#[repr(C)]
pub struct MemmapEntry {
    pub base: u64,
    pub length: u64,
    pub entry_type: u64,
}

#[repr(C)]
pub struct MemmapResponse {
    pub revision: u64,
    pub entry_count: u64,
    pub entries: *mut *mut MemmapEntry,
}

#[repr(C)]
pub struct MemmapRequest {
    pub id: [u64; 4],
    pub revision: u64,
    pub response: *mut MemmapResponse,
}

unsafe impl Sync for MemmapRequest {}
unsafe impl Sync for MemmapResponse {}

// ---------------------------------------------------------------------------
// Kernel address request
// ---------------------------------------------------------------------------

pub const KERNEL_ADDRESS_REQUEST_ID: [u64; 4] = [
    COMMON_MAGIC_0,
    COMMON_MAGIC_1,
    0x71ba76863cc55f63,
    0xb2644a48c516a487,
];

#[repr(C)]
pub struct KernelAddressResponse {
    pub revision: u64,
    pub physical_base: u64,
    pub virtual_base: u64,
}

#[repr(C)]
pub struct KernelAddressRequest {
    pub id: [u64; 4],
    pub revision: u64,
    pub response: *mut KernelAddressResponse,
}

unsafe impl Sync for KernelAddressRequest {}

// ---------------------------------------------------------------------------
// Bootloader info request
// ---------------------------------------------------------------------------

pub const BOOTLOADER_INFO_REQUEST_ID: [u64; 4] = [
    COMMON_MAGIC_0,
    COMMON_MAGIC_1,
    0xf55038d8e2a1202f,
    0x279426fcf5f59740,
];

#[repr(C)]
pub struct BootloaderInfoResponse {
    pub revision: u64,
    pub name: *const u8,
    pub version: *const u8,
}

#[repr(C)]
pub struct BootloaderInfoRequest {
    pub id: [u64; 4],
    pub revision: u64,
    pub response: *mut BootloaderInfoResponse,
}

unsafe impl Sync for BootloaderInfoRequest {}

// ---------------------------------------------------------------------------
// Device Tree Blob request
// ---------------------------------------------------------------------------

// Device Tree Blob request (Limine protocol)
// Magic from: https://github.com/limine-bootloader/limine/blob/stable-v8.x/limine.h
pub const DEVICE_TREE_BLOB_REQUEST_ID: [u64; 4] = [
    COMMON_MAGIC_0,
    COMMON_MAGIC_1,
    0xb40ddb48fb54bac7,
    0x545081493f81ffb7,
];

#[repr(C)]
pub struct DeviceTreeBlobResponse {
    pub revision: u64,
    pub address: *mut u8,
}

#[repr(C)]
pub struct DeviceTreeBlobRequest {
    pub id: [u64; 4],
    pub revision: u64,
    pub response: *mut DeviceTreeBlobResponse,
}

unsafe impl Sync for DeviceTreeBlobRequest {}
unsafe impl Sync for DeviceTreeBlobResponse {}

// ---------------------------------------------------------------------------
// RSDP request (PROTOCOL.md "RSDP Feature")
//
// A response means the firmware described the machine with ACPI. Without
// ACPI there is no response.
// ---------------------------------------------------------------------------

pub const RSDP_REQUEST_ID: [u64; 4] = [
    COMMON_MAGIC_0,
    COMMON_MAGIC_1,
    0xc5e77b6b397e7b43,
    0x27637845accdcf3c,
];

#[repr(C)]
pub struct RsdpResponse {
    pub revision: u64,
    /// HHDM address of the RSDP (base revision 4 and later).
    pub address: *mut u8,
}

#[repr(C)]
pub struct RsdpRequest {
    pub id: [u64; 4],
    pub revision: u64,
    pub response: *mut RsdpResponse,
}

unsafe impl Sync for RsdpRequest {}

// ---------------------------------------------------------------------------
// Date at boot request (PROTOCOL.md "Date at Boot Feature")
// ---------------------------------------------------------------------------

pub const DATE_AT_BOOT_REQUEST_ID: [u64; 4] = [
    COMMON_MAGIC_0,
    COMMON_MAGIC_1,
    0x502746e184c088aa,
    0xfbc5ec83e6327893,
];

#[repr(C)]
pub struct DateAtBootResponse {
    pub revision: u64,
    /// UNIX time in seconds, "taken from the system RTC", at boot.
    pub timestamp: i64,
}

#[repr(C)]
pub struct DateAtBootRequest {
    pub id: [u64; 4],
    pub revision: u64,
    pub response: *mut DateAtBootResponse,
}

unsafe impl Sync for DateAtBootRequest {}

// ---------------------------------------------------------------------------
// Kernel file request — gives access to the kernel's own limine_file entry,
// including the `cmdline` field which carries boot parameters like `root=`.
//
// Magic: LIMINE_KERNEL_FILE_REQUEST / LIMINE_EXECUTABLE_FILE_REQUEST
// Source: limine/limine.h, LIMINE_API_REVISION < 2 branch.
// ---------------------------------------------------------------------------

pub const KERNEL_FILE_REQUEST_ID: [u64; 4] = [
    COMMON_MAGIC_0,
    COMMON_MAGIC_1,
    0xad97e90e83f1ed67,
    0x31eb5d1c5ff23b69,
];

/// UUID from limine_file (used for partition identification).
#[repr(C)]
pub struct LimineUuid {
    pub a: u32,
    pub b: u16,
    pub c: u16,
    pub d: [u8; 8],
}

/// A file loaded by Limine (module or kernel image).
///
/// Source: limine/limine.h `struct limine_file`.
#[repr(C)]
pub struct LimineFile {
    pub revision: u64,
    pub address: *mut u8,
    pub size: u64,
    pub path: *const u8,
    /// Kernel command-line string, null-terminated.
    /// Set via `cmdline:` in limine.conf for the boot entry.
    pub cmdline: *const u8,
    pub media_type: u32,
    pub unused: u32,
    pub tftp_ip: u32,
    pub tftp_port: u32,
    pub partition_index: u32,
    pub mbr_disk_id: u32,
    pub gpt_disk_uuid: LimineUuid,
    pub gpt_part_uuid: LimineUuid,
    pub part_uuid: LimineUuid,
}

#[repr(C)]
pub struct KernelFileResponse {
    pub revision: u64,
    pub kernel_file: *mut LimineFile,
}

#[repr(C)]
pub struct KernelFileRequest {
    pub id: [u64; 4],
    pub revision: u64,
    pub response: *mut KernelFileResponse,
}

unsafe impl Sync for LimineFile {}
unsafe impl Sync for KernelFileResponse {}
unsafe impl Sync for KernelFileRequest {}
