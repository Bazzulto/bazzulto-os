// drivers/virtio/block.rs - VirtIO block device driver.
//
// One driver for virtio-blk on either transport (`transport.rs`: legacy
// virtio-mmio or virtio 1.x over PCI), with a single requestq (queue 0).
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
// DMA: a device that is not cache-coherent (`Transport::dma_coherent`,
// decision D14) reads RAM, not the CPU's caches, so the driver cleans what
// the device reads (the rings and header it just wrote, the bounce page of a
// write) before the doorbell, and invalidates what the device wrote (the
// used ring, the status byte, the bounce page of a read) before looking at
// it (`hal::dma`). With a coherent device those calls do nothing.
//
// Reference: virtio spec 1.2 §5.2 (block device) and §2.7 (split
// virtqueues; §2.6 in the 1.1 numbering).
//
// Which devices exist, how to reach them and which interrupt each raises
// come from the firmware (`drivers::virtio`: devicetree `virtio,mmio` nodes
// or PCIe functions); this driver assumes none of it. There is no limit on
// the number of disks: each is a heap-allocated `Disk`.

use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

use alloc::boxed::Box;
use alloc::vec::Vec;

use super::queue::{
    VirtqAvailableRing, VirtqDescriptor, VirtqUsedRing, AVAILABLE_OFFSET, DESCRIPTORS_OFFSET, DESCRIPTOR_FLAG_NEXT,
    DESCRIPTOR_FLAG_WRITE, DEVICE_AREA_ALIGN, PADDING_BYTES, QUEUE_SIZE, USED_OFFSET,
};
use super::transport::{Queue, Transport};
use crate::hal::disk::{current_wait_mode, WaitMode};
use crate::hal::dma;
use crate::process::Pid;
use crate::sync::Mutex;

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
const VIRTIO_BLK_FEATURE_FLUSH: u64 = 1 << 9;

/// Feature bit 6, `VIRTIO_BLK_F_BLK_SIZE` (virtio spec 1.2 §5.2.3): the
/// device-specific configuration holds `blk_size`, the device's logical block
/// size, at byte 20 (§5.2.4). The protocol's units stay 512-byte sectors
/// (§5.2.6.1) but QEMU, like real devices, refuses a request that does not
/// start and end on a multiple of `blk_size`.
const VIRTIO_BLK_FEATURE_BLK_SIZE: u64 = 1 << 6;
/// Byte offset of `blk_size` in the configuration (§5.2.4); read through the
/// 64-bit accessor at the dword-aligned offset below, `blk_size` being its
/// upper half.
const CONFIG_BLK_SIZE_PAIR_OFFSET: usize = 16;

/// Sectors moved by one request: one DMA bounce page (4096 / 512).
const SECTORS_PER_REQUEST: u32 = (PAGE_SIZE / 512) as u32;

const PAGE_SIZE: u64 = 4096;

// ---------------------------------------------------------------------------
// The queue page (virtio spec 1.1 §2.7; shared pieces in `queue.rs`)
// ---------------------------------------------------------------------------

#[repr(C)]
struct VirtioBlkRequestHeader {
    request_type: u32,
    reserved:     u32,
    sector:       u64,
}

/// The header the driver writes and the status byte the device writes,
/// alone on their cache lines: a clean of the header must not write back
/// stale bytes of the used ring in front of it.
#[repr(C, align(128))]
struct BlkRequest {
    header:      VirtioBlkRequestHeader,
    status_byte: u8,
}

#[repr(C)]
struct BlkVirtqueue {
    descriptor_table: [VirtqDescriptor; QUEUE_SIZE],   // offset 0
    available_ring:   VirtqAvailableRing,               // offset 256
    alignment_pad:    [u8; PADDING_BYTES],              // up to 512
    used_ring:        VirtqUsedRing,                    // offset 512
    request:          BlkRequest,                       // next DEVICE_AREA_ALIGN boundary
}

// The page layout `Transport::setup_queue` is told about.
const _: () = {
    assert!(core::mem::offset_of!(BlkVirtqueue, descriptor_table) == DESCRIPTORS_OFFSET);
    assert!(core::mem::offset_of!(BlkVirtqueue, available_ring) == AVAILABLE_OFFSET);
    assert!(core::mem::offset_of!(BlkVirtqueue, used_ring) == USED_OFFSET);
    assert!(core::mem::offset_of!(BlkVirtqueue, request) % DEVICE_AREA_ALIGN == 0);
    assert!(core::mem::size_of::<BlkVirtqueue>() <= PAGE_SIZE as usize);
};

// ---------------------------------------------------------------------------
// Driver state
// ---------------------------------------------------------------------------

