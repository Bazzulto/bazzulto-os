// drivers/virtio/block.rs - VirtIO block device driver.
//
// Uses virtio-mmio legacy (v1) transport with a single requestq (queue 0).
// Each read or write is a 3-descriptor chain: header → data → status; a
// cache flush is header → status. One request is in flight per disk at a
// time: the disk's `Disk::request_slot` mutex is held from submission to
// completion, because the chain and the DMA bounce page are per disk.
//
// I/O is synchronous for the caller but not for the CPU. How the caller
// waits for the completion depends on whether it can sleep:
//
//   - A task (a system call, or the EL0 timer tick committing Btrfs) sleeps:
//     it records itself in `DiskState::waiter` and blocks; the completion
//     interrupt (`disk_irq_handler`) makes it ready again and the scheduler
//     runs other tasks meanwhile.
//   - Early boot (before the first process), the idle loop and any code
//     holding the scheduler lock cannot sleep: they poll the used ring,
//     with `WFI` between checks.
//
// Reference: virtio spec 1.1 §5.2, §4.2.3, §4.2.4 (legacy MMIO), §2.6
// (split virtqueues; §2.7 in the 1.0 numbering).
//
// Which devices exist, where their registers are and which interrupt each
// raises come from the firmware (`drivers::virtio`, filled from the
// devicetree `virtio,mmio` nodes); this driver assumes none of it. There
// is no limit on the number of disks: each is a heap-allocated `Disk`.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::process::Pid;
use crate::sync::Mutex;

// ---------------------------------------------------------------------------
// VirtIO MMIO register offsets (legacy v1)
// ---------------------------------------------------------------------------

const REG_STATUS:              u32 = 0x070;
const REG_QUEUE_SEL:           u32 = 0x030;
const REG_QUEUE_NUM_MAX:       u32 = 0x034;
const REG_QUEUE_NUM:           u32 = 0x038;
const REG_QUEUE_NOTIFY:        u32 = 0x050;
const REG_INTERRUPT_STATUS:    u32 = 0x060;
const REG_INTERRUPT_ACK:       u32 = 0x064;
const REG_LEGACY_HOST_FEATURES:  u32 = 0x010;
const REG_LEGACY_HOST_FEATURES_SEL:  u32 = 0x014;
const REG_LEGACY_GUEST_FEATURES: u32 = 0x020;
const REG_LEGACY_GUEST_FEATURES_SEL: u32 = 0x024;
const REG_LEGACY_GUEST_PAGE_SIZE: u32 = 0x028;
const REG_LEGACY_QUEUE_ALIGN:  u32 = 0x03C;
const REG_LEGACY_QUEUE_PFN:    u32 = 0x040;
const REG_CONFIG_CAPACITY_LO:  u32 = 0x100;
const REG_CONFIG_CAPACITY_HI:  u32 = 0x104;

// Device status bits
const STATUS_ACKNOWLEDGE: u32 = 1 << 0;
const STATUS_DRIVER:      u32 = 1 << 1;
const STATUS_DRIVER_OK:   u32 = 1 << 2;
const STATUS_FAILED:      u32 = 1 << 7;

// Descriptor flags
const VIRTQ_DESC_FLAG_NEXT:  u16 = 1 << 0;
const VIRTQ_DESC_FLAG_WRITE: u16 = 1 << 1;

// Block request types (virtio spec 1.1 §5.2.6 "Device Operation").
const VIRTIO_BLK_TYPE_IN:  u32 = 0; // device → driver (read)
const VIRTIO_BLK_TYPE_OUT: u32 = 1; // driver → device (write)
/// `VIRTIO_BLK_T_FLUSH`: make every completed write durable. Valid only
/// when `VIRTIO_BLK_F_FLUSH` was negotiated; the driver sets sector 0 and
/// sends no data descriptor (§5.2.6.2).
const VIRTIO_BLK_TYPE_FLUSH: u32 = 4;

