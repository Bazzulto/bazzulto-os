// fs/btrfs/ops.rs — file and directory operations on top of the FS tree.
//
// File data is stored as EXTENT_DATA items keyed by file offset. A write
// replaces every extent it overlaps with new extents of at most
// `EXTENT_PIECE_BYTES`, so a later write never has to rewrite more than that
// around the bytes it changes (extents created by the image tool can be
// larger and are rewritten whole the first time they are touched).

extern crate alloc;

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use super::ondisk::*;
use super::tree::Change;
use super::write::BLOCK_SIZE;
use super::BtrfsVolume;
use crate::fs::FsError;

const EXTENT_PIECE_BYTES: usize = 64 * 1024;
/// Data up to this size is stored inside the leaf instead of a data block.
const INLINE_EXTENT_MAX_BYTES: usize = 2048;

const MODE_TYPE_MASK: u32 = 0o170000;
const MODE_DIRECTORY: u32 = 0o040000;
const MODE_SYMLINK: u32 = 0o120000;
const MODE_FIFO: u32 = 0o010000;
const MODE_CHAR_DEVICE: u32 = 0o020000;
const MODE_SOCKET: u32 = 0o140000;

pub struct DirectoryEntry {
    pub name: String,
    pub objectid: u64,
    pub file_type: u8,
}

fn file_type_of_mode(mode: u32) -> u8 {
    match mode & MODE_TYPE_MASK {
        MODE_DIRECTORY => BTRFS_FT_DIR,
        MODE_SYMLINK => BTRFS_FT_SYMLINK,
        MODE_FIFO => BTRFS_FT_FIFO,
        MODE_CHAR_DEVICE => BTRFS_FT_CHRDEV,
        MODE_SOCKET => BTRFS_FT_SOCK,
        _ => BTRFS_FT_REG_FILE,
    }
}

fn now() -> BtrfsTimespec {
    let (sec, nsec) = crate::platform::qemu_virt::rtc::wall_clock_now();
    BtrfsTimespec { sec, nsec: nsec as u32 }
}

fn extent_length(item: &[u8]) -> u64 {
    let extent = BtrfsFileExtentItem::from_bytes(item);
    if extent.extent_type == BTRFS_FILE_EXTENT_INLINE {
        (item.len() - BtrfsFileExtentItem::INLINE_HEADER_SIZE) as u64
    } else {
        extent.num_bytes
    }
}

/// Split the packed entries of a DIR_ITEM / DIR_INDEX item.
/// Returns (byte range of the entry inside the item, entry).
fn parse_directory_item(data: &[u8]) -> Vec<(core::ops::Range<usize>, DirectoryEntry)> {
    let mut entries = Vec::new();
    let mut offset = 0;
    while offset + BtrfsDirItem::HEADER_SIZE <= data.len() {
        let header = BtrfsDirItem::from_bytes(&data[offset..]);
        let name_start = offset + BtrfsDirItem::HEADER_SIZE;
        let name_end = name_start + header.name_len as usize;
        let end = name_end + header.data_len as usize;
        if end > data.len() { break; }
        entries.push((offset..end, DirectoryEntry {
            name: crate::fs::decode_name_bytes(&data[name_start..name_end]),
            objectid: header.location.objectid,
            file_type: header.dir_type,
        }));
        offset = end;
    }
    entries
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && crate::fs::encode_name_text(name).len() <= 255
}

fn orphan_key(objectid: u64) -> BtrfsKey {
    BtrfsKey::new(BTRFS_ORPHAN_OBJECTID, BTRFS_ORPHAN_ITEM_KEY, objectid)
}

fn build_directory_entry(child: u64, file_type: u8, generation: u64, name: &str) -> Vec<u8> {
    let name = crate::fs::encode_name_text(name);
    let mut entry = vec![0u8; BtrfsDirItem::HEADER_SIZE + name.len()];
    BtrfsDirItem {
        location: BtrfsKey::new(child, BTRFS_INODE_ITEM_KEY, 0),
        transid: generation,
        data_len: 0,
        name_len: name.len() as u16,
        dir_type: file_type,
    }.to_bytes(&mut entry);
    entry[BtrfsDirItem::HEADER_SIZE..].copy_from_slice(&name);
    entry
}

