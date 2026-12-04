// hal/block_translate.rs - From the kernel's 512-byte sectors to the
// logical blocks a device really has.
//
// The kernel's block layer speaks in 512-byte sectors: Btrfs, FAT32 and the
// partition parser all count them (`hal::disk::BlockDevice`). A device's
// logical block, the smallest unit it reads or writes, is any power of two
// from 512 to 4096 bytes (release 1.1 decision D12): NVMe reports it as the
// LBA data size of the namespace's format, virtio-blk as `blk_size`. A
// device with 4096-byte blocks refuses (or, as QEMU does, fails) a request
// that does not start and end on a block boundary, so something has to turn
// "512-byte sectors 9 to 10" into "block 1, read, copy out 1024 bytes".
//
// This file is that something, as pure code so the host tests can run it
// against an in-memory device (`bsl-tests/tests/block_translate.rs`):
//
// - a read covers the whole blocks around the sectors asked for and copies
//   the wanted bytes out;
// - a write that starts or ends inside a block is a read-modify-write: the
//   block's other bytes are read first, so they are written back unchanged.
//   Only the first and the last block can be partial.
//
// A read-modify-write is two device requests, so two writers touching the
// same block could lose an update. `hal::disk::LogicalDisk` serialises every
// write to a device whose block is larger than a sector.

use alloc::vec;

/// A device that moves whole logical blocks.
pub trait NativeBlocks {
    /// Bytes per logical block: a power of two, 512 to 4096.
    fn block_size(&self) -> usize;
    /// Read `count` blocks starting at block `first` into `buffer`
    /// (`count * block_size()` bytes).
    fn read_blocks(&self, first: u64, count: u32, buffer: &mut [u8]) -> bool;
    /// Write `count` blocks starting at block `first` from `buffer`.
    fn write_blocks(&self, first: u64, count: u32, buffer: &[u8]) -> bool;
}

const SECTOR_BYTES: u64 = 512;

/// The block range covering `count` sectors from sector `lba`: the first
/// block, the number of blocks, and the offset in bytes of the first wanted
/// byte inside the first block.
fn covering_blocks(block_size: usize, lba: u64, count: u32) -> (u64, u32, usize) {
    let block = block_size as u64;
    let start = lba * SECTOR_BYTES;
    let end = start + count as u64 * SECTOR_BYTES;
    let first = start / block;
    let after_last = end.div_ceil(block);
    (first, (after_last - first) as u32, (start - first * block) as usize)
}

/// Read `count` 512-byte sectors starting at sector `lba` into `buffer`.
pub fn read_sectors<D: NativeBlocks + ?Sized>(device: &D, lba: u64, count: u32, buffer: &mut [u8]) -> bool {
    let block_size = device.block_size();
    let wanted = count as usize * SECTOR_BYTES as usize;
    if count == 0 || buffer.len() < wanted {
        return false;
    }
    let (first, blocks, skip) = covering_blocks(block_size, lba, count);
    if skip == 0 && wanted == blocks as usize * block_size {
        return device.read_blocks(first, blocks, &mut buffer[..wanted]);
    }
    let mut blocks_buffer = vec![0u8; blocks as usize * block_size];
    if !device.read_blocks(first, blocks, &mut blocks_buffer) {
        return false;
    }
    buffer[..wanted].copy_from_slice(&blocks_buffer[skip..skip + wanted]);
    true
}

/// Write `count` 512-byte sectors starting at sector `lba` from `buffer`.
pub fn write_sectors<D: NativeBlocks + ?Sized>(device: &D, lba: u64, count: u32, buffer: &[u8]) -> bool {
    let block_size = device.block_size();
    let wanted = count as usize * SECTOR_BYTES as usize;
    if count == 0 || buffer.len() < wanted {
        return false;
    }
    let (first, blocks, skip) = covering_blocks(block_size, lba, count);
    if skip == 0 && wanted == blocks as usize * block_size {
        return device.write_blocks(first, blocks, &buffer[..wanted]);
    }
    let mut blocks_buffer = vec![0u8; blocks as usize * block_size];
    // Only the first and the last block can hold bytes this write does not
    // replace. When they are the same block it is read once.
    if skip != 0 && !device.read_blocks(first, 1, &mut blocks_buffer[..block_size]) {
        return false;
    }
    let ends_inside_block = (skip + wanted) % block_size != 0;
    let last = blocks as usize - 1;
    if ends_inside_block && !(skip != 0 && last == 0) {
        let tail = &mut blocks_buffer[last * block_size..];
        if !device.read_blocks(first + last as u64, 1, tail) {
            return false;
        }
    }
    blocks_buffer[skip..skip + wanted].copy_from_slice(&buffer[..wanted]);
    device.write_blocks(first, blocks, &blocks_buffer)
}