/// Feature bit 9, `VIRTIO_BLK_F_FLUSH` (virtio spec 1.1 §5.2.3; the legacy
/// interface calls it `VIRTIO_BLK_F_WCE`, §5.2.3.1): the device has a
/// volatile write cache and accepts `VIRTIO_BLK_T_FLUSH`. QEMU offers it
/// when its block backend caches writes (the default `cache=writeback`), and
/// turns that cache off for a driver that does not accept the bit
/// (`virtio_blk_set_status` in QEMU `hw/block/virtio-blk.c`), so every write
/// is durable when it completes in that case.
const VIRTIO_BLK_FEATURE_FLUSH: u32 = 1 << 9;

/// Sectors moved by one request: one DMA bounce page (4096 / 512).
const SECTORS_PER_REQUEST: u32 = (PAGE_SIZE / 512) as u32;

// Interrupt status flags
const VIRTIO_MMIO_INT_VRING: u32 = 1 << 0;

const BLK_VIRTQUEUE_SIZE: usize = 16;
const BLK_VIRTQUEUE_ALIGN: u32 = 256;
const PAGE_SIZE: u64 = 4096;

// ---------------------------------------------------------------------------
// Virtqueue structures (virtio spec 1.1 §2.7)
// ---------------------------------------------------------------------------

#[repr(C)]
struct VirtqDescriptor {
    address: u64,
    length:  u32,
    flags:   u16,
    next:    u16,
}

#[repr(C)]
struct VirtqAvailableRing {
    flags:      u16,
    idx:        u16,
    ring:       [u16; BLK_VIRTQUEUE_SIZE],
    used_event: u16,
}

#[repr(C)]
struct VirtqUsedElement {
    identifier: u32,
    length:     u32,
}

#[repr(C)]
struct VirtqUsedRing {
    flags:       u16,
    idx:         u16,
    ring:        [VirtqUsedElement; BLK_VIRTQUEUE_SIZE],
    avail_event: u16,
}

// BLK_PADDING_SIZE = 512 - (sizeof(VirtqAvailableRing)) = 512 - (2+2+16*2+2) = 512 - 38 = 474?
// Wait: with BLK_VIRTQUEUE_SIZE=16:
//   descriptor_table: 16*16 = 256 bytes
//   available_ring: 2+2+(2*16)+2 = 38 bytes → ends at 294
//   alignment_pad: need to reach 512 → 512-294 = 218 bytes
//   used_ring: 2+2+(8*16)+2 = 134 bytes
//   request_header: 16 bytes
//   status_byte: 1 byte
const BLK_PADDING_SIZE: usize = 218;

#[repr(C)]
struct VirtioBlkRequestHeader {
    request_type: u32,
    reserved:     u32,
    sector:       u64,
}

#[repr(C)]
struct BlkVirtqueue {
    descriptor_table: [VirtqDescriptor; BLK_VIRTQUEUE_SIZE],   // offset 0
    available_ring:   VirtqAvailableRing,                        // offset 256
    alignment_pad:    [u8; BLK_PADDING_SIZE],                   // offset 294
    used_ring:        VirtqUsedRing,                             // offset 512
    request_header:   VirtioBlkRequestHeader,                    // after used ring
    status_byte:      u8,
}

// ---------------------------------------------------------------------------
// Driver state
// ---------------------------------------------------------------------------

struct DiskState {
    virtqueue_virt:   u64,   // virtual address of BlkVirtqueue
    virtqueue_phys:   u64,   // physical address of the queue page
    mmio_virt_base:   u64,   // virtual MMIO base
    /// DMA bounce buffer — one page allocated directly from the physical
    /// allocator and accessed via HHDM.  Because it is a raw physical page,
    /// `dma_buf_phys = dma_buf_virt - hhdm_offset` is always correct.
    /// Heap allocations (Vec, Box) are mapped at kernel image VAs, NOT at
    /// HHDM VAs, so the same subtraction would yield garbage physical addresses.
    dma_buf_virt:     u64,
    dma_buf_phys:     u64,
    last_used_index:  u16,
    irq_intid:        u32,
    capacity_sectors: u64,
    initialized:      bool,
    /// `VIRTIO_BLK_F_FLUSH` was offered and accepted.
    flush_supported:  bool,
    /// The task sleeping until the request in flight completes; `None` when
    /// nobody sleeps (no request, or a polled one). Written by the requester
    /// and read by `disk_irq_handler`, both under the scheduler lock.
    waiter:           Option<Pid>,
}