/// Split the packed (index, name) records of an INODE_REF item.
fn parse_inode_references(data: &[u8]) -> Vec<(core::ops::Range<usize>, &[u8])> {
    let mut references = Vec::new();
    let mut offset = 0;
    while offset + BtrfsInodeRef::HEADER_SIZE <= data.len() {
        let header = BtrfsInodeRef::from_bytes(&data[offset..]);
        let name_start = offset + BtrfsInodeRef::HEADER_SIZE;
        let end = name_start + header.name_len as usize;
        if end > data.len() { break; }
        references.push((offset..end, &data[name_start..end]));
        offset = end;
    }
    references
}

impl BtrfsVolume {
    // -----------------------------------------------------------------------
    // Inodes
    // -----------------------------------------------------------------------

    pub(super) fn inode(&mut self, objectid: u64) -> Option<BtrfsInodeItem> {
        let data = self.get(BtrfsKey::new(objectid, BTRFS_INODE_ITEM_KEY, 0))?;
        if data.len() < BtrfsInodeItem::SIZE { return None; }
        Some(BtrfsInodeItem::from_bytes(&data))
    }

    fn inode_change(&self, objectid: u64, inode: &BtrfsInodeItem) -> Change {
        let mut inode = *inode;
        inode.transid = self.generation;
        let mut data = vec![0u8; BtrfsInodeItem::SIZE];
        inode.to_bytes(&mut data);
        (BtrfsKey::new(objectid, BTRFS_INODE_ITEM_KEY, 0), Some(data))
    }

    /// Change mode permission bits and/or ownership. `None` leaves a field as is.
    pub(super) fn set_attributes(
        &mut self, objectid: u64, mode: Option<u32>, uid: Option<u32>, gid: Option<u32>,
    ) -> Result<(), FsError> {
        let mut inode = self.inode(objectid).ok_or(FsError::NotFound)?;
        if let Some(mode) = mode {
            inode.mode = (inode.mode & MODE_TYPE_MASK) | (mode & !MODE_TYPE_MASK);
        }
        if let Some(uid) = uid { inode.uid = uid; }
        if let Some(gid) = gid { inode.gid = gid; }
        inode.ctime = now();
        let change = self.inode_change(objectid, &inode);
        self.apply(vec![change])
    }

    /// Set the access and/or modification time; the change time becomes now.
    pub(super) fn set_times(
        &mut self, objectid: u64, access: Option<BtrfsTimespec>, modify: Option<BtrfsTimespec>,
    ) -> Result<(), FsError> {
        let mut inode = self.inode(objectid).ok_or(FsError::NotFound)?;
        if let Some(access) = access { inode.atime = access; }
        if let Some(modify) = modify { inode.mtime = modify; }
        inode.ctime = now();
        let change = self.inode_change(objectid, &inode);
        self.apply(vec![change])
    }

    /// Queue a directory's mtime/ctime update after one of its entries changed.
    fn touch_directory(&mut self, directory: u64, changes: &mut Vec<Change>) {
        if let Some(mut inode) = self.inode(directory) {
            inode.mtime = now();
            inode.ctime = inode.mtime;
            changes.push(self.inode_change(directory, &inode));
        }
    }

    // -----------------------------------------------------------------------
    // File data
    // -----------------------------------------------------------------------

    /// The file's extents as (file offset, EXTENT_DATA item), sorted.
    // ponytail: every read and write lists all extents of the file, which is
    // linear in the file's extent count. Query only the affected key range
    // once extents have a bounded size on disk (the image tool emits one
    // extent per file, of any size).
    fn extents(&mut self, objectid: u64) -> Vec<(u64, Vec<u8>)> {
        self.range(
            BtrfsKey::new(objectid, BTRFS_EXTENT_DATA_KEY, 0),
            BtrfsKey::new(objectid, BTRFS_EXTENT_DATA_KEY, u64::MAX),
        ).into_iter()
            .filter(|(_, item)| item.len() >= BtrfsFileExtentItem::INLINE_HEADER_SIZE)
            .map(|(key, item)| (key.offset, item))
            .collect()
    }

