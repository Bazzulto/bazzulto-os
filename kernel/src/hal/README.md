# Hardware Abstraction Layer (HAL)

The only door from the rest of the kernel to the hardware.
The scheduler, the system calls, the file systems, the exception handlers, `kernel_main` and `smp` ask for a service by a neutral name (the tick count, the time of day, "call this function when INTID 48 fires", "power off", "read sector 2048 of disk 0") and never name a driver or a board.
Each module here is a set of free functions that forward to the driver for the hardware the machine has: the Arm-architected drivers in [`../arch/arm64/`](../arch/README.md) (GIC, Generic Timer, PSCI), the PL011 in [`../drivers/`](../drivers/README.md), and the board facts and virtio devices in [`../platform/`](../platform/README.md).
The HAL touches no device register itself.

See also: [Hardware abstraction](../../../docs/explanation/hardware-abstraction.md), [ADR 0009](../../../docs/decisions/0009-hardware-abstraction-layer.md) (routing, steps 1, 2 and 5) and [ADR 0011](../../../docs/decisions/0011-generic-arm-platform-baseline.md) (run-time discovery), and the [Arm platform baseline](../../../docs/specs/arm-platform-baseline.md).

Background: [`ARCHITECTURE.md`](../../../ARCHITECTURE.md), [`docs/glossary.md`](../../../docs/glossary.md), and [`boot-to-shell.md`](../../../docs/explanation/walkthroughs/boot-to-shell.md) (step 6, "interrupts and timer").

## Start reading here

1. `kernel/src/hal/irq.rs` `dispatch`: what every interrupt does. Acknowledge at the GIC, look the INTID up in the handler table, call the handler, end the interrupt.
2. `kernel/src/hal/irq.rs` `set_handler` and `enable`: how a driver claims its interrupt (`virtio_blk::disk_init_instance` is a complete example).
3. `kernel/src/hal/platform.rs` `init`: called once by `kernel_main`; brings up the interrupt controller, the timer, the wall clock and the serial receive interrupt.
4. `kernel/src/hal/disk.rs` trait `BlockDevice`: the contract a disk offers to every file system.

## Who calls it, and what it calls

```mermaid
flowchart LR
    K["scheduler, systemcalls, fs, exceptions, kernel_main, smp, memory"] --> HAL["hal"]
    HAL --> ARCH["arch::arm64: gic, timer, psci"]
    HAL --> DRV["drivers::uart (PL011)"]
    HAL --> QV["platform::qemu_virt: platform_init, addresses, virtio"]
    QV -->|"set_handler, enable, set_boot_time"| HAL
```

The arrow back from `platform::qemu_virt` is the registration direction: the board's drivers register their interrupt handlers and the boot time with the HAL, which owns the handler table and the clock.

| Module | Service | Used by | Forwards to |
|---|---|---|---|
| `timer` | `current_tick`, `TICK_INTERVAL_MS` | scheduler, sleeps and timeouts (`systemcalls`, `fs::poll`), Btrfs commits, procfs, the IRQ exception handlers | `arch::arm64::timer` |
| `clock` | `wall_clock_now`, `set_boot_time` | `clock_gettime`, `gettimeofday`, Btrfs and identity timestamps; the board at boot | `arch::arm64::timer` counter reads; the vDSO data page |
| `irq` | `set_handler`, `enable`, `dispatch` | the board's drivers; `exception_handler_irq_el0/el1` | `arch::arm64::gic` |
| `platform` | `init`, `secondary_cpu_init`, `mmio_regions` | `kernel_main`, `smp::ap_entry`, `memory_init` | `platform::qemu_virt` |
| `power` | `power_off`, `reset` | `sys_machine_poweroff`, `sys_machine_reboot` | `arch::arm64::psci` with the board's conduit |
| `uart` | `init` | `kernel_main` (first line of output) | `drivers::uart::early_init` with the board's address |
| `disk` | `BlockDevice`, `init`, `get_disk`, `disk_count`, `capacity` | every disk file system, `fs::partition`, `sys_mount`, `kernel_main` | `platform::qemu_virt::virtio_blk` |
| `keyboard` | `init` | `kernel_main` | `platform::qemu_virt::keyboard_virtio` |

