# Btrfs driver

A read-write driver for a single-device, uncompressed Btrfs volume.
Bazzulto's root file system (`disk.img`, label `BAZZULTO`) and `/home/user` (`disk2.img`) are Btrfs.
The driver plugs into the VFS through `BtrfsInode`, which implements the `Inode` trait from [`../inode.rs`](../README.md).
It does not support compression, RAID or several devices, subvolumes other than the default one, reflinks, or the on-disk extent tree.
The disk images are built on the host by `tools/mkfs_btrfs`.

Background: [`ARCHITECTURE.md`](../../../../ARCHITECTURE.md), [`docs/glossary.md`](../../../../docs/glossary.md) (B-tree, copy-on-write, extent, logical address), and the mount order in [`boot-to-shell.md`](../../../../docs/explanation/walkthroughs/boot-to-shell.md).

## Start reading here

1. `kernel/src/fs/btrfs/mod.rs` `btrfs_mount`: reads the superblock, builds the chunk map, finds the FS tree root and returns the root directory inode. This is the whole mount sequence in 70 lines.
2. `kernel/src/fs/btrfs/ops.rs` `BtrfsVolume::read_file`: how a read finds bytes (the read path below).
3. `kernel/src/fs/btrfs/tree.rs` `BtrfsVolume::apply`: the only way anything is written (the write path below).
4. `kernel/src/fs/btrfs/mod.rs` struct `BtrfsVolume`: the in-memory state of a mounted volume, shared by every inode behind `Arc<SpinLock<BtrfsVolume>>`.

## On-disk structures

Everything on disk is a node of a B-tree, except the superblock and file data blocks.

```mermaid
flowchart TB
    SB["BtrfsSuperblock<br/>at byte 0x10000 (64 KiB)"] -->|"root"| RT["root tree (one leaf)"]
    SB -->|"chunk_root"| CT["chunk tree<br/>logical to physical"]
    RT -->|"ROOT_ITEM for objectid 5"| FSR["FS tree root node"]
    FSR -->|"BtrfsKeyPtr"| INT["internal node (level > 0)"]
    INT -->|"BtrfsKeyPtr"| LEAF["leaf (level 0)"]
    LEAF --> ITEM["BtrfsItem: key + offset + size"]
    ITEM --> DATA["item data, packed at the end of the leaf"]
```

A **key** (`BtrfsKey`, 17 bytes) is `(objectid, item_type, offset)`, compared in that order.
Every item in every tree is sorted by it.
For files, `objectid` is the inode number (the root directory is 256, `BTRFS_FIRST_FREE_OBJECTID`).

A **node** is `nodesize` bytes (from the superblock) and starts with a `BtrfsHeader` (101 bytes) whose `level` says what follows:

| Node | After the header | Read with |
|---|---|---|
| internal (`level > 0`) | an array of `BtrfsKeyPtr` (key + child address) | `btree::get_keyptr` |
| leaf (`level == 0`) | an array of `BtrfsItem` (key, data offset, data size); the data itself grows backwards from the end of the node | `btree::get_item_data` |

Items the driver uses in the FS tree:

| Key | Data | Meaning |
|---|---|---|
| `(ino, INODE_ITEM, 0)` | `BtrfsInodeItem` | mode, size, uid/gid, link count, times |
| `(dir, DIR_ITEM, hash(name))` | one or more `BtrfsDirItem` + name | name lookup; names whose hashes collide share one item |
| `(dir, DIR_INDEX, n)` | one `BtrfsDirItem` + name | directory listing in creation order; `n` starts at 2 |
| `(ino, INODE_REF, parent)` | index + name records | back reference from a file to its directory |
| `(ino, EXTENT_DATA, file offset)` | `BtrfsFileExtentItem` | file data: inline in the leaf, or a pointer to a data block |

Addresses inside the trees are **logical**.
The chunk tree maps them to byte offsets on the disk (`ChunkMap::logical_to_physical`).
At mount, `parse_sys_chunk_array` reads the bootstrap mapping stored inside the superblock; it is just enough to read the chunk tree itself, which `load_chunk_tree` then loads.

## How a read finds data

Example: `read(fd, buf, 100)` at offset 0 of `/etc/hostname`, inode 300.

1. `BtrfsInode::read_at` locks the volume and calls `BtrfsVolume::read_file(300, 0, buf)`.
2. `BtrfsVolume::inode` fetches `(300, INODE_ITEM, 0)` with `get`, which is `range(key, key)`. The size caps the read.
3. `extents` lists every `(300, EXTENT_DATA, *)` item with `range`. `collect` walks down from `fs_tree_root`, skipping children whose key span cannot overlap.
4. For each extent that overlaps the request, `read_extent` copies bytes:
   - inline extent: the bytes sit inside the leaf item, after `INLINE_HEADER_SIZE`;
   - regular extent: `read_bytes(disk_bytenr + offset + skip)` translates the logical address and reads sectors;
   - `disk_bytenr == 0`: a hole, filled with zeros.

Nodes are cached by logical address (`node_cache`, 32 entries, oldest evicted first) in `BtrfsVolume::read_node`.
Node checksums are written (`seal_node`) but not verified on read; only the superblock checksum is checked, at mount.

## How a write becomes a transaction

No code writes a tree node in place.
Every change is a list of `Change = (BtrfsKey, Option<Vec<u8>>)`: `Some` inserts or replaces an item, `None` deletes it.
The list goes to `BtrfsVolume::apply`, which makes it one transaction.