    /// Copy `destination.len()` bytes of an extent, starting `skip` bytes in.
    fn read_extent(&mut self, item: &[u8], skip: u64, destination: &mut [u8]) -> bool {
        let extent = BtrfsFileExtentItem::from_bytes(item);
        if extent.extent_type == BTRFS_FILE_EXTENT_INLINE {
            let start = BtrfsFileExtentItem::INLINE_HEADER_SIZE + skip as usize;
            destination.copy_from_slice(&item[start..start + destination.len()]);
            return true;
        }
        if extent.disk_bytenr == 0 {
            destination.fill(0);
            return true;
        }
        self.read_bytes(extent.disk_bytenr + extent.offset + skip, destination)
    }

    pub(super) fn read_file(&mut self, objectid: u64, offset: u64, buffer: &mut [u8]) -> Result<usize, FsError> {
        let inode = self.inode(objectid).ok_or(FsError::NotFound)?;
        if inode.is_directory() { return Err(FsError::IsDirectory); }
        if offset >= inode.size { return Ok(0); }
        let length = core::cmp::min(buffer.len() as u64, inode.size - offset) as usize;
        let buffer = &mut buffer[..length];
        buffer.fill(0);
        let end = offset + length as u64;
        for (extent_start, item) in self.extents(objectid) {
            let extent_end = extent_start + extent_length(&item);
            if extent_end <= offset || extent_start >= end { continue; }
            let from = core::cmp::max(extent_start, offset);
            let to = core::cmp::min(extent_end, end);
            let target = &mut buffer[(from - offset) as usize..(to - offset) as usize];
            if !self.read_extent(&item, from - extent_start, target) {
                return Err(FsError::IoError);
            }
        }
        Ok(length)
    }

    /// Write one piece of file data and return its EXTENT_DATA item.
    fn store_piece(&mut self, data: &[u8]) -> Result<Vec<u8>, FsError> {
        let mut extent = BtrfsFileExtentItem {
            generation: self.generation,
            ram_bytes: data.len() as u64,
            compression: 0,
            encryption: 0,
            other_encoding: 0,
            extent_type: BTRFS_FILE_EXTENT_INLINE,
            disk_bytenr: 0,
            disk_num_bytes: 0,
            offset: 0,
            num_bytes: 0,
        };
        if data.len() <= INLINE_EXTENT_MAX_BYTES {
            let mut item = vec![0u8; BtrfsFileExtentItem::INLINE_HEADER_SIZE + data.len()];
            extent.to_bytes(&mut item);
            item[BtrfsFileExtentItem::INLINE_HEADER_SIZE..].copy_from_slice(data);
            return Ok(item);
        }
        let disk_bytes = (data.len() as u64 + BLOCK_SIZE - 1) & !(BLOCK_SIZE - 1);
        let logical = self.allocate(disk_bytes, BTRFS_BLOCK_GROUP_DATA).ok_or(FsError::OutOfMemory)?;
        let mut padded = vec![0u8; disk_bytes as usize];
        padded[..data.len()].copy_from_slice(data);
        if !self.write_bytes(logical, &padded) { return Err(FsError::IoError); }
        extent.extent_type = BTRFS_FILE_EXTENT_REG;
        extent.disk_bytenr = logical;
        extent.disk_num_bytes = disk_bytes;
        extent.num_bytes = data.len() as u64;
        let mut item = vec![0u8; BtrfsFileExtentItem::REG_SIZE];
        extent.to_bytes(&mut item);
        Ok(item)
    }

    /// Queue the removal of an extent item and the release of its blocks.
    fn drop_extent(&mut self, objectid: u64, extent_start: u64, item: &[u8], changes: &mut Vec<Change>) {
        changes.push((BtrfsKey::new(objectid, BTRFS_EXTENT_DATA_KEY, extent_start), None));
        let extent = BtrfsFileExtentItem::from_bytes(item);
        if extent.extent_type != BTRFS_FILE_EXTENT_INLINE && extent.disk_bytenr != 0 {
            self.free_after_commit(extent.disk_bytenr, extent.disk_num_bytes);
        }
    }

