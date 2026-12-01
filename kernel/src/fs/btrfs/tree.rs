// fs/btrfs/tree.rs — FS tree access: range queries and copy-on-write updates.
//
// Every mutation goes through `BtrfsVolume::apply`, which rewrites the nodes
// on the path from the root to each touched leaf at new addresses and splits
// nodes that overflow. The new nodes stay in memory (`dirty_nodes`): the
// in-memory tree is the truth that every read sees. `BtrfsVolume::commit`
// later writes them out and points the superblock at the new root, so many
// operations share one superblock write (a write cache).
//
// The disk always holds the last committed tree, complete: nothing that tree
// refers to is overwritten before the next commit stops referring to it. A
// block the committed tree uses is released only after that commit
// (`freed_by_commit`); a block allocated since the last commit is not on the
// committed tree, so it is released as soon as the in-memory tree drops it.

extern crate alloc;

use alloc::vec::Vec;
use core::sync::atomic::Ordering;

use super::btree;
use super::ondisk::*;
use super::write;
use super::BtrfsVolume;
use crate::fs::FsError;

/// Insert or replace (`Some`) or delete (`None`) the item at a key.
pub type Change = (BtrfsKey, Option<Vec<u8>>);

const NODE_CACHE_ENTRIES: usize = 32;
/// Largest transfer handed to the block device in one request.
const IO_CHUNK_BYTES: usize = 64 * 1024;

impl BtrfsVolume {
    // -----------------------------------------------------------------------
    // Raw I/O on logical addresses
    // -----------------------------------------------------------------------

    /// Read `destination.len()` bytes starting at any logical address.
    pub(super) fn read_bytes(&self, logical: u64, destination: &mut [u8]) -> bool {
        let Some(physical) = self.chunk_map.logical_to_physical(logical) else { return false };
        let mut done = 0;
        while done < destination.len() {
            let position = physical + done as u64;
            let in_sector = (position % 512) as usize;
            let length = core::cmp::min(destination.len() - done, IO_CHUNK_BYTES - in_sector);
            let sectors = (in_sector + length + 511) / 512;
            let mut bounce = alloc::vec![0u8; sectors * 512];
            let lba = self.partition_start_lba + position / 512;
            if !self.disk.read_sectors(lba, sectors as u32, &mut bounce) { return false; }
            destination[done..done + length].copy_from_slice(&bounce[in_sector..in_sector + length]);
            done += length;
        }
        true
    }

    /// Write whole sectors starting at a sector-aligned logical address.
    pub(super) fn write_bytes(&self, logical: u64, source: &[u8]) -> bool {
        let Some(physical) = self.chunk_map.logical_to_physical(logical) else { return false };
        for (index, part) in source.chunks(IO_CHUNK_BYTES).enumerate() {
            let lba = self.partition_start_lba + (physical + (index * IO_CHUNK_BYTES) as u64) / 512;
            if !self.disk.write_sectors(lba, (part.len() / 512) as u32, part) { return false; }
        }
        true
    }

    /// Allocate blocks that are released again if the transaction fails.
    pub(super) fn allocate(&mut self, size: u64, chunk_type: u64) -> Option<u64> {
        let logical = self.allocator.allocate(size, chunk_type)?;
        self.pending_allocations.push((logical, size));
        Some(logical)
    }

    /// Release blocks once the operation succeeded and no committed tree
    /// refers to them any more (see `end_operation`).
    pub(super) fn free_after_commit(&mut self, logical: u64, size: u64) {
        self.pending_frees.push((logical, size));
    }

    // -----------------------------------------------------------------------
    // Nodes
    // -----------------------------------------------------------------------

    pub(super) fn read_node(&mut self, logical: u64) -> Option<Vec<u8>> {
        // A node written since the last commit exists only in memory.
        if let Some(node) = self.dirty_nodes.get(&logical) {
            return Some(node.clone());
        }
        if let Some((_, node)) = self.node_cache.iter().find(|(address, _)| *address == logical) {
            return Some(node.clone());
        }
        let node = btree::read_node(
            &*self.disk, self.partition_start_lba, &self.chunk_map, logical, self.nodesize(),
        )?;
        self.cache_node(logical, &node);
        Some(node)
    }

