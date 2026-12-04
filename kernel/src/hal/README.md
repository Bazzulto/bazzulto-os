# Hardware Abstraction Layer (HAL)

The only door from the rest of the kernel to the hardware.
The scheduler, the system calls, the file systems, the exception handlers, and `kernel_main` ask for a service by a neutral name (the tick count, the time of day, "call this function when INTID 48 fires", "power off", "read sector 2048 of disk 0") and never name a driver or a board.
Each module here is a set of free functions that forward to the driver for the hardware the machine has: the Arm-architected drivers in [`../arch/arm64/`](../arch/README.md) (GIC, Generic Timer, PSCI), the UART, PL031 and virtio drivers in [`../drivers/`](../drivers/README.md), and the discovery and bring-up in [`../platform/`](../platform/README.md), which learns the machine from the firmware's ACPI tables or, without ACPI, its devicetree.
The HAL touches no device register itself.

See also: [Hardware abstraction](../../../docs/explanation/hardware-abstraction.md), [ADR 0009](../../../docs/decisions/0009-hardware-abstraction-layer.md) (routing, steps 1, 2 and 5) and [ADR 0011](../../../docs/decisions/0011-generic-arm-platform-baseline.md) (run-time discovery), and the [Arm platform baseline](../../../docs/specs/arm-platform-baseline.md).

Background: [`ARCHITECTURE.md`](../../../ARCHITECTURE.md), [`docs/glossary.md`](../../../docs/glossary.md), and [`boot-to-shell.md`](../../../docs/explanation/walkthroughs/boot-to-shell.md) (step 6, "interrupts and timer").

## Start reading here

1. `kernel/src/hal/irq.rs` `dispatch`: what every interrupt does. Acknowledge at the GIC, look the INTID up in the handler table, call the handler, end the interrupt.
2. `kernel/src/hal/irq.rs` `set_handler` and `enable`: how a driver claims its interrupt (`virtio_blk::disk_init_instance` is a complete example).
3. `kernel/src/hal/platform.rs` `discover` and `init`: called once each by `kernel_main`; the first reads the machine from the firmware, ACPI first (before `memory_init` maps its registers), the second brings up the interrupt controller, the timer, the wall clock, the serial receive interrupt and the virtio devices.
4. `kernel/src/hal/disk.rs` trait `BlockDevice`: the contract a disk offers to every file system.

## Who calls it, and what it calls

```mermaid
flowchart LR
    K["scheduler, systemcalls, fs, exceptions, kernel_main, memory"] --> HAL["hal"]
    HAL --> ARCH["arch::arm64: gic, timer, psci"]
    HAL --> DRV["drivers: uart, virtio, pl031"]
    HAL --> P["platform: discover, init"]
    P --> FW["firmware::acpi or firmware::devicetree"]
    P -->|"set_handler, enable, set_boot_time"| HAL
    DRV -->|"set_handler, enable"| HAL
```

The arrows back into the HAL are the registration direction: the platform layer and the drivers register their interrupt handlers and the boot time with the HAL, which owns the handler table and the clock.

| Module | Service | Used by | Forwards to |
|---|---|---|---|
| `timer` | `current_tick`, `TICK_INTERVAL_MS` | scheduler, sleeps and timeouts (`systemcalls`, `fs::poll`), Btrfs commits, procfs, the IRQ exception handlers | `arch::arm64::timer` |
| `clock` | `wall_clock_now`, `set_boot_time` | `clock_gettime`, `gettimeofday`, Btrfs and identity timestamps; `platform::init` at boot | `arch::arm64::timer` counter reads; the vDSO data page |
| `irq` | `set_handler`, `enable`, `dispatch` | `platform::init` and the drivers; `exception_handler_irq_el0/el1` | `arch::arm64::gic` |
| `pcie` | `devices`: the PCIe functions whose BARs firmware assigned; `enable_interrupts`: MSI-X or MSI vectors with a handler each | the drivers of phases P6 to P9 (virtio-pci, NVMe, AHCI, xHCI) | `drivers::pcie` (and through it `arch::arm64::gic::msi`, `platform::msi_route`) |
| `platform` | `discover`, `for_each_device_region`, `init` | `kernel_main`, `memory_init` | `platform` |
| `power` | `power_off`, `reset` | `sys_machine_poweroff`, `sys_machine_reboot` | `arch::arm64::psci` with the conduit the FADT `ARM_BOOT_ARCH` or the devicetree `/psci` `method` names |
| `uart` | `init` | `kernel_main` (after `memory_init` mapped the UART) | `drivers::uart::init` with the SPCR or `stdout-path` UART |
| `disk` | `BlockDevice`, `LogicalDisk`, `StorageDriver`, `WaitMode`, `init`, `get_disk`, `disk_count`, `capacity` | every disk file system, `fs::partition`, `sys_mount`, `kernel_main` | `drivers::virtio::block`, `drivers::nvme` |
| `block_translate` | `NativeBlocks`, `read_sectors`, `write_sectors` (pure) | `LogicalDisk` | nothing |
| `keyboard` | `init` | `kernel_main` | `drivers::virtio::keyboard` |