impl DiskState {
    const fn uninit() -> Self {
        Self {
            virtqueue_virt: 0,
            virtqueue_phys: 0,
            mmio_virt_base: 0,
            dma_buf_virt: 0,
            dma_buf_phys: 0,
            last_used_index: 0,
            irq_intid: 0,
            capacity_sectors: 0,
            initialized: false,
            flush_supported: false,
            waiter: None,
        }
    }
}

/// One initialised disk. Boxed, so its address stays fixed while the list
/// of disks grows: the interrupt handler finds it through that address.
struct Disk {
    /// One request slot per disk: held from submission to completion, and
    /// across the copy to or from the bounce page. A sleeping lock, because
    /// its holder sleeps while the device works.
    request_slot: Mutex<()>,
    state: core::cell::UnsafeCell<DiskState>,
}

struct SyncCell<T>(core::cell::UnsafeCell<T>);
unsafe impl<T> Sync for SyncCell<T> {}

/// The initialised disks, in the order `init_all` found them: index 0 is
/// diska. Pushed to only during single-threaded boot.
static DISKS: SyncCell<Vec<Box<Disk>>> = SyncCell(core::cell::UnsafeCell::new(Vec::new()));

fn disk(disk_index: usize) -> Option<&'static Disk> {
    // SAFETY: see `DISKS`; read after boot, entries are never removed.
    unsafe { (&*DISKS.0.get()).get(disk_index).map(|disk| &**disk) }
}

// ---------------------------------------------------------------------------
// MMIO helpers
// ---------------------------------------------------------------------------

#[inline]
unsafe fn mmio_read(base: u64, offset: u32) -> u32 {
    read_volatile((base + offset as u64) as *const u32)
}

#[inline]
unsafe fn mmio_write(base: u64, offset: u32, value: u32) {
    write_volatile((base + offset as u64) as *mut u32, value);
}

// ---------------------------------------------------------------------------
// One request: build the chain, notify, wait
// ---------------------------------------------------------------------------

/// How the caller of a request waits for its completion.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WaitMode {
    /// Block the current task until `disk_irq_handler` wakes it.
    Sleep,
    /// Poll the used ring (early boot, idle loop, scheduler lock held).
    Poll,
}

/// Whether the current context may sleep for the disk.
///
/// Not when the scheduler lock is held (`with_scheduler` cannot nest, and
/// on one CPU nobody else could release it), and not for the idle task,
/// which is what runs at boot before the first process and in the idle
/// loop: it has nothing to switch away from.
fn current_wait_mode() -> WaitMode {
    if crate::scheduler::scheduler_lock_is_held() {
        return WaitMode::Poll;
    }
    // SAFETY: the scheduler is initialised before any disk exists
    // (`scheduler_init` runs before `hal::disk::init` in `kernel_main`).
    let is_idle = unsafe { crate::scheduler::with_scheduler(|scheduler| scheduler.current_pid() == Pid::IDLE) };
    if is_idle { WaitMode::Poll } else { WaitMode::Sleep }
}

/// True once the device has returned the request in flight; consumes it.
unsafe fn take_completion(state: &mut DiskState) -> bool {
    let vq = state.virtqueue_virt as *const BlkVirtqueue;
    let used_idx = read_volatile(&(*vq).used_ring.idx);
    if used_idx == state.last_used_index {
        return false;
    }
    state.last_used_index = used_idx;
    true
}

