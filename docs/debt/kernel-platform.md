# Debt: kernel platform, portability and SMP assumptions

Board code lives in `kernel/src/platform/` (start with its [README](../../kernel/src/platform/README.md)); the hardware abstraction layer (HAL) in `kernel/src/hal/`.
The background is in [Hardware abstraction](../explanation/hardware-abstraction.md) and [ADR 0009](../decisions/0009-hardware-abstraction-layer.md).
What counts as debt, and how to add an item: [README](README.md).

### The kernel calls `platform::qemu_virt` directly

- Where: 12 files outside `platform/` and `hal/` (38 lines, counted 2026-11-28), among them `main.rs`, `scheduler/mod.rs`, `smp/mod.rs`, `arch/arm64/exceptions/mod.rs`, `systemcalls/time.rs`, `fs/procfs.rs`, `fs/btrfs/ops.rs`. Most are `qemu_virt::timer` (`current_tick`, `TICK_INTERVAL_MS`, 31 lines) and `qemu_virt::rtc::wall_clock_now` (4 lines). `drivers/uart.rs` `early_init` hard-codes the PL011 at `0x09000000` instead of the address found in the device tree.
- Limitation: ARM-standard hardware (Generic Timer, GICv2/v3, PL011, PL031) is reached through the QEMU board module. `hal/` and the `Platform` trait (`platform/platform_trait.rs`) exist but are mostly unused.
- Impact: any other board (a Raspberry Pi, for example) means editing the scheduler, system calls and filesystems.
- Fix: move ARM-standard drivers to `arch/arm64` or `drivers/`, route callers through `hal/`, keep `platform/qemu_virt` for board facts and virtio, and add a `make test` check that forbids `qemu_virt::` outside `platform/` and `hal/` ([ADR 0009](../decisions/0009-hardware-abstraction-layer.md)).
- Issue: bz-cu2.

### `exit_group` assumes one CPU

- Where: `kernel/src/scheduler/mod.rs` `Scheduler::exit_group` (`ponytail:` comment).
- Limitation: it assumes no other thread of the group runs on another CPU.
- Impact: none today (one CPU); a thread on another core would keep running after the group exits once SMP is enabled.
- Fix: an IPI-driven kill of the other members before enabling SMP.
- Issue: none yet.

### Secondary cores never load the kernel page table

- Where: `kernel/src/smp/mod.rs` `ap_entry`; only `PageTable::activate` writes `TTBR1_EL1`, on the boot CPU.
- Limitation: application processors would keep Limine's page tables. Hidden because QEMU runs with one CPU.
- Impact: blocks SMP (roadmap N7).
- Fix: write `TTBR1_EL1` (and the matching `TCR_EL1`/`MAIR_EL1`) in `ap_entry`, then invalidate the TLB.
- Issue: bz-2sn.

### Boot leftovers from the FAT32 era

- Where: `esp/limine.conf` (`root=UUID=BA27-0001`); the storage passes in `kernel/src/main.rs` `kernel_main`; `systemcalls/terminal.rs` (unused private `sys_futex`).
- Limitation: the `root=` argument names a FAT32 volume and is ignored for Btrfs (the kernel falls back to the label `BAZZULTO`); non-root Btrfs volumes are mounted, discarded and mounted again; a dead copy of `sys_futex`; stale FAT32 comments.
- Impact: slower boot and misleading code.
- Fix: parse `root=` for Btrfs (label or UUID), mount each volume once, delete the dead copy.
- Issue: bz-584.
