//! Memory: anonymous mappings, raw heap blocks, memory statistics.
//!
//! Thread safety: every function is safe to call from any thread.

use core::alloc::Layout;
use crate::raw;

/// Page protection bits for [`Memory::map`].
///
/// Stability: stable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Protection(i32);

impl Protection {
    /// No access.
    pub const NONE: Protection = Protection(0x0);
    /// Readable.
    pub const READ: Protection = Protection(0x1);
    /// Writable.
    pub const WRITE: Protection = Protection(0x2);
    /// Executable.
    pub const EXECUTE: Protection = Protection(0x4);
}

impl core::ops::BitOr for Protection {
    type Output = Protection;
    fn bitor(self, rhs: Protection) -> Protection {
        Protection(self.0 | rhs.0)
    }
}

/// Mapping flags for [`Memory::map`].
///
/// Stability: stable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct MapFlags(i32);

impl MapFlags {
    /// Not backed by a file; the memory starts zeroed.
    pub const ANONYMOUS: MapFlags = MapFlags(0x20);
    /// Copy-on-write: changes are private to the process.
    pub const PRIVATE: MapFlags = MapFlags(0x02);
    /// Shared with the processes that inherit the mapping through fork.
    pub const SHARED: MapFlags = MapFlags(0x01);
}

impl core::ops::BitOr for MapFlags {
    type Output = MapFlags;
    fn bitor(self, rhs: MapFlags) -> MapFlags {
        MapFlags(self.0 | rhs.0)
    }
}

/// An owned memory mapping, unmapped on drop.
///
/// Thread safety: `Send`; `Sync` access goes through the usual `&`/`&mut`
/// rules of the slices. Stability: stable.
pub struct MemoryMap {
    base: *mut u8,
    length: usize,
    protection: Protection,
}

unsafe impl Send for MemoryMap {}
unsafe impl Sync for MemoryMap {}

impl MemoryMap {
    /// Start address of the mapping. Stability: stable.
    pub fn data(&self) -> *mut u8 {
        self.base
    }

    /// Length in bytes, as requested. Stability: stable.
    pub fn size(&self) -> usize {
        self.length
    }

    /// The mapping as bytes, or `None` if it was not mapped readable.
    ///
    /// Stability: stable.
    pub fn as_slice(&self) -> Option<&[u8]> {
        let readable = self.protection.0 & Protection::READ.0 != 0;
        // Safety: the region is mapped readable for its whole length.
        readable.then(|| unsafe { core::slice::from_raw_parts(self.base, self.length) })
    }

    /// The mapping as mutable bytes, or `None` unless it was mapped readable
    /// and writable. Stability: stable.
    pub fn as_slice_mut(&mut self) -> Option<&mut [u8]> {
        let read_write = Protection::READ.0 | Protection::WRITE.0;
        let writable = self.protection.0 & read_write == read_write;
        // Safety: the region is mapped readable and writable, and `&mut self` is unique.
        writable.then(|| unsafe { core::slice::from_raw_parts_mut(self.base, self.length) })
    }
}

impl Drop for MemoryMap {
    fn drop(&mut self) {
        raw::raw_munmap(self.base as u64, self.length as u64);
    }
}

/// Memory operations.
///
/// Stability: stable.
pub struct Memory;

impl Memory {
    /// Allocate `size` bytes, 8-byte aligned, from the global allocator.
    ///
    /// Returns null when `size` is 0 or memory is exhausted. Free with
    /// [`Memory::free`] and the same size. Stability: stable.
    pub fn alloc(size: usize) -> *mut u8 {
        match Layout::from_size_align(size, 8) {
            Ok(layout) if size > 0 => unsafe { alloc::alloc::alloc(layout) },
            _ => core::ptr::null_mut(),
        }
    }

    /// Free a block from [`Memory::alloc`]. Null is ignored.
    ///
    /// # Safety
    /// `pointer` must come from [`Memory::alloc`] (or [`Memory::realloc`])
    /// with this `size`, and not be used again.
    ///
    /// Stability: stable.
    pub unsafe fn free(pointer: *mut u8, size: usize) {
        if let (false, Ok(layout)) = (pointer.is_null(), Layout::from_size_align(size, 8)) {
            unsafe { alloc::alloc::dealloc(pointer, layout) };
        }
    }

    /// Resize a block from [`Memory::alloc`] to `new_size` bytes, keeping
    /// its contents. Returns null (and leaves the block alone) on failure.
    ///
    /// # Safety
    /// As for [`Memory::free`]: `pointer` with `old_size`; on success the old
    /// pointer must not be used again.
    ///
    /// Stability: stable.
    pub unsafe fn realloc(pointer: *mut u8, old_size: usize, new_size: usize) -> *mut u8 {
        match Layout::from_size_align(old_size, 8) {
            Ok(layout) if new_size > 0 => unsafe { alloc::alloc::realloc(pointer, layout, new_size) },
            _ => core::ptr::null_mut(),
        }
    }

    /// Map `size` bytes of memory. `address` is a placement hint.
    ///
    /// Errors: `-EINVAL` (size 0, bad flags), `-ENOMEM`. Stability: stable.
    pub fn map(address: Option<usize>, size: usize, protection: Protection, flags: MapFlags) -> Result<MemoryMap, i32> {
        let base = crate::check(raw::raw_mmap(address.unwrap_or(0) as u64, size as u64, protection.0, flags.0))?;
        Ok(MemoryMap { base: base as usize as *mut u8, length: size, protection })
    }

    /// Page size: 4096 bytes on AArch64 Bazzulto. Stability: stable.
    pub fn page_size() -> usize {
        4096
    }

    /// Total physical memory in bytes, from `sysinfo`. Stability: stable.
    pub fn total() -> Option<u64> {
        sysinfo().map(|info| info[1])
    }

    /// Free physical memory in bytes, from `sysinfo`. Stability: stable.
    pub fn available() -> Option<u64> {
        sysinfo().map(|info| info[2])
    }
}

pub(crate) fn sysinfo() -> Option<[u64; 4]> {
    let mut info = [0u64; 4];
    (raw::raw_sysinfo(info.as_mut_ptr()) == 0).then_some(info)
}
