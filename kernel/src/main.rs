//! Bazzulto OS — Rust kernel entry point
//!
//! This is the Rust rewrite of the Bazzulto AArch64 kernel.
//! Boot path: UEFI firmware → Limine (base revision 6) → _start (start.S) → kernel_main (here).
//! The machine is learnt from the firmware's ACPI tables or devicetree (`platform::discover`).

#![no_std]
#![no_main]

extern crate alloc;

/// The system release, as uname reports it and the boot banner prints it.
/// A macro so that concat! can build the other strings from it.
macro_rules! bazzulto_release {
    () => { "1.0" };
}

mod arch;
mod crypto;
mod display;
mod drivers;
mod firmware;
mod fs;
mod hal;
mod ipc;
mod limine;
mod loader;
mod memory;
mod permission;
mod platform;
mod process;
mod scheduler;
mod smp;
mod sync;
mod systemcalls;
mod vdso;

use memory::heap::KernelGlobalAllocator;

#[global_allocator]
static GLOBAL_ALLOCATOR: KernelGlobalAllocator = KernelGlobalAllocator;

use drivers::{console, uart};

// ---------------------------------------------------------------------------
// Limine requests
//
// Placed in .limine_requests so the bootloader can locate them.
// #[used] prevents the compiler from discarding them as dead code.
// ---------------------------------------------------------------------------

#[used]
#[link_section = ".limine_requests_start"]
static LIMINE_REQUESTS_START: [u64; 4] = [
    0xf6b8f4b39de7d1ae,
    0xfab91a6940fcb9cf,
    0x785c6ed015d3e316,
    0x181e920a7852b9d9,
];

#[used]
#[link_section = ".limine_requests_end"]
static LIMINE_REQUESTS_END: [u64; 2] = [0xadc0e0531bb10d03, 0x9572709f31764c62];

// Limine request objects MUST be in a writable section.
// Limine writes the response pointer into the `response` field at boot time.
// Using `static mut` ensures the compiler emits a writable section (W flag in ELF).
// All accesses are wrapped in `unsafe`; this is safe because Limine writes once
// before handing control to the kernel, and the kernel is single-core at this point.

/// The Limine base revision tag. Limine zeroes its third word when it
/// honours the revision, so it is a `static mut` in a writable section and
/// read back with a volatile load (PROTOCOL.md "Base Revisions").
#[used]
#[link_section = ".limine_requests"]
static mut BASE_REVISION: [u64; 3] = limine::base_revision_tag(limine::REQUESTED_BASE_REVISION);

#[used]
#[link_section = ".limine_requests"]
static mut FRAMEBUFFER_REQUEST: limine::FramebufferRequest = limine::FramebufferRequest {
    id: limine::FRAMEBUFFER_REQUEST_ID,
    revision: 0,
    response: core::ptr::null_mut(),
};

#[used]
#[link_section = ".limine_requests"]
static mut HHDM_REQUEST: limine::HhdmRequest = limine::HhdmRequest {
    id: limine::HHDM_REQUEST_ID,
    revision: 0,
    response: core::ptr::null_mut(),
};

#[used]
#[link_section = ".limine_requests"]
static mut MEMMAP_REQUEST: limine::MemmapRequest = limine::MemmapRequest {
    id: limine::MEMMAP_REQUEST_ID,
    revision: 0,
    response: core::ptr::null_mut(),
};

#[used]
#[link_section = ".limine_requests"]
static mut KERNEL_ADDRESS_REQUEST: limine::KernelAddressRequest = limine::KernelAddressRequest {
    id: limine::KERNEL_ADDRESS_REQUEST_ID,
    revision: 0,
    response: core::ptr::null_mut(),
};

#[used]
#[link_section = ".limine_requests"]
static mut BOOTLOADER_INFO_REQUEST: limine::BootloaderInfoRequest =
    limine::BootloaderInfoRequest {
        id: limine::BOOTLOADER_INFO_REQUEST_ID,
        revision: 0,
        response: core::ptr::null_mut(),
    };

#[used]
#[link_section = ".limine_requests"]
static mut DEVICE_TREE_BLOB_REQUEST: limine::DeviceTreeBlobRequest =
    limine::DeviceTreeBlobRequest {
        id: limine::DEVICE_TREE_BLOB_REQUEST_ID,
        revision: 0,
        response: core::ptr::null_mut(),
    };

#[used]
#[link_section = ".limine_requests"]
static mut RSDP_REQUEST: limine::RsdpRequest = limine::RsdpRequest {
    id: limine::RSDP_REQUEST_ID,
    revision: 0,
    response: core::ptr::null_mut(),
};

