# What happens when the kernel finds, negotiates with and drives a virtio-pci device

A PCI Express function says "vendor 0x1AF4, device 0x1042". Twenty lines of boot log later the kernel has read a Btrfs superblock from it.
This page follows that path for a virtio block device on the **virtio 1.x PCI transport** ("modern"), and shows which part is shared with the older virtio-mmio transport.

Start reading at `kernel/src/drivers/virtio/pci.rs` `discover` (how a function becomes a device) and `kernel/src/drivers/virtio/block.rs` `init_disk` (the eight steps a driver takes).
The proof that it works is the whole regression suite: since release 1.1 phase P6 the reference test machine is QEMU `virt` booted through ACPI with a virtio-pci keyboard and three virtio-pci disks, and no virtio-mmio device at all.

## Why a transport layer exists

virtio separates what a device does from how the driver reaches it (virtio spec 1.2 §4, "Virtio Transport Options").
A block device is the same on every bus: one queue, a three-descriptor request, a status byte. Only the registers that start, stop and notify it differ.
Bazzulto has two transports behind one enum, `kernel/src/drivers/virtio/transport.rs` `Transport`:

| | virtio-mmio | virtio over PCI |
|---|---|---|
| Found by | a devicetree `virtio,mmio` node (ACPI describes it only in AML, which is not read) | the PCIe enumeration (`hal::pcie::devices`) |
| Interface | legacy (version 1, spec §4.2.4) | 1.x "modern" (§4.1) |
| Queue given to the device as | one page frame number | three 64-bit addresses |
| Doorbell | one `QueueNotify` register | an address per queue |
| Interrupt | the INTID the devicetree names | an MSI-X vector |

`block.rs` and `keyboard.rs` call the same eight `Transport` methods on either. The queue memory layout (`queue.rs`) is chosen so that one page serves both.

## The whole path

```mermaid
sequenceDiagram
    participant P as platform::init
    participant V as virtio::register_pci (pci::discover)
    participant K as kernel_main
    participant B as block::init_disk
    participant T as Transport (Pci)
    participant D as the device
    P->>V: PCIe enumerated, MSI controller up
    V->>V: each function: virtio ID? type? capabilities valid?
    K->>B: hal::disk::init, once per virtio-blk
    B->>T: attach_interrupt
    T->>D: MSI-X enabled, vector programmed
    B->>T: negotiate(FLUSH)
    T->>D: reset, ACKNOWLEDGE, DRIVER, features, FEATURES_OK
    B->>T: device_config_u64(0)
    T->>D: read the capacity
    B->>T: setup_queue(0, ...)
    T->>D: size, vector, three ring addresses, enable
    B->>T: start
    T->>D: DRIVER_OK
    B->>T: notify (every request)
    D-->>B: MSI-X vector, disk_irq_handler
```

## Step 1: is it a virtio function?

Where: `drivers/virtio/pci.rs` `virtio_type`.
What happens: the vendor ID must be 0x1AF4 (Red Hat, Inc.). A device ID from 0x1040 to 0x107F is a modern device and the virtio **device type** is `ID - 0x1040` (2 is block, 18 is input). An ID from 0x1000 to 0x103F is a **transitional** device, which can also be driven the old way; its type is the PCI Subsystem Device ID (virtio spec 1.2 §4.1.2).
Why: the spec puts the type in the ID so that a driver can match without touching the device.
A function whose type has no driver here (the virtio-rng, the virtio-net QEMU adds on its own) is logged and left alone: `[virtio-pci] 0000:00:01.0: device type 1 has no driver: left alone`.

## Step 2: where are its registers?

Where: `drivers/virtio/capability.rs` `parse`.
What happens: a virtio 1.x function has no fixed register block. Its configuration space holds *vendor-specific capabilities* (PCI capability ID 0x09), and each one says "structure of type T is in BAR b, at this offset, this long" (§4.1.4):

```mermaid
flowchart LR
    C["capability list in configuration space"] --> A["cfg_type 1: common configuration<br/>(status, features, queues)"]
    C --> N["cfg_type 2: notification<br/>(doorbells + notify_off_multiplier)"]
    C --> I["cfg_type 3: ISR status<br/>(INTx only: not used)"]
    C --> E["cfg_type 4: device-specific<br/>(block: the capacity)"]
    A --> BAR["a memory BAR the firmware assigned,<br/>mapped Device-nGnRE at boot"]
    N --> BAR
    E --> BAR
```

Every value is checked before it becomes an address: the BAR must be a memory BAR that firmware assigned, the structure must fit inside it (the end is computed with overflow checks), its offset must be 4-byte aligned, the capability long enough for its type, the common structure at least 56 bytes, `notify_off_multiplier` even. The host tests (`bsl-tests/tests/pcie.rs`) run these refusals on a fake function.
A function with **no** common configuration capability is a legacy-only device (its registers are in an I/O BAR, which Arm machines do not reach): `[virtio-pci] <function>: no virtio 1.x common configuration capability (legacy or transitional-only device; virtio 1.2 §4.1.4): device refused`.
A transitional device such as QEMU's default `virtio-blk-pci` on a conventional bus has both interfaces; the kernel always uses the modern one.

## Step 3: an interrupt, before anything else