/// Submit one request and wait for it. `data` is the bounce page's
/// physical address and length for a read or write, `None` for a flush.
///
/// The caller holds the disk's `request_slot`.
unsafe fn blk_do_request(
    state: &mut DiskState,
    request_type: u32,
    sector: u64,
    data: Option<(u64, u32)>,
    mode: WaitMode,
) -> bool {
    let vq = state.virtqueue_virt as *mut BlkVirtqueue;

    // Physical addresses of header and status within the queue page.
    let header_offset = core::mem::offset_of!(BlkVirtqueue, request_header) as u64;
    let status_offset = core::mem::offset_of!(BlkVirtqueue, status_byte) as u64;
    let header_phys = state.virtqueue_phys + header_offset;
    let status_phys = state.virtqueue_phys + status_offset;

    // Fill request header.
    let header_ptr = (state.virtqueue_virt + header_offset) as *mut VirtioBlkRequestHeader;
    write_volatile(&mut (*header_ptr).request_type, request_type);
    write_volatile(&mut (*header_ptr).reserved, 0);
    write_volatile(&mut (*header_ptr).sector, sector);

    // Status sentinel.
    let status_ptr = (state.virtqueue_virt + status_offset) as *mut u8;
    write_volatile(status_ptr, 0xFF);

    // Descriptor 0: request header (device-readable)
    let desc0 = &mut (*vq).descriptor_table[0] as *mut VirtqDescriptor;
    write_volatile(&mut (*desc0).address, header_phys);
    write_volatile(&mut (*desc0).length, core::mem::size_of::<VirtioBlkRequestHeader>() as u32);
    write_volatile(&mut (*desc0).flags, VIRTQ_DESC_FLAG_NEXT);

    // Descriptor 1: the data buffer, when there is one; a flush goes
    // straight from the header to the status byte.
    if let Some((data_buf_phys, data_len)) = data {
        write_volatile(&mut (*desc0).next, 1);
        let data_write_flag = if request_type == VIRTIO_BLK_TYPE_IN { VIRTQ_DESC_FLAG_WRITE } else { 0 };
        let desc1 = &mut (*vq).descriptor_table[1] as *mut VirtqDescriptor;
        write_volatile(&mut (*desc1).address, data_buf_phys);
        write_volatile(&mut (*desc1).length, data_len);
        write_volatile(&mut (*desc1).flags, VIRTQ_DESC_FLAG_NEXT | data_write_flag);
        write_volatile(&mut (*desc1).next, 2);
    } else {
        write_volatile(&mut (*desc0).next, 2);
    }

    // Descriptor 2: status byte (device-writable)
    let desc_status = &mut (*vq).descriptor_table[2] as *mut VirtqDescriptor;
    write_volatile(&mut (*desc_status).address, status_phys);
    write_volatile(&mut (*desc_status).length, 1);
    write_volatile(&mut (*desc_status).flags, VIRTQ_DESC_FLAG_WRITE);
    write_volatile(&mut (*desc_status).next, 0);

    // Place descriptor chain head (0) in the available ring.
    let avail_ring = &mut (*vq).available_ring as *mut VirtqAvailableRing;
    let avail_idx = read_volatile(&(*avail_ring).idx);
    let avail_slot = (avail_idx as usize) % BLK_VIRTQUEUE_SIZE;
    write_volatile(&mut (*avail_ring).ring[avail_slot], 0u16);

    fence(Ordering::Release);
    write_volatile(&mut (*avail_ring).idx, avail_idx.wrapping_add(1));

    // Notify the device.
    fence(Ordering::Release);
    mmio_write(state.mmio_virt_base, REG_QUEUE_NOTIFY, 0);

    match mode {
        WaitMode::Sleep => loop {
            // The check and the block happen under the scheduler lock with
            // IRQs masked, and `disk_irq_handler` wakes `waiter` under the
            // same lock: a completion that arrives before we block is seen
            // by the check, one that arrives after finds us in `waiter`.
            let completed = crate::scheduler::with_scheduler(|scheduler| {
                if take_completion(state) {
                    state.waiter = None;
                    scheduler.end_uninterruptible_wait();
                    return true;
                }
                state.waiter = Some(scheduler.current_pid());
                // Uninterruptible: a signal wakes us, we find the request
                // still in flight and block again (the loop). The bounce
                // page and the chain belong to this request until the
                // device returns it, so the wait cannot be abandoned.
                scheduler.block_current_uninterruptible();
                false
            });
            if completed { break; }
        },
        WaitMode::Poll => {
            let may_take_interrupts = !crate::scheduler::scheduler_lock_is_held();
            while !take_completion(state) {
                // WFI returns on any pending interrupt, masked or not; the
                // completion raises one. Other interrupts are taken in
                // between, except under the scheduler lock, where their
                // handlers could not run (they would wait for that lock).
                core::arch::asm!("wfi", options(nostack));
                if may_take_interrupts {
                    core::arch::asm!("msr daifclr, #2", "isb", "msr daifset, #2", options(nostack));
                }
            }
        }
    }

    fence(Ordering::Acquire);

    // Check status byte.
    let status = read_volatile(status_ptr);
    status == 0 // VIRTIO_BLK_S_OK
}

