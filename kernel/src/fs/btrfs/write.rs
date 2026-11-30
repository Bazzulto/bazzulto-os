// fs/btrfs/write.rs — block allocation and B-tree node serialization.
//
// Btrfs is copy-on-write: a modification writes new copies of the affected
// nodes and the superblock pointer is updated last, so a crash at any other
// point leaves the previous consistent state intact.
//
// Free space is tracked in memory only, as one bitmap per chunk rebuilt at
// mount time from the live trees. The on-disk extent tree is not maintained.

extern crate alloc;

use alloc::vec;
use alloc::vec::Vec;

use super::chunk::ChunkMap;
use super::crc32c;
use super::ondisk::*;
use crate::hal::disk::BlockDevice;

/// Allocation granularity (the Btrfs sector size).
pub const BLOCK_SIZE: u64 = 4096;

pub struct ChunkAllocator {
    chunks: Vec<ChunkBitmap>,
}

struct ChunkBitmap {
    logical_start: u64,
    block_count: u64,
    chunk_type: u64,
    /// One bit per block, set when the block is in use.
    used: Vec<u64>,
    used_blocks: u64,
    /// Where the next search starts. Freed blocks are only reused after the
    /// search wraps around, which keeps recently freed tree nodes intact.
    hint: u64,
}

impl ChunkBitmap {
    fn is_used(&self, block: u64) -> bool {
        self.used[(block / 64) as usize] & (1 << (block % 64)) != 0
    }

    fn set(&mut self, block: u64, used: bool) {
        if self.is_used(block) == used { return; }
        let word = &mut self.used[(block / 64) as usize];
        if used {
            *word |= 1 << (block % 64);
            self.used_blocks += 1;
        } else {
            *word &= !(1 << (block % 64));
            self.used_blocks -= 1;
        }
    }

    fn find_free_run(&self, blocks: u64) -> Option<u64> {
        let wrap_end = core::cmp::min(self.block_count, self.hint + blocks);
        for (from, to) in [(self.hint, self.block_count), (0, wrap_end)] {
            let mut run = 0;
            let mut block = from;
            while block < to {
                if block % 64 == 0 && self.used[(block / 64) as usize] == u64::MAX {
                    run = 0;
                    block += 64;
                    continue;
                }
                if self.is_used(block) {
                    run = 0;
                } else {
                    run += 1;
                    if run == blocks { return Some(block + 1 - blocks); }
                }
                block += 1;
            }
        }
        None
    }
}

impl ChunkAllocator {
    /// Create an allocator with every block of every chunk free.
    pub fn new(chunk_map: &ChunkMap) -> Self {
        let chunks = chunk_map.iter().map(|mapping| {
            let block_count = mapping.length / BLOCK_SIZE;
            ChunkBitmap {
                logical_start: mapping.logical,
                block_count,
                chunk_type: mapping.chunk_type,
                used: vec![0u64; ((block_count + 63) / 64) as usize],
                used_blocks: 0,
                hint: 0,
            }
        }).collect();
        ChunkAllocator { chunks }
    }

    /// Mark the logical range as used or free.
    pub fn set_used(&mut self, logical: u64, length: u64, used: bool) {
        for chunk in self.chunks.iter_mut() {
            let chunk_end = chunk.logical_start + chunk.block_count * BLOCK_SIZE;
            if logical < chunk.logical_start || logical >= chunk_end { continue; }
            let first = (logical - chunk.logical_start) / BLOCK_SIZE;
            let last = core::cmp::min(
                chunk.block_count,
                (logical + length - chunk.logical_start + BLOCK_SIZE - 1) / BLOCK_SIZE,
            );
            for block in first..last {
                chunk.set(block, used);
            }
        }
    }

    /// Allocate `size` bytes (rounded up to whole blocks) from a chunk whose
    /// type matches `chunk_type_mask`. Returns the logical address.
    pub fn allocate(&mut self, size: u64, chunk_type_mask: u64) -> Option<u64> {
        let blocks = (size + BLOCK_SIZE - 1) / BLOCK_SIZE;
        for chunk in self.chunks.iter_mut() {
            if chunk.chunk_type & chunk_type_mask == 0 { continue; }
            if let Some(first) = chunk.find_free_run(blocks) {
                for block in first..first + blocks {
                    chunk.set(block, true);
                }
                chunk.hint = first + blocks;
                return Some(chunk.logical_start + first * BLOCK_SIZE);
            }
        }
        None
    }

    /// Return `(total, used)` bytes over the chunks matching the mask.
    pub fn usage(&self, chunk_type_mask: u64) -> (u64, u64) {
        self.chunks.iter()
            .filter(|chunk| chunk.chunk_type & chunk_type_mask != 0)
            .fold((0, 0), |(total, used), chunk| {
                (total + chunk.block_count * BLOCK_SIZE, used + chunk.used_blocks * BLOCK_SIZE)
            })
    }
}

