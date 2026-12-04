// hal/disk.rs - Block device HAL: the BlockDevice trait, the disk registry,
// and `LogicalDisk`, which gives every storage driver (virtio-blk, NVMe) the
// same 512-byte-sector face whatever logical block the device has.

extern crate alloc;

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::UnsafeCell;

use super::block_translate::{self, NativeBlocks};
use crate::process::Pid;
use crate::sync::Mutex;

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

    /// The kernel's sector size in bytes: always 512. `read_sectors`,
    /// `write_sectors` and `sector_count` count in these, whatever the
    /// device's own logical block is (`LogicalDisk` translates).
    fn sector_size(&self) -> u32 { 512 }

    /// The device's logical block size in bytes: a power of two from 512 to
    /// 4096 (release 1.1 decision D12). Software that reads structures whose
    /// addresses are in the device's own blocks, such as a GPT or an MBR
    /// partition table, needs it to turn those addresses into sectors.
    fn logical_block_size(&self) -> u32 { 512 }

    /// Human-readable name for logging.
    fn name(&self) -> &str;
}

// ---------------------------------------------------------------------------
// How a task waits for a device
// ---------------------------------------------------------------------------

/// How the caller of a request waits for its completion.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum WaitMode {
    /// Block the current task until the device's completion interrupt wakes it.
    Sleep,
    /// Poll the completion (early boot, idle loop, scheduler lock held).
    Poll,
}

/// Whether the current context may sleep for a disk.
///
/// Not when the scheduler lock is held (`with_scheduler` cannot nest, and
/// on one CPU nobody else could release it), and not for the idle task,
/// which is what runs at boot before the first process and in the idle
/// loop: it has nothing to switch away from.
pub fn current_wait_mode() -> WaitMode {
    if crate::scheduler::scheduler_lock_is_held() {
        return WaitMode::Poll;
    }
    // SAFETY: the scheduler is initialised before any disk exists
    // (`scheduler_init` runs before `hal::disk::init` in `kernel_main`).
    let is_idle = unsafe { crate::scheduler::with_scheduler(|scheduler| scheduler.current_pid() == Pid::IDLE) };
    if is_idle { WaitMode::Poll } else { WaitMode::Sleep }
}

// ---------------------------------------------------------------------------
// LogicalDisk - a storage driver behind the BlockDevice trait
// ---------------------------------------------------------------------------

/// What a storage driver (virtio-blk, NVMe) provides: whole logical blocks.
pub trait StorageDriver: NativeBlocks + Send + Sync {
    /// Capacity in logical blocks.
    fn block_count(&self) -> u64;
    /// Make every completed write durable; `true` when the device has no
    /// volatile cache to flush.
    fn flush(&self) -> bool;
}

/// A disk the registry serves: a `StorageDriver` seen as 512-byte sectors.
///
/// With a 512-byte logical block every request goes straight through. With a
/// larger block `block_translate` aligns it, and writes take `write_lock`,
/// because a partial-block write is a read followed by a write
/// (read-modify-write) that no other write to the device may interleave
/// with. Where the caller cannot sleep (`WaitMode::Poll`) the lock is only
/// tried, and a busy lock fails the write like a busy device does.
pub struct LogicalDisk<D: StorageDriver> {
    driver: D,
    name: String,
    write_lock: Mutex<()>,
}

impl<D: StorageDriver> LogicalDisk<D> {
    pub fn new(driver: D, name: String) -> Self {
        Self { driver, name, write_lock: Mutex::new(()) }
    }
}

impl<D: StorageDriver> BlockDevice for LogicalDisk<D> {
    fn read_sectors(&self, lba: u64, count: u32, buf: &mut [u8]) -> bool {
        if self.driver.block_size() == 512 {
            let bytes = count as usize * 512;
            return count != 0 && buf.len() >= bytes && self.driver.read_blocks(lba, count, &mut buf[..bytes]);
        }
        block_translate::read_sectors(&self.driver, lba, count, buf)
    }

    fn write_sectors(&self, lba: u64, count: u32, buf: &[u8]) -> bool {
        if self.driver.block_size() == 512 {
            let bytes = count as usize * 512;
            return count != 0 && buf.len() >= bytes && self.driver.write_blocks(lba, count, &buf[..bytes]);
        }
        let _guard = match current_wait_mode() {
            WaitMode::Sleep => self.write_lock.lock(),
            WaitMode::Poll => match self.write_lock.try_lock() {
                Some(guard) => guard,
                None => return false,
            },
        };
        block_translate::write_sectors(&self.driver, lba, count, buf)
    }

    fn flush(&self) -> bool {
        self.driver.flush()
    }

    fn sector_count(&self) -> u64 {
        self.driver.block_count() * (self.driver.block_size() as u64 / 512)
    }

    fn logical_block_size(&self) -> u32 {
        self.driver.block_size() as u32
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

/// Initialise every storage controller the firmware described (virtio-blk,
/// then NVMe) and register each disk, in that order. There is no limit on
/// their number; the order is only the `diska`, `diskb`, ... naming, nothing
/// finds a volume by it (the root is found by its Btrfs label).
///
/// # Safety
/// Must be called once during single-threaded kernel boot.
pub unsafe fn init(hhdm_offset: u64) {
    let count = crate::drivers::virtio::block::init_all(hhdm_offset);
    for index in 0..count {
        let name = crate::drivers::virtio::block::disk_name(disk_count());
        register_disk(Arc::new(LogicalDisk::new(crate::drivers::virtio::block::VirtioBlockDriver { index }, name)));
    }
    for driver in crate::drivers::nvme::init_all(hhdm_offset) {
        let name = crate::drivers::virtio::block::disk_name(disk_count());
        register_disk(Arc::new(LogicalDisk::new(driver, name)));
    }
}

/// Total capacity in 512-byte sectors for disk 0.
pub fn capacity() -> u64 {
    get_disk(0).map_or(0, |disk| disk.sector_count())
}
