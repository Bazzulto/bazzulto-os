# Platform: QEMU `virt`

The code that knows the machine: where the devices are, which interrupt each one raises, and in what order they are brought up.
Bazzulto supports one platform, the QEMU `virt` board for AArch64, in `qemu_virt/`.
It holds the board's addresses and interrupt numbers, brings up the Generic Interrupt Controller (GIC), the Generic Timer, the PL031 real-time clock and the serial receive interrupt, and drives the virtio-mmio bus with its block and keyboard devices.
The Arm-architected drivers it brings up are not here: the GIC, the Generic Timer and PSCI are in [`../arch/arm64/`](../arch/README.md), the PL011 in [`../drivers/`](../drivers/README.md).
Only [`../hal/`](../hal/README.md) calls into this folder; `tools/check_hardware_boundary.py` fails `make test` otherwise, and it keeps QEMU `virt` addresses and INTID literals inside this folder.
It does not handle exceptions or system calls (that is [`../arch/arm64/`](../arch/README.md)), and it does not decide what to do with a key or a disk block (that is [`../drivers/`](../drivers/README.md) and [`../fs/`](../fs/README.md)).

See also: [Hardware abstraction](../../../docs/explanation/hardware-abstraction.md), [ADR 0009](../../../docs/decisions/0009-hardware-abstraction-layer.md) and [ADR 0011](../../../docs/decisions/0011-generic-arm-platform-baseline.md). Every constant here is debt that P2 (bz-i35.2) removes by reading the devicetree.

Background: [`ARCHITECTURE.md`](../../../ARCHITECTURE.md), [`docs/glossary.md`](../../../docs/glossary.md) (GIC, INTID, SPI, PPI, EOI, MMIO, HHDM, virtqueue), and [`boot-to-shell.md`](../../../docs/explanation/walkthroughs/boot-to-shell.md).

## Start reading here

1. `kernel/src/platform/qemu_virt/mod.rs` `platform_init`: the bring-up order. `kernel_main` reaches it once through `hal::platform::init`, with the HHDM offset and the Device Tree Blob address from Limine.
2. `kernel/src/platform/qemu_virt/mod.rs` constants `INTID_TIMER`, `INTID_UART`, `UART_PHYS_BASE`, `PSCI_CONDUIT` and `platform_mmio_regions`: the board facts the rest of the kernel receives through the HAL.
3. `kernel/src/hal/irq.rs` `dispatch`: what happens on every interrupt. The handlers it calls are registered here (`timer::handle_interrupt`, `uart_interrupt`) and in the virtio drivers (`disk_interrupt`, `keyboard_interrupt`).
4. `kernel/src/platform/qemu_virt/virtio_blk.rs` `disk_read_sectors`: a complete device driver: one request, a three-descriptor chain, sleep until the interrupt (`blk_do_request`, `disk_irq_handler`).

## Memory map

Physical addresses from the QEMU-generated Device Tree (`-machine virt,dumpdtb=...`), listed in CLAUDE.md "Verified machine facts", and QEMU `hw/arm/virt.c` `virt_memmap[]`:

| Device | Physical base | Used in |
|---|---|---|
| RAM | `0x40000000` | memory subsystem (from the Limine memory map) |
| GIC distributor (GICD) | `0x08000000` | `GICD_PHYS_BASE` (mapped by `platform_mmio_regions`), `DtbInfo::qemu_virt_defaults` |
| GIC CPU interface (GICC) | `0x08010000` | `GICC_PHYS_BASE` (mapped by `platform_mmio_regions`), `DtbInfo::qemu_virt_defaults` |
| GICv2M (MSI frame) | `0x08020000` | not used |
| PL011 UART | `0x09000000` | `UART_PHYS_BASE`, passed to `drivers::uart::early_init` by `hal::uart::init` |
| PL031 RTC | `0x09010000` | `rtc.rs` `PL031_PHYS_BASE` |
| fw_cfg | `0x09020000` | not used |
| virtio-mmio window | `0x0A000000`, 32 slots of `0x200` bytes | `virtio_mmio.rs` `VIRTIO_MMIO_BASE`, `VIRTIO_MMIO_STRIDE`, `VIRTIO_MMIO_COUNT` |

