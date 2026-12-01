# Debt: kernel platform, portability and SMP assumptions

Board code lives in `kernel/src/platform/` (start with its [README](../../kernel/src/platform/README.md)); the hardware abstraction layer (HAL) in `kernel/src/hal/`.
The background is in [Hardware abstraction](../explanation/hardware-abstraction.md), [ADR 0009](../decisions/0009-hardware-abstraction-layer.md) and [ADR 0011](../decisions/0011-generic-arm-platform-baseline.md).
What counts as debt, and how to add an item: [README](README.md).

### Board facts are constants in `platform/qemu_virt`

- Where: `kernel/src/platform/qemu_virt/mod.rs` (`GICD_PHYS_BASE`, `GICC_PHYS_BASE`, `UART_PHYS_BASE`, `INTID_TIMER`, `INTID_UART`, `PSCI_CONDUIT`, `platform_mmio_regions`), `qemu_virt/virtio_mmio.rs` (`VIRTIO_MMIO_BASE`, `VIRTIO_MMIO_INTID_BASE`), `qemu_virt/rtc.rs` (`PL031_PHYS_BASE`), `platform/dtb.rs` `DtbInfo::qemu_virt_defaults`.
- Limitation: the kernel reaches hardware only through `hal/` since release 1.1 phase P1, and `tools/check_hardware_boundary.py` keeps addresses and INTID literals inside `platform/`; but those values are still QEMU `virt` constants, not read from the firmware.
- Impact: the kernel runs only on QEMU `virt`; it breaks the "no hardcoded hardware" rule of CLAUDE.md and the [Arm platform baseline](../specs/arm-platform-baseline.md) sections 1, 5, 6, 7, 9, 10 and 11.
- Fix: read them from the devicetree (P2) and ACPI (P3), as [release 1.1](../releases/1.1.md) plans; then delete the constants and their allow-list entries.
- Issue: bz-i35.2 (devicetree), bz-i35.3 (ACPI and the PSCI conduit).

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
