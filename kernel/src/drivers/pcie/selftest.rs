// drivers/pcie/selftest.rs - Prove that a message-signalled interrupt
// reaches the CPU, on the devices QEMU gives for the purpose.
//
// Release 1.1 phase P5 is finished when "a test device raises an interrupt"
// through each path (GICv3 + ITS, GICv3 + GICv2m, GICv2 + GICv2m). The
// regression suite needs the kernel to say so on the serial console, so at
// boot, after IRQs are on, this file looks for two QEMU devices and makes
// each raise one interrupt:
//
// - **`edu`** (vendor 0x1234, device 0x11e8, QEMU `hw/misc/edu.c`), a device
//   QEMU provides to test drivers. It has an MSI capability and a register
//   that raises its interrupt on demand: writing a non-zero value to
//   `0x60` (interrupt raise) makes the device send its MSI; writing the
//   status it reads from `0x24` back to `0x64` (interrupt acknowledge)
//   clears it. That is the simplest device that can raise an MSI at all: no
//   queue, no DMA. It proves the **MSI** path.
// - **A modern virtio-rng** (vendor 0x1af4, device 0x1044), which has an
//   **MSI-X** capability. Making it fire needs the smallest virtio-pci
//   transport that exists: negotiate `VIRTIO_F_VERSION_1`, set up one
//   virtqueue, point its MSI-X vector at table entry 0, hand it one
//   buffer to fill with random bytes and notify it; the device writes the
//   buffer, then its MSI-X message. That is a few dozen lines and uses
//   nothing P6 has to build better (P6's driver replaces it). It proves the
//   **MSI-X** path, including the table in a BAR.
//
// Neither device exists on a real machine that is not a QEMU test machine,
// so there this file does nothing. The log lines the suite checks:
//
//     [msi] self-test: MSI vector of edu <addr> fired (INTID n via ITS|GICv2m)
//     [msi] self-test: MSI-X vector of virtio-rng <addr> fired (INTID n via ITS|GICv2m)
//
// virtio-pci modern (virtio spec 1.1 §4.1): configuration structures are
// found through vendor-specific capabilities (ID 0x09) whose `cfg_type` byte
// says which (1 common, 2 notify) and whose `bar` and `offset` say where.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, AtomicU32, Ordering};
use core::fmt::Write;

use super::interrupt::{self, DeviceInterrupts};
use super::{Address, Device};
use crate::drivers::uart;
use crate::hal::timer;

const EDU_VENDOR: u16 = 0x1234;
const EDU_DEVICE: u16 = 0x11E8;
/// edu register offsets in BAR 0 (QEMU `hw/misc/edu.c`): identification
/// (low byte 0xED), interrupt status, raise, acknowledge.
const EDU_IDENTIFICATION: usize = 0x00;
const EDU_INTERRUPT_STATUS: usize = 0x24;
const EDU_INTERRUPT_RAISE: usize = 0x60;
const EDU_INTERRUPT_ACKNOWLEDGE: usize = 0x64;
const EDU_IDENTIFICATION_LOW_BYTE: u32 = 0xED;

const VIRTIO_VENDOR: u16 = 0x1AF4;
/// A modern (non-transitional) virtio-rng: 0x1040 + device type 4
/// (virtio spec 1.1 §4.1.2.1).
const VIRTIO_RNG_MODERN: u16 = 0x1044;

const CAPABILITY_VENDOR_SPECIFIC: u8 = 0x09;
const VIRTIO_CAP_COMMON: u8 = 1;
const VIRTIO_CAP_NOTIFY: u8 = 2;

// Common configuration structure offsets (virtio spec 1.1 §4.1.4.3).
const COMMON_DRIVER_FEATURE_SELECT: usize = 8;
const COMMON_DEVICE_FEATURE_SELECT: usize = 0;
const COMMON_DEVICE_FEATURE: usize = 4;
const COMMON_DRIVER_FEATURE: usize = 12;
const COMMON_DEVICE_STATUS: usize = 20;
const COMMON_QUEUE_SELECT: usize = 22;
const COMMON_QUEUE_SIZE: usize = 24;
const COMMON_QUEUE_MSIX_VECTOR: usize = 26;
const COMMON_QUEUE_ENABLE: usize = 28;
const COMMON_QUEUE_NOTIFY_OFFSET: usize = 30;
const COMMON_QUEUE_DESCRIPTORS: usize = 32;
const COMMON_QUEUE_DRIVER: usize = 40;
const COMMON_QUEUE_DEVICE: usize = 48;

// Device status bits (§2.1) and the feature bit that makes a device modern.
const STATUS_ACKNOWLEDGE: u8 = 1;
const STATUS_DRIVER: u8 = 2;
const STATUS_DRIVER_OK: u8 = 4;
const STATUS_FEATURES_OK: u8 = 8;
/// VIRTIO_F_VERSION_1 is feature bit 32: bit 0 of feature word 1.
const FEATURE_VERSION_1_WORD: u32 = 1;
const FEATURE_VERSION_1_BIT: u32 = 1;
/// `queue_msix_vector` value for "no vector" (§4.1.4.3).
const NO_VECTOR: u16 = 0xFFFF;