/// Run `request` with the disk's request slot held, or fail when the slot
/// is busy and the caller cannot sleep (the idle loop's periodic commit
/// then retries later).
unsafe fn with_device<R>(disk_index: usize, failure: R, request: impl FnOnce(&mut DiskState, WaitMode) -> R) -> R {
    let Some(disk) = disk(disk_index) else { return failure };
    let mode = current_wait_mode();
    let _slot = match mode {
        WaitMode::Sleep => disk.request_slot.lock(),
        WaitMode::Poll => match disk.request_slot.try_lock() {
            Some(guard) => guard,
            None => return failure,
        },
    };
    let state = &mut *disk.state.get();
    if !state.initialized || state.dma_buf_virt == 0 {
        return failure;
    }
    request(state, mode)
}

// ---------------------------------------------------------------------------
// Public API (implements hal::disk)
// ---------------------------------------------------------------------------

/// Initialise every virtio-blk device the firmware described, in order,
/// and return how many work. A device that fails is reported and skipped.
///
/// # Safety
/// Single-threaded boot, after `drivers::virtio::register` ran for every
/// described window, with the heap and the scheduler up.
pub unsafe fn init_all(hhdm_offset: u64) -> usize {
    let mut instance = 0usize;
    while let Some(device) = super::find_device_by_index(super::DEVICE_ID_BLOCK, instance) {
        instance += 1;
        let disk = Box::new(Disk {
            request_slot: Mutex::new(()),
            state: core::cell::UnsafeCell::new(DiskState::uninit()),
        });
        let index = (&*DISKS.0.get()).len();
        if init_disk(hhdm_offset, &disk, index, device) {
            (&mut *DISKS.0.get()).push(disk);
        }
    }
    (&*DISKS.0.get()).len()
}

