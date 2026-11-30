# 0002: Boot through UEFI and the Limine bootloader

- Status: accepted
- Date: 2026-04-09 (commit `1711f2c`, the first commit, already boots with Limine)
- Deciders: project owner

## Context and problem statement

QEMU `virt` can start a kernel directly (`-kernel`), or start firmware that loads a bootloader.
Real AArch64 machines boot through firmware, not through QEMU's loader.
How should `bazzulto.elf` get control?

## Decision drivers

- Boot the same way a real AArch64 PC does, so boot assumptions stay honest.
- Receive the memory map, framebuffer, Device Tree Blob (DTB) and the higher-half direct map (HHDM) from a documented protocol instead of discovering them by hand.
- Start the secondary cores without writing PSCI code first.

## Considered options

- QEMU `-kernel` direct boot
- UEFI firmware (edk2) plus Limine
- UEFI firmware plus a custom UEFI application

## Decision outcome

Chosen option: "UEFI firmware (edk2) plus Limine", because Limine's boot protocol hands the kernel everything above at EL1 with the MMU on, and the firmware path is the one real hardware uses.

### Consequences

- Good: `_start` in [`kernel/src/arch/arm64/boot/start.S`](../../kernel/src/arch/arm64/boot/start.S) only sets up a stack and calls `kernel_main`.
- Good: request and response structures are documented by the Limine protocol and mirrored in [`kernel/src/limine/`](../../kernel/src/limine/README.md).
- Bad: booting needs the edk2 firmware file (`UEFI_FW` in the `Makefile`) and an ESP; there is no `-kernel` shortcut.
- Bad: the kernel depends on Limine's protocol version (see the `limine` folder and [`esp/limine.conf`](../../esp/limine.conf), `protocol: limine`).

### Confirmation

`make run` copies the kernel to `esp/bazzulto.elf` and boots QEMU with `-bios $(UEFI_FW)` and the `esp/` folder as a FAT drive.
The walkthrough [boot-to-shell](../explanation/walkthroughs/boot-to-shell.md) follows the whole path.

## Pros and cons of the options

### QEMU `-kernel`

- Good: fastest edit-boot loop; no firmware.
- Bad: QEMU-only boot contract; the kernel would have to find the memory map and framebuffer itself.

### Custom UEFI application

- Good: full control.
- Bad: a bootloader is a project of its own.

## More information

[`ARCHITECTURE.md`](../../ARCHITECTURE.md), layer 1.
