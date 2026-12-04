# Host tools

The programs in this folder run on the development machine, not inside Bazzulto.
They build the disk images that QEMU attaches: `mkfs_btrfs` writes the Btrfs root disk (`disk.img`) and home disk (`disk2.img`), and `mkfatimg` writes FAT32 images, today mainly the EFI System Partition image inside `bazzulto.iso`.
Both are plain Rust programs with their own `Cargo.toml`. They are not members of the `userspace` workspace, because that workspace builds for the bare-metal target.
They only create fresh images. They cannot read, check or update an existing one.

New to the project? Read [ARCHITECTURE.md](../ARCHITECTURE.md) first.
[The boot walkthrough](../docs/explanation/walkthroughs/boot-to-shell.md) shows where the kernel finds and mounts these disks.
Terms such as superblock, chunk and leaf are in [the glossary](../docs/glossary.md).

## Start reading here
1. `mkfs_btrfs/src/main.rs` `main`: parses the mappings, builds the whole filesystem in memory, then writes every block at a fixed offset. Read it top to bottom; its sections are marked with comment banners.
2. `mkfs_btrfs/src/main.rs` `VirtualFs`: the in-memory file tree that the mappings fill before any Btrfs structure exists.
3. `mkfs_btrfs/src/main.rs` `split_into_leaves` and `build_internal_node`: how the sorted filesystem items become B-tree nodes.
4. `mkfatimg/src/main.rs` `create_image`: formats with the `fatfs` crate and copies files in. Much shorter, because the crate does the format work. `--sector-size 4096` (also 1024 and 2048; default 512) builds a volume for a disk with 4096-byte logical blocks (`make disk-fat32 FAT_SECTOR_SIZE=4096`); `mkfs_btrfs` needs no such option, its images hold no sector counts and no partition table.

## Who calls it, and what it calls

The `Makefile` builds each tool with the host `cargo` and runs it:

| Target | Command | Result |
|---|---|---|
| `disk` / `disk-image` | `mkfs_btrfs disk.img 1024 --label BAZZULTO ...` | Root filesystem: `/system`, `/data`, libraries, headers, test programs. |
| `disk2` | `mkfs_btrfs disk2.img 2048 --label BZZUTHOME --owner 1000` | Empty home volume owned by uid/gid 1000. |
| `iso-image` | `mkfatimg build/iso/efi.img 64 --label BAZZULTO TREE:esp:/` | The FAT image UEFI boots from the CD (El Torito entry). |
| `disk-fat32` | `mkfatimg disk.img 1024 --volume-id BA270001 ...` | Legacy FAT32 root disk. |

The kernel tells the disks apart by Btrfs label.
`kernel/src/main.rs` mounts the volume named by the `root=` boot option as `/` (by default the one labelled `BAZZULTO`) and mounts the first other Btrfs volume at `/home/user` (`btrfs_label`, `btrfs_mount`, `vfs_mount`).
The image is read by the kernel driver in `kernel/src/fs/btrfs/`.

## Mapping arguments

Both tools take the output path, a size in MiB, options, and then any number of mappings:

```text
host/path/file:/target/path        copy one host file
DIR:/target/dir                    create an empty directory (and its parents)
TREE:host/dir:/target/dir          copy a host directory recursively
```

For example, `tests/libc/test_hello:/data/test/test_hello` puts a test program on the root disk.
Parent directories are created as needed.
Symbolic links in a `TREE` are skipped by both tools.

## What `mkfs_btrfs` writes

The image is a minimal single-device Btrfs volume: node size 16 KiB, sector size 4 KiB, CRC32C checksums on the superblock and on every tree node (`btrfs_crc32c_final`, `finalize_node`).
Logical and physical addresses are equal, because every chunk maps onto the same offset of the one device.

