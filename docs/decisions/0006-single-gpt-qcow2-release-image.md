# 0006: Ship 1.0 as one GPT qcow2 disk image instead of an ISO

- Status: accepted, implemented in the working tree (`make release`, `tools/make_gpt_image.py`)
- Date: unknown
- Deciders: project owner

## Context and problem statement

The ISO built by `make iso` carries only the ESP (Limine and the kernel).
The root filesystem (`disk.img`) and the home disk (`disk2.img`) must still be attached as separate drives (`Makefile` comment above `ISO_STAGING`).
A user who downloads a release needs one file that boots to a shell.

## Decision drivers

- One download, one drive, boots in QEMU and VirtualBox.
- The root filesystem is Btrfs and writable ([ADR 0001](0001-btrfs-root-filesystem.md)); an ISO 9660 image is read-only.

## Considered options

- ISO with the root filesystem created on first boot
- ISO plus separate raw disk images
- One GPT disk image (ESP partition plus Btrfs root partition) in qcow2 format

## Decision outcome

Proposed option: "One GPT qcow2 image", because a single writable disk holds both the ESP and the root filesystem, and qcow2 is compact to download and supported by QEMU (VirtualBox can import it or use a converted VDI).

### Consequences

- Good: no first-boot installer.
- Bad: the kernel must find its root on a GPT partition instead of a whole virtio disk; the boot path in [boot-to-shell](../explanation/walkthroughs/boot-to-shell.md) changes.
- Bad: `make iso` and `make test-iso` become secondary or are removed.

### Confirmation

Not possible yet. Tracking issue: bz-mi0.
