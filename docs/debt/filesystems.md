# Debt: filesystems

The VFS is `kernel/src/fs/` (start with its [README](../../kernel/src/fs/README.md)); Btrfs is `kernel/src/fs/btrfs/` (start with its [README](../../kernel/src/fs/btrfs/README.md)); the file system calls are in `kernel/src/systemcalls/vfs.rs`, `io.rs`, `posix_abi.rs` and `identity.rs`.
What counts as debt, and how to add an item: [README](README.md).

## VFS and file system calls

### Only Btrfs keeps file times

- Where: `kernel/src/fs/inode.rs` `Inode::times` and `Inode::set_times` (default: zero, no-op); only `BtrfsInode` overrides them.
- Limitation: tmpfs, FAT32, devfs and procfs report time 0, and `utimensat` on them does nothing.
- Impact: `ls -l`, `find -newer/-mtime/-mmin` and `make`-style checks are wrong outside Btrfs (for example in `/dev` or on the EFI partition).
- Fix: keep times in tmpfs; read and write the FAT32 directory-entry times.
- Issue: none yet.

### Reading never updates `st_atime`

- Where: Btrfs read path, `kernel/src/fs/btrfs/ops.rs` `read_file`.
- Limitation: behaves like `noatime`.
- Impact: tools that look at access times (`find -atime`) see creation or last-write times.
- Fix: `relatime` semantics, batched with the write cache (bz-5d3) so reads do not commit.
- Issue: none yet.

### `access()` ignores the requested mode

- Where: `kernel/src/systemcalls/posix_abi.rs` `sys_access(path_ptr, _amode)`.
- Limitation: it only checks that the path exists.
- Impact: `test -w`, `test -x` through `access` and shells that probe `PATH` with it get "yes" for files they cannot use.
- Fix: check `amode` with `current_process_may` against the real uid/gid.
- Issue: bz-65y.

### `*at` system calls accept only `AT_FDCWD` or absolute paths

- Where: `systemcalls/posix_abi.rs` `sys_openat`, `sys_fstatat` (ignores `dirfd` and `AT_EMPTY_PATH`), `unlinkat`, `mkdirat`, `renameat`; `systemcalls/identity.rs` `sys_utimensat`.
- Limitation: a real directory descriptor is ignored or rejected.
- Impact: `openat`-based code (musl `fstatat(fd, "", AT_EMPTY_PATH)`, `nftw`, `find` implementations) misbehaves.
- Fix: put a relative path after the canonical path the `dirfd` descriptor keeps (`InoFile::directory_path`, as `fchdir` does) and resolve that; a walk from the inode would not enter mounts.
- Issue: bz-65y.

### There is no `sync` system call

- Where: `userspace/programs/coreutils/src/bin/sync.rs` (calls `raw_fsync` on each mount root).
- Limitation: `sync` is emulated with one `fsync` per mount.
- Impact: works only because every Btrfs operation already commits; it will stop being enough with a write cache (bz-5d3).
- Fix: a `sync` system call that flushes every mounted volume.
- Issue: none yet.

### `chmod` and `chown` are no-ops off Btrfs

- Where: `kernel/src/fs/inode.rs` `Inode::set_mode` and `Inode::set_owner` defaults (no-op); FAT32 (`fs/fat32.rs`), the tmpfs behind devices, BAFS (`fs/bafs_driver.rs`).
- Limitation: the call succeeds and nothing changes.
- Impact: a script that tightens permissions there believes it did.
- Fix: return `EPERM`/`ENOTSUP` where the filesystem cannot store the change; store it in tmpfs.
- Issue: none yet.

### The sticky bit is not enforced

- Where: the unlink and rename permission checks (`PARENT_MODIFY_ACCESS` in `systemcalls/io.rs` and `systemcalls/posix_abi.rs`).
- Limitation: `S_ISVTX` on a directory does not restrict who may delete or rename in it.
- Impact: in a shared temporary directory any user can delete another user's files.
- Fix: with the sticky bit set, allow the change only to the owner of the file, the owner of the directory, or root (POSIX.1-2017 §4.6 / `unlink`).
- Issue: none yet.

### `st_dev` is not stable across boots

- Where: `kernel/src/systemcalls/mod.rs` `device_number`.
- Limitation: it is derived from the address of the mounted volume object.
- Impact: tools that record `(st_dev, st_ino)` (backup, `tar --one-file-system`) see new devices after each boot.
- Fix: number devices from the block device and partition (or the Btrfs fsid).
- Issue: none yet.

### Non-UTF-8 names travel as private-use text