    /// Queue new extents holding `data` at file offset `start`.
    fn store_range(
        &mut self, objectid: u64, start: u64, data: &[u8], changes: &mut Vec<Change>,
    ) -> Result<(), FsError> {
        for (index, piece) in data.chunks(EXTENT_PIECE_BYTES).enumerate() {
            let item = self.store_piece(piece)?;
            let piece_start = start + (index * EXTENT_PIECE_BYTES) as u64;
            changes.push((BtrfsKey::new(objectid, BTRFS_EXTENT_DATA_KEY, piece_start), Some(item)));
        }
        Ok(())
    }

    pub(super) fn write_file(&mut self, objectid: u64, offset: u64, buffer: &[u8]) -> Result<usize, FsError> {
        if buffer.is_empty() { return Ok(0); }
        let result = self.write_file_changes(objectid, offset, buffer);
        match result {
            Ok(changes) => self.apply(changes).map(|()| buffer.len()),
            Err(error) => {
                self.abort();
                Err(error)
            }
        }
    }

    fn write_file_changes(&mut self, objectid: u64, offset: u64, buffer: &[u8]) -> Result<Vec<Change>, FsError> {
        let mut inode = self.inode(objectid).ok_or(FsError::NotFound)?;
        let end = offset + buffer.len() as u64;

        // The rewritten range covers every extent the write overlaps, plus a
        // tail extent that ends mid-block right where the write starts, so
        // that small appends grow one extent instead of adding one each.
        let (mut range_start, mut range_end) = (offset, end);
        let mut replaced = Vec::new();
        for (extent_start, item) in self.extents(objectid) {
            let extent_end = extent_start + extent_length(&item);
            let overlaps = extent_start < end && extent_end > offset;
            let partial_tail = extent_end == offset && extent_end % BLOCK_SIZE != 0;
            if overlaps || partial_tail {
                range_start = core::cmp::min(range_start, extent_start);
                range_end = core::cmp::max(range_end, extent_end);
                replaced.push((extent_start, item));
            }
        }

        let mut data = vec![0u8; (range_end - range_start) as usize];
        let mut changes = Vec::new();
        for (extent_start, item) in &replaced {
            let from = (extent_start - range_start) as usize;
            let length = extent_length(item) as usize;
            if !self.read_extent(item, 0, &mut data[from..from + length]) {
                return Err(FsError::IoError);
            }
            self.drop_extent(objectid, *extent_start, item, &mut changes);
        }
        let from = (offset - range_start) as usize;
        data[from..from + buffer.len()].copy_from_slice(buffer);
        self.store_range(objectid, range_start, &data, &mut changes)?;

        inode.size = core::cmp::max(inode.size, end);
        inode.nbytes = inode.size;
        inode.mtime = now();
        inode.ctime = inode.mtime;
        changes.push(self.inode_change(objectid, &inode));
        Ok(changes)
    }

    pub(super) fn truncate_file(&mut self, objectid: u64, new_size: u64) -> Result<(), FsError> {
        let result = self.truncate_file_changes(objectid, new_size);
        match result {
            Ok(changes) => self.apply(changes),
            Err(error) => {
                self.abort();
                Err(error)
            }
        }
    }

    fn truncate_file_changes(&mut self, objectid: u64, new_size: u64) -> Result<Vec<Change>, FsError> {
        let mut inode = self.inode(objectid).ok_or(FsError::NotFound)?;
        let mut changes = Vec::new();
        for (extent_start, item) in self.extents(objectid) {
            let extent_end = extent_start + extent_length(&item);
            if extent_end <= new_size { continue; }
            if extent_start < new_size {
                let mut kept = vec![0u8; (new_size - extent_start) as usize];
                if !self.read_extent(&item, 0, &mut kept) { return Err(FsError::IoError); }
                self.drop_extent(objectid, extent_start, &item, &mut changes);
                self.store_range(objectid, extent_start, &kept, &mut changes)?;
            } else {
                self.drop_extent(objectid, extent_start, &item, &mut changes);
            }
        }
        inode.size = new_size;
        inode.nbytes = new_size;
        inode.mtime = now();
        inode.ctime = inode.mtime;
        changes.push(self.inode_change(objectid, &inode));
        Ok(changes)
    }

