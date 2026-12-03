// hal/disk.rs — Block device HAL: BlockDevice trait, global disk registry,
// and a thin wrapper around drivers/virtio/block.rs.

extern crate alloc;

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::UnsafeCell;

// ---------------------------------------------------------------------------
// BlockDevice trait
// ---------------------------------------------------------------------------

/// Abstract interface for a block (sector-addressable) storage device.
///
/// All methods are `&self` — implementations use interior mutability.
/// Every call returns only when the operation is complete, but the caller
/// may sleep meanwhile: a task blocks until the device's completion
/// interrupt and other tasks run. So never call these with a `SpinLock`
/// held that another task could need; hold a `sync::Mutex` instead.
///
/// Reference: Linux `include/linux/blkdev.h` `struct block_device`.
pub trait BlockDevice: Send + Sync {
    /// Read `count` 512-byte sectors starting at `lba` into `buf`.
    ///
    /// `buf` must be at least `count * 512` bytes.
    /// Returns `true` on success.
    fn read_sectors(&self, lba: u64, count: u32, buf: &mut [u8]) -> bool;

    /// Write `count` 512-byte sectors starting at `lba` from `buf`.
    ///
    /// `buf` must be at least `count * 512` bytes.
    /// Returns `true` on success. Success means the device accepted the
    /// data, not that it survives a power cut: a device with a volatile
    /// write cache may still hold it there, and may write cached sectors
    /// in any order.
    fn write_sectors(&self, lba: u64, count: u32, buf: &[u8]) -> bool;

    /// Make every write completed before this call durable. A file system
    /// calls it between writes whose order matters (a write barrier).
    /// Returns `true` on success; a device without a volatile write cache
    /// has nothing to do and returns `true`.
    fn flush(&self) -> bool { true }

    /// Total device capacity in 512-byte sectors.
    fn sector_count(&self) -> u64;

    /// Sector size in bytes (always 512 for the current virtio-blk implementation).
    fn sector_size(&self) -> u32 { 512 }

    /// Human-readable name for logging.
    fn name(&self) -> &str;
}

// ---------------------------------------------------------------------------
// VirtioBlkDevice — wraps the virtio-blk platform functions
// ---------------------------------------------------------------------------

/// `BlockDevice` implementation backed by one virtio-blk device.
///
/// `index` identifies which device (0 = diska, 1 = diskb, …, in the order
/// the firmware described them). All I/O is delegated to
/// `drivers::virtio::block`, which serialises requests per disk with a
/// sleeping lock.
pub struct VirtioBlkDevice {
    index: usize,
    name: alloc::string::String,
}

unsafe impl Send for VirtioBlkDevice {}
unsafe impl Sync for VirtioBlkDevice {}

impl BlockDevice for VirtioBlkDevice {
    fn read_sectors(&self, lba: u64, count: u32, buf: &mut [u8]) -> bool {
        unsafe { crate::drivers::virtio::block::disk_read_sectors(self.index, lba, count, buf) }
    }

    fn write_sectors(&self, lba: u64, count: u32, buf: &[u8]) -> bool {
        unsafe { crate::drivers::virtio::block::disk_write_sectors(self.index, lba, count, buf) }
    }

    fn flush(&self) -> bool {
        unsafe { crate::drivers::virtio::block::disk_flush(self.index) }
    }

    fn sector_count(&self) -> u64 {
        crate::drivers::virtio::block::disk_capacity(self.index)
    }

    fn name(&self) -> &str {
        &self.name
    }
}

// ---------------------------------------------------------------------------
// Global disk registry
// ---------------------------------------------------------------------------

struct DiskRegistry(UnsafeCell<Vec<Arc<dyn BlockDevice>>>);
unsafe impl Sync for DiskRegistry {}

static DISK_REGISTRY: DiskRegistry = DiskRegistry(UnsafeCell::new(Vec::new()));

/// Register a block device.
///
/// Called from `platform_init()` after virtio enumeration.
/// # Safety
/// Must be called single-threaded with IRQs disabled.
pub unsafe fn register_disk(device: Arc<dyn BlockDevice>) {
    let registry = &mut *DISK_REGISTRY.0.get();
    registry.push(device);
}

/// Return the number of registered block devices.
pub fn disk_count() -> usize {
    let registry = unsafe { &*DISK_REGISTRY.0.get() };
    registry.len()
}

/// Return the block device at `index`, or `None` if out of range.
pub fn get_disk(index: usize) -> Option<Arc<dyn BlockDevice>> {
    let registry = unsafe { &*DISK_REGISTRY.0.get() };
    registry.get(index).cloned()
}

// ---------------------------------------------------------------------------
// Legacy free functions — kept for callers that have not been updated
// ---------------------------------------------------------------------------

/// Initialise every virtio-blk device the firmware described and register
/// each in the disk registry, in order. There is no limit on their number.
///
/// # Safety
/// Must be called once during single-threaded kernel boot.
pub unsafe fn init(hhdm_offset: u64) {
    let count = crate::drivers::virtio::block::init_all(hhdm_offset);
    for index in 0..count {
        let name = crate::drivers::virtio::block::disk_name(index);
        let device: Arc<dyn BlockDevice> = Arc::new(VirtioBlkDevice { index, name });
        register_disk(device);
    }
}

/// Total capacity in 512-byte sectors for disk 0.
pub fn capacity() -> u64 {
    crate::drivers::virtio::block::disk_capacity(0)
}
