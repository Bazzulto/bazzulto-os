// platform/qemu_virt/mod.rs — QEMU virt platform initialisation.
//
// This module owns the global GIC and Timer instances and provides the
// `irq_dispatch()` function called by the exception handlers.
//
// Physical MMIO addresses for QEMU virt (verified from QEMU-generated DTB
// — see CLAUDE.md "Verified machine facts"):
//   GIC distributor:   0x08000000
//   GIC CPU interface: 0x08010000
//   PL011 UART:        0x09000000, interrupt SPI 1 (INTID 33)
//
// These constants are the ONLY place in the Rust kernel where QEMU virt
// addresses appear; all other code receives them as parameters.

pub mod keyboard_virtio;
pub mod rtc;
pub mod virtio_blk;
pub mod virtio_mmio;

// Transitional: callers outside platform/ still name `qemu_virt::timer`
// until they are routed through `hal::timer`.
pub use crate::arch::arm64::timer;

use crate::arch::arm64::gic::{self, InterruptPriority, INTID_SPURIOUS};

use crate::drivers::uart;
use crate::platform::dtb;
use crate::platform::platform_trait::{DetectedPlatform, platform_set};

// ---------------------------------------------------------------------------
// QEMU virt MMIO physical base addresses (fallback defaults)
// Reference: QEMU hw/arm/virt.c, virt_memmap[].
// ---------------------------------------------------------------------------

/// GIC Distributor physical base address on QEMU virt.
pub const GICD_PHYS_BASE: u64 = 0x08000000;

/// GIC CPU Interface physical base address on QEMU virt.
pub const GICC_PHYS_BASE: u64 = 0x08010000;

/// PL011 UART0 physical base address on QEMU virt.
pub const UART_PHYS_BASE: u64 = 0x09000000;

/// GIC interrupt ID of the PL011's UARTINTR on QEMU virt: SPI 1, so INTID
/// 32 + 1 (GIC IHI 0048B §2.2.1: SPIs start at INTID 32). The
/// QEMU-generated DTB gives the node `pl011@9000000`
/// `interrupts = <0x00 0x01 0x04>` (GIC_SPI 1, IRQ_TYPE_LEVEL_HIGH); QEMU
/// hw/arm/virt.c `a15irqmap[VIRT_UART] = 1`.
pub const INTID_UART: u32 = 33;

/// GIC interrupt ID of the EL1 physical timer: PPI 14, INTID 30. Arm BSA
/// DEN0094 recommends this INTID and the QEMU-generated DTB node `timer`
/// gives it (`interrupts = <1 14 ...>`, the second entry); a firmware
/// description may give another, which P2 reads.
pub const INTID_TIMER: u32 = 30;

// ---------------------------------------------------------------------------
// Initialisation
// ---------------------------------------------------------------------------

/// Initialise all platform hardware: GIC, then timer.
///
/// `hhdm_offset` is the HHDM direct-map offset for MMIO virtual address
/// calculation.
///
/// `dtb_addr` is the physical address of the Device Tree Blob provided by
/// Limine.  Pass 0 if no DTB is available; the QEMU virt defaults are used.
///
/// Must be called after the memory subsystem is up (HHDM mapped) so that
/// MMIO registers are accessible via the HHDM virtual addresses.
///
/// After this function returns:
///   - VBAR_EL1 is set to the Rust exception vector table.
///   - The GIC distributor and CPU interface are enabled.
///   - The EL1 physical timer interrupt (INTID 30) is enabled and armed.
///   - IRQs are unmasked (DAIF.I = 0).
///
/// # Safety
/// Must be called from a single-threaded EL1 context.
pub unsafe fn platform_init(hhdm_offset: u64, dtb_addr: u64) {
    // --- Step 1: detect hardware platform from DTB or fall back to defaults ---

    let dtb_info = if dtb_addr != 0 {
        let dtb_ptr = (dtb_addr + hhdm_offset) as *const u8;
        match dtb::parse_dtb(dtb_ptr) {
            Some(info) => {
                uart::puts("DTB: parsed successfully\r\n");
                info
            }
            None => {
                uart::puts("DTB: parse failed — using QEMU virt defaults\r\n");
                dtb::DtbInfo::qemu_virt_defaults()
            }
        }
    } else {
        uart::puts("DTB: not provided — using QEMU virt defaults\r\n");
        dtb::DtbInfo::qemu_virt_defaults()
    };

    // Store the detected platform description for use by other subsystems.
    platform_set(DetectedPlatform {
        uart_phys_base:     dtb_info.uart_phys_base,
        gicd_phys_base:     dtb_info.gicd_phys_base,
        gicc_phys_base:     dtb_info.gicc_phys_base,
        gicr_phys_base:     dtb_info.gicr_phys_base,
        gic_version:        dtb_info.gic_version,
        timer_intid:        dtb_info.timer_intid,
        total_memory_bytes: dtb_info.total_memory_bytes,
        cpu_count:          dtb_info.cpu_count,
    });

    // --- Step 2: enumerate the virtio-mmio bus ---
    virtio_mmio::enumerate(hhdm_offset);

    // --- Step 3: initialise the interrupt controller ---
    gic::init(
        dtb_info.gic_version,
        dtb_info.gicd_phys_base,
        dtb_info.gicc_phys_base,
        dtb_info.gicr_phys_base,
        hhdm_offset,
    );
    // Enable the EL1 physical timer PPI.
    gic::enable_interrupt(INTID_TIMER, InterruptPriority::Timer);

    uart::puts("GIC: initialised\r\n");

    // --- Step 4: initialise the timer ---
    timer::init();
    uart::puts("Timer: armed\r\n");

    // --- Step 4b: initialise the PL031 RTC and record boot-time wall clock ---
    let pl031_rtc = rtc::Pl031Rtc::new(hhdm_offset);
    pl031_rtc.enable();
    let boot_rtc_seconds = pl031_rtc.read_seconds() as u64;
    rtc::set_boot_rtc_seconds(boot_rtc_seconds);
    // Also populate the vDSO data page so fast clock_gettime can read it from EL0.
    crate::vdso::vdso_set_boot_rtc_seconds(boot_rtc_seconds);
    uart::puts("RTC: PL031 enabled\r\n");

    // --- Step 4c: serial input by interrupt (drivers/uart.rs) ---
    gic_enable_interrupt(INTID_UART);
    uart::enable_receive_interrupt();
    uart::puts("UART: receive interrupt enabled\r\n");

    // --- Step 5: install exception vectors and unmask IRQs ---
    crate::arch::arm64::exceptions::exceptions_init();

    uart::puts("Exceptions: VBAR_EL1 set, IRQs unmasked\r\n");
}