Disk index 0 is named `diska`, 1 `diskb`, and so on (`virtio::block::disk_name`), in registration order: the virtio devices (virtio-mmio nodes in devicetree order, then virtio-pci functions in bus, device, function order), then the NVMe controllers (bus, device, function order). There is no limit on their number.

A driver gives `hal::disk` whole logical blocks (`StorageDriver`, `NativeBlocks`); `LogicalDisk` is the one `BlockDevice` the file systems see, in 512-byte sectors whatever the block size (512 to 4096, decision D12). `block_translate.rs` aligns each request and does the read-modify-write for a partial-block write; the write path takes a lock only when the block is larger than a sector. `current_wait_mode` says whether the caller may sleep for the device or must poll, for every driver. Under ACPI the disks are the virtio-pci ones (QEMU describes virtio-mmio only in AML, which is not read: decision D4).

## Contracts

- **The boundary is checked.** No source file under `kernel/src/` may hold a QEMU `virt` device address, an INTID literal or the name of a board module: every such value comes from the firmware. `tools/check_hardware_boundary.py` enforces this as the first step of `make test`; its allow-list (`tools/hardware_boundary_allowlist.txt`) only shrinks.
- **Register a handler before enabling its INTID.** `set_handler` writes the table slot; `enable` unmasks the interrupt at the GIC. In that order the first interrupt always finds its handler, so the table needs no lock on one CPU. Handlers run with IRQs masked and must not block (see [`../platform/README.md`](../platform/README.md) "Contracts").
- **Interrupts carry their trigger.** `enable` takes the `Interrupt` the firmware described (`firmware::description::Interrupt`, from ACPI or the devicetree) (INTID and edge or level) and programs both; nothing assumes a trigger.
- **INTIDs 0 to 1019, and the first 256 LPIs.** `set_handler` panics on 1020 to 8191 (the GIC's special values and reserved range, IHI 0069 §2.2.1) and on LPIs past `LPI_COUNT` (a kernel capacity, not a hardware limit). LPIs, the interrupts an ITS raises for MSIs, are INTIDs from 8192 and have their own small handler table indexed by `INTID - 8192`. `hal::pcie::enable_interrupts` registers handlers for you; drivers do not call `set_handler` for MSI vectors.
- **No end of interrupt for the spurious INTID 1023** (IHI 0048B §3.3); `dispatch` returns early for it. An INTID with no handler is logged (`IRQ: unexpected INTID`) and ended.
- **Static dispatch.** Every forwarder is a direct call the compiler can inline; the only indirect call is the handler from the table. No trait objects on these paths (ADR 0011, decision D1).
- **512-byte sectors, absolute LBA.** `BlockDevice` addresses the whole disk. A file system adds its partition's start LBA itself (`partition_start_lba` in Btrfs, `start_lba` in FAT32 and the BAFS adapter).
- **Synchronous disk calls, sleeping waits.** `read_sectors` returns when the data is in the buffer, but the calling task sleeps meanwhile until the completion interrupt. The idle task and code under the scheduler lock poll instead. Never call these with a `SpinLock` held that another task could need; use `sync::Mutex`.
- **`flush` is a write barrier.** `write_sectors` succeeding means the device accepted the data, which may sit in a volatile write cache. `flush` returns once every earlier write is durable; Btrfs calls it before and after the superblock.
- **Boot-time registries.** The disk registry and the handler table are written during single-threaded boot (or before an INTID is enabled) and read afterwards.

## Files

| File | Role |
|---|---|
| `mod.rs` | Module list. |
| `irq.rs` | Handler table indexed by INTID; `set_handler`, `enable`, `dispatch`. |
| `timer.rs` | `current_tick`, `TICK_INTERVAL_MS`. |
| `clock.rs` | Boot-time snapshot and `wall_clock_now`. |
| `platform.rs` | `discover`, `for_each_device_region`, `init`. |
| `power.rs` | `power_off`, `reset` through PSCI, or a halt with the baseline's message without PSCI. |
| `uart.rs` | `init`: the console UART the SPCR or `/chosen` `stdout-path` names. |
| `disk.rs` | `BlockDevice`, `VirtioBlkDevice`, the disk registry, `capacity` of disk 0. |
| `keyboard.rs` | `init` forwards to `virtio::keyboard::keyboard_init`. |

## Limitations

- Limitation: no AML is read, so under ACPI the disks and keyboard that QEMU describes only in the DSDT are absent; the machine must offer them over PCIe (virtio-pci, P6).
- Limitation: `capacity` without an index always means disk 0.
