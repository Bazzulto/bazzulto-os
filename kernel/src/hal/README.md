# Hardware Abstraction Layer (HAL)

A thin layer of free functions and one trait between the rest of the kernel and [`../platform/qemu_virt/`](../platform/README.md).
Its one part that matters today is the block device interface in `disk.rs`: the `BlockDevice` trait and the global list of disks that every file system reads and writes through.
The other files (`irq.rs`, `timer.rs`, `uart.rs`, `keyboard.rs`, `platform.rs`) are one-line forwarders, and most of them have no caller: the exception handlers, `kernel_main` and the drivers call `platform::qemu_virt` directly.
The HAL does not touch registers itself.

See also: [Hardware abstraction](../../../docs/explanation/hardware-abstraction.md) and [ADR 0009](../../../docs/decisions/0009-hardware-abstraction-layer.md) (bz-cu2).

Background: [`ARCHITECTURE.md`](../../../ARCHITECTURE.md), [`docs/glossary.md`](../../../docs/glossary.md), and [`boot-to-shell.md`](../../../docs/explanation/walkthroughs/boot-to-shell.md) (step "VirtIO devices initialised").

## Start reading here

1. `kernel/src/hal/disk.rs` trait `BlockDevice`: the contract a disk offers: `read_sectors`, `write_sectors`, `flush`, `sector_count`, in 512-byte sectors.
2. `kernel/src/hal/disk.rs` `init`: called from `kernel_main`; brings up every virtio-blk device and registers one `VirtioBlkDevice` per disk.
3. `kernel/src/hal/disk.rs` `get_disk` and `disk_count`: how `kernel_main`, `fs::partition::enumerate_partitions` and `sys_mount` find the disks.

## Who calls it, and what it calls

```mermaid
flowchart LR
    MAIN["kernel_main"] -->|"hal::disk::init, hal::keyboard::init"| HAL["hal"]
    FS["fs: btrfs, fat32, bafs_driver, partition"] -->|"BlockDevice"| HAL
    HAL --> BLK["platform::qemu_virt::virtio_blk"]
    HAL --> KBD["platform::qemu_virt::keyboard_virtio"]
```

Disk index 0 is named `diska`, 1 `diskb`, and so on (`VirtioBlkDevice::name`).
The order is the order in which `virtio_blk::disk_init_instance` finds devices on the virtio-mmio bus.

Used from outside this folder:

| Symbol | Used by |
|---|---|
| `disk::BlockDevice` | every disk file system and `kernel/src/fs/partition.rs` |
| `disk::init`, `disk::get_disk`, `disk::disk_count` | `kernel_main`, `sys_mount` |
| `disk::capacity` | `kernel/src/systemcalls/system.rs` (disk 0 only) |
| `keyboard::init` | `kernel_main` |
| `MmioRegion` | return type of `platform::qemu_virt::platform_mmio_regions` |

`irq.rs`, `timer.rs`, `uart.rs`, `platform.rs` and the rest of `keyboard.rs` and `disk.rs` (`read_sectors`, `write_sectors`, `get_irq_id`, `irq_handler`) are not called from outside `hal/`.

## Contracts

- **512-byte sectors, absolute LBA.** `BlockDevice` addresses the whole disk. A file system adds its partition's start LBA itself (`partition_start_lba` in Btrfs, `start_lba` in FAT32 and the BAFS adapter).
- **Synchronous calls, sleeping waits.** `read_sectors` returns when the data is in the buffer, but the calling task sleeps meanwhile: the virtio-blk driver blocks it until the completion interrupt and other tasks run. The idle task (boot, idle loop) and code under the scheduler lock cannot sleep; for them the driver polls. So never call these with a `SpinLock` held that another task could need; use `sync::Mutex`.
- **`flush` is a write barrier.** `write_sectors` succeeding means the device accepted the data, which may sit in a volatile write cache and reach the medium in any order. `flush` returns once every earlier write is durable; Btrfs calls it before and after the superblock. The default (and a device without such a cache) does nothing and succeeds.
- **Single core, IRQs masked.** The disk registry is an `UnsafeCell<Vec<...>>`; `register_disk` and `init` run once at boot.

## Files

| File | Role |
|---|---|
| `mod.rs` | Module list and `MmioRegion`. |
| `disk.rs` | `BlockDevice`, `VirtioBlkDevice`, the disk registry, and legacy disk-0 helpers. |
| `keyboard.rs` | `init` forwards to `keyboard_virtio::keyboard_init`. |
| `irq.rs` | GIC forwarders (`enable`, `acknowledge`, `end`) and INTID constants. Unused. |
| `timer.rs` | `TICK_MS`, counter reads, delay. Unused. |
| `uart.rs` | Forwarders to `drivers::uart`. Unused. |
| `platform.rs` | `mmio_regions`, `init`. Unused: `kernel_main` calls `platform::qemu_virt::platform_init` directly. |

## Limitations

- Limitation: the HAL is half a layer. Only disks go through it; new code should either route through it consistently or the unused forwarders should be removed.
- Limitation: `capacity`, `read_sectors` and `write_sectors` without an index always mean disk 0.