```mermaid
sequenceDiagram
    participant Ops as ops.rs write_file
    participant Tree as tree.rs apply
    participant Disk as BlockDevice
    Ops->>Ops: write_file_changes: read overlapped extents, merge new bytes
    Ops->>Disk: store_piece: write new data blocks (allocate)
    Ops->>Tree: apply(changes)
    Tree->>Tree: apply_and_commit: sort, keep last change per key
    Tree->>Disk: update_node: rewrite every node on the path at a new address
    Tree->>Disk: commit: new root-tree leaf, then commit_superblock
    Tree->>Tree: release pending_frees (success) or pending_allocations (failure)
```

Step by step:

1. `ops.rs` builds the change list. For a write, `write_file_changes` reads every extent the write overlaps, merges the new bytes in, writes the result as new extents of at most 64 KiB (`EXTENT_PIECE_BYTES`; 2 KiB or less stays inline in the leaf), queues the old extents for deletion, and updates the inode item.
2. `apply_and_commit` sorts the changes by key; when two name the same key, the later one wins.
3. `update_node` descends from the FS tree root. Each node it touches is read, marked with `free_after_commit`, rebuilt with the changes applied, and written at a newly allocated address (`write_node`). A leaf that overflows is split by `write_leaves`; the parent grows by `write_internal_nodes`; when the root splits, the tree gains a level.
4. `commit` rewrites the root-tree leaf so the FS tree `ROOT_ITEM` points to the new root, then `write::commit_superblock` writes the superblock with the new root-tree address and `generation + 1`.
5. Only after the superblock is written are the old blocks returned to the allocator.

Why copy-on-write: until step 4 finishes, the superblock on disk still points to the old, complete tree. A crash at any earlier point leaves the previous state intact.

## Free space exists only in memory

The on-disk extent tree is never read or updated.
At mount, `scan_used_space` walks every tree reachable from the root tree and marks each node and each regular data extent as used in a `ChunkAllocator` (one bitmap of 4 KiB blocks per chunk, `write.rs`).
`allocate` takes the next free run after the last allocation (a next-fit search that wraps around); `free_after_commit` defers a free until the transaction commits.
Why: maintaining the extent tree means a second copy-on-write tree per transaction; rebuilding at mount is simpler and exact for a single-device volume.
Consequence: Linux `btrfs check` would see an extent tree that does not match the FS tree.

## Who calls it, and what it calls

- `kernel_main` (`kernel/src/main.rs`) calls `btrfs_probe`, `btrfs_label` and `btrfs_mount`, then `vfs_mount`.
- After that, all access comes through the `Inode` methods of `BtrfsInode` (from `sys_read`, `sys_write`, `sys_open`, `sys_rename`, ...).
- The driver calls `hal::disk::BlockDevice::read_sectors` / `write_sectors` and `platform::qemu_virt::rtc::wall_clock_now` for timestamps.

## Contracts

- **Every change goes through `BtrfsVolume::apply`.** Never call `write_node` or `write_bytes` on a live block. Code that fails before calling `apply` must call `BtrfsVolume::abort` to release its allocations.
- **Blocks are freed with `free_after_commit`, never directly.** A block freed early could be reused while the committed tree still points at it.
- **The volume lock is held for the whole operation, including disk I/O.** `BtrfsInode` methods take `self.volume.lock()`; do not call back into the VFS while holding it.
- **The root tree must be a single leaf.** `commit` and `scan_used_space` refuse anything else (`FsError::NotSupported`).
- **Leaf item offsets.** `build_leaf` and `get_item_data` measure an item's data offset from byte 0 of the node; `tools/mkfs_btrfs` uses the same convention. Keep the two in step.

## Files

| File | Role |
|---|---|
| `mod.rs` | `BtrfsVolume`, `BtrfsInode` (the `Inode` impl), `btrfs_probe`, `btrfs_mount`, `btrfs_label`. |
| `superblock.rs` | `read_superblock` (magic, CRC32C), `probe_btrfs_magic`. |
| `chunk.rs` | `ChunkMap`, `parse_sys_chunk_array`, `load_chunk_tree`. |
| `btree.rs` | Raw node accessors (`get_item_data`, `get_keyptr`) and the mount-time `search_slot` / `search_first_ge`. |
| `tree.rs` | Logical I/O, node cache, `range`/`get` queries, and the transaction: `apply`, `update_node`, `commit`, `scan_used_space`. |
| `ops.rs` | Files and directories as change lists: `read_file`, `write_file`, `truncate_file`, `create_node`, `unlink` (orphans), `link`, `rename`, `lookup_entry`, `entries`. |
| `write.rs` | `ChunkAllocator` (in-memory free space), `build_leaf`, `build_internal`, `seal_node`, `commit_superblock`. |
| `ondisk.rs` | `#[repr(C, packed)]` on-disk structures and constants. |
| `crc32c.rs` | CRC32C checksum (`btrfs_checksum`). |

## Limitations

- Limitation: a file unlinked while open stays readable through its descriptors as an orphan (orphan item), and is freed by the first transaction after its last close, or at mount (`delete_closed_orphans`).
- Limitation: every operation commits the superblock and does its I/O with the volume lock held (bz-5d3).
- Limitation: every read and write lists all extents of the file, which is linear in the extent count (`ops.rs` `extents`).
- Limitation: tree node checksums are not verified when a node is read (`btree::read_node`).
- Not implemented: compression, multiple devices, subvolumes, the extent tree, and the superblock mirrors (only the primary copy at 64 KiB is read).
