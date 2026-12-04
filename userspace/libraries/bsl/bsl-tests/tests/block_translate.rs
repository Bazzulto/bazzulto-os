// Host tests of the translation from the kernel's 512-byte sectors to a
// device's logical blocks (release 1.1 phase P7, decision D12), on an
// in-memory device that, like QEMU, insists on whole blocks. The kernel file
// is included with #[path].

extern crate alloc;

#[path = "../../../../../kernel/src/hal/block_translate.rs"]
mod block_translate;

use block_translate::{read_sectors, write_sectors, NativeBlocks};
use std::cell::{Cell, RefCell};

struct MemoryDevice {
    block_size: usize,
    bytes: RefCell<Vec<u8>>,
    writes: Cell<usize>,
}

impl MemoryDevice {
    /// `blocks` blocks whose byte `i` holds `i % 251`, so any misplaced
    /// copy shows.
    fn new(block_size: usize, blocks: usize) -> Self {
        let bytes = (0..block_size * blocks).map(|i| (i % 251) as u8).collect();
        Self { block_size, bytes: RefCell::new(bytes), writes: Cell::new(0) }
    }
}

impl NativeBlocks for MemoryDevice {
    fn block_size(&self) -> usize {
        self.block_size
    }
    fn read_blocks(&self, first: u64, count: u32, buffer: &mut [u8]) -> bool {
        let length = count as usize * self.block_size;
        assert_eq!(buffer.len(), length, "a request is a whole number of blocks");
        let start = first as usize * self.block_size;
        let bytes = self.bytes.borrow();
        if start + length > bytes.len() {
            return false;
        }
        buffer.copy_from_slice(&bytes[start..start + length]);
        true
    }
    fn write_blocks(&self, first: u64, count: u32, buffer: &[u8]) -> bool {
        let length = count as usize * self.block_size;
        assert_eq!(buffer.len(), length, "a request is a whole number of blocks");
        let start = first as usize * self.block_size;
        let mut bytes = self.bytes.borrow_mut();
        if start + length > bytes.len() {
            return false;
        }
        bytes[start..start + length].copy_from_slice(buffer);
        self.writes.set(self.writes.get() + 1);
        true
    }
}

fn expected(offset: usize, length: usize) -> Vec<u8> {
    (offset..offset + length).map(|i| (i % 251) as u8).collect()
}

#[test]
fn reads_on_every_block_size_return_the_bytes_asked_for() {
    for block_size in [512, 1024, 2048, 4096] {
        let device = MemoryDevice::new(block_size, 16384 / block_size);
        // Aligned, a single unaligned sector, an unaligned run across blocks,
        // and the last sector of the device.
        for (lba, count) in [(0u64, 8u32), (1, 1), (3, 9), (7, 2), (31, 1)] {
            let mut buffer = vec![0u8; count as usize * 512];
            assert!(read_sectors(&device, lba, count, &mut buffer), "block {block_size} lba {lba} count {count}");
            assert_eq!(buffer, expected(lba as usize * 512, count as usize * 512), "block {block_size} lba {lba} count {count}");
        }
    }
}

#[test]
fn a_read_past_the_end_fails() {
    let device = MemoryDevice::new(4096, 2);
    let mut buffer = vec![0u8; 1024];
    assert!(!read_sectors(&device, 15, 2, &mut buffer));
}

#[test]
fn writes_touch_only_their_own_bytes() {
    for block_size in [512, 1024, 2048, 4096] {
        for (lba, count) in [(0u64, 8u32), (1, 1), (3, 9), (7, 2), (8, 16), (5, 3)] {
            let device = MemoryDevice::new(block_size, 16384 / block_size);
            let data: Vec<u8> = (0..count as usize * 512).map(|i| 0xA0 | (i % 7) as u8).collect();
            assert!(write_sectors(&device, lba, count, &data), "block {block_size} lba {lba} count {count}");
            let mut want = expected(0, 16384);
            want[lba as usize * 512..lba as usize * 512 + data.len()].copy_from_slice(&data);
            assert_eq!(*device.bytes.borrow(), want, "block {block_size} lba {lba} count {count}");
        }
    }
}

#[test]
fn an_aligned_write_is_one_request() {
    let device = MemoryDevice::new(4096, 4);
    assert!(write_sectors(&device, 8, 8, &vec![1u8; 4096]));
    assert_eq!(device.writes.get(), 1);
}

#[test]
fn a_write_past_the_end_fails_and_changes_nothing() {
    let device = MemoryDevice::new(4096, 2);
    assert!(!write_sectors(&device, 15, 2, &vec![9u8; 1024]));
    assert_eq!(*device.bytes.borrow(), expected(0, 8192));
}

#[test]
fn short_buffers_and_zero_counts_are_refused() {
    let device = MemoryDevice::new(4096, 2);
    let mut buffer = [0u8; 512];
    assert!(!read_sectors(&device, 0, 2, &mut buffer));
    assert!(!read_sectors(&device, 0, 0, &mut buffer));
    assert!(!write_sectors(&device, 0, 2, &buffer));
}