#[used]
#[link_section = ".limine_requests"]
static mut DATE_AT_BOOT_REQUEST: limine::DateAtBootRequest = limine::DateAtBootRequest {
    id: limine::DATE_AT_BOOT_REQUEST_ID,
    revision: 0,
    response: core::ptr::null_mut(),
};

#[used]
#[link_section = ".limine_requests"]
static mut KERNEL_FILE_REQUEST: limine::KernelFileRequest = limine::KernelFileRequest {
    id: limine::KERNEL_FILE_REQUEST_ID,
    revision: 0,
    response: core::ptr::null_mut(),
};

// ---------------------------------------------------------------------------
// Panic handler — no unwinding in a freestanding kernel
// ---------------------------------------------------------------------------

#[panic_handler]
fn panic_handler(info: &core::panic::PanicInfo) -> ! {
    use core::fmt::Write as _;

    // ── UART — always available ───────────────────────────────────────────────
    uart::puts("\r\nKERNEL PANIC: ");
    if let Some(msg) = info.message().as_str() {
        uart::puts(msg);
    } else {
        uart::puts("<format-args>");
    }
    if let Some(loc) = info.location() {
        uart::puts(" @ ");
        uart::puts(loc.file());
        uart::puts(":");
        let line = loc.line();
        let mut buf = [0u8; 10];
        let mut pos = 10usize;
        let mut n = line;
        if n == 0 {
            pos -= 1;
            buf[pos] = b'0';
        } else {
            while n > 0 {
                pos -= 1;
                buf[pos] = b'0' + (n % 10) as u8;
                n /= 10;
            }
        }
        if let Ok(s) = core::str::from_utf8(&buf[pos..]) {
            uart::puts(s);
        }
    }
    uart::puts("\r\n");

    // ── Framebuffer — so the crash is visible without a serial terminal ───────
    // Build a single-line header ("KERNEL PANIC: <message> @ file:line").
    // We need it as a &str, so format into a small stack buffer.
    let mut header_buf = [0u8; 256];
    let header_len = {
        let mut cursor = 0usize;
        let prefix = b"Rust panic: ";
        let copy_len = prefix.len().min(header_buf.len() - cursor);
        header_buf[cursor..cursor + copy_len].copy_from_slice(&prefix[..copy_len]);
        cursor += copy_len;
        if let Some(msg) = info.message().as_str() {
            let bytes = msg.as_bytes();
            let copy_len = bytes.len().min(header_buf.len() - cursor);
            header_buf[cursor..cursor + copy_len].copy_from_slice(&bytes[..copy_len]);
            cursor += copy_len;
        }
        if let Some(loc) = info.location() {
            let at = b" @ ";
            let copy_len = at.len().min(header_buf.len() - cursor);
            header_buf[cursor..cursor + copy_len].copy_from_slice(&at[..copy_len]);
            cursor += copy_len;
            let file = loc.file().as_bytes();
            let copy_len = file.len().min(header_buf.len().saturating_sub(cursor + 12));
            header_buf[cursor..cursor + copy_len].copy_from_slice(&file[..copy_len]);
            cursor += copy_len;
        }
        cursor
    };
    let header = core::str::from_utf8(&header_buf[..header_len]).unwrap_or("Rust panic");
    console::console_panic_screen(header);

    halt()
}

fn halt() -> ! {
    loop {
        unsafe {
            core::arch::asm!("wfe");
        }
    }
}

// ---------------------------------------------------------------------------
// ---------------------------------------------------------------------------
// Boot cmdline helpers
// ---------------------------------------------------------------------------

/// Extract the value of a key from a kernel command-line string.
///
/// Scans `cmdline` for the first token of the form `key=value` and returns
/// a byte-slice of the value (up to the next space or end of string).
///
/// # Safety
/// `cmdline` must point to a valid null-terminated C string.
unsafe fn cmdline_get_value<'a>(cmdline: *const u8, key: &[u8]) -> Option<&'a [u8]> {
    if cmdline.is_null() {
        return None;
    }
    // Build a &[u8] slice of the entire cmdline (no allocation).
    let mut len = 0usize;
    while *cmdline.add(len) != 0 {
        len += 1;
    }
    let bytes = core::slice::from_raw_parts(cmdline, len);

    let mut i = 0usize;
    while i < bytes.len() {
        // Find end of current token (space or end).
        let token_end = bytes[i..].iter().position(|&b| b == b' ')
            .map(|pos| i + pos)
            .unwrap_or(bytes.len());
        let token = &bytes[i..token_end];

        // Check if token starts with "key=".
        if token.len() > key.len() + 1
            && token[..key.len()].eq_ignore_ascii_case(key)
            && token[key.len()] == b'='
        {
            return Some(&token[key.len() + 1..]);
        }

        i = token_end + 1; // skip past the space
    }
    None
}