/// Bring up one device as disk `index`.
unsafe fn init_disk(hhdm_offset: u64, disk: &Disk, index: usize, device: super::VirtioMmioDevice) -> bool {
    let state = &mut *disk.state.get();
    let physical_base = device.physical_base;
    state.mmio_virt_base = hhdm_offset + physical_base;
    let base = state.mmio_virt_base;

    // Step 1: Reset
    mmio_write(base, REG_STATUS, 0);

    // Step 2: ACKNOWLEDGE
    mmio_write(base, REG_STATUS, STATUS_ACKNOWLEDGE);

    // Step 3: DRIVER
    mmio_write(base, REG_STATUS, STATUS_ACKNOWLEDGE | STATUS_DRIVER);

    // Step 4: Feature negotiation (legacy interface: one 32-bit word per
    // selector value, §4.2.4). Accept only VIRTIO_BLK_F_FLUSH, when offered.
    mmio_write(base, REG_LEGACY_HOST_FEATURES_SEL, 0);
    let host_features = mmio_read(base, REG_LEGACY_HOST_FEATURES);
    let accepted_features = host_features & VIRTIO_BLK_FEATURE_FLUSH;
    mmio_write(base, REG_LEGACY_GUEST_FEATURES_SEL, 0);
    mmio_write(base, REG_LEGACY_GUEST_FEATURES, accepted_features);
    state.flush_supported = accepted_features != 0;

    // Step 5: Guest page size
    mmio_write(base, REG_LEGACY_GUEST_PAGE_SIZE, PAGE_SIZE as u32);

    // Read device capacity from config space (offset 0x100).
    let cap_lo = mmio_read(base, REG_CONFIG_CAPACITY_LO);
    let cap_hi = mmio_read(base, REG_CONFIG_CAPACITY_HI);
    state.capacity_sectors = ((cap_hi as u64) << 32) | cap_lo as u64;

    // Step 6: Allocate virtqueue page.
    let queue_phys = crate::memory::with_physical_allocator(|phys| {
        phys.alloc().map(|pa| pa.as_u64())
    });

    let queue_phys = match queue_phys {
        Some(p) => p,
        None => {
            crate::drivers::uart::puts("[blk] failed to alloc virtqueue page\r\n");
            mmio_write(base, REG_STATUS, STATUS_FAILED);
            return false;
        }
    };

    let queue_virt = hhdm_offset + queue_phys;

    // Zero the page.
    core::ptr::write_bytes(queue_virt as *mut u8, 0, PAGE_SIZE as usize);

    state.virtqueue_phys = queue_phys;
    state.virtqueue_virt = queue_virt;

    // Allocate a dedicated DMA bounce buffer page.
    // Heap allocations (Vec/Box) live at kernel-image VAs, not HHDM VAs, so
    // subtracting hhdm_offset from a heap pointer yields a wrong physical
    // address.  A raw physical page accessed through HHDM is always correct:
    //   dma_buf_phys = dma_buf_virt - hhdm_offset  ✓
    let dma_phys = crate::memory::with_physical_allocator(|phys| {
        phys.alloc().map(|pa| pa.as_u64())
    });
    let dma_phys = match dma_phys {
        Some(p) => p,
        None => {
            crate::drivers::uart::puts("[blk] failed to alloc DMA bounce buffer\r\n");
            mmio_write(base, REG_STATUS, STATUS_FAILED);
            return false;
        }
    };
    let dma_virt = hhdm_offset + dma_phys;
    state.dma_buf_phys = dma_phys;
    state.dma_buf_virt = dma_virt;

    // Configure queue 0.
    mmio_write(base, REG_QUEUE_SEL, 0);

    let queue_num_max = mmio_read(base, REG_QUEUE_NUM_MAX);
    if queue_num_max < BLK_VIRTQUEUE_SIZE as u32 {
        crate::drivers::uart::puts("[blk] device queue too small\r\n");
        mmio_write(base, REG_STATUS, STATUS_FAILED);
        return false;
    }

    mmio_write(base, REG_QUEUE_NUM, BLK_VIRTQUEUE_SIZE as u32);
    mmio_write(base, REG_LEGACY_QUEUE_ALIGN, BLK_VIRTQUEUE_ALIGN);
    mmio_write(base, REG_LEGACY_QUEUE_PFN, (queue_phys / PAGE_SIZE) as u32);

    // Step 7: register this disk's handler for the interrupt the firmware
    // described, then enable it in the interrupt controller (in that
    // order, so the first interrupt already finds the handler). The
    // handler's argument is the `Disk`'s address, which the box keeps
    // fixed.
    state.irq_intid = device.interrupt.intid;
    crate::hal::irq::set_handler(state.irq_intid, disk_interrupt, disk as *const Disk as usize);
    crate::hal::irq::enable(device.interrupt);

    // Step 8: DRIVER_OK
    mmio_write(base, REG_STATUS, STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_DRIVER_OK);

    state.initialized = true;

    crate::drivers::uart::puts("[blk] ");
    crate::drivers::uart::puts(&disk_name(index));
    crate::drivers::uart::puts(" initialized, capacity=");
    crate::drivers::uart::put_hex(state.capacity_sectors);
    crate::drivers::uart::puts(if state.flush_supported { " sectors, flush\r\n" } else { " sectors, no flush\r\n" });

    true
}

/// Read `count` 512-byte sectors starting at `lba` into `buf`, using disk `disk_index`.
///
/// Uses the pre-allocated DMA bounce buffer (HHDM VA, known physical address)
/// for each request of up to `SECTORS_PER_REQUEST` sectors, then copies the
/// result into the caller's buffer.  This avoids the assumption that the
/// caller's buffer resides in HHDM virtual space — heap allocations (Vec,
/// Box) live at kernel-image VAs and their physical addresses cannot be
/// derived by subtracting hhdm_offset.
pub unsafe fn disk_read_sectors(disk_index: usize, lba: u64, count: u32, buf: &mut [u8]) -> bool {
    if count == 0 || buf.len() < count as usize * 512 {
        return false;
    }
    with_device(disk_index, false, |state, mode| {
        let mut done = 0u32;
        while done < count {
            let sectors = (count - done).min(SECTORS_PER_REQUEST);
            let bytes = sectors as usize * 512;
            if !blk_do_request(state, VIRTIO_BLK_TYPE_IN, lba + done as u64,
                               Some((state.dma_buf_phys, bytes as u32)), mode) {
                return false;
            }
            let destination = buf.as_mut_ptr().add(done as usize * 512);
            core::ptr::copy_nonoverlapping(state.dma_buf_virt as *const u8, destination, bytes);
            done += sectors;
        }
        true
    })
}