    fn cache_node(&mut self, logical: u64, node: &[u8]) {
        self.node_cache.retain(|(address, _)| *address != logical);
        if self.node_cache.len() >= NODE_CACHE_ENTRIES {
            self.node_cache.remove(0);
        }
        self.node_cache.push((logical, node.to_vec()));
    }

    pub(super) fn write_node(&mut self, mut node: Vec<u8>) -> Result<u64, FsError> {
        let logical = self.allocate(self.nodesize() as u64, BTRFS_BLOCK_GROUP_METADATA)
            .ok_or(FsError::OutOfMemory)?;
        write::seal_node(&mut node, logical);
        // Reaches the disk at the next commit.
        self.dirty_nodes.insert(logical, node);
        Ok(logical)
    }

    // -----------------------------------------------------------------------
    // Queries
    // -----------------------------------------------------------------------

    /// All FS tree items with `low <= key <= high`, in key order.
    pub(super) fn range(&mut self, low: BtrfsKey, high: BtrfsKey) -> Vec<(BtrfsKey, Vec<u8>)> {
        let mut items = Vec::new();
        self.collect(self.fs_tree_root, self.fs_tree_level, &low, &high, &mut items);
        items
    }

    pub(super) fn get(&mut self, key: BtrfsKey) -> Option<Vec<u8>> {
        self.range(key, key).pop().map(|(_, data)| data)
    }

    fn collect(
        &mut self, logical: u64, level: u8, low: &BtrfsKey, high: &BtrfsKey,
        items: &mut Vec<(BtrfsKey, Vec<u8>)>,
    ) {
        let Some(node) = self.read_node(logical) else { return };
        let count = BtrfsHeader::from_bytes(&node).nritems as usize;
        if level == 0 {
            for slot in 0..count {
                let Some((key, data)) = btree::get_item_data(&node, slot) else { continue };
                if key > *high { break; }
                if key >= *low { items.push((key, data.to_vec())); }
            }
            return;
        }
        for slot in 0..count {
            let pointer = btree::get_keyptr(&node, slot);
            if slot > 0 && pointer.key > *high { break; }
            if slot + 1 < count && btree::get_keyptr(&node, slot + 1).key <= *low { continue; }
            self.collect(pointer.blockptr, level - 1, low, high, items);
        }
    }

    // -----------------------------------------------------------------------
    // Updates
    // -----------------------------------------------------------------------

    /// Apply the changes to the in-memory FS tree as one operation: all of
    /// them or none. They reach the disk at the next `commit`.
    ///
    /// When two changes name the same key the later one wins.
    pub(super) fn apply(&mut self, changes: Vec<Change>) -> Result<(), FsError> {
        self.apply_changes(changes)?;
        // Orphans closed since the last operation; a failure leaves them
        // for the next one or the next mount.
        let _ = self.delete_closed_orphans();
        Ok(())
    }

    /// `apply` without the orphan cleanup.
    pub(super) fn apply_changes(&mut self, changes: Vec<Change>) -> Result<(), FsError> {
        let result = self.update_tree(changes);
        self.end_operation(result.is_ok());
        result
    }

    /// Drop the allocations of an operation that failed before `apply`.
    pub(super) fn abort(&mut self) {
        self.end_operation(false);
    }

    /// Settle the blocks an operation allocated and freed.
    ///
    /// Failure: the in-memory tree is unchanged, so its new blocks go back.
    /// Success: its new blocks become uncommitted ones; each block it freed
    /// goes back now if it was uncommitted, or after the next commit if the
    /// committed tree on disk still refers to it.
    fn end_operation(&mut self, succeeded: bool) {
        let allocations = core::mem::take(&mut self.pending_allocations);
        let frees = core::mem::take(&mut self.pending_frees);
        if !succeeded {
            for (logical, size) in allocations {
                self.release(logical, size);
            }
            return;
        }
        if self.uncommitted.is_empty() && !allocations.is_empty() {
            self.arm_commit_timer();
        }
        self.uncommitted.extend(allocations);
        for (logical, size) in frees {
            if self.uncommitted.remove(&logical).is_some() {
                self.release(logical, size);
            } else {
                self.freed_by_commit.push((logical, size));
            }
        }
    }

    fn release(&mut self, logical: u64, size: u64) {
        self.dirty_nodes.remove(&logical);
        self.allocator.set_used(logical, size, false);
    }

