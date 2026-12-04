# NVMe: disks on PCIe

This folder drives NVM Express controllers: PCIe functions of class 01h, subclass 08h, interface 02h. It finds them, resets and enables them, identifies the first namespace, creates one I/O queue pair, and serves reads, writes and flushes with a message-signalled interrupt as the completion signal. It does not enumerate PCIe (that is [`../pcie/`](../pcie/README.md)), program an interrupt controller (that is `hal::pcie::enable_interrupts`), or know about file systems: it hands the disk to `hal::disk` as 512-byte sectors, and the volume on it is found by label like on any other disk.

Read [the walkthrough](../../../../docs/explanation/walkthroughs/nvme-disk.md) first: it follows one controller from discovery to one read. The [glossary](../../../../docs/glossary.md) defines submission queue, completion queue, doorbell, PRP, phase tag and logical block. The decision behind block sizes is D12 in [release 1.1](../../../../docs/releases/1.1.md).

## Start reading here

1. `mod.rs` `init_all`: which PCIe functions are NVMe, and what comes back (one `NvmeDisk` each).
2. `controller.rs` `Controller::start`: the controller initialization of NVMe Base 3.5.1 as numbered steps.
3. `controller.rs` `Controller::transfer` and `io_command`: one read or write, and how the caller waits.
4. `format.rs`: every register, command, completion, IDENTIFY structure and PRP rule as pure functions, with the specification section next to each. It is run by the host tests, so read the tests (`userspace/libraries/bsl/bsl-tests/tests/nvme.rs`) as examples.

## Who calls it, and what it calls

```mermaid
flowchart LR
    DISK["hal::disk::init"] --> INIT["nvme::init_all"]
    INIT --> CTL["Controller::bring_up"]
    CTL --> PCIE["hal::pcie: devices, enable_interrupts"]
    CTL --> DMA["hal::dma: cache maintenance"]
    DISK --> LD["LogicalDisk + block_translate"]
    POWER["hal::power"] --> SHUT["nvme::shutdown_all"]
```

## Contracts

- **PCIe is read, never configured.** The driver uses the BAR0 the firmware assigned (mapped by `drivers::pcie`), checks that the doorbells it uses lie inside it, and never allocates a BAR. A controller whose BAR firmware left unassigned never reaches this code (`drivers::pcie` refuses it).
- **Interrupts only through `hal::pcie::enable_interrupts`, and first.** The call also enables memory decode and bus mastering, which every register access and DMA below needs. A function with neither MSI-X nor MSI is refused with the `[msi]` line. One vector serves the admin and the I/O completion queue (the Create I/O Completion Queue `IV` field is 0).
- **The page size is the controller's.** `CC.MPS` is `CAP.MPSMIN` (a controller whose minimum is above 64 KiB is refused). Queues, the PRP list and the bounce buffer are aligned to it. MDTS is in units of `CAP.MPSMIN` (Base Figure 275).
- **Physically contiguous queues.** Satisfies `CAP.CQR`; both Create I/O Queue commands set `PC`.
- **One request in flight per controller.** `Controller::request_slot` (a `sync::Mutex`) is held from submission to completion, because the queue slot and the bounce buffer belong to the request. A task sleeps until the interrupt; the idle task and code under the scheduler lock poll the completion queue, with a timeout and a check of `CSTS.CFS`. Disk waits are uninterruptible, so `exit_group` waits for them ([CLAUDE.md](../../../../CLAUDE.md), "Disk I/O sleeps").
- **DMA is non-coherent unless the firmware says otherwise** (decision D14, `hal::platform::pci_dma_coherent`). Commands, the PRP list and write data are cleaned before the doorbell; completion entries, read data and Identify data are invalidated before the CPU reads them (`hal::dma`).
- **Ordering around doorbells.** Every doorbell write is preceded by `DSB ST`, so the controller never sees the doorbell before the queue entry.
- **Logical blocks of 512 to 4096 bytes, no metadata, no protection information.** Anything else is refused with a message. `LogicalDisk` aligns every request to whole blocks.
- **Shutdown notification.** `shutdown_all` runs in `hal::power` before PSCI `SYSTEM_OFF` and `SYSTEM_RESET`.
- **Register access.** 64-bit properties are read and written as two 32-bit accesses, low half first (the conservative choice; the transport specification, not available when this was written, is the authority).

## Files

| File | Role |
|---|---|
| `mod.rs` | `init_all`, `shutdown_all`, the class code. |
| `controller.rs` | `Controller`: bring-up, admin commands, `transfer`, `flush`, `shutdown`, `nvme_interrupt`, `NvmeDisk`. |
| `format.rs` | Pure wire formats: `Capabilities`, `choose_page_size`, command encoders, `Completion`, `ControllerIdentity`, `select_format`, `build_prps`. Host tested. |

## Limitations

- Limitation: only the first active namespace of each controller is a disk; the others are ignored ([DEBT](../../../../docs/DEBT.md) 1.9).
- Limitation: one I/O queue pair and one request in flight, each at most 128 KiB (or MDTS); no queue per CPU, no SGLs, no chained PRP lists.
- Limitation: a sleeping wait has no timeout; a controller that never answers hangs the task ([DEBT](../../../../docs/DEBT.md) 1.9).
- Limitation: shutdown does not delete the I/O queues first (Base 3.6 says "should").
- Limitation: no hot-plug, no controller reset on error, no asynchronous events, no power management, no namespace formats with metadata.
- Not verified on hardware: only QEMU's `nvme` device has run it; the NVM Command Set and NVMe over PCIe Transport specifications were not available, so Read/Write, Identify Namespace and doorbell placement follow QEMU and other drivers.
