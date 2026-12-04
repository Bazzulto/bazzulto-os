# What happens when the kernel finds, starts and reads an NVMe disk

A PCI Express function says "class 01h, subclass 08h, interface 02h". Forty lines of boot log later the kernel has mounted a Btrfs root from it.
This page follows that path: how an NVMe controller is found, reset, identified and given a queue pair, and how one read travels through the queues and comes back as a message-signalled interrupt.

Start reading at `kernel/src/drivers/nvme/mod.rs` `init_all` (how a function becomes a disk) and `kernel/src/drivers/nvme/controller.rs` `Controller::start` (the controller initialization, one numbered step at a time).
The proof that it works is the QEMU matrix: `make test-matrix` boots the whole boot subset with root and home on `-device nvme` with 512-byte logical blocks (`nvme-512`), 4096-byte ones (`nvme-4096`) and 4096-byte ones with forced cache maintenance (`nvme-noncoherent`).

Vocabulary: [NVMe, submission queue, completion queue, doorbell, PRP, phase tag, logical block](../../glossary.md) are in the glossary.
Section numbers below are from the NVM Express Base Specification 2.0c ("Base"), which is the document that was read. Two documents were not available and are named where they matter: the NVM Command Set Specification (Read, Write, the Identify Namespace layout) and the NVMe over PCIe Transport Specification (BAR0, doorbell placement, register access widths).

## The whole path

```mermaid
sequenceDiagram
    participant H as hal::disk::init
    participant N as nvme::init_all
    participant C as Controller::bring_up
    participant I as hal::pcie::enable_interrupts
    participant D as the controller (BAR0)
    H->>N: after the virtio disks
    N->>N: each PCIe function of class 01h/08h/02h
    N->>C: bring_up(function)
    C->>I: one MSI-X (or MSI) vector
    I->>D: memory decode, bus master, vector programmed
    C->>D: CAP read, CC.EN = 0, wait CSTS.RDY = 0
    C->>D: AQA, ASQ, ACQ, CC.EN = 1, wait CSTS.RDY = 1
    C->>D: admin: Identify Controller, namespace list, Identify Namespace
    C->>D: admin: Set Features, Create I/O CQ, Create I/O SQ
    C-->>H: NvmeDisk, wrapped in a LogicalDisk and registered
```

## Step 1: is it an NVMe function?

Where: `drivers/nvme/mod.rs` `init_all`.
What happens: the PCIe enumeration (`hal::pcie::devices`) already lists every function whose BARs firmware assigned. `init_all` keeps those with class code 01h (mass storage), subclass 08h (non-volatile memory), programming interface 02h (NVM Express).
Why the class and not the vendor: the class is what every NVMe controller shares, so no vendor or device ID is listed anywhere ([baseline](../../specs/arm-platform-baseline.md) §11, "supported").

## Step 2: the interrupt comes first

Where: `controller.rs` `Controller::bring_up`, then `drivers/pcie/interrupt.rs` `enable`.
What happens: the driver asks `hal::pcie::enable_interrupts` for one vector with `nvme_interrupt` as its handler. That call also switches on memory decode and bus mastering in the function's Command register, which the registers and the DMA below need, and it refuses (`[msi] <function>: ...: device refused`) a function with neither MSI-X nor MSI, because INTx is not in release 1.1. The driver never learns whether the vector comes through a GICv3 ITS or a GICv2m frame ([message-signalled interrupts walkthrough](message-signalled-interrupt.md)).
Why one vector: the queue pair here is one admin queue and one I/O queue, and the admin completion queue always uses vector 0 (Base 3.1.3.10). The I/O completion queue is told to use vector 0 as well, so both wake the same handler.

## Step 3: CAP, and a reset

Where: `controller.rs` `Controller::start`; the decoding is `format.rs` `Capabilities::from_register`.
What happens: BAR0 is the register window (NVMe over PCIe Transport; section not verified). The driver reads CAP (Base 3.1.3.1) as two 32-bit reads and extracts:

