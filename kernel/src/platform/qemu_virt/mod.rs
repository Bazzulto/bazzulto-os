// platform/qemu_virt/mod.rs - The QEMU `virt` board: its facts and its bring-up order.
//
// What is left here is what is specific to this machine, not to the Arm
// architecture: the physical addresses and interrupt numbers of its
// devices (from the QEMU-generated DTB, see CLAUDE.md "Verified machine
// facts"), the PL031 RTC, the PSCI conduit, and the virtio-mmio bus with
// its block and keyboard drivers. The Arm-architected drivers it brings up
// live in `arch/arm64/` (GIC, Generic Timer, PSCI) and `drivers/` (PL011).
//
// Only `hal/` calls into this module (checked by
// tools/check_hardware_boundary.py). The constants below are the debt P2
// removes by reading the devicetree; until then this file and `dtb.rs` are
// where QEMU `virt` addresses may appear.

pub mod keyboard_virtio;
pub mod rtc;
pub mod virtio_blk;
pub mod virtio_mmio;

// Transitional: callers outside platform/ still name `qemu_virt::timer`
// until they are routed through `hal::timer`.
pub use crate::arch::arm64::timer;

use crate::arch::arm64::gic::{self, InterruptPriority};
use crate::arch::arm64::psci;
use crate::hal::MmioRegion;

use crate::drivers::uart;
use crate::platform::dtb;
use crate::platform::platform_trait::{DetectedPlatform, platform_set};

// ---------------------------------------------------------------------------
// QEMU virt MMIO physical base addresses (fallback defaults)
// Reference: QEMU hw/arm/virt.c, virt_memmap[].
// ---------------------------------------------------------------------------

/// GIC Distributor physical base address on QEMU virt.
const GICD_PHYS_BASE: u64 = 0x08000000;

/// GIC CPU Interface physical base address on QEMU virt.
const GICC_PHYS_BASE: u64 = 0x08010000;

/// PL011 UART0 physical base address on QEMU virt.
pub const UART_PHYS_BASE: u64 = 0x09000000;

/// Base of the virtio-mmio window: 32 slots of 0x200 bytes
/// (`virtio_mmio::VIRTIO_MMIO_BASE`, QEMU hw/arm/virt.c `virt_memmap[VIRT_MMIO]`).
const VIRTIO_MMIO_WINDOW_SIZE: u64 = virtio_mmio::VIRTIO_MMIO_STRIDE * virtio_mmio::VIRTIO_MMIO_COUNT as u64;

/// The PSCI conduit: the QEMU-generated DTB node `psci` has
/// `method = "hvc"` (QEMU runs the guest at EL1 and emulates PSCI as the
/// hypervisor). P3 reads it from the FADT, P2 from the devicetree.
pub const PSCI_CONDUIT: psci::Conduit = psci::Conduit::Hvc;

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
    crate::hal::irq::set_handler(INTID_TIMER, timer::handle_interrupt, 0);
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
    crate::hal::clock::set_boot_time(pl031_rtc.read_seconds() as u64);
    uart::puts("RTC: PL031 enabled\r\n");

    // --- Step 4c: serial input by interrupt (drivers/uart.rs) ---
    crate::hal::irq::set_handler(INTID_UART, uart_interrupt, 0);
    crate::hal::irq::enable(INTID_UART);
    uart::enable_receive_interrupt();
    uart::puts("UART: receive interrupt enabled\r\n");

    // --- Step 5: install exception vectors and unmask IRQs ---
    crate::arch::arm64::exceptions::exceptions_init();

    uart::puts("Exceptions: VBAR_EL1 set, IRQs unmasked\r\n");
}

/// The PL011's receive interrupt handler, registered for `INTID_UART`.
fn uart_interrupt(_argument: usize) {
    // SAFETY: called from the EL1 IRQ handler after `uart::early_init`.
    unsafe { uart::receive_interrupt() };
}

/// Initialise the GIC CPU interface and arm the timer on the calling
/// secondary core. Both are banked per PE: the GICC registers (IHI 0048B
/// §4.4) and CNTP_CTL_EL0 / CNTP_CVAL_EL0 (ARM ARM DDI 0487 §D11.2).
///
/// # Safety
/// Must be called on the secondary core after `platform_init` ran on the
/// boot CPU.
pub unsafe fn secondary_cpu_init() {
    gic::secondary_cpu_interface_init();
    timer::arm_this_core();
}

/// Device register ranges outside the Limine memory map, which the kernel
/// page table maps as Device memory: the GICv2 distributor and CPU
/// interface, the PL011 and the virtio-mmio window. One 4 KiB page for each
/// GIC frame and the UART is enough for the registers the drivers use.
/// Reference: QEMU hw/arm/virt.c `virt_memmap[]`.
pub fn platform_mmio_regions() -> &'static [MmioRegion] {
    const REGIONS: &[MmioRegion] = &[
        MmioRegion { base: GICD_PHYS_BASE, size: 0x1000 },
        MmioRegion { base: GICC_PHYS_BASE, size: 0x1000 },
        MmioRegion { base: UART_PHYS_BASE, size: 0x1000 },
        MmioRegion { base: virtio_mmio::VIRTIO_MMIO_BASE, size: VIRTIO_MMIO_WINDOW_SIZE },
    ];
    REGIONS
}

// Transitional: `smp::ap_entry` until it calls `hal::platform::secondary_cpu_init`.
pub unsafe fn ap_gic_cpu_interface_init() { gic::secondary_cpu_interface_init(); }
pub unsafe fn ap_timer_arm_this_core() { timer::arm_this_core(); }