/// Compare a FAT32 volume label (11-byte space-padded) against a name string.
///
/// The comparison is case-insensitive and ignores trailing spaces in the label.
fn volume_label_matches(label: &[u8; 11], name: &[u8]) -> bool {
    let trimmed = label.iter().rposition(|&b| b != b' ')
        .map(|pos| &label[..=pos])
        .unwrap_or(&label[..0]);
    trimmed.eq_ignore_ascii_case(name)
}

/// Parse a `root=UUID=XXXX-XXXX` value into a FAT32 Volume Serial Number.
///
/// Accepts 8 uppercase hex digits with an optional '-' separator in the
/// middle (e.g. `UUID=BAZ7-0001` or `UUID=BAZ70001`).
/// Returns `None` if the value does not start with `UUID=` or is not valid hex.
fn parse_uuid_root(value: &[u8]) -> Option<u32> {
    let prefix = b"UUID=";
    if value.len() < prefix.len() || !value[..prefix.len()].eq_ignore_ascii_case(prefix) {
        return None;
    }
    let hex_part = &value[prefix.len()..];
    // Accept "XXXX-XXXX" (9 chars) or "XXXXXXXX" (8 chars).
    let hex_str = core::str::from_utf8(hex_part).ok()?;
    let hex_clean: &str;
    let buf: [u8; 8];
    if hex_str.len() == 9 && hex_str.as_bytes()[4] == b'-' {
        // Rebuild without the dash into a stack buffer.
        buf = [
            hex_str.as_bytes()[0], hex_str.as_bytes()[1],
            hex_str.as_bytes()[2], hex_str.as_bytes()[3],
            hex_str.as_bytes()[5], hex_str.as_bytes()[6],
            hex_str.as_bytes()[7], hex_str.as_bytes()[8],
        ];
        hex_clean = core::str::from_utf8(&buf).ok()?;
    } else if hex_str.len() == 8 {
        hex_clean = hex_str;
    } else {
        return None;
    }
    u32::from_str_radix(hex_clean, 16).ok()
}

// kernel_main — called from start.S via `bl kernel_main`
// ---------------------------------------------------------------------------

