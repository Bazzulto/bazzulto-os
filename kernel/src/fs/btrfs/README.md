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
3. `kernel/src/fs/btrfs/tree.rs` `BtrfsVolume::apply`: the only way anything is changed (the write path below), and `BtrfsVolume::commit`: the only way changes reach the disk.
4. `kernel/src/fs/btrfs/mod.rs` struct `BtrfsVolume`: the in-memory state of a mounted volume, shared by every inode behind `Arc<Mutex<BtrfsVolume>>` (a sleeping lock, see [Contracts](#contracts)).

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

`BtrfsVolume::read_node` looks for a node first in `dirty_nodes` (nodes written since the last commit, which exist only in memory), then in `node_cache` (32 committed nodes by logical address, oldest evicted first), then on disk.
So a read always sees the in-memory tree, committed or not.
Node checksums are written (`seal_node`) but not verified on read; only the superblock checksum is checked, at mount.

## How a write becomes a transaction

No code writes a tree node in place.
Every change is a list of `Change = (BtrfsKey, Option<Vec<u8>>)`: `Some` inserts or replaces an item, `None` deletes it.
The list goes to `BtrfsVolume::apply`, which applies all of it or none of it to the **in-memory** tree.
The disk catches up later, when `BtrfsVolume::commit` writes one Btrfs transaction holding every operation applied since the previous commit: a write cache.

```mermaid
sequenceDiagram
    participant Ops as ops.rs write_file
    participant Tree as tree.rs apply
    participant Commit as tree.rs commit
    participant Disk as BlockDevice
    Ops->>Ops: write_file_changes: read overlapped extents, merge new bytes
    Ops->>Disk: store_piece: write new data blocks (allocate)
    Ops->>Tree: apply(changes)
    Tree->>Tree: update_tree: sort, keep last change per key
    Tree->>Tree: update_node: rewrite every node on the path at a new address, into dirty_nodes
    Tree->>Tree: end_operation: settle allocations and frees
    Note over Tree,Commit: later: fsync, sync, shutdown or the commit= timer
    Commit->>Disk: new root-tree leaf and every dirty node
    Commit->>Disk: flush (write barrier)
    Commit->>Disk: commit_superblock
    Commit->>Commit: release freed_by_commit
    Commit->>Disk: flush
```

Step by step:

1. `ops.rs` builds the change list. For a write, `write_file_changes` reads every extent the write overlaps, merges the new bytes in, writes the result as new extents of at most 64 KiB (`EXTENT_PIECE_BYTES`; 2 KiB or less stays inline in the leaf), queues the old extents for deletion, and updates the inode item. Data blocks are written to disk at once, at newly allocated addresses that no committed tree refers to.
2. `update_tree` sorts the changes by key; when two name the same key, the later one wins.
3. `update_node` descends from the FS tree root. Each node it touches is read, marked with `free_after_commit`, rebuilt with the changes applied, and given a newly allocated address (`write_node`), where it waits in `dirty_nodes`. A leaf that overflows is split by `write_leaves`; the parent grows by `write_internal_nodes`; when the root splits, the tree gains a level. `fs_tree_root` then names the new root: from here on every read sees the change.
4. `end_operation` settles the blocks (below).
5. `commit` (from `fsync`, `fdatasync`, `syncfs`, `sync`, machine power-off or reboot, or the `commit=` timer) rewrites the root-tree leaf so the FS tree `ROOT_ITEM` points to the current root, writes every dirty node, flushes the disk's write cache (`BlockDevice::flush`), then `write::commit_superblock` writes the superblock with the new root-tree address and `generation + 1`, and a second flush makes it durable before `commit` returns.
6. Only after the superblock is written are the blocks the previous commit used returned to the allocator.

Why two flushes (a write barrier, as in Linux btrfs `write_all_supers`): a disk with a volatile write cache may write cached sectors in any order. Without the first flush, the new superblock could reach the platter before the nodes it names, and a power cut in between would leave a superblock that points at garbage. The second flush is `fsync`'s promise: the commit survives a power cut once `commit` returns. On virtio-blk the flush is `VIRTIO_BLK_T_FLUSH`, sent only when the device offered `VIRTIO_BLK_F_FLUSH`; a device that did not has no cache to flush (QEMU then writes through), and `flush` succeeds at once.

Why copy-on-write: until the superblock write in step 5 finishes, the superblock on disk still points to the previous commit's tree, and nothing that tree uses has been overwritten. A power cut at any point loses the operations applied since the last commit, never the volume.

### Which freed block goes back when

A block an operation stops using is in one of two states:

| Block | Who refers to it | Released |
|---|---|---|
| allocated since the last commit (`uncommitted`) | only the in-memory tree | at once, when the operation succeeds |
| written by an earlier commit | the tree on disk | after the next commit (`freed_by_commit`) |

The first rule keeps a burst of small writes from eating space: each one rewrites the same few nodes, and the copy it replaces was never on disk, so it is dropped from `dirty_nodes` and its address reused.
The second rule is the crash guarantee: the committed tree stays intact until a new superblock stops referring to it.
A failed operation releases everything it allocated (`abort`); the in-memory tree did not change.

### When a commit runs

- `fsync`, `fdatasync` and `syncfs` on any file of the volume: `BtrfsInode::fsync` commits the whole volume, because a Btrfs transaction is volume-wide.
- `sync(2)` and the `sync` command, and `machine_poweroff` / `machine_reboot`: `vfs_sync_all` calls `fsync` on every mount root.
- The `commit=N` mount option (seconds, default 5; Linux defaults to 30): the first change after a commit sets `commit_due_tick` to now + N. `commit_due_volumes` compares it with the current tick on every timer tick taken at EL0 and on every pass of the idle loop, so the timer fires whether the CPU is busy with user code or idle, and always in a context that holds no kernel lock. It takes the volume with `try_lock`: a volume some task holds is skipped and committed on a later tick. At the EL0 tick the commit's disk I/O sleeps (it runs as the interrupted process); in the idle loop, which cannot sleep, it is polled.
- Mount options come from the kernel command line, `rootflags=commit=N` (Linux's name for the root file system's options), and apply to both volumes the kernel mounts, `/` and `/home/user`. `mount_options.rs` `commit_interval_seconds` parses them: the last `commit=` wins; 0, an empty value, a non-number or a value above `u32::MAX` mean the default. It is pure text processing, tested on the host by `userspace/libraries/bsl/bsl-tests/tests/kernel_pure.rs`.
- `/proc/btrfs` shows, per volume, the label, `commit=`, the number of commits since mount, and `dirty=1` while changes wait for a commit.

## Free space exists only in memory

The on-disk extent tree is never read or updated.
At mount, `scan_used_space` walks every tree reachable from the root tree and marks each node and each regular data extent as used in a `ChunkAllocator` (one bitmap of 4 KiB blocks per chunk, `write.rs`).
`allocate` takes the next free run after the last allocation (a next-fit search that wraps around); `free_after_commit` defers a free until the operation succeeds, or until the next commit if the committed tree still uses the block.
Why: maintaining the extent tree means a second copy-on-write tree per transaction; rebuilding at mount is simpler and exact for a single-device volume.
Consequence: Linux `btrfs check` would see an extent tree that does not match the FS tree.

## Who calls it, and what it calls

- `kernel_main` (`kernel/src/main.rs`) calls `btrfs_probe`, `btrfs_label` and `btrfs_mount` (with the `rootflags=` options), then `vfs_mount`. A partition is mounted once: a second instance on the same partition would commit its own in-memory tree over the first.
- The idle loops (`kernel_main`, `smp`) and `exception_handler_irq_el0` call `commit_due_volumes`; `sys_sync`, `sys_machine_poweroff` and `sys_machine_reboot` reach `BtrfsInode::fsync` through `vfs_sync_all`; procfs calls `proc_status` for `/proc/btrfs`.
- After that, all access comes through the `Inode` methods of `BtrfsInode` (from `sys_read`, `sys_write`, `sys_open`, `sys_rename`, ...).
- The driver calls `hal::disk::BlockDevice::read_sectors` / `write_sectors` / `flush` and `platform::qemu_virt::rtc::wall_clock_now` for timestamps.

## Contracts

- **Every change goes through `BtrfsVolume::apply`, and reaches the disk only through `BtrfsVolume::commit`.** Never call `write_node` or `write_bytes` on a live block. Code that fails before calling `apply` must call `BtrfsVolume::abort` to release its allocations.
- **Blocks are freed with `free_after_commit`, never directly.** A block freed early could be reused while the committed tree still points at it.
- **The volume lock is a sleeping `sync::Mutex`, held for the whole operation and the whole commit, including disk I/O.** Disk I/O sleeps (the task blocks until the virtio-blk completion interrupt), so a spinlock here would let a second task spin forever on one CPU; with the mutex it sleeps, and the lock is handed to waiters in arrival order. Readers wait too, so a reader never sees a half-written tree: until `commit` finishes, `dirty_nodes` is the truth and nobody reads those nodes from disk. `BtrfsInode` methods take `self.volume.lock()`; do not call back into the VFS while holding it, and never call them inside `with_scheduler` (the lock may sleep). The idle loop and the timer tick only `try_lock` it.
- **One `BtrfsVolume` per partition.** Uncommitted changes live in that instance; a second mount of the same partition would commit over them.
- **The root tree must be a single leaf.** `commit` and `scan_used_space` refuse anything else (`FsError::NotSupported`).
- **Leaf item offsets.** `build_leaf` and `get_item_data` measure an item's data offset from byte 0 of the node; `tools/mkfs_btrfs` uses the same convention. Keep the two in step.

## Files

| File | Role |
|---|---|
| `mod.rs` | `BtrfsVolume`, `BtrfsInode` (the `Inode` impl), `btrfs_probe`, `btrfs_mount`, `btrfs_label`, the volume list behind `commit_due_volumes` and `/proc/btrfs`. |
| `mount_options.rs` | `commit_interval_seconds`: parses `rootflags=` (host-tested). |
| `superblock.rs` | `read_superblock` (magic, CRC32C), `probe_btrfs_magic`. |
| `chunk.rs` | `ChunkMap`, `parse_sys_chunk_array`, `load_chunk_tree`. |
| `btree.rs` | Raw node accessors (`get_item_data`, `get_keyptr`) and the mount-time `search_slot` / `search_first_ge`. |
| `tree.rs` | Logical I/O, node cache and dirty nodes, `range`/`get` queries, operations (`apply`, `update_node`, `end_operation`), the transaction (`commit`), `scan_used_space`. |
| `ops.rs` | Files and directories as change lists: `read_file`, `write_file`, `truncate_file`, `create_node`, `unlink` (orphans), `link`, `rename` (with renameat2's `RENAME_NOREPLACE`, checked under the volume lock, and `RENAME_EXCHANGE`: two entries removed and re-added crosswise in one transaction), `lookup_entry`, `entries`. |
| `write.rs` | `ChunkAllocator` (in-memory free space), `build_leaf`, `build_internal`, `seal_node`, `commit_superblock`. |
| `ondisk.rs` | `#[repr(C, packed)]` on-disk structures and constants. |
| `crc32c.rs` | CRC32C checksum (`btrfs_checksum`). |

## Limitations

- Limitation: a file unlinked while open stays readable through its descriptors as an orphan (orphan item), and is freed by the first transaction after its last close, or at mount (`delete_closed_orphans`).
- Limitation: one lock serialises every operation on a volume, so a reader sleeps while another task writes data or commits (bz-67n).
- Limitation: every read and write lists all extents of the file, which is linear in the extent count (`ops.rs` `extents`).
- Limitation: tree node checksums are not verified when a node is read (`btree::read_node`).
- Not implemented: compression, multiple devices, subvolumes, the extent tree, and the superblock mirrors (only the primary copy at 64 KiB is read).