The kernel reaches every device through the Higher Half Direct Map (HHDM): virtual address = physical address + `hhdm_offset`.
When Limine passes a Device Tree Blob, `dtb::parse_dtb` reads the UART, GIC and timer details from it; otherwise `DtbInfo::qemu_virt_defaults` supplies the values above.

## Interrupt routing

| Source | INTID | Why that number |
|---|---|---|
| EL1 physical timer | 30 (`INTID_TIMER`) | PPI 14, the INTID Arm BSA recommends; the DTB `timer` node gives it |
| PL011 UART | 33 (`INTID_UART`) | SPI 1 in `a15irqmap[]` (DTB `interrupts = <0 1 4>`: SPI 1, level high); receive and receive-timeout interrupts, enabled by `platform_init` |
| virtio-mmio slot N | 48 + N (`virtio_mmio::VIRTIO_MMIO_INTID_BASE`) | SPI 16 + N in `virt_irqmap[]`, plus 32 for the SPI range |
| none | 1023 (`INTID_SPURIOUS`) | no interrupt pending; no EOI is sent (IHI 0048B §3.3) |

```mermaid
sequenceDiagram
    participant V as vectors.S
    participant E as exception_handler_irq_el0
    participant D as hal::irq::dispatch
    participant G as arch::arm64::gic
    V->>E: IRQ taken from EL0
    E->>D: dispatch()
    D->>G: acknowledge (GICC_IAR or ICC_IAR1_EL1)
    D->>D: the handler registered for the INTID: timer, PL011 receive, disk or keyboard
    D->>G: end_of_interrupt (GICC_EOIR or ICC_EOIR1_EL1)
    E->>E: schedule() if a tick passed, deliver_pending_signals
```

The timer handler only counts ticks and re-arms the compare register (`arch::arm64::timer::handle_interrupt`, every `TICK_INTERVAL_MS` = 10 ms).
Preemption is decided by the caller: `exception_handler_irq_el0` in `kernel/src/arch/arm64/exceptions/mod.rs` calls `Scheduler::schedule` when the tick counter moved.

## Bring-up order (`platform_init`)

1. Parse the DTB, or fall back to the defaults, and record the result with `platform_set`.
2. `virtio_mmio::enumerate`: read the magic value and device id of all 32 slots.
3. Register the timer handler for INTID 30, `gic::init` (v3 when the DTB says so and gives a redistributor, otherwise v2), and enable INTID 30 at timer priority.
4. `timer::init`: read `CNTFRQ_EL0`, allow EL0 to read the counter (`CNTKCTL_EL1`), arm the first tick.
5. Enable the PL031 and give the boot wall-clock time to `hal::clock::set_boot_time` (for `clock_gettime` and the vDSO).
6. Register `uart_interrupt` for INTID 33, enable it, and enable the PL011 receive interrupts (`uart::enable_receive_interrupt`): serial input arrives by interrupt from here on.
7. `exceptions_init`: install `VBAR_EL1` and unmask IRQs.

Disks and the keyboard come later: `kernel_main` calls `hal::disk::init` and `hal::keyboard::init`, which call `virtio_blk::disk_init_instance` and `keyboard_virtio::keyboard_init`; each registers its handler with `hal::irq::set_handler` and then enables its INTID with `hal::irq::enable`.

## Who calls it, and what it calls

- Callers: only the HAL forwarders in [`../hal/`](../hal/README.md): `hal::platform` (`platform_init`, `secondary_cpu_init`, `platform_mmio_regions`), `hal::disk`, `hal::keyboard`, `hal::uart` (`UART_PHYS_BASE`) and `hal::power` (`PSCI_CONDUIT`).
- Callees: `arch::arm64::gic`, `arch::arm64::timer`, `hal::irq::set_handler` and `enable`, `hal::clock::set_boot_time`, `drivers::uart` for log lines and the receive interrupt, `drivers::tty::tty_receive_char` from the keyboard handler, `arch::arm64::exceptions::exceptions_init`.

## Contracts