Where: `drivers/virtio/transport.rs` `Transport::attach_interrupt`, `drivers/virtio/pci.rs` `PciTransport::attach_interrupt`.
What happens: the driver asks `hal::pcie::enable_interrupts` for one vector with its handler (the mechanism is in [the MSI walkthrough](message-signalled-interrupt.md)). That call also turns on the function's memory decode and bus mastering, which every register access below needs, so it comes first.
Why MSI-X only: the virtio spec lets a driver tell the device which vector a queue uses only through MSI-X (`queue_msix_vector`, §4.1.5); for plain MSI it defines nothing, and the other choice, a wired INTx line, is out of scope for release 1.1. A function with MSI but no MSI-X is refused: `[virtio-pci] <function>: the function has MSI but no MSI-X ...; device refused`.

## Step 4: reset and feature negotiation

Where: `PciTransport::negotiate`.
What happens, in the order of virtio spec 1.2 §3.1.1:

1. Write 0 to `device_status` (reset) and read it until it reads 0 (§2.4). A device that never does is reported.
2. Set `ACKNOWLEDGE` (a device was found), then `DRIVER` (the driver knows how to drive it).
3. Read the 64 device feature bits, 32 at a time through `device_feature_select`.
4. Require `VIRTIO_F_VERSION_1` (bit 32). Without it the device is a legacy device and is refused. Accept that bit plus the driver's own wishes the device offers: the block driver asks for `VIRTIO_BLK_F_FLUSH` (bit 9), the keyboard for nothing.
5. Write the accepted bits and set `FEATURES_OK`; read the status back. If the device cleared `FEATURES_OK` it refused the set and the driver stops.

Why `VERSION_1` is mandatory: it switches the device to the 1.x rules (little-endian rings, the separate queue address registers). A driver that skipped it would be programming a different device than the one it negotiated with.

## Step 5: the queue

Where: `PciTransport::setup_queue`, layout in `drivers/virtio/queue.rs`.
What happens: the driver allocates one physical page and zeroes it. The **split virtqueue** in it has three parts (§2.7): a descriptor table at offset 0 (where each buffer is), the *available ring* at 256 (the chains the driver offers) and the *used ring* at 512 (the chains the device finished). The driver selects queue 0, checks the device offers at least 16 entries, writes 16, writes the MSI-X vector (0), reads it back (a device that did not accept it answers `0xFFFF`), writes the three physical addresses as pairs of 32-bit writes (low half first, §4.1.3) and sets `queue_enable`.
It also reads `queue_notify_off` and computes the queue's **doorbell** once: `notify structure + queue_notify_off * notify_off_multiplier` (§4.1.4). The doorbell must lie inside the notification structure; if not, the device is refused.

Then `start` sets `DRIVER_OK` and the device is live. The log line says so: `[blk] diska initialized (virtio-pci 0000:00:07.0), capacity=... sectors, flush`.

## Step 6: one request

Where: `drivers/virtio/block.rs` `blk_do_request`.
What happens: the driver fills a header (read, write or flush, and the sector), links three descriptors (header, the 4 KiB bounce page, a status byte), puts the chain's head in the available ring, bumps the ring index, and writes the queue number to the doorbell. The task then sleeps. The device does the transfer, adds the chain to the used ring and writes its MSI-X message; `disk_irq_handler` wakes the task, which finds the used index advanced and reads the status. Details of the sleep and wake-up are in the [virtio README](../../../kernel/src/drivers/virtio/README.md).

## Step 7: cache maintenance when the device does not snoop

Where: `kernel/src/hal/dma.rs`, called from `block.rs` and `keyboard.rs`.
A device that is **cache-coherent** reads and writes memory through the same caches as the CPU. A **non-coherent** one reads RAM directly: the CPU must first push what it wrote out of its caches (`DC CVAC`), and drop its copy of what the device wrote before reading it (`DC CIVAC`). The standards leave the choice to the machine, so the firmware says: the IORT root complex's *Cache Coherent Attribute* on ACPI, the `dma-coherent` property on a devicetree. Silence means non-coherent (decision D14), because assuming coherence on a machine that lacks it corrupts data silently, while cleaning a coherent machine's caches only costs time.

```mermaid
sequenceDiagram
    participant CPU
    participant RAM
    participant Dev as device
    CPU->>RAM: write header, descriptors, ring (sync_for_device: DC CVAC)
    CPU->>Dev: doorbell (after DSB SY)
    Dev->>RAM: write data, status, used ring
    Dev-->>CPU: interrupt
    CPU->>RAM: read used ring, status, data (sync_for_cpu: DC CIVAC first)
```

The queue page puts everything the device writes (the used ring, the request status, the input events) on cache lines the CPU never writes, so invalidating them cannot discard CPU data and cleaning the CPU's data cannot write stale bytes over the device's.
QEMU's devices are coherent, so the maintenance would never run. Booting with `dma=noncoherent` on the kernel command line (the `noncoherent` configuration of `make test-matrix`) forces it for every device and runs the whole boot subset that way. QEMU's own caches are coherent, so this proves the instructions execute and the driver still works; it cannot prove that real non-coherent hardware is handled.

## Where to go next

- [The MSI walkthrough](message-signalled-interrupt.md): how the vector in step 3 reaches the CPU.
- [`kernel/src/drivers/virtio/README.md`](../../../kernel/src/drivers/virtio/README.md): the files, the contracts and the limits.
- [`kernel/src/drivers/pcie/README.md`](../../../kernel/src/drivers/pcie/README.md): how the function was found.
- [The Arm platform baseline](../../specs/arm-platform-baseline.md) sections 4 (DMA), 8 (PCIe), 11 (storage), 12 (keyboard).
