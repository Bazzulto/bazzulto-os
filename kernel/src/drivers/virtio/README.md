# virtio devices: block and keyboard, over virtio-mmio or PCIe

The drivers for virtio disks (`block.rs`) and the virtio-input keyboard (`keyboard.rs`), and the two transports that reach them: **virtio-mmio** (the `virtio,mmio` nodes a devicetree describes, legacy interface) and **virtio 1.x over PCIe** (functions found by the PCIe enumeration, which is how an ACPI machine has its devices).
`mod.rs` keeps the list of devices: `platform::init` calls `register_mmio` for each described window and `register_pci` once; the drivers ask for the n-th device of their type with `find_device_by_index`.
No window address, slot count, INTID, BAR or disk limit is built in; every one comes from the firmware or from the device's own capabilities.
It does not decide which disk is the root (that is `kernel_main`, by Btrfs label) and does not interpret key codes beyond the virtio-input event (that is `drivers/tty.rs`).

Background: [`../../platform/README.md`](../../platform/README.md) (where the devices come from), [`../../hal/README.md`](../../hal/README.md) (`BlockDevice`), [`../pcie/README.md`](../pcie/README.md) (how a PCIe function is found and given an interrupt), the walkthrough [what happens when the kernel finds, negotiates with and drives a virtio-pci device](../../../../docs/explanation/walkthroughs/virtio-pci-device.md), virtio spec 1.2 §4.1 (PCI), 1.1 §4.2 (MMIO), §5.2 (block), §5.8 (input), §2.7 (split virtqueues).
Spec section numbers: the 4.1 sub-sections 4.1.2 (device discovery), 4.1.3 (device layout) and 4.1.4 (structure capabilities), 2.4 (reset) and 2.7 were checked against the 1.2 table of contents; the finer references (for example the MSI-X vector configuration) are cited at their parent section because their numbers were not checked.

## Start reading here

1. `transport.rs` header comment: the eight steps a driver takes, as a sequence diagram, and `Transport`, the enum both drivers use.
2. `pci.rs` `discover` and `PciTransport::negotiate` / `setup_queue`: a function becomes a device, then a live queue.
3. `capability.rs` `parse`: the virtio capability list read and validated (pure, host-tested).
4. `block.rs` `init_disk` and `blk_do_request`: one disk from interrupt to `DRIVER_OK`, and one request: a three-descriptor chain, sleep until the interrupt.
5. `keyboard.rs` `keyboard_init` and `keyboard_irq_handler`: the event queue and the translation to bytes for the terminal.

## How a disk request waits

```mermaid
sequenceDiagram
    participant T as task (system call)
    participant B as block blk_do_request
    participant S as Scheduler
    participant D as device
    participant H as disk_irq_handler
    T->>B: disk_write_sectors (Disk::request_slot held)
    B->>D: descriptor chain, Transport::notify
    B->>S: under the lock: not complete, waiter = me, block_current_uninterruptible
    S->>S: other tasks run, or the idle loop
    D->>H: completion interrupt
    H->>S: unblock(waiter), request_reschedule
    S->>B: task runs again, used ring advanced: done
```

One request is in flight per disk, because the descriptor chain and the 4 KiB DMA bounce page belong to the disk; `Disk::request_slot` (a `sync::Mutex` per disk) serialises requests, and a request moves up to 8 sectors (one bounce page). The check of the used ring and the decision to block happen under the scheduler lock with IRQs masked, and the handler reads `waiter` under the same lock, so a completion is never missed. The wait is uninterruptible: a signal wakes the task, it finds the request still in flight and blocks again, because the bounce page cannot be given back before the device returns it. The idle task and code under the scheduler lock poll the used ring with `WFI` instead (`WaitMode::Poll`).

At initialisation the driver accepts feature bit 9, `VIRTIO_BLK_F_FLUSH` (virtio 1.1 §5.2.3), when offered, and `disk_flush` then sends `VIRTIO_BLK_T_FLUSH` (type 4, §5.2.6). QEMU offers it with its default write-back cache and writes through for a driver that does not accept it (`virtio_blk_set_status` in `hw/block/virtio-blk.c`); the boot log shows `flush` or `no flush` per disk.

The driver also accepts `VIRTIO_BLK_F_BLK_SIZE` (bit 6, §5.2.3) and reads `blk_size` (§5.2.4, byte 20 of the configuration), the device's logical block size. Requests are still counted in 512-byte sectors (§5.2.6), but QEMU fails one that does not start and end on a multiple of `blk_size`, so `VirtioBlockDriver` implements `hal::block_translate::NativeBlocks` and `hal::disk::LogicalDisk` aligns the requests. A `blk_size` that is not a power of two from 512 to 4096 refuses the disk (decision D12). The boot log shows `block 512` or `block 4096` per disk.