- **Register before enabling.** A driver calls `hal::irq::set_handler` for its INTID before `hal::irq::enable`, so the first interrupt finds its handler.
- **Interrupt handlers run with IRQs masked** and must not block or touch user memory. A handler may wake a task (`Scheduler::unblock` under `with_scheduler`, as `disk_irq_handler` does) and then call `scheduler::request_reschedule`, so the EL0 return path switches to it at once.

## How a disk request waits

```mermaid
sequenceDiagram
    participant T as task (system call)
    participant B as virtio_blk blk_do_request
    participant S as Scheduler
    participant D as device (QEMU)
    participant H as disk_irq_handler
    T->>B: disk_write_sectors (DEVICE_LOCKS[disk] held)
    B->>D: descriptor chain, QUEUE_NOTIFY
    B->>S: under the lock: not complete, waiter = me, block_current_uninterruptible
    S->>S: other tasks run, or the idle loop
    D->>H: completion interrupt
    H->>S: unblock(waiter), request_reschedule
    S->>B: task runs again, used ring advanced: done
```

One request is in flight per disk, because the descriptor chain and the 4 KiB DMA bounce page belong to the disk; `DEVICE_LOCKS` (a `sync::Mutex` per disk) serialises requests, and a request moves up to 8 sectors (one bounce page). The check of the used ring and the decision to block happen under the scheduler lock with IRQs masked, and the handler reads `waiter` under the same lock, so a completion is never missed. The wait is uninterruptible: a signal wakes the task, it finds the request still in flight and blocks again, because the bounce page cannot be given back before the device returns it. The idle task and code under the scheduler lock poll the used ring with `WFI` instead (`WaitMode::Poll`).

At initialisation the driver accepts feature bit 9, `VIRTIO_BLK_F_FLUSH` (virtio 1.1 §5.2.3), when offered, and `disk_flush` then sends `VIRTIO_BLK_T_FLUSH` (type 4, §5.2.6). QEMU offers it with its default write-back cache and writes through for a driver that does not accept it (`virtio_blk_set_status` in `hw/block/virtio-blk.c`); the boot log shows `flush` or `no flush` per disk.
- **Every MMIO address must cite** the device tree facts above or `hw/arm/virt.c`. Every register write names the register and the spec section (GIC: IHI 0048B and IHI 0069; timer: ARM ARM DDI 0487 D11; PL031: DDI 0224B; virtio: virtio 1.1 §4.2 and §5).
- **Virtio uses the legacy (version 1) MMIO transport.** Register offsets in `virtio_blk.rs` and `keyboard_virtio.rs` follow that layout.
- **Timer and GIC CPU interface registers are banked per core.** Each core sets up its own (`secondary_cpu_init`).

## Files

| File | Role |
|---|---|
| `mod.rs` | Module list and re-exports of `platform_trait`. |
| `dtb.rs` | Flattened Device Tree parser (`parse_dtb`, `DtbInfo`). |
| `platform_trait.rs` | `Platform` trait, `DetectedPlatform`, `platform_set` / `platform_get`. |
| `qemu_virt/mod.rs` | Board addresses and INTIDs, `PSCI_CONDUIT`, `platform_init`, `secondary_cpu_init`, `platform_mmio_regions`, the PL011 interrupt handler. |
| `qemu_virt/rtc.rs` | PL031 driver (`Pl031Rtc`); the wall clock itself is `hal::clock`. |
| `qemu_virt/virtio_mmio.rs` | Bus scan: `enumerate`, `find_device`, `find_device_by_index`; the window base and `VIRTIO_MMIO_INTID_BASE`. |
| `qemu_virt/virtio_blk.rs` | Block device driver, up to four disks. |
| `qemu_virt/keyboard_virtio.rs` | virtio-input keyboard; translates key events to bytes for the TTY. |

## Limitations

- Limitation: the virtio-mmio base is a constant; it is not read from the DTB.
- Limitation: `platform_get` has no caller; the recorded `DetectedPlatform` is not used after boot.
- Limitation: GICv3 secondary cores are not initialised (`gic::secondary_cpu_interface_init` only logs a message).
- Limitation: the PL031 is assumed at a fixed address; the baseline assumes no RTC and takes the boot time from the firmware (§10, P2).
- Limitation: one request is in flight per disk (no request queue), and each is at most one 4 KiB bounce page.
