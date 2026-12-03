# Debt: kernel platform, portability and SMP assumptions

Machine discovery and bring-up live in `kernel/src/platform/` (start with its [README](../../kernel/src/platform/README.md)); the hardware abstraction layer (HAL) in `kernel/src/hal/`.
The background is in [Hardware abstraction](../explanation/hardware-abstraction.md), [ADR 0009](../decisions/0009-hardware-abstraction-layer.md) and [ADR 0011](../decisions/0011-generic-arm-platform-baseline.md).
What counts as debt, and how to add an item: [README](README.md).

### `exit_group` assumes one CPU

- Where: `kernel/src/scheduler/mod.rs` `Scheduler::exit_group` (`ponytail:` comment).
- Limitation: it assumes no other thread of the group runs on another CPU.
- Impact: none today (one CPU); a thread on another core would keep running after the group exits once SMP is enabled.
- Fix: an IPI-driven kill of the other members before enabling SMP.
- Issue: none yet.

### Boot leftovers from the FAT32 era

- Where: `esp/limine.conf` (`root=UUID=BA27-0001`); the storage passes in `kernel/src/main.rs` `kernel_main`; `systemcalls/terminal.rs` (unused private `sys_futex`).
- Limitation: the `root=` argument names a FAT32 volume and is ignored for Btrfs (the kernel falls back to the label `BAZZULTO`); non-root Btrfs volumes are mounted, discarded and mounted again; a dead copy of `sys_futex`; stale FAT32 comments.
- Impact: slower boot and misleading code.
- Fix: parse `root=` for Btrfs (label or UUID), mount each volume once, delete the dead copy.
- Issue: bz-584.

### virtio-mmio drivers assume coherent DMA, 512-byte blocks and the legacy transport

- Where: `kernel/src/drivers/virtio/block.rs`, `keyboard.rs`, `mod.rs` `register`.
- Limitation: no cache maintenance around DMA (QEMU marks every `virtio,mmio` node `dma-coherent`, so nothing breaks there); the block size is taken as 512 bytes, `blk_size` is not read; only the version 1 (legacy) MMIO transport is driven.
- Impact: a non-coherent machine could read stale data; a 4096-byte disk would be misread; a virtio 1.x window is skipped.
- Fix: release 1.1 phases P6 (D14 cache maintenance, virtio 1.x) and P7 (D12 block sizes), as [release 1.1](../releases/1.1.md) plans.
- Issue: bz-i35.6, bz-i35.7.