/// Split virtqueue layout inside one page (§2.6): the descriptor table, the
/// available ring and the used ring each at its own aligned offset, then the
/// buffer the device fills.
const QUEUE_SIZE: u16 = 8;
const AVAILABLE_OFFSET: usize = 0x100;
const USED_OFFSET: usize = 0x200;
const BUFFER_OFFSET: usize = 0x800;
const BUFFER_BYTES: u32 = 16;
const DESCRIPTOR_FLAG_WRITE: u16 = 2;

/// How long to wait for an interrupt: 1 second of ticks.
const WAIT_TICKS: u64 = 1000 / timer::TICK_INTERVAL_MS;

static EDU_FIRED: AtomicU32 = AtomicU32::new(0);
static RNG_FIRED: AtomicU32 = AtomicU32::new(0);

fn edu_handler(registers: usize) {
    // SAFETY: `registers` is edu's mapped BAR 0 (`run_edu`).
    unsafe {
        let status = read_volatile((registers + EDU_INTERRUPT_STATUS) as *const u32);
        write_volatile((registers + EDU_INTERRUPT_ACKNOWLEDGE) as *mut u32, status);
    }
    EDU_FIRED.store(1, Ordering::SeqCst);
}

fn rng_handler(_argument: usize) {
    RNG_FIRED.store(1, Ordering::SeqCst);
}

/// Wait with the CPU idle (`wfi`; the timer tick wakes it) until `flag` is
/// set or a second has passed.
fn wait_for(flag: &AtomicU32) -> bool {
    let start = timer::current_tick();
    while flag.load(Ordering::SeqCst) == 0 {
        if timer::current_tick() - start > WAIT_TICKS {
            return false;
        }
        // SAFETY: waiting for an interrupt has no other effect.
        unsafe { core::arch::asm!("wfi", options(nomem, nostack)) };
    }
    true
}

fn report(kind: &str, name: &str, device: &Device, interrupts: &DeviceInterrupts, fired: bool) {
    let mut out = uart::UartWriter;
    if fired {
        let _ = write!(out, "[msi] self-test: {} vector of {} {} fired (INTID {} via {})\r\n", kind, name,
                       Address(device.function.location), interrupts.intid(0), interrupts.controller_name());
    } else {
        let _ = write!(out, "[msi] self-test: {} vector of {} {} did not fire within 1 s (INTID {} via {})\r\n", kind, name,
                       Address(device.function.location), interrupts.intid(0), interrupts.controller_name());
    }
}

pub unsafe fn run() {
    let devices = super::devices();
    if let Some(device) = devices.iter().find(|device| device.function.vendor_id == EDU_VENDOR && device.function.device_id == EDU_DEVICE) {
        run_edu(device);
    }
    if let Some(device) =
        devices.iter().find(|device| device.function.vendor_id == VIRTIO_VENDOR && device.function.device_id == VIRTIO_RNG_MODERN)
    {
        run_virtio_rng(device);
    }
}

unsafe fn run_edu(device: &Device) {
    let Some(registers) = device.bar_virtual_address(0) else { return };
    // Handlers get the register block's address as their argument.
    let Ok(interrupts) = interrupt::enable(device, &[(edu_handler, registers)]) else { return };
    if read_volatile((registers + EDU_IDENTIFICATION) as *const u32) & 0xFF != EDU_IDENTIFICATION_LOW_BYTE {
        let _ = write!(uart::UartWriter, "[msi] self-test: edu identification register is not 0x..ED: not an edu device\r\n");
        return;
    }
    write_volatile((registers + EDU_INTERRUPT_RAISE) as *mut u32, 1);
    let fired = wait_for(&EDU_FIRED);
    report("MSI", "edu", device, &interrupts, fired);
}

/// A virtio capability's BAR address and the dword at `+16` (the notify
/// capability's `notify_off_multiplier`).
struct VirtioStructure {
    address: usize,
    extra: u32,
}

unsafe fn virtio_structure(device: &Device, cfg_type: u8) -> Option<VirtioStructure> {
    let space = &device.ecam;
    use super::config::ConfigSpace;
    let location = device.function.location;
    for capability in device.function.capabilities(space).filter(|capability| capability.id == CAPABILITY_VENDOR_SPECIFIC) {
        let read = |offset: u16| space.read32(location.bus, location.devfn, capability.offset + offset);
        // `cfg_type` is byte 3, `bar` byte 4, `offset` the dword at +8.
        if (read(0) >> 24) as u8 == cfg_type {
            let base = device.bar_virtual_address((read(4) & 0xFF) as usize)?;
            return Some(VirtioStructure { address: base + read(8) as usize, extra: read(16) });
        }
    }
    None
}