/// Main kernel entry point.
///
/// Called by `_start` in `src/arch/arm64/boot/start.S` after the stack is set up.
/// `extern "C"` ensures the symbol name is not mangled and the calling convention
/// matches what the assembler `bl kernel_main` instruction expects (AAPCS64).
#[no_mangle]
pub extern "C" fn kernel_main() -> ! {
    // --- Step 0: get HHDM offset (needed by the console) ---
    // Without it nothing is reachable and nothing can be printed.
    let hhdm_offset = unsafe {
        if HHDM_REQUEST.response.is_null() {
            halt();
        }
        (*HHDM_REQUEST.response).offset
    };

    // No UART output yet: with base revision 6 the HHDM maps only RAM-like
    // regions, so device registers are reachable only once memory_init has
    // mapped them (Phase 2). Until then the framebuffer, which Limine maps,
    // is the only console.

    // --- Step 2: the framebuffer, if the machine has one ---
    // A machine without a screen boots with the UART as its only console;
    // a framebuffer in a format the console cannot draw is left alone
    // (baseline §12). Either way the reason is printed once the UART is up.
    // Only the first framebuffer is used: the UEFI GOP mode Limine chose.
    let framebuffer_problem: Option<(u16, u8)> = unsafe {
        let response = FRAMEBUFFER_REQUEST.response;
        if response.is_null() || (*response).framebuffer_count < 1 {
            Some((0, 0))
        } else {
            let fb = &**(*response).framebuffers;
            if fb.memory_model != limine::FRAMEBUFFER_MEMORY_MODEL_RGB || fb.bpp != 32 {
                Some((fb.bpp, fb.memory_model))
            } else {
                // The console early, so a refusal or a panic shows on screen.
                console::init(fb.address, fb.width, fb.height, fb.pitch);
                // For sys_framebuffer_map (bzdisplayd).
                display::store(
                    fb.address,
                    fb.width, fb.height, fb.pitch,
                    fb.bpp,
                    fb.red_mask_size,   fb.red_mask_shift,
                    fb.green_mask_size, fb.green_mask_shift,
                    fb.blue_mask_size,  fb.blue_mask_shift,
                    hhdm_offset,
                );
                None
            }
        }
    };

    console::println(concat!("Bazzulto OS ", bazzulto_release!(), " booting..."));

    // --- Step 2b: the bootloader honoured base revision 6 ---
    // SAFETY: Limine wrote the tag before entry; nothing else writes it.
    let base_revision_tag = unsafe { core::ptr::read_volatile(&raw const BASE_REVISION) };
    if !limine::base_revision_supported(&base_revision_tag) {
        platform::refuse("bootloader does not support Limine base revision 6 (Limine \"Base Revisions\")");
    }

    // --- Step 3: print bootloader info ---
    unsafe {
        if !BOOTLOADER_INFO_REQUEST.response.is_null() {
            let resp = &*BOOTLOADER_INFO_REQUEST.response;
            console::print_str("Bootloader: ");
            console::print_str(cstr_to_str(resp.name));
            console::print_str(" ");
            console::println(cstr_to_str(resp.version));
        }
    }

    // --- Step 4: print HHDM info ---
    {
        use core::fmt::Write;
        let _ = writeln!(console::ConsoleWriter, "HHDM offset: {:#018x}", hhdm_offset);
    }

    // --- Step 5: count usable physical memory ---
    let usable_pages = unsafe {
        if MEMMAP_REQUEST.response.is_null() {
            platform::refuse("no memory map from the bootloader (Limine Memory Map Feature, BBR DEN0044 §6.4.1)");
        }
        let resp = &*MEMMAP_REQUEST.response;
        let mut pages: u64 = 0;
        for i in 0..resp.entry_count as usize {
            let entry = &**resp.entries.add(i);
            if entry.entry_type == limine::MEMMAP_USABLE {
                pages += entry.length / 4096;
            }
        }
        pages
    };

    {
        use core::fmt::Write;
        let _ = writeln!(
            console::ConsoleWriter,
            "Physical memory: {} pages usable",
            usable_pages
        );
    }

    // --- Step 6: print kernel load address ---
    unsafe {
        if !KERNEL_ADDRESS_REQUEST.response.is_null() {
            let resp = &*KERNEL_ADDRESS_REQUEST.response;
            use core::fmt::Write;
            let _ = writeln!(
                console::ConsoleWriter,
                "Kernel: phys {:#018x}  virt {:#018x}",
                resp.physical_base, resp.virtual_base
            );
        }
    }

    console::println("Phase 1 complete — framebuffer operational.");

    // -----------------------------------------------------------------------
    // Phase 1b: what machine is this?
    //
    // The firmware's description of the machine (ACPI or a devicetree,
    // docs/specs/arm-platform-baseline.md §1) says where every device is.
    // It must be read now: memory_init maps the device registers it names,
    // and nothing else can be reached before that. A machine the baseline
    // does not accept is refused here, on the framebuffer.
    // -----------------------------------------------------------------------
    let memmap_resp = unsafe {
        if MEMMAP_REQUEST.response.is_null() {
            platform::refuse("no memory map from the bootloader (Limine Memory Map Feature, BBR DEN0044 §6.4.1)");
        }
        &*MEMMAP_REQUEST.response
    };
    unsafe {
        // The RSDP is an HHDM address from Limine base revision 4 on
        // (Limine "RSDP Feature"); no response, no ACPI.
        let rsdp = if RSDP_REQUEST.response.is_null() || (*RSDP_REQUEST.response).address.is_null() {
            None
        } else {
            Some((*RSDP_REQUEST.response).address as *const u8)
        };
        // The DTB pointer is an HHDM address in bootloader-reclaimable
        // memory (Limine "Device Tree Blob Feature"); no response, no DTB.
        let devicetree = if DEVICE_TREE_BLOB_REQUEST.response.is_null() {
            None
        } else {
            let address = (*DEVICE_TREE_BLOB_REQUEST.response).address;
            if address.is_null() { None } else { Some(address as *const u8) }
        };
        hal::platform::discover(rsdp, devicetree, hhdm_offset, memmap_resp);
    }

    // -----------------------------------------------------------------------
    // Phase 2: memory subsystem
    // -----------------------------------------------------------------------

    // Kernel address: needed to map the kernel image into our own page table.
    let (kernel_phys_base, kernel_virt_base) = unsafe {
        if KERNEL_ADDRESS_REQUEST.response.is_null() {
            platform::refuse("no executable address from the bootloader (Limine Executable Address Feature)");
        }
        let resp = &*KERNEL_ADDRESS_REQUEST.response;
        (resp.physical_base, resp.virtual_base)
    };

    unsafe {
        match memory::memory_init(
            hhdm_offset,
            memmap_resp,
            kernel_phys_base,
            kernel_virt_base,
        ) {
            Ok(()) => {}
            Err(e) => {
                uart::puts("FATAL: memory_init failed: ");
                uart::puts(match e {
                    memory::MapError::OutOfPhysicalMemory => "out of physical memory\r\n",
                    memory::MapError::UnalignedAddress    => "unaligned address\r\n",
                });
                halt();
            }
        }
    }

    {
        use core::fmt::Write;
        let _ = writeln!(console::ConsoleWriter, "Physical memory initialised.");
        let _ = writeln!(console::ConsoleWriter, "Virtual memory: kernel page table active.");
        let _ = writeln!(console::ConsoleWriter, "Heap: operational.");
        let _ = writeln!(console::ConsoleWriter, "Phase 2 complete.");
    }

    // The kernel page table maps the device registers now, so the serial
    // console can start.
    // SAFETY: once, after discovery and after memory_init mapped the UART.
    unsafe { hal::uart::init(hhdm_offset) };
    uart::puts(concat!("Bazzulto OS ", bazzulto_release!(), " booting...\r\n"));
    uart::puts("Phase 2 complete.\r\n");
    match framebuffer_problem {
        None => {}
        Some((0, 0)) => uart::puts("[display] no framebuffer: the console is the UART only\r\n"),
        Some((bits_per_pixel, memory_model)) => {
            use core::fmt::Write;
            let _ = write!(uart::UartWriter,
                "[display] framebuffer format {} bpp model {} not supported: no screen console\r\n",
                bits_per_pixel, memory_model);
        }
    }
    {
        use core::fmt::Write;
        let level = arch::arm64::cpu::current_exception_level();
        let _ = writeln!(
            console::ConsoleWriter,
            "Limine base revision {}, kernel at EL{}{}",
            limine::REQUESTED_BASE_REVISION,
            level,
            if level == 2 { " (VHE)" } else { "" }
        );
    }

    // -----------------------------------------------------------------------
    // Phase 3: exceptions + GIC + timer
    // -----------------------------------------------------------------------

    unsafe {
        // The boot CPU's per-CPU block first: `platform_init` unmasks IRQs,
        // and the first timer tick reads it (`smp::current_cpu`). Set any
        // later, a tick that comes before it finds TPIDR_EL1 still zero and
        // panics; it did, on a host slow enough to let 10 ms pass. The boot
        // CPU is always cpu_id 0 (Phase 3.5).
        smp::per_cpu_init(0);
        // The bootloader's boot time (Limine "Date at Boot Feature"), if any.
        let boot_time = if DATE_AT_BOOT_REQUEST.response.is_null() {
            None
        } else {
            Some((*DATE_AT_BOOT_REQUEST.response).timestamp)
        };
        // `dma=noncoherent` on the command line: cache maintenance for every
        // device, read before the drivers decide (`platform::init` registers
        // the virtio devices with their coherence).
        let file_response = KERNEL_FILE_REQUEST.response;
        if !file_response.is_null() && !(*file_response).kernel_file.is_null() {
            if cmdline_get_value((*(*file_response).kernel_file).cmdline, b"dma") == Some(b"noncoherent") {
                hal::platform::assume_non_coherent_dma();
            }
        }
        hal::platform::init(hhdm_offset, boot_time);
    }

    {
        use core::fmt::Write;
        let _ = writeln!(console::ConsoleWriter, "Phase 3 complete — GIC + timer + exceptions active.");
    }
    uart::puts("Phase 3 complete.\r\n");

    // Secondary cores are not started: they stay powered off as the
    // firmware handed them over (Arm BBR DEN0044 §5), and the kernel makes
    // no Limine MP request, which would start them all and park them in
    // bootloader memory. Bringing them up with PSCI CPU_ON is the SMP
    // milestone (roadmap v1.3); docs/specs/arm-platform-baseline.md §9.

    // -----------------------------------------------------------------------
    // Phase 4: scheduler + file system + user processes
    // -----------------------------------------------------------------------

    // 4a. Initialise the scheduler (creates the idle process).
    let scheduler_ready = unsafe { scheduler::scheduler_init() };
    if !scheduler_ready {
        uart::puts("FATAL: scheduler_init failed\r\n");
        halt();
    }
    uart::puts("Scheduler initialised.\r\n");

    // 4b. Initialise virtio devices (disk + keyboard).
    unsafe {
        hal::disk::init(hhdm_offset);
        hal::keyboard::init(hhdm_offset);
    }
    uart::puts("VirtIO devices initialised.\r\n");

    // 4c. Initialise VFS (tmpfs root + devfs at /dev).
    unsafe {
        fs::vfs_init();
    }
    uart::puts("VFS initialised.\r\n");

    // 4d. Initialise block devices and mount FAT32 partitions.
    //
    // The partition to mount as "/" is identified by the `root=` value from
    // the Limine kernel cmdline (e.g. `cmdline: root=bazzulto`).  The value
    // is compared case-insensitively against each partition's FAT32 volume
    // label (BPB bytes 43–53, space-padded).
    //
    // If `root=` is absent, the first FAT32 partition is mounted as "/" (same
    // behaviour as before).  Additional partitions are mounted at
    // /mnt/disk{letter}{N}.
    uart::puts("[storage] initializing...\r\n");
    {
        // Read root= from Limine kernel cmdline.
        let root_label: Option<&[u8]> = unsafe {
            let resp = KERNEL_FILE_REQUEST.response;
            if resp.is_null() {
                uart::puts("[storage] no kernel file response — root= not available\r\n");
                None
            } else {
                let file = (*resp).kernel_file;
                if file.is_null() {
                    None
                } else {
                    let cmdline = cmdline_get_value((*file).cmdline, b"root");
                    if let Some(label) = cmdline {
                        uart::puts("[storage] root= label: ");
                        uart::puts(core::str::from_utf8(label).unwrap_or("?"));
                        uart::puts("\r\n");
                    }
                    cmdline
                }
            }
        };

        // Btrfs mount options from `rootflags=` (comma-separated, Linux's
        // name for the root file system's options), e.g. `rootflags=commit=5`.
        // The kernel also mounts /home/user itself, with the same options.
        let btrfs_mount_options: &str = unsafe {
            let resp = KERNEL_FILE_REQUEST.response;
            let file = if resp.is_null() { core::ptr::null_mut() } else { (*resp).kernel_file };
            if file.is_null() {
                ""
            } else {
                cmdline_get_value((*file).cmdline, b"rootflags")
                    .and_then(|value| core::str::from_utf8(value).ok())
                    .unwrap_or("")
            }
        };

        let disk_count = hal::disk::disk_count();
        if disk_count == 0 {
            uart::puts("[storage] no block devices\r\n");
        }
        let mut root_mounted = false;
        for disk_index in 0..disk_count {
            let disk = match hal::disk::get_disk(disk_index) {
                Some(device) => device,
                None => continue,
            };
            let partitions = fs::partition::enumerate_partitions(disk, disk_index);
            for partition in partitions {
                // ── Btrfs probe ─────────────────────────────────────────────
                // Check for Btrfs superblock magic (_BHRfS_M at 64 KiB).
                // Btrfs is the default root filesystem from v1.0 onward.
                //
                // Root selection: match the Btrfs volume label against the
                // root= cmdline value (same as FAT32).  If root= is absent,
                // fall back to label "BAZZULTO".
                if fs::btrfs::btrfs_probe(&partition.disk, partition.start_lba) {
                    // Determine if this Btrfs partition should be root.
                    //
                    // Match logic:
                    // - root=BAZZULTO   → match by label (case-insensitive)
                    // - root=UUID=...   → UUID is FAT32-specific, so fall back
                    //                     to default label match ("BAZZULTO")
                    // - root= absent    → match default label "BAZZULTO"
                    let btrfs_label = fs::btrfs::btrfs_label(&*partition.disk, partition.start_lba);
                    let is_root_candidate = if !root_mounted {
                        match &btrfs_label {
                            Some(vol_label) => {
                                let is_uuid_root = root_label.map_or(false, |l|
                                    l.len() > 5 && l[..5].eq_ignore_ascii_case(b"UUID="));
                                if is_uuid_root || root_label.is_none() {
                                    // UUID= is FAT32-specific or no root= at all:
                                    // default to matching label "BAZZULTO".
                                    vol_label == "BAZZULTO"
                                } else if let Some(label) = root_label {
                                    // root= is a plain label: match directly.
                                    vol_label.as_bytes().eq_ignore_ascii_case(label)
                                } else {
                                    false
                                }
                            }
                            None => false,
                        }
                    } else {
                        false
                    };

                    if is_root_candidate {
                        // Mounted only once it is known to be the root: a
                        // mounted volume keeps uncommitted changes in memory,
                        // so a second instance on the same partition (the
                        // deferred mount below) would commit over the first.
                        let btrfs_root = match fs::btrfs::btrfs_mount(
                            partition.disk.clone(), partition.start_lba, btrfs_mount_options,
                        ) {
                            Some(root) => root,
                            None => {
                                uart::puts("[storage] Btrfs probe passed but mount failed — skipping\r\n");
                                continue;
                            }
                        };
                        unsafe { fs::vfs_mount("/", btrfs_root, &partition.device_path(), "btrfs"); }
                        uart::puts("[storage] Btrfs mounted as / (label: ");
                        if let Some(ref l) = btrfs_label {
                            uart::puts(l);
                        }
                        uart::puts(")\r\n");
                        root_mounted = true;
                    } else {
                        // Non-root Btrfs: defer until root is mounted.
                        uart::puts("[storage] Btrfs partition deferred (label: ");
                        if let Some(ref l) = btrfs_label {
                            uart::puts(l);
                        }
                        uart::puts(")\r\n");
                    }
                    continue;
                }

                // ── BAFS probe ──────────────────────────────────────────────
                // Check for BAFS magic before FAT32.  Any partition type may
                // carry a BAFS filesystem (BAFS does not have a reserved MBR
                // type byte yet).  The probe reads one sector and is cheap.
                if fs::bafs_driver::bafs_probe(&partition.disk, partition.start_lba) {
                    let bafs_root = match fs::bafs_driver::bafs_mount_partition(
                        partition.disk.clone(), partition.start_lba
                    ) {
                        Some(root) => root,
                        None => {
                            uart::puts("[storage] BAFS probe passed but mount failed — skipping\r\n");
                            continue;
                        }
                    };
                    let mount_path = partition.mount_path();
                    unsafe {
                        let dir_name = mount_path.trim_start_matches("/mnt/");
                        if let Ok((mnt_inode, _)) = fs::vfs_resolve_parent("/mnt/placeholder") {
                            let _ = mnt_inode.mkdir(dir_name);
                        }
                        fs::vfs_mount(&mount_path, bafs_root, &partition.device_path(), "bafs");
                    }
                    uart::puts("[storage] BAFS mounted at ");
                    uart::puts(&mount_path);
                    uart::puts("\r\n");
                    continue;
                }

                // ── FAT32 probe ─────────────────────────────────────────────
                if !partition.is_fat32_candidate() { continue; }
                let fat32_volume = match fs::fat32::fat32_init_partition(
                    partition.disk.clone(), partition.start_lba
                ) {
                    Some(vol) => vol,
                    None => continue,
                };
                let Some(fat32_root) = fs::fat32::fat32_root_inode(fat32_volume.clone()) else { continue };

                // Decide whether this partition should become the root mount.
                // - If root=UUID=XXXX-XXXX: match by FAT32 Volume Serial Number.
                // - If root=LABEL:          match by volume label (fallback for
                //                           development without a fixed UUID).
                // - If root= absent:        mount the first FAT32/Btrfs found as root.
                let is_root_candidate = match root_label {
                    Some(label) => {
                        if let Some(target_uuid) = parse_uuid_root(label) {
                            let vol_uuid = fs::fat32::fat32_volume_uuid(&fat32_volume);
                            vol_uuid == target_uuid
                        } else {
                            let vol = fs::fat32::fat32_volume_label(&fat32_volume);
                            volume_label_matches(&vol, label)
                        }
                    }
                    None => !root_mounted,
                };

                if is_root_candidate && !root_mounted {
                    // Mount as the root filesystem.
                    // The root partition is always named //dev:diska:1/ by convention —
                    // it is the canonical "first data disk" regardless of which physical
                    // virtio-mmio slot it occupies (that slot depends on firmware/QEMU
                    // enumeration order, not on OS-level disk identity).
                    unsafe { fs::vfs_mount("/", fat32_root, "//dev:diska:1/", "fat32"); }
                    uart::puts("[storage] FAT32 mounted as /\r\n");
                    root_mounted = true;
                } else {
                    // Additional partition — deferred to bzinit via
                    // /system/config/disk-mounts.  Do not mount here.
                    uart::puts("[storage] additional partition found, deferred to bzinit\r\n");
                }
            }
        }
        if !root_mounted {
            // No root volume: nothing to run, so stop with the baseline's
            // refusal (§11) instead of failing later on a missing bzinit.
            // Under ACPI this is the expected end of the boot until
            // virtio-pci (release 1.1 phase P6): QEMU describes its
            // virtio-mmio disks only in AML, which Bazzulto does not read.
            if root_label.is_some() {
                uart::puts("[storage] root= in limine.conf names a volume no disk has\r\n");
            }
            platform::refuse_with_prefix(
                "[storage] refused: ",
                "no disk with a Btrfs volume labelled BAZZULTO on a supported controller",
            );
        }

        // Second pass: mount deferred Btrfs partitions now that root is mounted.
        // The first non-root Btrfs volume is mounted at /home/user.
        if root_mounted {
            let mut home_mounted = false;
            for disk_index in 0..disk_count {
                if home_mounted { break; }
                let disk = match hal::disk::get_disk(disk_index) {
                    Some(device) => device,
                    None => continue,
                };
                let partitions = fs::partition::enumerate_partitions(disk, disk_index);
                for partition in partitions {
                    if home_mounted { break; }
                    if !fs::btrfs::btrfs_probe(&partition.disk, partition.start_lba) {
                        continue;
                    }
                    let btrfs_label = fs::btrfs::btrfs_label(&*partition.disk, partition.start_lba);
                    let is_root = btrfs_label.as_deref() == Some("BAZZULTO");
                    if is_root { continue; } // Skip the root partition.

                    let btrfs_root = match fs::btrfs::btrfs_mount(
                        partition.disk.clone(), partition.start_lba, btrfs_mount_options,
                    ) {
                        Some(root) => root,
                        None => continue,
                    };
                    unsafe {
                        fs::vfs_mount("/home/user", btrfs_root, &partition.device_path(), "btrfs");
                    }
                    uart::puts("[storage] Btrfs mounted at /home/user (label: ");
                    if let Some(ref l) = btrfs_label {
                        uart::puts(l);
                    }
                    uart::puts(")\r\n");
                    home_mounted = true;
                }
            }
        }
    }
    uart::puts("[storage] ready\r\n");

    // 4e. Spawn bzinit as PID 1 from the VFS (FAT32 disk).
    //
    // All userspace binaries now live on the disk image rather than being
    // embedded in the kernel binary.  The kernel simply reads bzinit from
    // /system/bin/bzinit and launches it; bzinit then starts all services.
    unsafe {
        // Mark bzinit as kernel-exec-only before spawning it.
        // This ensures no userspace process can re-exec bzinit after boot.
        // Reference: docs/features/Binary Permission Model.md §INODE_KERNEL_EXEC_ONLY.
        fs::vfs_mark_kernel_exec_only("/system/bin/bzinit");

        // Spawn bzinit as PID 1.
        let spawn_result = scheduler::with_scheduler(|sched| {
            loader::spawn_from_vfs(sched, "/system/bin/bzinit")
        });
        match spawn_result {
            Ok(pid) => {
                // Register PID 1 with the scheduler for orphan reparenting.
                scheduler::with_scheduler(|sched| sched.set_init_pid(pid));

                // Grant bzinit all capabilities and root identity.
                // PID 1 is the system init — it runs as uid=0 ("system")
                // and distributes narrower identity/permissions to children.
                scheduler::with_scheduler(|sched| {
                    if let Some(process) = sched.process_mut(pid) {
                        process.capabilities = crate::process::CAP_ALL;
                        process.uid  = 0;
                        process.gid  = 0;
                        process.euid = 0;
                        process.egid = 0;
                        process.suid = 0;
                        process.sgid = 0;
                    }
                });

                uart::puts("Spawned bzinit as PID ");
                uart::put_hex(pid.index as u64);
                uart::puts(" (PID 1 — init)\r\n");
            }
            Err(_) => {
                uart::puts("FATAL: failed to spawn bzinit — system cannot boot\r\n");
                crate::drivers::console::console_panic_screen(
                    "Failed to spawn /system/bin/bzinit — system cannot boot.\n\
                     \n\
                     The root filesystem was mounted but bzinit could not be\n\
                     loaded.  Verify that the disk image contains a valid ELF\n\
                     at /system/bin/bzinit."
                );
                loop { core::hint::spin_loop(); }
            }
        }
    }

    // 4e. Enable TTBR0 walks (required before any eret to EL0).
    memory::virtual_memory::PageTable::enable_user_space();

    {
        use core::fmt::Write;
        let _ = writeln!(console::ConsoleWriter, "Phase 4 complete — scheduler active.");
    }
    uart::puts("Phase 4 complete.\r\n");

    // 4f. Hand off to the scheduler.  The idle process runs wfe in a loop.
    // The timer IRQ (Phase 3) will preempt when the first user process is ready.
    //
    // `schedule_next()` acquires the scheduler spinlock, calls schedule()
    // (which may context-switch to another process), and releases the lock.
    // Using schedule_next() rather than with_scheduler + schedule() is
    // necessary because schedule() releases the spinlock before context_switch()
    // and reacquires it after; the outer with_scheduler would double-release.
    loop {
        unsafe {
            scheduler::schedule_next();
            // Nothing else wants the CPU: a due Btrfs commit runs here.
            fs::btrfs::commit_due_volumes();
            scheduler::idle_wait_for_interrupt();
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Convert a NUL-terminated C string pointer to a Rust &str.
///
/// # Safety
/// `ptr` must point to a valid NUL-terminated byte sequence.
unsafe fn cstr_to_str(ptr: *const u8) -> &'static str {
    if ptr.is_null() {
        return "<null>";
    }
    let mut len = 0usize;
    while *ptr.add(len) != 0 {
        len += 1;
    }
    core::str::from_utf8_unchecked(core::slice::from_raw_parts(ptr, len))
}
