# virtio-mmio devices: block and keyboard

The drivers for the virtio devices the firmware describes as `virtio,mmio` devicetree nodes (Linux binding `virtio/mmio.yaml`): disks (`block.rs`) and the keyboard (`keyboard.rs`).
`mod.rs` keeps the list of devices: `platform::init` calls `register` for each described window, which reads the window's magic, version and DeviceID (virtio 1.1 §4.2.2) and keeps it when a device is there.
No window address, slot count, INTID or disk limit is built in; every one comes from the devicetree.
It does not decide which disk is the root (that is `kernel_main`, by Btrfs label) and does not interpret key codes beyond the virtio-input event (that is `drivers/tty.rs`).

Background: [`../../platform/README.md`](../../platform/README.md) (where the devices come from), [`../../hal/README.md`](../../hal/README.md) (`BlockDevice`), virtio 1.1 §4.2 (MMIO transport), §5.2 (block), §5.8 (input), §2.6 (split virtqueues).

## Start reading here

1. `mod.rs` `register` and `find_device_by_index`: the device list.
2. `block.rs` `init_all` and `init_disk`: one disk from reset to `DRIVER_OK`, its interrupt from the devicetree.
3. `block.rs` `disk_read_sectors` and `blk_do_request`: one request, a three-descriptor chain, sleep until the interrupt.
4. `keyboard.rs` `keyboard_init` and `keyboard_irq_handler`: the event queue and the translation to bytes for the terminal.

## How a disk request waits

```mermaid
sequenceDiagram
    participant T as task (system call)
    participant B as block blk_do_request
    participant S as Scheduler
    participant D as device
    participant H as disk_irq_handler
    T->>B: disk_write_sectors (Disk::request_slot held)
    B->>D: descriptor chain, QUEUE_NOTIFY
    B->>S: under the lock: not complete, waiter = me, block_current_uninterruptible
    S->>S: other tasks run, or the idle loop
    D->>H: completion interrupt
    H->>S: unblock(waiter), request_reschedule
    S->>B: task runs again, used ring advanced: done
```

One request is in flight per disk, because the descriptor chain and the 4 KiB DMA bounce page belong to the disk; `Disk::request_slot` (a `sync::Mutex` per disk) serialises requests, and a request moves up to 8 sectors (one bounce page). The check of the used ring and the decision to block happen under the scheduler lock with IRQs masked, and the handler reads `waiter` under the same lock, so a completion is never missed. The wait is uninterruptible: a signal wakes the task, it finds the request still in flight and blocks again, because the bounce page cannot be given back before the device returns it. The idle task and code under the scheduler lock poll the used ring with `WFI` instead (`WaitMode::Poll`).

At initialisation the driver accepts feature bit 9, `VIRTIO_BLK_F_FLUSH` (virtio 1.1 §5.2.3), when offered, and `disk_flush` then sends `VIRTIO_BLK_T_FLUSH` (type 4, §5.2.6). QEMU offers it with its default write-back cache and writes through for a driver that does not accept it (`virtio_blk_set_status` in `hw/block/virtio-blk.c`); the boot log shows `flush` or `no flush` per disk.

## Contracts

- **Devicetree order is disk order.** Disk 0 is `diska`, then `diskb`, ..., `diskz`, `diskaa` (`disk_name`). Nothing depends on the order: the root is found by its label.
- **A disk's address never moves.** Each `Disk` is boxed; its interrupt handler receives that address as its argument, so pushing more disks to the list cannot invalidate it.
- **Register before enabling.** Each driver calls `hal::irq::set_handler` for the INTID the devicetree gave and then `hal::irq::enable` with the described trigger (`virtio,mmio` interrupts are edge-triggered on QEMU `virt`).
- **Legacy (version 1) transport.** Register offsets in `block.rs` and `keyboard.rs` follow the legacy layout (virtio 1.1 §4.2.4).

## Files

| File | Role |
|---|---|
| `mod.rs` | `register`, `find_device_by_index`, `DEVICE_ID_BLOCK`, `DEVICE_ID_INPUT`. |
| `block.rs` | Block device driver: `init_all`, `disk_read_sectors`, `disk_write_sectors`, `disk_flush`, `disk_capacity`, `disk_name`. |
| `keyboard.rs` | virtio-input keyboard; translates key events to bytes for the TTY. |

## Limitations

- Limitation: one request is in flight per disk (no request queue), and each is at most one 4 KiB bounce page.
- Limitation: DMA is assumed cache-coherent (QEMU marks every node `dma-coherent`); cache maintenance for non-coherent devices is release 1.1 phase P6 (decision D14).
- Limitation: only the legacy transport is driven; a version 2 (virtio 1.x) window is listed but its registers differ (P6 brings virtio 1.x over PCIe).
- Limitation: the logical block size is taken as 512 bytes; `blk_size` (decision D12) is not read yet.