    /// The first uncommitted change must reach the disk `commit=` seconds
    /// from now (`commit_due_volumes`).
    fn arm_commit_timer(&self) {
        let now = crate::platform::qemu_virt::timer::current_tick();
        self.commit_due_tick.store(now + self.commit_interval_ticks, Ordering::Relaxed);
    }

    fn update_tree(&mut self, mut changes: Vec<Change>) -> Result<(), FsError> {
        if changes.is_empty() { return Ok(()); }
        changes.sort_by(|left, right| left.0.cmp(&right.0));
        let mut unique: Vec<Change> = Vec::with_capacity(changes.len());
        for change in changes {
            match unique.last_mut() {
                Some(last) if last.0 == change.0 => *last = change,
                _ => unique.push(change),
            }
        }

        let mut level = self.fs_tree_level;
        let mut nodes = self.update_node(self.fs_tree_root, level, &unique)?;
        while nodes.len() > 1 {
            level += 1;
            nodes = self.write_internal_nodes(level, &nodes)?;
        }
        let root = match nodes.pop() {
            Some((_, logical)) => logical,
            None => {
                level = 0;
                let fsid = self.superblock.fsid;
                self.write_node(write::build_leaf(
                    self.nodesize(), BTRFS_FS_TREE_OBJECTID, self.generation, &fsid, &[],
                ))?
            }
        };
        self.fs_tree_root = root;
        self.fs_tree_level = level;
        Ok(())
    }

    /// Rewrite the subtree at `logical` with the changes applied. Returns the
    /// nodes that replace it as (first key, address): none when it became
    /// empty, several when it had to be split.
    fn update_node(
        &mut self, logical: u64, level: u8, changes: &[Change],
    ) -> Result<Vec<(BtrfsKey, u64)>, FsError> {
        let node = self.read_node(logical).ok_or(FsError::IoError)?;
        let count = BtrfsHeader::from_bytes(&node).nritems as usize;
        self.free_after_commit(logical, self.nodesize() as u64);

        if level == 0 {
            let mut items: Vec<(BtrfsKey, Vec<u8>)> = Vec::with_capacity(count + changes.len());
            let mut pending = changes.iter().peekable();
            for slot in 0..count {
                let (key, data) = btree::get_item_data(&node, slot).ok_or(FsError::IoError)?;
                while let Some((change_key, change)) = pending.next_if(|change| change.0 < key) {
                    if let Some(new_data) = change { items.push((*change_key, new_data.clone())); }
                }
                match pending.next_if(|change| change.0 == key) {
                    Some((_, Some(new_data))) => items.push((key, new_data.clone())),
                    Some((_, None)) => {}
                    None => items.push((key, data.to_vec())),
                }
            }
            for (change_key, change) in pending {
                if let Some(new_data) = change { items.push((*change_key, new_data.clone())); }
            }
            return self.write_leaves(items);
        }

        let mut children: Vec<(BtrfsKey, u64)> = Vec::with_capacity(count + 1);
        let mut remaining = changes;
        for slot in 0..count {
            let pointer = btree::get_keyptr(&node, slot);
            let taken = if slot + 1 < count {
                let next_key = btree::get_keyptr(&node, slot + 1).key;
                remaining.partition_point(|change| change.0 < next_key)
            } else {
                remaining.len()
            };
            let (mine, rest) = remaining.split_at(taken);
            remaining = rest;
            if mine.is_empty() {
                children.push((pointer.key, pointer.blockptr));
            } else {
                children.extend(self.update_node(pointer.blockptr, level - 1, mine)?);
            }
        }
        self.write_internal_nodes(level, &children)
    }

    /// Pack sorted items into as many leaves as they need and write them.
    /// No items, no leaves.
    fn write_leaves(
        &mut self, items: Vec<(BtrfsKey, Vec<u8>)>,
    ) -> Result<Vec<(BtrfsKey, u64)>, FsError> {
        let capacity = self.nodesize() as usize - BtrfsHeader::SIZE;
        let fsid = self.superblock.fsid;
        let (nodesize, generation) = (self.nodesize(), self.generation);
        // Spread the items evenly over the fewest leaves that hold them, so
        // that a split leaves room in both halves.
        let total: usize = items.iter().map(|(_, data)| BtrfsItem::SIZE + data.len()).sum();
        let target = total / ((total + capacity - 1) / capacity).max(1);
        let mut written = Vec::new();
        let mut start = 0;
        while start < items.len() {
            let mut used = 0;
            let mut end = start;
            while end < items.len() {
                let cost = BtrfsItem::SIZE + items[end].1.len();
                if cost > capacity { return Err(FsError::InvalidArgument); }
                if used + cost > capacity || (used >= target && end > start) { break; }
                used += cost;
                end += 1;
            }
            let group: Vec<(BtrfsKey, &[u8])> = items[start..end].iter()
                .map(|(key, data)| (*key, data.as_slice())).collect();
            let leaf = write::build_leaf(nodesize, BTRFS_FS_TREE_OBJECTID, generation, &fsid, &group);
            written.push((group[0].0, self.write_node(leaf)?));
            start = end;
        }
        Ok(written)
    }