| CAP field | Bits | Used for |
|---|---|---|
| MQES | 15:0 | the queue depth (16, or fewer if the controller allows fewer; 0's based) |
| CQR | 16 | queues must be physically contiguous: they always are here |
| TO | 31:24 | how long to wait for `CSTS.RDY` to change, in 500 ms units |
| DSTRD | 35:32 | the doorbell stride, `4 << DSTRD` bytes |
| CSS | 44:37 | bit 0 must be set: the NVM command set |
| MPSMIN, MPSMAX | 51:48, 55:52 | the memory page sizes the controller accepts, `2^(12 + n)` |

The controller then gets a reset: `CC.EN = 0` and a wait for `CSTS.RDY = 0` (Base 3.5.1 step 1). Firmware may have left it enabled (a UEFI NVMe driver does its own queues), and the reset is what makes the kernel's queues the only ones.
Why the page size is chosen and not assumed: `choose_page_size` takes MPSMIN, which the controller must support. It is 4 KiB on every controller the author knows, but a controller may demand more, and everything below (queue alignment, PRP entries) is in units of that page. A minimum above 64 KiB is refused with a message.

## Step 4: memory the controller reads and writes

Where: `controller.rs` `Controller::start`, the `*_PAGE` constants.
What happens: one physically contiguous run, aligned to the controller page (`alloc_contiguous`), holds seven things in order: the admin submission queue, the admin completion queue, the I/O submission queue, the I/O completion queue, a page for Identify data, a page for a PRP list, then the 128 KiB bounce buffer. It is zeroed, and cleaned out of the CPU's caches when the device is not cache-coherent (`hal::dma`).
Why a bounce buffer: heap and user buffers are not addresses the kernel can turn into physical ones by subtraction, so data goes through a buffer whose physical address is known, as with virtio-blk. Why zeroed: an empty completion queue has every phase tag at 0 (Base 3.3.3.2.2).

## Step 5: enable

Where: `controller.rs` `Controller::start`; the values are `format.rs` `enable_value` and `admin_queue_attributes`.
What happens: AQA gets both admin queue sizes (Base 3.1.3.8), ASQ and ACQ the two physical addresses (Base 3.1.3.9, 3.1.3.10), then CC is written once with EN = 1, the command set (CSS = 000b), round-robin arbitration (AMS = 000b), the page size (MPS), and the queue entry sizes the I/O queues will use (IOSQES = 6, IOCQES = 4: 64 and 16 bytes, Base Figure 46). The driver then waits for `CSTS.RDY = 1`, at most CAP.TO, and gives up early on `CSTS.CFS` (Base 3.5.1 steps 2 to 6).

## Step 6: Identify

Where: `controller.rs` `admin_command`; the parsing is `format.rs` `ControllerIdentity::parse`, `first_active_namespace`, `select_format`.
What happens: three admin commands, each answered in the Identify page (Base 5.17):

1. Identify Controller (CNS 01h) gives MDTS (byte 77: the largest transfer, in units of the minimum page size), SQES and CQES (bytes 512 and 513: the entry sizes the controller takes, checked against 64 and 16) and VWC (byte 525, bit 0: a volatile write cache exists, so Flush matters).
2. Identify Active Namespace ID list (CNS 02h) gives the namespace IDs; the first one is used.
3. Identify Namespace (CNS 00h) gives the block count and the LBA format in use. The layout is from the NVM Command Set Specification (section not verified): FLBAS names the format, and that format's LBADS is the log2 of the logical block size.

The format is accepted only if the block is a power of two from 512 to 4096 bytes (decision D12), has no per-block metadata, and the namespace has no protection information; otherwise the controller is refused with the reason in the boot log.

## Step 7: the I/O queue pair

Where: `controller.rs` `Controller::start`; the encoders are `format.rs` `set_one_io_queue_pair`, `create_io_completion_queue`, `create_io_submission_queue`.
What happens: Set Features "Number of Queues" asks for one pair (Base 5.27.1.5, required before any queue exists), then Create I/O Completion Queue (Base 5.4: size, id 1, interrupt vector 0, interrupts enabled, physically contiguous), then Create I/O Submission Queue (Base 5.5) naming that completion queue.
Why the completion queue first: a submission queue must name an existing completion queue (Base Figure 163, "Completion Queue Invalid").
The boot log now shows, for each controller: `[nvme] 0000:00:07.0: namespace 1: 262144 blocks of 4096 bytes, page size 4096, queue depth 16, max transfer 131072 bytes, MSI-X vector INTID 83 via GICv2m, DMA coherent, write cache (flush)`.

## Step 8: from controller to disk

Where: `hal/disk.rs` `init`, `LogicalDisk`.
What happens: each controller becomes an `NvmeDisk` and is wrapped in a `LogicalDisk`, which gives it the same face as every other disk: 512-byte sectors. With a 4096-byte logical block it aligns each request through `hal/block_translate.rs` (a read is rounded out to whole blocks; a write that starts or ends inside a block first reads the block and writes it back whole, a read-modify-write, under a lock so two writers cannot lose each other's bytes). The partition parser and FAT32 scale their addresses by the block size (`fs/partition.rs`, `fs/fat32.rs`).
Then `main.rs` mounts volumes **by label**, exactly as for virtio-blk: the first Btrfs volume labelled `BAZZULTO` is the root and the next one found is `/home/user`. Nothing in the kernel knows which controller they are on.

## One read

```mermaid
sequenceDiagram
    participant T as task (Btrfs)
    participant L as LogicalDisk::read_sectors
    participant X as Controller::transfer
    participant Q as I/O SQ and CQ (RAM)
    participant D as controller
    participant H as nvme_interrupt
    T->>L: read_sectors(lba, count)
    L->>X: read_blocks (aligned by block_translate)
    X->>X: request slot, PRPs for the bounce buffer
    X->>Q: 64-byte command: Read, NSID, LBA, NLB, PRP1, PRP2
    X->>D: SQ 1 tail doorbell
    D->>Q: DMA the data into the bounce buffer
    D->>Q: completion entry, phase tag flipped
    D-->>H: MSI-X vector 0
    H->>T: unblock the sleeping task
    X->>Q: phase matches: take the entry
    X->>D: CQ 1 head doorbell
    X->>T: copy out of the bounce buffer
```

### The command

Where: `format.rs` `read_write`, `build_prps`.
A submission queue entry is 64 bytes (Base 3.3.3.1): command dword 0 holds the opcode (Read is 02h) and a command identifier, dword 1 the namespace, dwords 6 to 9 the two PRP fields, dwords 10 and 11 the starting LBA, dword 12 the block count minus one.
A **PRP** (physical region page) entry is the address of one controller page (Base 4.1.1). PRP1 points at the buffer. If the data fits in the first page there is no PRP2; if it ends in the second page PRP2 is that page; otherwise PRP2 points to a list of the remaining pages, in a page the driver owns. The 128 KiB bounce buffer with 4 KiB pages needs a 31-entry list. A transfer is cut to the smaller of the bounce buffer and MDTS; one that would need a chained list (more than one list page) is refused by `build_prps`, and the buffers here never are that large.

### The doorbell

Where: `controller.rs` `QueuePair::submit`.
The driver writes the command into the next slot, cleans it out of the CPU cache if the device is not coherent, issues `DSB ST`, and writes the new tail index to the queue's tail doorbell. Doorbell `y` is at `1000h + (2y * stride)` for submission queues and `1000h + ((2y + 1) * stride)` for completion queues (Base 5.8 quotes this; the transport specification defines it).

### The completion

Where: `controller.rs` `QueuePair::take_completion`, `nvme_interrupt`; decoding in `format.rs` `Completion`.
The controller DMAs the data, then writes a 16-byte completion entry whose dword 3 holds the command identifier (15:0), a **phase tag** (bit 16) and the status (31:17). The controller inverts the phase tag on every pass over the queue (Base 3.3.3.2.2), so the driver knows an entry is new when its tag equals the one it expects, and flips its expectation when its head wraps. Then the controller raises the MSI-X vector.
The handler runs `nvme_interrupt`: it makes the sleeping task ready and asks for a reschedule. The task checks the queue under the scheduler lock before it blocks, and the handler wakes it under the same lock, so a completion can neither be missed nor wake nobody (the same protocol as virtio-blk). The task takes the entry, rings the completion queue head doorbell to give the slot back, checks the status is 0, drops stale cache lines of the bounce buffer, and copies the data out.

### Where it cannot sleep

The idle task, early boot and code under the scheduler lock cannot block (`hal::disk::current_wait_mode`). They spin on the completion queue instead, for at most ten seconds and until `CSTS.CFS` says the controller failed (`Controller::poll_for`). A sleeping wait has no timeout, like virtio-blk's: [DEBT](../../DEBT.md) 1.9.

## Step 9: shutdown

Where: `hal/power.rs` `power_off` and `reset`, `controller.rs` `Controller::shutdown`.
Before PSCI powers the machine off or resets it, each controller gets `CC.SHN = 01b` (normal shutdown) and the driver waits, at most one second, for `CSTS.SHST = 10b` (Base 3.6). A real drive then flushes its caches and records a clean shutdown. The file systems were written and flushed before (`vfs_sync_all`).

## What goes wrong, and what the log says

| Symptom | Log line |
|---|---|
| no MSI-X or MSI, or no controller for it | `[msi] <function>: <reason>: device refused` |
| reset or enable too slow | `[nvme] <function>: the controller did not become ready within CAP.TO ...: device refused` |
| LBA size not 512 to 4096, metadata, protection information | `[nvme] <function>: the namespace's ... : device refused` |
| a command fails | `[nvme] <function>: command opcode 0x2 failed: status code type 0 code 0x80` |

## Where to go next

- [Virtio PCI device](virtio-pci-device.md): the other disk driver, and what a transport layer is.
- [Message-signalled interrupts](message-signalled-interrupt.md): how vector 0 reaches `nvme_interrupt`.
- [Platform baseline](../../specs/arm-platform-baseline.md) §11 (storage, logical block sizes) and §4 (DMA coherence).
- `kernel/src/drivers/nvme/README.md` for the file map and the contracts.