unsafe fn run_virtio_rng(device: &Device) {
    let (Some(common), Some(notify)) = (virtio_structure(device, VIRTIO_CAP_COMMON), virtio_structure(device, VIRTIO_CAP_NOTIFY)) else {
        let _ = write!(uart::UartWriter, "[msi] self-test: virtio-rng without common and notify capabilities\r\n");
        return;
    };
    // MSI-X first: the device only accepts a queue vector once MSI-X is on.
    let Ok(interrupts) = interrupt::enable(device, &[(rng_handler, 0)]) else { return };

    let common = common.address;
    let byte = |offset: usize| (common + offset) as *mut u8;
    let half = |offset: usize| (common + offset) as *mut u16;
    let word = |offset: usize| (common + offset) as *mut u32;

    // Initialisation (virtio spec 1.1 §3.1.1): reset, acknowledge, driver,
    // features, features OK.
    write_volatile(byte(COMMON_DEVICE_STATUS), 0);
    while read_volatile(byte(COMMON_DEVICE_STATUS)) != 0 {}
    write_volatile(byte(COMMON_DEVICE_STATUS), STATUS_ACKNOWLEDGE | STATUS_DRIVER);
    write_volatile(word(COMMON_DEVICE_FEATURE_SELECT), FEATURE_VERSION_1_WORD);
    if read_volatile(word(COMMON_DEVICE_FEATURE)) & FEATURE_VERSION_1_BIT == 0 {
        let _ = write!(uart::UartWriter, "[msi] self-test: virtio-rng does not offer VIRTIO_F_VERSION_1\r\n");
        return;
    }
    write_volatile(word(COMMON_DRIVER_FEATURE_SELECT), 0);
    write_volatile(word(COMMON_DRIVER_FEATURE), 0);
    write_volatile(word(COMMON_DRIVER_FEATURE_SELECT), FEATURE_VERSION_1_WORD);
    write_volatile(word(COMMON_DRIVER_FEATURE), FEATURE_VERSION_1_BIT);
    write_volatile(byte(COMMON_DEVICE_STATUS), STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK);
    if read_volatile(byte(COMMON_DEVICE_STATUS)) & STATUS_FEATURES_OK == 0 {
        let _ = write!(uart::UartWriter, "[msi] self-test: virtio-rng refused the features\r\n");
        return;
    }

    // Queue 0 in one DMA page: descriptors at 0, available ring, used ring,
    // and the buffer. The device reaches it at its physical address (no
    // IOMMU is programmed, baseline "Not in 1.1").
    let Some(page) = crate::memory::with_physical_allocator(|physical| physical.alloc()) else { return };
    let hhdm_offset = device.ecam.hhdm_offset;
    let page_virtual = (page.as_u64() + hhdm_offset) as usize;
    core::ptr::write_bytes(page_virtual as *mut u8, 0, 4096);

    write_volatile(half(COMMON_QUEUE_SELECT), 0);
    let supported = read_volatile(half(COMMON_QUEUE_SIZE));
    if supported == 0 {
        let _ = write!(uart::UartWriter, "[msi] self-test: virtio-rng queue 0 is not available\r\n");
        return;
    }
    write_volatile(half(COMMON_QUEUE_SIZE), supported.min(QUEUE_SIZE));
    // Vector 0 of the MSI-X table; a device that cannot use it reads back NO_VECTOR.
    write_volatile(half(COMMON_QUEUE_MSIX_VECTOR), 0);
    if read_volatile(half(COMMON_QUEUE_MSIX_VECTOR)) == NO_VECTOR {
        let _ = write!(uart::UartWriter, "[msi] self-test: virtio-rng did not accept MSI-X vector 0\r\n");
        return;
    }
    for (offset, address) in [
        (COMMON_QUEUE_DESCRIPTORS, page.as_u64()),
        (COMMON_QUEUE_DRIVER, page.as_u64() + AVAILABLE_OFFSET as u64),
        (COMMON_QUEUE_DEVICE, page.as_u64() + USED_OFFSET as u64),
    ] {
        write_volatile(word(offset), address as u32);
        write_volatile(word(offset + 4), (address >> 32) as u32);
    }
    write_volatile(half(COMMON_QUEUE_ENABLE), 1);
    let notify_offset = read_volatile(half(COMMON_QUEUE_NOTIFY_OFFSET)) as usize;
    write_volatile(byte(COMMON_DEVICE_STATUS), STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK | STATUS_DRIVER_OK);

    // One device-writable descriptor (address, length, flags, next), made
    // available as entry 0 of the ring, then a notification of queue 0.
    let descriptor = page_virtual as *mut u8;
    write_volatile(descriptor as *mut u64, page.as_u64() + BUFFER_OFFSET as u64);
    write_volatile(descriptor.add(8) as *mut u32, BUFFER_BYTES);
    write_volatile(descriptor.add(12) as *mut u16, DESCRIPTOR_FLAG_WRITE);
    let available = (page_virtual + AVAILABLE_OFFSET) as *mut u16;
    write_volatile(available.add(2), 0);
    fence(Ordering::SeqCst);
    write_volatile(available.add(1), 1);
    core::arch::asm!("dsb sy");
    let doorbell = notify.address + notify_offset * notify.extra as usize;
    write_volatile(doorbell as *mut u16, 0);

    let fired = wait_for(&RNG_FIRED);
    report("MSI-X", "virtio-rng", device, &interrupts, fired);
}
