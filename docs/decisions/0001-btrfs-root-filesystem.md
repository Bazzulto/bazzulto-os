# 0001: Btrfs is the root filesystem

- Status: accepted
- Date: 2026-04-15 (commit `5ae5adb`, "M4: Btrfs as default root filesystem")
- Deciders: project owner

## Context and problem statement

The kernel needs a writable root filesystem on the virtio disk.
Before milestone M4 the root disk was FAT32, which has no Unix permissions, no symlinks and no crash safety.
The project also has its own filesystem in development, BAFS ([`kernel/src/fs/bafs/`](../../kernel/src/fs/bafs/README.md)).
Which filesystem should hold `/`?

## Decision drivers

- Unix semantics: owners, modes, symlinks, hard links.
- Crash safety without writing a journal from scratch.
- An on-disk format that host tools can create and inspect.

## Considered options

- FAT32
- BAFS, the Bazzulto filesystem
- Btrfs

## Decision outcome

Chosen option: "Btrfs", because it is a proven copy-on-write format with checksums, and the project can rely on its published on-disk format instead of designing and validating a new one.
FAT32 remains only for the EFI System Partition. BAFS remains a secondary filesystem mounted under `/mnt`.

### Consequences

- Good: copy-on-write commits through the superblock give atomic updates (see the "Btrfs writes are transactions" contract in [`CLAUDE.md`](../../CLAUDE.md)).
- Good: host images are built by [`tools/mkfs_btrfs`](../../tools/README.md), and both `disk.img` (`/`) and `disk2.img` (`/home/user`) use it.
- Bad: the kernel carries a Btrfs read-write driver ([`kernel/src/fs/btrfs/`](../../kernel/src/fs/README.md)) that implements only a single-device subset.
- Bad: known gaps remain: checksums are not verified on read (bz-npc).

### Confirmation

`Makefile` target `disk` runs `mkfs_btrfs disk.img 1024 --label BAZZULTO`.
The `fs:` cases in [`tests/run_qemu.py`](../../tests/run_qemu.py) exercise the root and home disks.

## Pros and cons of the options

### FAT32

- Good: already implemented; UEFI needs it anyway for the ESP. A `make disk-fat32` target still exists.
- Bad: no owners, modes or symlinks; no crash safety.

### BAFS

- Good: designed for Bazzulto; a teaching vehicle.
- Bad: unproven format; every guarantee (CoW, checksums, journaling) would have to be designed and tested from zero.

### Btrfs

- Good: CoW, checksums, a documented format, Linux tools to inspect images.
- Bad: a large and complex format; the kernel implements a subset.

## More information

Roadmap milestone M4, summarized in [`docs/releases/roadmap.md`](../releases/roadmap.md).