Disk index 0 is named `diska`, 1 `diskb`, and so on (`VirtioBlkDevice::name`), in the order `virtio_blk::disk_init_instance` finds devices on the virtio-mmio bus.

## Contracts

- **The boundary is checked.** Outside `kernel/src/platform/` and `kernel/src/hal/`, no source file may name `qemu_virt`; outside `kernel/src/platform/`, none may hold a QEMU `virt` device address or an INTID literal. `tools/check_hardware_boundary.py` enforces this as the first step of `make test`; its allow-list (`tools/hardware_boundary_allowlist.txt`) only shrinks.
- **Register a handler before enabling its INTID.** `set_handler` writes the table slot; `enable` unmasks the interrupt at the GIC. In that order the first interrupt always finds its handler, so the table needs no lock on one CPU. Handlers run with IRQs masked and must not block (see [`../platform/README.md`](../platform/README.md) "Contracts").
- **INTIDs 0 to 1019 only.** `set_handler` panics on 1020 and above: those are the GIC's special values (IHI 0069 §2.2.1). GICv3 LPIs (8192 and up) arrive with MSI support (P5).
- **No end of interrupt for the spurious INTID 1023** (IHI 0048B §3.3); `dispatch` returns early for it. An INTID with no handler is logged (`IRQ: unexpected INTID`) and ended.
- **Static dispatch.** Every forwarder is a direct call the compiler can inline; the only indirect call is the handler from the table. No trait objects on these paths (ADR 0011, decision D1).
- **512-byte sectors, absolute LBA.** `BlockDevice` addresses the whole disk. A file system adds its partition's start LBA itself (`partition_start_lba` in Btrfs, `start_lba` in FAT32 and the BAFS adapter).
- **Synchronous disk calls, sleeping waits.** `read_sectors` returns when the data is in the buffer, but the calling task sleeps meanwhile until the completion interrupt. The idle task and code under the scheduler lock poll instead. Never call these with a `SpinLock` held that another task could need; use `sync::Mutex`.
- **`flush` is a write barrier.** `write_sectors` succeeding means the device accepted the data, which may sit in a volatile write cache. `flush` returns once every earlier write is durable; Btrfs calls it before and after the superblock.
- **Boot-time registries.** The disk registry and the handler table are written during single-threaded boot (or before an INTID is enabled) and read afterwards.

## Files

| File | Role |
|---|---|
| `mod.rs` | Module list and `MmioRegion`. |
| `irq.rs` | Handler table indexed by INTID; `set_handler`, `enable`, `dispatch`. |
| `timer.rs` | `current_tick`, `TICK_INTERVAL_MS`. |
| `clock.rs` | Boot-time snapshot and `wall_clock_now`. |
| `platform.rs` | `init`, `secondary_cpu_init`, `mmio_regions`. |
| `power.rs` | `power_off`, `reset` through PSCI. |
| `uart.rs` | `init`: the early PL011 at the board's address. |
| `disk.rs` | `BlockDevice`, `VirtioBlkDevice`, the disk registry, `capacity` of disk 0. |
| `keyboard.rs` | `init` forwards to `keyboard_virtio::keyboard_init`. |

## Limitations

- Limitation: every forwarder names `platform::qemu_virt`, the only board module; the addresses and INTIDs it holds are constants until P2 reads them from the devicetree (bz-i35.2).
- Limitation: the PSCI conduit is the board constant `PSCI_CONDUIT` (HVC), not read from the firmware (P3, bz-i35.3).
- Limitation: `capacity` without an index always means disk 0.