/// Write `count` 512-byte sectors starting at `lba` from `buf`, using disk `disk_index`.
///
/// Copies each piece into the DMA bounce buffer before issuing its request.
pub unsafe fn disk_write_sectors(disk_index: usize, lba: u64, count: u32, buf: &[u8]) -> bool {
    if count == 0 || buf.len() < count as usize * 512 {
        return false;
    }
    with_device(disk_index, false, |state, mode| {
        let mut done = 0u32;
        while done < count {
            let sectors = (count - done).min(SECTORS_PER_REQUEST);
            let bytes = sectors as usize * 512;
            let source = buf.as_ptr().add(done as usize * 512);
            core::ptr::copy_nonoverlapping(source, state.dma_buf_virt as *mut u8, bytes);
            if !blk_do_request(state, VIRTIO_BLK_TYPE_OUT, lba + done as u64,
                               Some((state.dma_buf_phys, bytes as u32)), mode) {
                return false;
            }
            done += sectors;
        }
        true
    })
}

/// Make every write completed so far durable (`VIRTIO_BLK_T_FLUSH`).
///
/// A device that did not offer `VIRTIO_BLK_F_FLUSH` has no volatile write
/// cache the driver can control (QEMU then writes through), so there is
/// nothing to flush and this returns `true` at once.
pub unsafe fn disk_flush(disk_index: usize) -> bool {
    with_device(disk_index, false, |state, mode| {
        !state.flush_supported || blk_do_request(state, VIRTIO_BLK_TYPE_FLUSH, 0, None, mode)
    })
}

pub fn disk_capacity(disk_index: usize) -> u64 {
    // SAFETY: `capacity_sectors` is written once at init.
    disk(disk_index).map_or(0, |disk| unsafe { (*disk.state.get()).capacity_sectors })
}

/// The letters after "disk" for disk `index`: a to z, then aa, ab, ...,
/// like Linux names `sda` to `sdz` and then `sdaa`.
pub fn disk_name(index: usize) -> alloc::string::String {
    let mut letters = alloc::vec::Vec::new();
    let mut remaining = index + 1;
    while remaining > 0 {
        remaining -= 1;
        letters.push(b'a' + (remaining % 26) as u8);
        remaining /= 26;
    }
    letters.reverse();
    alloc::format!("disk{}", core::str::from_utf8(&letters).unwrap_or("?"))
}

/// Interrupt handler registered with `hal::irq::set_handler`; the argument
/// is the address of the `Disk` given at registration.
fn disk_interrupt(disk_address: usize) {
    // SAFETY: called from the EL1 IRQ handler; the `Disk` lives forever.
    unsafe { disk_irq_handler(&*(disk_address as *const Disk)) };
}

unsafe fn disk_irq_handler(disk: &Disk) {
    // A raw pointer, not `&mut`: the requester that sleeps on this disk
    // holds a reference to the same state across its wait.
    let state = disk.state.get();
    if !(*state).initialized {
        return;
    }

    // Acknowledge the interrupt.
    let base = (*state).mmio_virt_base;
    let interrupt_status = mmio_read(base, REG_INTERRUPT_STATUS);
    mmio_write(base, REG_INTERRUPT_ACK, interrupt_status);

    if interrupt_status & VIRTIO_MMIO_INT_VRING == 0 {
        return;
    }

    fence(Ordering::Acquire);

    // A polled request checks the used ring itself; a sleeping requester is
    // made ready here and re-checks the ring when it runs. `waiter` is read
    // under the scheduler lock, the lock the requester held when it set it
    // and blocked. The unlocked peek keeps the scheduler lock out of this
    // handler when nobody sleeps (boot, polled requests). Reached at EL1
    // only from the idle loop's or a polled request's interrupt window,
    // neither of which holds the scheduler lock.
    let waiter_field = core::ptr::addr_of!((*state).waiter);
    if read_volatile(waiter_field).is_none() {
        return;
    }
    let woken = crate::scheduler::with_scheduler(|scheduler| {
        let waiter = read_volatile(waiter_field);
        if let Some(pid) = waiter {
            scheduler.unblock(pid);
        }
        waiter.is_some()
    });
    if woken {
        crate::scheduler::request_reschedule();
    }
}