    fn write_internal_nodes(
        &mut self, level: u8, children: &[(BtrfsKey, u64)],
    ) -> Result<Vec<(BtrfsKey, u64)>, FsError> {
        let capacity = (self.nodesize() as usize - BtrfsHeader::SIZE) / BtrfsKeyPtr::SIZE;
        let fsid = self.superblock.fsid;
        let (nodesize, generation) = (self.nodesize(), self.generation);
        let mut written = Vec::new();
        for group in children.chunks(capacity) {
            let node = write::build_internal(
                nodesize, BTRFS_FS_TREE_OBJECTID, generation, &fsid, level, group,
            );
            written.push((group[0].0, self.write_node(node)?));
        }
        Ok(written)
    }

    /// Make every operation applied so far durable, as one Btrfs transaction:
    /// point the root tree at the current FS tree root, write every dirty
    /// node, then the superblock. Until the superblock write, the disk still
    /// describes the previous commit, complete; a crash loses only what was
    /// applied since then.
    ///
    /// Called by fsync, sync, shutdown and the `commit=` timer.
    pub(super) fn commit(&mut self) -> Result<(), FsError> {
        if self.uncommitted.is_empty() { return Ok(()); }
        let old_root_tree = self.root_tree_root;
        let written = self.write_root_tree().and_then(|new_root_tree| {
            let (_, bytes_used) = self.allocator.usage(
                BTRFS_BLOCK_GROUP_DATA | BTRFS_BLOCK_GROUP_METADATA,
            );
            let nodes_written = self.dirty_nodes.iter()
                .all(|(&logical, node)| self.write_bytes(logical, node));
            // Write barriers, as Linux btrfs does (`write_all_supers` waits
            // for the tree blocks and flushes before and after the super):
            //   1. the flush after the nodes (and the data blocks
            //      `store_piece` wrote earlier) makes them durable before
            //      any superblock can point to them; a device with a write
            //      cache may otherwise persist the superblock first, and a
            //      power cut would leave it naming nodes that never reached
            //      the disk;
            //   2. the flush after the superblock (at the end of `commit`)
            //      makes the commit itself durable before `commit` returns
            //      (fsync's promise).
            // A device without a volatile cache has no flush (`flush` is
            // then a no-op that succeeds).
            if nodes_written && self.disk.flush() && write::commit_superblock(
                &*self.disk, self.partition_start_lba, &self.superblock,
                new_root_tree, 0, self.generation + 1, bytes_used,
            ) {
                Ok(new_root_tree)
            } else {
                Err(FsError::IoError)
            }
        });
        let new_root_tree = match written {
            Ok(address) => address,
            Err(error) => {
                // Drops the new root-tree leaf; everything else stays dirty
                // for the next attempt.
                self.abort();
                self.arm_commit_timer();
                return Err(error);
            }
        };
        self.pending_allocations.clear();
        self.root_tree_root = new_root_tree;
        self.generation += 1;
        self.commits += 1;
        self.uncommitted.clear();
        for (logical, node) in core::mem::take(&mut self.dirty_nodes) {
            self.cache_node(logical, &node);
        }
        // The new superblock no longer refers to these.
        self.freed_by_commit.push((old_root_tree, self.nodesize() as u64));
        for (logical, size) in core::mem::take(&mut self.freed_by_commit) {
            self.allocator.set_used(logical, size, false);
        }
        self.commit_due_tick.store(u64::MAX, Ordering::Relaxed);
        // The superblock is written, so the in-memory state above is the
        // committed one whatever happens here; a failed flush only means
        // the device cannot promise it survives a power cut.
        if self.disk.flush() { Ok(()) } else { Err(FsError::IoError) }
    }