## Contracts

- **Device order is disk order.** Disk 0 is `diska`, then `diskb`, ..., `diskz`, `diskaa` (`disk_name`). virtio-mmio nodes come first in devicetree order, then PCIe functions in bus, device, function order. Nothing depends on the order but `userspace/config/disk-mounts` (`//dev:diskb:1/` is `/home/user`) and the test machines, which attach the root disk first, then the home disk, then the ESP. The root is found by its label.
- **A disk's address never moves.** Each `Disk` is boxed; its interrupt handler receives that address as its argument, so pushing more disks to the list cannot invalidate it.
- **Interrupt first.** Every driver calls `Transport::attach_interrupt` before `negotiate`: on PCI that enables MSI-X and also turns on the function's memory decode and bus mastering, and a queue can be given an MSI-X vector only once MSI-X is on. The handler is registered before the device is started.
- **PCI: modern only, MSI-X only.** A device without `VIRTIO_F_VERSION_1`, without a common configuration capability (legacy-only), or whose capabilities do not check out against its BARs is refused with `[virtio-pci] <function>: <reason>: device refused`. A function without MSI-X is refused (`[virtio-pci] ... no MSI-X ...`): virtio assigns queue vectors only through MSI-X, and INTx is not in 1.1. One vector serves every queue; the configuration-change vector stays unassigned.
- **Register widths.** Each field of the common configuration is accessed at its natural width; a 64-bit field is written as two 32-bit writes, low half first (virtio 1.2 §4.1.3). The device-specific configuration is read under `config_generation`, retried if it changed.
- **One page per queue, 16 entries.** `queue.rs` lays out the descriptors at 0, the available ring at 256 and the used ring at 512 so that the legacy interface (told only the page) and the 1.x interface (told three addresses) share it. Everything the device writes (the used ring, the block request status, the input events) sits on cache lines the CPU never writes (`DEVICE_AREA_ALIGN`).
- **DMA is non-coherent unless the firmware says otherwise** (decision D14). `Transport::dma_coherent` comes from the IORT root complex's Cache Coherent Attribute (ACPI), the host bridge's or the node's `dma-coherent` (devicetree); silence, or `dma=noncoherent` on the kernel command line, makes the drivers clean what the device reads and invalidate what it writes (`hal::dma`) around every transfer and ring update.
- **The doorbell is ordered.** `Transport::notify` issues `DSB SY` before the device write, after the callers cleaned the rings, so the device never sees the doorbell before the data.
- **virtio-mmio registers** (`transport.rs`) follow the legacy layout (virtio 1.1 §4.2.4). A version 2 window is listed as skipped: virtio 1.x is reached over PCIe.

## Files

| File | Role |
|---|---|
| `mod.rs` | `register_mmio`, `register_pci`, `find_device_by_index`, `DEVICE_ID_BLOCK`, `DEVICE_ID_INPUT`. |
| `transport.rs` | `Transport` (virtio-mmio or PCI), the eight steps, `Queue`, status bits. |
| `pci.rs` | virtio over PCIe: discovery by device ID, the common configuration registers, negotiation, queue setup, MSI-X. |
| `capability.rs` | The virtio PCI capability list, validated against the BARs. Pure: host tests in `bsl-tests/tests/pcie.rs`. |
| `queue.rs` | The split virtqueue structures and layout constants shared by both drivers. |
| `block.rs` | Block device driver: `init_all`, `disk_read_sectors`, `disk_write_sectors`, `disk_flush`, `disk_capacity`, `disk_name`. |
| `keyboard.rs` | virtio-input keyboard; translates key events to bytes for the TTY. |

## Limitations

- Limitation: one request is in flight per disk (no request queue), and each is at most one 4 KiB bounce page.
- Limitation: only the first virtio-input device is driven, and it is assumed to be a keyboard (the event types are not queried).
- Limitation: a devicetree `dma-coherent` property is looked for on the node itself, not on its parents.
- Limitation: virtio-pci devices are reached by physical address; no IOMMU is programmed (`VIRTIO_F_ACCESS_PLATFORM` is not asked for), as in all of 1.1.
- Limitation: the non-coherent path is exercised on QEMU only by forcing it (`dma=noncoherent`), where the hardware is coherent anyway; no real non-coherent machine has run it.
- Limitation: the selftest in `drivers/pcie/selftest.rs` still drives a virtio-rng through its own minimal transport; it was written before this driver and is not shared with it.