/// Set the node's own address and checksum; the last step before writing it.
pub fn seal_node(node: &mut [u8], logical: u64) {
    node[48..56].copy_from_slice(&logical.to_le_bytes());
    let checksum = crc32c::btrfs_checksum(&node[0x20..]);
    node[..BTRFS_CSUM_SIZE].fill(0);
    node[0..4].copy_from_slice(&checksum.to_le_bytes());
}

/// Build an internal node at `level` (>= 1) pointing at `children`, given as
/// (first key of the child, logical address of the child), sorted by key.
pub fn build_internal(
    nodesize: u32,
    owner: u64,
    generation: u64,
    fsid: &[u8; BTRFS_UUID_SIZE],
    level: u8,
    children: &[(BtrfsKey, u64)],
) -> Vec<u8> {
    let mut node = vec![0u8; nodesize as usize];
    let header = BtrfsHeader {
        csum: [0u8; BTRFS_CSUM_SIZE],
        fsid: *fsid,
        bytenr: 0,
        flags: 0,
        chunk_tree_uuid: [0u8; BTRFS_UUID_SIZE],
        generation,
        owner,
        nritems: children.len() as u32,
        level,
    };
    header.to_bytes(&mut node);
    for (index, (key, blockptr)) in children.iter().enumerate() {
        let offset = BtrfsHeader::SIZE + index * BtrfsKeyPtr::SIZE;
        key.to_bytes(&mut node[offset..offset + BtrfsKey::SIZE]);
        node[offset + 17..offset + 25].copy_from_slice(&blockptr.to_le_bytes());
        node[offset + 25..offset + 33].copy_from_slice(&generation.to_le_bytes());
    }
    node
}

/// Build a new leaf node containing the given items.
///
/// `items` is a list of (key, data) pairs, assumed to be sorted by key.
/// The leaf is sized to `nodesize` bytes.
pub fn build_leaf(
    nodesize: u32,
    owner: u64,
    generation: u64,
    fsid: &[u8; BTRFS_UUID_SIZE],
    items: &[(BtrfsKey, &[u8])],
) -> Vec<u8> {
    let mut node = vec![0u8; nodesize as usize];

    // Write header.
    let mut header = BtrfsHeader {
        csum: [0u8; BTRFS_CSUM_SIZE],
        fsid: *fsid,
        bytenr: 0, // Set by write_node.
        flags: 0,
        chunk_tree_uuid: [0u8; BTRFS_UUID_SIZE],
        generation,
        owner,
        nritems: items.len() as u32,
        level: 0,
    };
    header.to_bytes(&mut node);

    // Item descriptors are packed after the header.
    // Item data is packed at the end of the node, growing backwards.
    let mut data_end = nodesize as usize;
    for (i, (key, data)) in items.iter().enumerate() {
        data_end -= data.len();

        let item = BtrfsItem {
            key: *key,
            offset: data_end as u32,
            size: data.len() as u32,
        };
        let item_offset = BtrfsHeader::SIZE + i * BtrfsItem::SIZE;
        item.to_bytes(&mut node[item_offset..]);

        // Copy item data.
        node[data_end..data_end + data.len()].copy_from_slice(data);
    }

    node
}

/// Write the updated superblock to disk.
///
/// Updates the root tree pointer, chunk root pointer, generation, and
/// bytes_used, then recomputes the checksum and writes to the primary
/// superblock location.
pub fn commit_superblock(
    disk: &dyn BlockDevice,
    partition_start_lba: u64,
    sb: &BtrfsSuperblock,
    new_root: u64,
    new_root_level: u8,
    new_generation: u64,
    new_bytes_used: u64,
) -> bool {
    let mut raw = vec![0u8; BTRFS_SUPER_INFO_SIZE];

    // First read the existing superblock to preserve fields we don't modify.
    let sb_sector = partition_start_lba + (BTRFS_SUPER_INFO_OFFSET / 512);
    let sectors = (BTRFS_SUPER_INFO_SIZE + 511) / 512;
    if !disk.read_sectors(sb_sector, sectors as u32, &mut raw) {
        return false;
    }

    // Update the fields that change per transaction.
    raw[SB_OFF_GENERATION..SB_OFF_GENERATION + 8].copy_from_slice(&new_generation.to_le_bytes());
    raw[SB_OFF_ROOT..SB_OFF_ROOT + 8].copy_from_slice(&new_root.to_le_bytes());
    raw[SB_OFF_ROOT_LEVEL] = new_root_level;
    raw[SB_OFF_BYTES_USED..SB_OFF_BYTES_USED + 8].copy_from_slice(&new_bytes_used.to_le_bytes());

    // Recompute checksum.
    let csum = crc32c::btrfs_checksum(&raw[0x20..BTRFS_SUPER_INFO_SIZE]);
    raw[0..4].copy_from_slice(&csum.to_le_bytes());
    for b in &mut raw[4..32] { *b = 0; }

    // Write back.
    disk.write_sectors(sb_sector, sectors as u32, &raw)
}