- Where: `kernel/src/fs/name_bytes.rs` (`ponytail:` comment).
- Limitation: each invalid byte becomes U+10FF00 + byte and is turned back on the way out. Text that really contains U+10FF80..U+10FFFF comes back as raw bytes.
- Impact: a real name with those code points is corrupted; `tar` writes the text form into ustar headers; the shell still decodes the environment lossily (U+FFFD).
- Fix: a byte-clean VFS and BSL (paths as `&[u8]`), which removes the mapping.
- Issue: none yet (helpers: bz-p3k). BSL 1.x froze `&str` paths with this mapping, so byte paths in the BSL would be a 2.0 change.

### `getmounts` cuts strings at 255 bytes

- Where: `kernel/src/systemcalls/vfs.rs` `sys_getmounts` (one-byte length fields).
- Limitation: mount points and sources longer than 255 bytes are truncated.
- Impact: `df` and BSL `getmounts` show wrong paths for deep mount points.
- Fix: two-byte lengths, now that paths reach 4096 bytes (`PATH_MAX`).
- Issue: none yet.

## Btrfs

### The extent tree is not maintained

- Where: `kernel/src/fs/btrfs/tree.rs` `scan_used_space`; `fs/btrfs/write.rs` free-space map.
- Limitation: free space exists only in memory and is rebuilt at mount by walking the live trees; the on-disk extent tree is not updated.
- Impact: a real `btrfs check` would reject the volume; mount time grows with the volume.
- Fix: update the extent tree inside `BtrfsVolume::apply`.
- Issue: none yet.

### The root tree is assumed to be one leaf

- Where: `kernel/src/fs/btrfs/tree.rs` `commit` and `scan_used_space` (`ponytail:` comments).
- Limitation: a root tree with more than one level returns `NotSupported`; no subvolumes.
- Impact: volumes made by Linux tools with subvolumes or snapshots cannot be written.
- Fix: give the root tree the same path rewrite as the FS tree.
- Issue: none yet.

### Every read and write lists all extents

- Where: `kernel/src/fs/btrfs/ops.rs` `extents` (`ponytail:` comment).
- Limitation: cost is linear in the file's extent count.
- Impact: large, fragmented files get slow.
- Fix: query only the key range of the affected offsets once extents have a bounded size.
- Issue: none yet.

### Nodes are never merged

- Where: `kernel/src/fs/btrfs/btree.rs`.
- Limitation: nodes that empty out are not merged and the tree never loses height.
- Impact: space and lookup cost stay high after mass deletions.
- Fix: rebalance or merge under-full nodes on delete.
- Issue: none yet.

### Orphans are freed on the next transaction, not at close

- Where: `kernel/src/fs/btrfs/ops.rs` `delete_closed_orphans`, called from `BtrfsVolume::apply` and at mount.
- Limitation: a file unlinked while open keeps its blocks until the first transaction after its last close (or the next mount), because dropping a `BtrfsInode` never takes the volume lock.
- Impact: space from a deleted temporary file returns a little later than on Linux.
- Fix: a deferred-work queue that runs the cleanup outside the drop path.
- Issue: none yet.

### One superblock commit per operation, I/O under the volume lock

- Where: `kernel/src/fs/btrfs/tree.rs` `apply`; `fs/btrfs/write.rs` `commit_superblock`.
- Limitation: there is no write cache; every operation commits the superblock, and disk I/O happens with the volume spinlock held.
- Impact: slow writes; other processes spin while one does I/O.
- Fix: batch commits (periodic, or on `fsync`/`sync`) and drop the spinlock around I/O, keeping crash consistency.
- Issue: bz-5d3.

### Checksums are not verified on read; item offsets may differ from Linux

- Where: `kernel/src/fs/btrfs/tree.rs` `read_node`; `BtrfsItem::offset` in the kernel and `tools/mkfs_btrfs`.
- Limitation: node checksums are written but never checked. Item offsets are measured from byte 0 of the node, while Linux measures from the end of the header.
- Impact: silent corruption goes unnoticed; images are probably not readable by Linux.
- Fix: verify CRC32C in `read_node`; check the offset convention with `btrfs check` on Linux and fix both sides.
- Issue: bz-npc.

## Other filesystems

### BAFS cannot truncate

- Where: `kernel/src/fs/bafs_driver.rs` `truncate` (returns `NotSupported`).
- Limitation: freeing extents is not written.
- Impact: `O_TRUNC` and `ftruncate` fail on a BAFS volume.
- Fix: free the extents past the new size in the BAFS submodule.
- Issue: none yet.