// ---------------------------------------------------------------------------
// IRQ dispatch — called from exception handlers in exceptions/mod.rs
// ---------------------------------------------------------------------------

/// Dispatch one pending interrupt from the GIC.
///
/// Called from `exception_handler_irq_el1` and `exception_handler_irq_el0`
/// in the exception handler module.
pub fn irq_dispatch() {
    let intid = unsafe { gic::acknowledge() };

    match intid {
        INTID_SPURIOUS => {
            // Spurious interrupt — GIC indicated no pending interrupt.
            // Per IHI 0048B §3.3 / IHI 0069: do NOT send EOI for spurious interrupts.
        }
        INTID_TIMER => {
            timer::handle_interrupt(0);
            unsafe { gic::end_of_interrupt(intid) };
        }
        INTID_UART => {
            unsafe { uart::receive_interrupt() };
            unsafe { gic::end_of_interrupt(intid) };
        }
        other => {
            // Check if this is a virtio-blk or virtio-keyboard IRQ.
            // Up to MAX_BLKS=4 disk instances may be registered; check each one.
            let keyboard_irq = crate::platform::qemu_virt::keyboard_virtio::keyboard_get_irq_id();
            let mut handled_as_disk = false;
            for disk_index in 0..4usize {
                let disk_irq = crate::platform::qemu_virt::virtio_blk::disk_get_irq_id(disk_index);
                if disk_irq != 0 && other == disk_irq {
                    unsafe { crate::platform::qemu_virt::virtio_blk::disk_irq_handler(disk_index) };
                    handled_as_disk = true;
                    break;
                }
            }
            if handled_as_disk {
                // already handled
            } else if other == keyboard_irq && keyboard_irq != 0 {
                unsafe { crate::platform::qemu_virt::keyboard_virtio::keyboard_irq_handler() };
            } else {
                uart::puts("IRQ: unexpected INTID ");
                uart::put_hex(other as u64);
                uart::puts("\r\n");
            }
            unsafe { gic::end_of_interrupt(other) };
        }
    }
}

/// Initialise the GIC CPU interface for the calling AP core.
///
/// # Safety
/// Must be called after `platform_init()` has run on the BSP.
pub unsafe fn ap_gic_cpu_interface_init() {
    gic::secondary_cpu_interface_init();
}

/// Arm the EL1 physical timer on the calling AP core.
///
/// # Safety
/// Must be called from EL1 after `platform_init()`.
pub unsafe fn ap_timer_arm_this_core() {
    timer::arm_this_core();
}

// ---------------------------------------------------------------------------
// HAL delegation helpers — called from hal::irq, hal::timer, hal::disk, etc.
// ---------------------------------------------------------------------------

/// Return the list of MMIO regions that must be mapped in the kernel page table.
pub fn platform_mmio_regions() -> &'static [crate::hal::MmioRegion] {
    // GIC and UART regions are mapped by the memory subsystem already.
    // Return empty slice; MMIO is accessed through HHDM.
    &[]
}

/// Enable interrupt `intid` in the GIC distributor.
///
/// # Safety
/// Must be called after platform_init.
pub unsafe fn gic_enable_interrupt(intid: u32) {
    gic::enable_interrupt(intid, InterruptPriority::Peripheral);
}

/// Acknowledge the highest-priority pending interrupt.
///
/// # Safety
/// Must be called from an IRQ handler.
pub unsafe fn gic_acknowledge() -> u32 {
    gic::acknowledge()
}

/// Signal end-of-interrupt.
///
/// # Safety
/// Must be called after handling the interrupt.
pub unsafe fn gic_end_of_interrupt(intid: u32) {
    gic::end_of_interrupt(intid);
}

/// Handle the timer IRQ (rearm the timer).
///
/// # Safety
/// Must be called from an IRQ handler.
pub unsafe fn timer_handle_irq() {
    timer::handle_interrupt(0);
}