    /// A new root-tree leaf whose FS tree `ROOT_ITEM` points at the current
    /// FS tree root, as a dirty node. Returns its address.
    fn write_root_tree(&mut self) -> Result<u64, FsError> {
        // ponytail: the root tree is assumed to be a single leaf (it holds a
        // handful of root items). Give it the same path rewrite as the FS
        // tree if subvolumes are ever added.
        if self.root_tree_level != 0 { return Err(FsError::NotSupported); }
        let (generation, fs_root, fs_level) = (self.generation, self.fs_tree_root, self.fs_tree_level);
        let leaf = self.read_node(self.root_tree_root).ok_or(FsError::IoError)?;
        let header = BtrfsHeader::from_bytes(&leaf);
        let mut items: Vec<(BtrfsKey, Vec<u8>)> = Vec::new();
        for slot in 0..header.nritems as usize {
            let (key, data) = btree::get_item_data(&leaf, slot).ok_or(FsError::IoError)?;
            let mut data = data.to_vec();
            if key.objectid == BTRFS_FS_TREE_OBJECTID && key.item_type == BTRFS_ROOT_ITEM_KEY
                && data.len() >= BtrfsRootItem::SIZE
            {
                let mut root_item = BtrfsRootItem::from_bytes(&data);
                root_item.bytenr = fs_root;
                root_item.level = fs_level;
                root_item.generation = generation;
                root_item.generation_v2 = generation;
                root_item.ctransid = generation;
                root_item.to_bytes(&mut data);
            }
            items.push((key, data));
        }
        let references: Vec<(BtrfsKey, &[u8])> = items.iter()
            .map(|(key, data)| (*key, data.as_slice())).collect();
        let new_leaf = write::build_leaf(
            self.nodesize(), header.owner, generation, &header.fsid, &references,
        );
        self.write_node(new_leaf)
    }

    // -----------------------------------------------------------------------
    // Mount-time scan
    // -----------------------------------------------------------------------

    /// Mark every block reachable from the root tree as used and find the
    /// highest object id of the FS tree.
    pub(super) fn scan_used_space(&mut self) -> Option<()> {
        let nodesize = self.nodesize() as u64;
        let root_leaf = self.read_node(self.root_tree_root)?;
        self.mark_tree(self.root_tree_root, self.root_tree_level, false)?;
        // ponytail: same single-leaf root tree assumption as `write_root_tree`.
        if self.root_tree_level != 0 { return None; }
        for slot in 0..BtrfsHeader::from_bytes(&root_leaf).nritems as usize {
            let (key, data) = btree::get_item_data(&root_leaf, slot)?;
            if key.item_type != BTRFS_ROOT_ITEM_KEY || data.len() < BtrfsRootItem::SIZE { continue; }
            let root_item = BtrfsRootItem::from_bytes(data);
            let is_fs_tree = key.objectid == BTRFS_FS_TREE_OBJECTID;
            self.mark_tree(root_item.bytenr, root_item.level, is_fs_tree)?;
        }
        self.allocator.set_used(self.superblock.chunk_root, nodesize, true);
        Some(())
    }

    fn mark_tree(&mut self, logical: u64, level: u8, is_fs_tree: bool) -> Option<()> {
        let node = self.read_node(logical)?;
        self.allocator.set_used(logical, self.nodesize() as u64, true);
        let count = BtrfsHeader::from_bytes(&node).nritems as usize;
        for slot in 0..count {
            if level > 0 {
                self.mark_tree(btree::get_keyptr(&node, slot).blockptr, level - 1, is_fs_tree)?;
                continue;
            }
            if !is_fs_tree { continue; }
            let (key, data) = btree::get_item_data(&node, slot)?;
            if key.objectid <= BTRFS_LAST_FREE_OBJECTID && key.objectid >= self.next_objectid {
                self.next_objectid = key.objectid + 1;
            }
            if key.item_type == BTRFS_EXTENT_DATA_KEY && data.len() >= BtrfsFileExtentItem::REG_SIZE {
                let extent = BtrfsFileExtentItem::from_bytes(data);
                if extent.extent_type != BTRFS_FILE_EXTENT_INLINE && extent.disk_bytenr != 0 {
                    self.allocator.set_used(extent.disk_bytenr, extent.disk_num_bytes, true);
                }
            }
        }
        Some(())
    }
}