    // -----------------------------------------------------------------------
    // Directories
    // -----------------------------------------------------------------------

    /// The item at `key` as the queued `changes` leave it, else as in the tree.
    fn get_pending(&mut self, key: BtrfsKey, changes: &[Change]) -> Option<Vec<u8>> {
        match changes.iter().rev().find(|(change_key, _)| *change_key == key) {
            Some((_, data)) => data.clone(),
            None => self.get(key),
        }
    }

    pub(super) fn lookup_entry(&mut self, directory: u64, name: &str) -> Option<DirectoryEntry> {
        let key = BtrfsKey::new(directory, BTRFS_DIR_ITEM_KEY, btrfs_name_hash(&crate::fs::encode_name_text(name)));
        let data = self.get(key)?;
        parse_directory_item(&data).into_iter()
            .map(|(_, entry)| entry)
            .find(|entry| entry.name == name)
    }

    /// The directory's entries as (DIR_INDEX sequence, entry), in creation order.
    pub(super) fn entries(&mut self, directory: u64) -> Vec<(u64, DirectoryEntry)> {
        self.range(
            BtrfsKey::new(directory, BTRFS_DIR_INDEX_KEY, 0),
            BtrfsKey::new(directory, BTRFS_DIR_INDEX_KEY, u64::MAX),
        ).into_iter()
            .filter_map(|(key, data)| {
                parse_directory_item(&data).into_iter().next().map(|(_, entry)| (key.offset, entry))
            })
            .collect()
    }

    fn add_entry(&mut self, directory: u64, name: &str, child: u64, file_type: u8, changes: &mut Vec<Change>) {
        let entry = build_directory_entry(child, file_type, self.generation, name);
        // Index 0 and 1 are reserved for "." and "..". An entry this same
        // transaction already added (RENAME_EXCHANGE adds two to one
        // directory) counts too, or both would get the same index.
        let pending_last = changes.iter()
            .filter(|(key, value)| key.objectid == directory && key.item_type == BTRFS_DIR_INDEX_KEY && value.is_some())
            .map(|(key, _)| key.offset)
            .max();
        let index = self.entries(directory).last().map(|(index, _)| *index)
            .max(pending_last)
            .map_or(2, |last| last + 1);

        // Names whose hashes collide share one DIR_ITEM.
        let item_key = BtrfsKey::new(directory, BTRFS_DIR_ITEM_KEY, btrfs_name_hash(&crate::fs::encode_name_text(name)));
        let mut item = self.get_pending(item_key, changes).unwrap_or_default();
        item.extend_from_slice(&entry);
        changes.push((item_key, Some(item)));
        changes.push((BtrfsKey::new(directory, BTRFS_DIR_INDEX_KEY, index), Some(entry)));

        let reference_key = BtrfsKey::new(child, BTRFS_INODE_REF_KEY, directory);
        let mut references = self.get_pending(reference_key, changes).unwrap_or_default();
        references.extend_from_slice(&index.to_le_bytes());
        let name_bytes = crate::fs::encode_name_text(name);
        references.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        references.extend_from_slice(&name_bytes);
        changes.push((reference_key, Some(references)));
        self.touch_directory(directory, changes);
    }

    fn remove_entry(&mut self, directory: u64, name: &str, child: u64, changes: &mut Vec<Change>) {
        let item_key = BtrfsKey::new(directory, BTRFS_DIR_ITEM_KEY, btrfs_name_hash(&crate::fs::encode_name_text(name)));
        if let Some(mut item) = self.get_pending(item_key, changes) {
            if let Some((range, _)) = parse_directory_item(&item).into_iter().find(|(_, entry)| entry.name == name) {
                item.drain(range);
            }
            changes.push((item_key, if item.is_empty() { None } else { Some(item) }));
        }

        for (index, entry) in self.entries(directory) {
            if entry.name == name {
                changes.push((BtrfsKey::new(directory, BTRFS_DIR_INDEX_KEY, index), None));
            }
        }

        let reference_key = BtrfsKey::new(child, BTRFS_INODE_REF_KEY, directory);
        if let Some(mut references) = self.get_pending(reference_key, changes) {
            let found = parse_inode_references(&references).into_iter()
                .find(|(_, reference_name)| *reference_name == crate::fs::encode_name_text(name).as_slice())
                .map(|(range, _)| range);
            if let Some(range) = found {
                references.drain(range);
            }
            changes.push((reference_key, if references.is_empty() { None } else { Some(references) }));
        }
        self.touch_directory(directory, changes);
    }