| Disk offset | Size | Contents |
|---|---|---|
| `0x10000` (64 KiB) | 4 KiB | Superblock (`BTRFS_SUPER_INFO_OFFSET`). Holds the bootstrap `sys_chunk_array`, so the reader can find the chunk tree. |
| `0x100000` (1 MiB) | 8 MiB | System chunk. The chunk tree leaf (`CHUNK_TREE_LEAF`). |
| `0x1000000` (16 MiB) | 256 MiB | Metadata chunk. Filesystem tree leaves (and one internal node when they do not fit in one leaf), then the extent tree leaf, then the root tree leaf. |
| `0x11000000` (272 MiB) | rest | Data chunk. File contents larger than the inline limit, each padded to 4 KiB. |

Files up to 2048 bytes are stored inline in the leaf (`make_inline_extent`).
Larger files get one regular extent each (`make_regular_extent`), placed by a simple bump pointer.

Ownership and modes are fixed by policy, not copied from the host:
- every inode gets the uid and gid given by `--owner` (default 0, root);
- directories are `0755`, except `/data/temp`, which is `1777` (world-writable, sticky);
- `/system/bin/su` and `/system/bin/passwd` are `4755` (setuid root);
- files under `/system/bin/` and any `*.sh` are `0755`;
- files under `/home/user/` and `/data/test/` are `0755` when they are ELF programs or libraries (they start with the ELF magic `\x7fELF`), so the BPM test programs run; the data fixtures next to them (`public.txt`, `pax.tar`) are `0644`;
- `*/shadow` and `*/root_secret.txt` are `0600`;
- everything else is `0644`.

Every timestamp is the build time.

## Contracts
- **The extent tree is empty.** The tool records no extent or block group items. The kernel rebuilds its free-space map in memory at mount (see "Btrfs writes are transactions" in `CLAUDE.md`). A driver that trusted the extent tree would treat the whole disk as free.
- **The kernel driver must accept what this tool writes.** It sets the incompatible feature flags `MIXED_BACKREF`, `SKINNY_METADATA` and `NO_HOLES`, and writes no checksum tree for file data. A change on either side needs a test boot.
- **Modes are part of the test suite.** `tests/run_qemu.py` cases such as `fs: chmod is enforced`, `fs: special file modes from mkfs_btrfs`, `coreutils: su` and the BPM cases depend on the mode rules above.
- **Labels select the mount point.** Keep `BAZZULTO` on the root disk.
- On-disk format facts such as the superblock field offsets (`SB_OFF_*`) follow the Btrfs on-disk format as documented by the Linux kernel (`fs/btrfs/` and the btrfs-progs documentation). They are not verified against a source in this repository.

## Files
| File | Role |
|---|---|
| `mkfs_btrfs/src/main.rs` | Btrfs image writer: argument parsing, `VirtualFs`, item builders (`make_inode_item`, `make_dir_item`, `make_chunk_item`, ...), node builders, superblock. |
| `mkfs_btrfs/Cargo.toml` | Depends on `crc32c` and `uuid` (random filesystem and device UUIDs). |
| `mkfatimg/src/main.rs` | FAT32 image writer: `create_image`, `install_file`, `install_tree`, `ensure_dir`. |
| `mkfatimg/Cargo.toml` | Depends on `fatfs`. |
| `check_hardware_boundary.py` | Not an image tool: the hardware boundary check `make test` runs first (`make check-hardware-boundary`). It fails when any file under `kernel/src/` names a board module (`qemu_virt`), holds a QEMU `virt` device address, or sets an INTID constant to a literal: since release 1.1 phase P2 every such value is read from the firmware. Its docstring lists the rules. |
| `hardware_boundary_allowlist.txt` | Accepted exceptions to that check, `<path> <literal> <reason>`; a stale entry fails the check, so the list only shrinks. |

## Limitations
- `mkfs_btrfs` builds the filesystem tree with at most one internal node over its leaves (level 0 or 1). A tree that needs more leaves than one internal node can point to would not fit. The root, extent and chunk trees are always a single leaf.
- Each file is one contiguous extent; there is no compression and no sparse file support.
- Neither tool copies host symbolic links, modes or owners; `TREE` silently skips links.
- `mkfatimg` prints a warning and continues when a host file cannot be read; `mkfs_btrfs` stops on a missing single-file mapping but writes an empty file when a file inside a `TREE` cannot be read.