struct DiskState {
    virtqueue_virt:   u64,   // virtual address of BlkVirtqueue
    virtqueue_phys:   u64,   // physical address of the queue page
    /// How to reach the device (`None` until `init_disk` succeeds).
    transport:        Option<Transport>,
    queue:            Option<Queue>,
    /// DMA bounce buffer — one page allocated directly from the physical
    /// allocator and accessed via HHDM.  Because it is a raw physical page,
    /// `dma_buf_phys = dma_buf_virt - hhdm_offset` is always correct.
    /// Heap allocations (Vec, Box) are mapped at kernel image VAs, NOT at
    /// HHDM VAs, so the same subtraction would yield garbage physical addresses.
    dma_buf_virt:     u64,
    dma_buf_phys:     u64,
    last_used_index:  u16,
    capacity_sectors: u64,
    /// The device's logical block size in bytes (`VIRTIO_BLK_F_BLK_SIZE`,
    /// else 512). Requests always count 512-byte sectors, but must start and
    /// end on a multiple of this.
    block_size:       u32,
    initialized:      bool,
    /// `VIRTIO_BLK_F_FLUSH` was offered and accepted.
    flush_supported:  bool,
    /// The device's DMA is cache-coherent: no `hal::dma` maintenance.
    coherent:         bool,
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
            transport: None,
            queue: None,
            dma_buf_virt: 0,
            dma_buf_phys: 0,
            last_used_index: 0,
            capacity_sectors: 0,
            block_size: 512,
            initialized: false,
            flush_supported: false,
            coherent: true,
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
// One request: build the chain, notify, wait
// ---------------------------------------------------------------------------

/// True once the device has returned the request in flight; consumes it.
unsafe fn take_completion(state: &mut DiskState) -> bool {
    let vq = state.virtqueue_virt as *const BlkVirtqueue;
    // The device writes the used ring: drop the CPU's copy first.
    dma::sync_for_cpu(state.virtqueue_virt as usize + USED_OFFSET, core::mem::size_of::<VirtqUsedRing>(), state.coherent);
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
    let (Some(transport), Some(queue)) = (state.transport, state.queue) else { return false };

    // Physical addresses of header and status within the queue page.
    let header_offset = core::mem::offset_of!(BlkVirtqueue, request) as u64
        + core::mem::offset_of!(BlkRequest, header) as u64;
    let status_offset = core::mem::offset_of!(BlkVirtqueue, request) as u64
        + core::mem::offset_of!(BlkRequest, status_byte) as u64;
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
    write_volatile(&mut (*desc0).flags, DESCRIPTOR_FLAG_NEXT);

    // Descriptor 1: the data buffer, when there is one; a flush goes
    // straight from the header to the status byte.
    if let Some((data_buf_phys, data_len)) = data {
        write_volatile(&mut (*desc0).next, 1);
        let data_write_flag = if request_type == VIRTIO_BLK_TYPE_IN { DESCRIPTOR_FLAG_WRITE } else { 0 };
        let desc1 = &mut (*vq).descriptor_table[1] as *mut VirtqDescriptor;
        write_volatile(&mut (*desc1).address, data_buf_phys);
        write_volatile(&mut (*desc1).length, data_len);
        write_volatile(&mut (*desc1).flags, DESCRIPTOR_FLAG_NEXT | data_write_flag);
        write_volatile(&mut (*desc1).next, 2);
        if request_type == VIRTIO_BLK_TYPE_OUT {
            // The device reads the bounce page: push the CPU's copy out.
            dma::sync_for_device(state.dma_buf_virt as usize, data_len as usize, state.coherent);
        } else {
            // The device will write it: drop stale lines now, so none is
            // evicted over the data later.
            dma::sync_for_cpu(state.dma_buf_virt as usize, data_len as usize, state.coherent);
        }
    } else {
        write_volatile(&mut (*desc0).next, 2);
    }

    // Descriptor 2: status byte (device-writable)
    let desc_status = &mut (*vq).descriptor_table[2] as *mut VirtqDescriptor;
    write_volatile(&mut (*desc_status).address, status_phys);
    write_volatile(&mut (*desc_status).length, 1);
    write_volatile(&mut (*desc_status).flags, DESCRIPTOR_FLAG_WRITE);
    write_volatile(&mut (*desc_status).next, 0);

    // Place descriptor chain head (0) in the available ring.
    let avail_ring = &mut (*vq).available_ring as *mut VirtqAvailableRing;
    let avail_idx = read_volatile(&(*avail_ring).idx);
    let avail_slot = (avail_idx as usize) % QUEUE_SIZE;
    write_volatile(&mut (*avail_ring).ring[avail_slot], 0u16);

    fence(Ordering::Release);
    write_volatile(&mut (*avail_ring).idx, avail_idx.wrapping_add(1));

    // Everything the device reads, out to RAM: descriptors and available
    // ring (offsets 0 to USED_OFFSET), the header and the status sentinel.
    dma::sync_for_device(state.virtqueue_virt as usize, USED_OFFSET, state.coherent);
    dma::sync_for_device(
        state.virtqueue_virt as usize + header_offset as usize,
        (status_offset - header_offset) as usize + 1,
        state.coherent,
    );

    // Notify the device.
    fence(Ordering::Release);
    transport.notify(queue);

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

    // The device wrote the status byte (and, for a read, the bounce page).
    dma::sync_for_cpu(status_ptr as usize, 1, state.coherent);
    if let (Some((_, data_len)), true) = (data, request_type == VIRTIO_BLK_TYPE_IN) {
        dma::sync_for_cpu(state.dma_buf_virt as usize, data_len as usize, state.coherent);
    }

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
/// Single-threaded boot, after `drivers::virtio::register_*` ran for every
/// described device, with the heap and the scheduler up.
pub unsafe fn init_all(hhdm_offset: u64) -> usize {
    let mut instance = 0usize;
    while let Some(transport) = super::find_device_by_index(super::DEVICE_ID_BLOCK, instance) {
        instance += 1;
        let disk = Box::new(Disk {
            request_slot: Mutex::new(()),
            state: core::cell::UnsafeCell::new(DiskState::uninit()),
        });
        let index = (&*DISKS.0.get()).len();
        if init_disk(hhdm_offset, &disk, index, transport) {
            (&mut *DISKS.0.get()).push(disk);
        }
    }
    (&*DISKS.0.get()).len()
}

/// Allocate one zeroed page from the physical allocator.
unsafe fn alloc_page() -> Option<u64> {
    crate::memory::with_physical_allocator(|phys| phys.alloc().map(|pa| pa.as_u64()))
}

/// Give a page back (an initialisation that failed after allocating it).
unsafe fn free_page(page: u64) {
    crate::memory::with_physical_allocator(|phys| phys.free_page(crate::memory::PhysicalAddress::new(page)));
}

/// Bring up one device as disk `index`.
unsafe fn init_disk(hhdm_offset: u64, disk: &Disk, index: usize, transport: Transport) -> bool {
    let state = &mut *disk.state.get();
    let name = disk_name(index);
    let fail = |reason: &str| {
        crate::drivers::uart::puts("[blk] ");
        crate::drivers::uart::puts(&name);
        crate::drivers::uart::puts(": ");
        crate::drivers::uart::puts(&alloc::format!("{}", transport));
        crate::drivers::uart::puts(": ");
        crate::drivers::uart::puts(reason);
        crate::drivers::uart::puts(": skipped\r\n");
        transport.fail();
        false
    };

    state.coherent = transport.dma_coherent();

    // Interrupt first (on PCI it also enables the function), then reset
    // and feature negotiation. The handler's argument is the `Disk`'s
    // address, which the box keeps fixed; the handler is registered before
    // the device can raise anything (it is not started yet).
    if let Err(reason) = transport.attach_interrupt(disk_interrupt, disk as *const Disk as usize) {
        return fail(reason);
    }
    // Accept only VIRTIO_BLK_F_FLUSH, when offered (and, on PCI,
    // VIRTIO_F_VERSION_1, which the transport adds).
    let accepted_features = match transport.negotiate(VIRTIO_BLK_FEATURE_FLUSH | VIRTIO_BLK_FEATURE_BLK_SIZE) {
        Ok(features) => features,
        Err(reason) => return fail(reason),
    };
    state.flush_supported = accepted_features & VIRTIO_BLK_FEATURE_FLUSH != 0;

    // The capacity is the first field of the device-specific configuration
    // (§5.2.4, `capacity` in 512-byte sectors).
    state.capacity_sectors = match transport.device_config_u64(0) {
        Ok(capacity) => capacity,
        Err(reason) => return fail(reason),
    };

    // The logical block size: `blk_size` when negotiated, else 512 (§5.2.4).
    // Decision D12 allows every power of two from 512 to 4096; anything else
    // is refused rather than served with requests the device would fail.
    if accepted_features & VIRTIO_BLK_FEATURE_BLK_SIZE != 0 {
        let block_size = match transport.device_config_u64(CONFIG_BLK_SIZE_PAIR_OFFSET) {
            Ok(pair) => (pair >> 32) as u32,
            Err(reason) => return fail(reason),
        };
        if !(512..=4096).contains(&block_size) || !block_size.is_power_of_two() {
            return fail("the logical block size (blk_size) is not a power of two from 512 to 4096 (release 1.1 decision D12)");
        }
        state.block_size = block_size;
    }
    if state.capacity_sectors < (state.block_size / 512) as u64 {
        return fail("the capacity is smaller than one logical block");
    }

    // Allocate the virtqueue page.
    let Some(queue_phys) = alloc_page() else { return fail("failed to allocate the virtqueue page") };
    let queue_virt = hhdm_offset + queue_phys;
    core::ptr::write_bytes(queue_virt as *mut u8, 0, PAGE_SIZE as usize);
    // The device will read it: make the zeros visible to it.
    dma::sync_for_device(queue_virt as usize, PAGE_SIZE as usize, state.coherent);
    state.virtqueue_phys = queue_phys;
    state.virtqueue_virt = queue_virt;

    // Allocate a dedicated DMA bounce buffer page.
    // Heap allocations (Vec/Box) live at kernel-image VAs, not HHDM VAs, so
    // subtracting hhdm_offset from a heap pointer yields a wrong physical
    // address.  A raw physical page accessed through HHDM is always correct:
    //   dma_buf_phys = dma_buf_virt - hhdm_offset  ✓
    let Some(dma_phys) = alloc_page() else {
        free_page(queue_phys);
        return fail("failed to allocate the DMA bounce buffer");
    };
    state.dma_buf_phys = dma_phys;
    state.dma_buf_virt = hhdm_offset + dma_phys;

    // Queue 0, then DRIVER_OK.
    match transport.setup_queue(
        0,
        QUEUE_SIZE as u16,
        queue_phys + DESCRIPTORS_OFFSET as u64,
        queue_phys + AVAILABLE_OFFSET as u64,
        queue_phys + USED_OFFSET as u64,
    ) {
        Ok(queue) => state.queue = Some(queue),
        Err(reason) => {
            free_page(queue_phys);
            free_page(dma_phys);
            return fail(reason);
        }
    }
    state.transport = Some(transport);
    transport.start();

    state.initialized = true;

    crate::drivers::uart::puts("[blk] ");
    crate::drivers::uart::puts(&name);
    crate::drivers::uart::puts(" initialized (");
    crate::drivers::uart::puts(&alloc::format!("{}", transport));
    crate::drivers::uart::puts("), capacity=");
    crate::drivers::uart::put_hex(state.capacity_sectors);
    crate::drivers::uart::puts(" sectors, block ");
    crate::drivers::uart::put_dec(state.block_size as u64);
    crate::drivers::uart::puts(if state.flush_supported { ", flush\r\n" } else { ", no flush\r\n" });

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

pub fn disk_block_size(disk_index: usize) -> u32 {
    // SAFETY: written once at init.
    disk(disk_index).map_or(512, |disk| unsafe { (*disk.state.get()).block_size })
}

/// A virtio-blk disk as the registry's storage driver: whole logical blocks
/// (`hal::disk::LogicalDisk` translates the kernel's 512-byte sectors).
/// A request is counted in 512-byte sectors on the wire, so `first` and
/// `count` are scaled by the block size over 512; the bounce page holds a
/// whole number of blocks, so no request splits one.
pub struct VirtioBlockDriver {
    pub index: usize,
}

impl crate::hal::block_translate::NativeBlocks for VirtioBlockDriver {
    fn block_size(&self) -> usize {
        disk_block_size(self.index) as usize
    }

    fn read_blocks(&self, first: u64, count: u32, buffer: &mut [u8]) -> bool {
        let scale = (self.block_size() / 512) as u64;
        unsafe { disk_read_sectors(self.index, first * scale, count * scale as u32, buffer) }
    }

    fn write_blocks(&self, first: u64, count: u32, buffer: &[u8]) -> bool {
        let scale = (self.block_size() / 512) as u64;
        unsafe { disk_write_sectors(self.index, first * scale, count * scale as u32, buffer) }
    }
}

impl crate::hal::disk::StorageDriver for VirtioBlockDriver {
    fn block_count(&self) -> u64 {
        disk_capacity(self.index) / (disk_block_size(self.index) as u64 / 512)
    }

    fn flush(&self) -> bool {
        unsafe { disk_flush(self.index) }
    }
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

    // Acknowledge the interrupt (virtio-mmio) and learn whether a used
    // buffer is why it was raised.
    let Some(transport) = (*state).transport else { return };
    if !transport.acknowledge_interrupt() {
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