    /// Create a file, directory or symlink (whose target is `content`).
    pub(super) fn create_node(
        &mut self, directory: u64, name: &str, mode: u32, content: &[u8],
    ) -> Result<u64, FsError> {
        if !valid_name(name) { return Err(FsError::InvalidArgument); }
        if self.lookup_entry(directory, name).is_some() { return Err(FsError::AlreadyExists); }
        let objectid = self.next_objectid;
        let generation = self.generation;
        let created = now();
        let inode = BtrfsInodeItem {
            generation, transid: generation, size: content.len() as u64, nbytes: content.len() as u64,
            block_group: 0, nlink: 1, uid: 0, gid: 0, mode, rdev: 0,
            flags: 0, sequence: 0, reserved: [0; 4],
            atime: created, ctime: created, mtime: created, otime: created,
        };
        let mut changes = vec![self.inode_change(objectid, &inode)];
        self.add_entry(directory, name, objectid, file_type_of_mode(mode), &mut changes);
        if !content.is_empty() {
            if let Err(error) = self.store_range(objectid, 0, content, &mut changes) {
                self.abort();
                return Err(error);
            }
        }
        self.apply(changes)?;
        self.next_objectid = objectid + 1;
        Ok(objectid)
    }

    /// Remove a name.
    pub(super) fn unlink(&mut self, directory: u64, name: &str) -> Result<(), FsError> {
        let entry = self.lookup_entry(directory, name).ok_or(FsError::NotFound)?;
        let mut changes = Vec::new();
        self.unlink_changes(directory, name, &entry, &mut changes)?;
        self.apply(changes)
    }

    /// Queue the removal of a name. The inode and its data go away with its
    /// last name, or, while it is still open, become an orphan that
    /// `delete_closed_orphans` deletes once it is closed (POSIX unlink(2)).
    fn unlink_changes(
        &mut self, directory: u64, name: &str, entry: &DirectoryEntry, changes: &mut Vec<Change>,
    ) -> Result<(), FsError> {
        let child = entry.objectid;
        let mut inode = self.inode(child).ok_or(FsError::IoError)?;
        let last_name = inode.nlink <= 1;
        if entry.file_type == BTRFS_FT_DIR && last_name && !self.entries(child).is_empty() {
            return Err(FsError::DirectoryNotEmpty);
        }
        self.remove_entry(directory, name, child, changes);
        if last_name && !self.is_open(child) {
            self.delete_inode(child, changes);
            return Ok(());
        }
        inode.nlink = inode.nlink.saturating_sub(1);
        inode.ctime = now();
        changes.push(self.inode_change(child, &inode));
        if last_name {
            // Lets the next mount delete it if the system stops before the close.
            changes.push((orphan_key(child), Some(Vec::new())));
        }
        Ok(())
    }

    /// Queue the deletion of an inode that has no name left.
    fn delete_inode(&mut self, child: u64, changes: &mut Vec<Change>) {
        for (extent_start, item) in self.extents(child) {
            self.drop_extent(child, extent_start, &item, changes);
        }
        let references = self.range(
            BtrfsKey::new(child, BTRFS_INODE_REF_KEY, 0),
            BtrfsKey::new(child, BTRFS_INODE_REF_KEY, u64::MAX),
        );
        for (key, _) in references {
            changes.push((key, None));
        }
        changes.push((BtrfsKey::new(child, BTRFS_INODE_ITEM_KEY, 0), None));
        changes.push((orphan_key(child), None));
    }

    /// Delete the orphans nobody has open any more, in one transaction.
    pub(super) fn delete_closed_orphans(&mut self) -> Result<(), FsError> {
        self.handles.retain(|_, handle| handle.strong_count() > 0);
        let mut changes = Vec::new();
        for (key, _) in self.range(orphan_key(0), orphan_key(u64::MAX)) {
            if !self.is_open(key.offset) {
                self.delete_inode(key.offset, &mut changes);
            }
        }
        self.apply_changes(changes)
    }

    /// Give an existing inode another name (POSIX link(2)).
    pub(super) fn link(&mut self, directory: u64, name: &str, child: u64) -> Result<(), FsError> {
        if !valid_name(name) { return Err(FsError::InvalidArgument); }
        if self.lookup_entry(directory, name).is_some() { return Err(FsError::AlreadyExists); }
        let mut inode = self.inode(child).ok_or(FsError::NotFound)?;
        let mut changes = Vec::new();
        self.add_entry(directory, name, child, file_type_of_mode(inode.mode), &mut changes);
        inode.nlink += 1;
        inode.ctime = now();
        changes.push(self.inode_change(child, &inode));
        self.apply(changes)
    }

    /// Move a name, replacing what `new_name` names, in one transaction
    /// (POSIX rename(2)).
    /// rename / renameat2 within one volume, as one transaction: either
    /// every directory entry and back reference changes, or none does.
    /// `flags` (checked here again, under the volume lock, so no other
    /// task can create or remove `new_name` in between):
    /// `RENAME_NOREPLACE` refuses an existing `new_name`; `RENAME_EXCHANGE`
    /// swaps the two names, which may be of different types, so each
    /// directory entry points at the other inode afterwards.
    pub(super) fn rename(
        &mut self, directory: u64, name: &str, new_directory: u64, new_name: &str, flags: u32,
    ) -> Result<(), FsError> {
        use crate::fs::inode::{RENAME_EXCHANGE, RENAME_NOREPLACE};
        if !valid_name(new_name) { return Err(FsError::InvalidArgument); }
        let entry = self.lookup_entry(directory, name).ok_or(FsError::NotFound)?;
        let is_directory = entry.file_type == BTRFS_FT_DIR;
        if is_directory && self.is_inside(new_directory, entry.objectid) {
            return Err(FsError::InvalidArgument);
        }
        let existing = self.lookup_entry(new_directory, new_name);
        let mut changes = Vec::new();
        if flags & RENAME_EXCHANGE != 0 {
            let other = existing.ok_or(FsError::NotFound)?;
            if other.objectid == entry.objectid { return Ok(()); }
            // Neither directory may end up inside itself.
            if other.file_type == BTRFS_FT_DIR && self.is_inside(directory, other.objectid) {
                return Err(FsError::InvalidArgument);
            }
            self.remove_entry(directory, name, entry.objectid, &mut changes);
            self.remove_entry(new_directory, new_name, other.objectid, &mut changes);
            self.add_entry(directory, name, other.objectid, other.file_type, &mut changes);
            self.add_entry(new_directory, new_name, entry.objectid, entry.file_type, &mut changes);
            return self.apply(changes);
        }
        if let Some(existing) = existing {
            if flags & RENAME_NOREPLACE != 0 { return Err(FsError::AlreadyExists); }
            // Two names of the same file: POSIX says do nothing.
            if existing.objectid == entry.objectid { return Ok(()); }
            match (is_directory, existing.file_type == BTRFS_FT_DIR) {
                (true, false) => return Err(FsError::NotDirectory),
                (false, true) => return Err(FsError::IsDirectory),
                _ => {}
            }
            self.unlink_changes(new_directory, new_name, &existing, &mut changes)?;
        }
        self.remove_entry(directory, name, entry.objectid, &mut changes);
        self.add_entry(new_directory, new_name, entry.objectid, entry.file_type, &mut changes);
        self.apply(changes)
    }

    /// Whether `directory` is `ancestor` or lies below it.
    fn is_inside(&mut self, mut directory: u64, ancestor: u64) -> bool {
        loop {
            if directory == ancestor { return true; }
            // A directory has a single name, so its one INODE_REF names the parent.
            let parent = self.range(
                BtrfsKey::new(directory, BTRFS_INODE_REF_KEY, 0),
                BtrfsKey::new(directory, BTRFS_INODE_REF_KEY, u64::MAX),
            ).first().map(|(key, _)| key.offset);
            match parent {
                Some(parent) if parent != directory => directory = parent,
                _ => return false,
            }
        }
    }
}
