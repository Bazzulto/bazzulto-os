# Hardware abstraction: how Bazzulto finds and drives hardware

This document explains what a hardware abstraction layer (HAL) is, how Bazzulto finds its devices today, which of them are standard ARM parts and which belong to the QEMU `virt` board, and what changes when the kernel moves to a real board such as a Raspberry Pi.
The decision behind the target design is [ADR 0009](../decisions/0009-hardware-abstraction-layer.md); the work is tracked as issue bz-cu2.

Start reading at [`kernel/src/platform/qemu_virt/mod.rs`](../../kernel/src/platform/qemu_virt/mod.rs) `platform_init`.
`kernel_main` in [`kernel/src/main.rs`](../../kernel/src/main.rs) calls it once, with the Higher Half Direct Map (HHDM) offset and the address of the Device Tree Blob (DTB) that Limine passed.
Every device the kernel uses is either set up there or found through what it records.
Terms such as GIC, INTID, MMIO and DTB are defined in the [glossary](../glossary.md).

## What a HAL is, and why an OS needs one

An operating system runs on many machines.
The scheduler, the file systems and the system calls are the same on all of them.
What differs is the hardware: where each device sits in the address space, which interrupt number it raises, and even which devices exist.

A hardware abstraction layer is the line between those two worlds.
Above it, code asks for a service by a neutral name: "how many ticks have passed?", "read sector 2048 of disk 0", "what time is it?".
Below it, one module per board answers with the real registers.
To support a new board, you write a new module below the line; nothing above it changes.

Two parts make that work:

- **Discovery**: how the kernel learns what hardware is present and where (a device tree, ACPI tables, or constants compiled in).
- **Dispatch**: how a neutral call reaches the right driver (a direct call chosen at build time, or an indirect call through a function table chosen at boot).

Linux, for example, discovers devices from the device tree at boot and dispatches through tables of function pointers, so one image boots many boards.
Small kernels such as xv6 compile one board's constants in and call drivers directly.
Bazzulto today sits closer to xv6, with a device tree parser on the side.

## How Bazzulto finds hardware today

```mermaid
sequenceDiagram
    participant L as Limine
    participant M as kernel_main
    participant P as platform_init
    participant D as dtb::parse_dtb
    participant V as virtio_mmio::enumerate
    participant H as hal::disk::init
    L->>M: DEVICE_TREE_BLOB_REQUEST.response
    M->>P: hhdm_offset, DTB physical address
    P->>D: walk the DTB
    D-->>P: DtbInfo (UART, GIC, RAM, CPUs) or qemu_virt_defaults
    P->>V: read magic and device id of 32 slots
    P->>P: init GIC, Timer::init, PL031, exceptions_init
    M->>H: later: find virtio-blk devices, register disks
```

### Step 1: Limine hands over a device tree

Where: `kernel/src/main.rs` `DEVICE_TREE_BLOB_REQUEST`; types in `kernel/src/limine/mod.rs` (`DeviceTreeBlobRequest`).

A device tree is a data structure that firmware gives the OS to describe the machine: one node per device, each with a `compatible` string (what it is, for example `arm,pl011`) and a `reg` property (where its registers are).
The binary form is the Flattened Device Tree, or DTB (Devicetree Specification v0.3 §5).
QEMU generates one for `virt`; edk2 passes it on; Limine answers the kernel's request with its address.
`kernel_main` converts that address from the HHDM back to a physical address and passes it to `platform_init`.

### Step 2: `parse_dtb` reads what it knows

Where: `kernel/src/platform/dtb.rs` `parse_dtb`, `apply_node_properties`, struct `DtbInfo`.

The parser walks the tree once and fills `DtbInfo`.
It recognises four kinds of node: `arm,pl011` (the UART), `arm,gic-v3`, `arm,cortex-a15-gic` or `arm,gic-400` (the interrupt controller, version 3 or 2), and `/memory` nodes (RAM size).
It ignores everything else.
If no DTB is passed or parsing fails, `DtbInfo::qemu_virt_defaults` supplies the QEMU `virt` addresses.
`platform_init` copies the result into a `DetectedPlatform` and stores it with `platform_set` (`kernel/src/platform/platform_trait.rs`).

Limitation: of these values, only the GIC fields are used.
`drivers/uart.rs` `early_init` uses the constant `0x09000000` (it runs before the DTB is parsed), and `platform_get` has no caller.

### Step 3: the virtio-mmio bus is scanned

Where: `kernel/src/platform/qemu_virt/virtio_mmio.rs` `enumerate`, `find_device`, `find_device_by_index`.

Virtio is a standard interface for virtual devices.
On QEMU `virt`, 32 virtio-mmio slots of `0x200` bytes start at `0x0A000000` (QEMU `hw/arm/virt.c` `virt_memmap[]`).
`enumerate` reads each slot's magic value (`0x74726976`, "virt") and device id, and remembers which slots hold a device.
Later, `virtio_blk::disk_init_instance` asks `find_device_by_index(2, n)` for the n-th block device (device id 2), and `keyboard_virtio::keyboard_init` asks `find_device(18)` for the input device (device id 18).
A device in slot N raises INTID 48 + N.

Limitation: the bus base is the constant `VIRTIO_MMIO_BASE`; the DTB's `virtio,mmio` nodes are not read.

### Step 4: the standard ARM parts are started

Where: `platform_init`, steps 3 to 5.

The GIC is started as version 3 when the DTB says so and gives a redistributor, otherwise as version 2 (the `ActiveGic` enum).
`Timer::init` reads the counter frequency from `CNTFRQ_EL0` and arms the first 10 ms tick.
`Pl031Rtc::new` and `enable` start the real-time clock at the constant `PL031_PHYS_BASE`, and the boot time is recorded for `clock_gettime` and the vDSO.
`exceptions_init` installs the vector table and unmasks interrupts.

From then on, `irq_dispatch` in the same file routes each interrupt: INTID 30 to the timer, the virtio INTIDs to the block or keyboard driver.

## Which hardware is ARM-standard and which is board-specific

"ARM-standard" means the device's programming model is published by ARM and is the same on every chip that includes it; only its address, and sometimes its interrupt number, change.

| Device | Kind | Defined by | Same driver on another board? | Where the code is today |
|---|---|---|---|---|
| Generic Timer (`CNTP_*_EL0`, `CNTFRQ_EL0`) | Part of the CPU architecture | ARM ARM DDI 0487 chapter D11 | Yes; system registers, no address | `platform/qemu_virt/timer.rs` |
| GICv2 / GICv3 | Architected interrupt controller | IHI 0048 (v2), IHI 0069 (v3) | Yes, with the board's addresses | `platform/qemu_virt/gicv2.rs`, `gicv3.rs` |
| PL011 UART | ARM PrimeCell peripheral | PL011 TRM DDI 0183 | Yes, with the board's address | `drivers/uart.rs` |
| PL031 RTC | ARM PrimeCell peripheral | PL031 TRM DDI 0224 | Yes, if the board has one | `platform/qemu_virt/rtc.rs` |
| Memory map (RAM base, device addresses) | Board fact | QEMU `hw/arm/virt.c`; the DTB | No | `DtbInfo::qemu_virt_defaults`, constants in `qemu_virt/mod.rs`, `rtc.rs`, `virtio_mmio.rs` |
| Interrupt numbers of peripherals (UART 33, virtio 48+N) | Board fact | QEMU `virt_irqmap[]` | No | `gicv2.rs` constants, `virtio_blk.rs`, `keyboard_virtio.rs` |
| virtio-mmio bus, virtio-blk, virtio-input | Virtual-machine devices | virtio 1.1 §4.2, §5 | Only on other virtual machines | `platform/qemu_virt/virtio_*.rs`, `keyboard_virtio.rs` |

Three of the four ARM-standard drivers live under `platform/qemu_virt/` although nothing in them is QEMU-specific apart from a default address.

## The current coupling

The HAL in `kernel/src/hal/` was meant to be the line between the two worlds.
Today only disks and the keyboard cross it; most kernel code reaches past it into `platform::qemu_virt`.

```mermaid
flowchart TB
    SYS["systemcalls (time, posix_abi, system, multiplexing, threads, identity)"]
    CORE["scheduler, fs::procfs, fs::btrfs::ops, arch::arm64::exceptions"]
    MAIN["kernel_main, smp"]
    FS["fs (Btrfs, FAT32, BAFS)"]
    HAL["hal (disk, keyboard; irq, timer, platform unused)"]
    QV["platform::qemu_virt"]
    SYS -->|"timer, rtc"| QV
    CORE -->|"timer, rtc"| QV
    MAIN -->|"platform_init, ap_* "| QV
    FS -->|"BlockDevice"| HAL
    MAIN -->|"disk::init, keyboard::init"| HAL
    HAL --> QV
```

On 2026-11-28, 12 files outside `platform/` and `hal/` named `qemu_virt` on 38 lines.
31 of those lines read the tick counter (`timer::current_tick`) or the tick length (`timer::TICK_INTERVAL_MS`); 4 read the wall clock (`rtc::wall_clock_now`).
None of them needs to know the board: a tick count and the time of day are kernel services.
The exact list is in [ADR 0009](../decisions/0009-hardware-abstraction-layer.md) "The coupling, counted".

Why it matters: to add a second board, every one of those files would have to choose between two board modules.

## The target layering

```mermaid
flowchart TB
    K["kernel code (concept): scheduler, systemcalls, fs, exceptions, kernel_main, smp"]
    HAL["hal (timer, clock, irq, disk, keyboard, platform)"]
    BOARD["platform::board (concept): compile-time alias of the chosen board"]
    QV["platform::qemu_virt: platform_init, irq_dispatch, defaults, virtio"]
    DTB["platform::dtb"]
    ARCH["arch::arm64: Generic Timer, GIC"]
    DRV["drivers: PL011, PL031"]
    K --> HAL
    HAL --> BOARD
    BOARD -.->|"is"| QV
    QV --> DTB
    QV --> ARCH
    QV --> DRV
```

Read it from the top:

1. Kernel code calls only `hal` functions such as `hal::timer::current_tick` (planned name).
2. `hal` forwards each call to the board module chosen when the kernel is built.
   The choice costs nothing at run time: it is a direct call the compiler can inline.
3. The board module, `platform::qemu_virt`, holds only what is true of this board: the bring-up order, which interrupt belongs to which device, the default addresses, and the virtio drivers.
4. The board module passes addresses (from the DTB or its defaults) to the shared drivers: the Generic Timer and GIC in `arch::arm64`, the PL011 and PL031 in `drivers`.

A check in `make test` will fail when `qemu_virt::` appears outside `platform/` and `hal/`, so the line stays where it is drawn.
The ADR explains why the choice of board is made at compile time and not at boot.

Not implemented: everything in this section is the target, not the code on 2026-11-28 (bz-cu2).

## What porting to a real board involves

Take a Raspberry Pi 4 or 5 as the example.
The facts about the Pi below are **not verified** against the board's documentation in this repository; check them against the board's device tree before relying on them.

**What carries over.**
The Generic Timer is part of the CPU, so its driver works unchanged.
The Pi's interrupt controller is described as a GIC-400, which is a GICv2; `dtb.rs` already recognises `arm,gic-400`.
The Pi's main UART is a PL011, so `drivers/uart.rs` works once it takes its address from the device tree.

**What the new board module must supply.**
A `platform_init` with the Pi's bring-up order, an `irq_dispatch` with the Pi's interrupt numbers, and default addresses.

**What must be written from scratch.**

- Storage: the Pi has no virtio; disks are SD cards behind an SDHCI-style controller, which needs a new driver behind `hal::disk::BlockDevice`.
- Keyboard: Pi keyboards are USB, which needs a USB host controller driver and a HID driver. Until then, the serial console is the only input.
- Wall clock: there is no PL031. A Pi 4 has no real-time clock at all; a Pi 5 has one outside the SoC.

**What the device tree parser must learn.**
On the Pi, peripherals sit under a `/soc` node whose `ranges` property translates bus addresses into CPU physical addresses.
`dtb::parse_dtb` assumes two-cell addresses and does not apply `ranges` (Devicetree Specification v0.3 §2.3.8), so it would read wrong addresses.

**What the boot path needs.**
Bazzulto boots through UEFI and Limine ([ADR 0002](../decisions/0002-limine-and-uefi-boot.md)).
The Pi boots through its own firmware; UEFI is available only through a community edk2 port.
Without UEFI, Limine and every Limine response the kernel reads (memory map, HHDM, framebuffer, DTB, SMP) would have to be replaced.

## Where to go next

- [ADR 0009: Route the kernel through the HAL](../decisions/0009-hardware-abstraction-layer.md): the options, the choice and the counted coupling.
- [`kernel/src/platform/README.md`](../../kernel/src/platform/README.md): the QEMU `virt` memory map, interrupt routing and bring-up order.
- [`kernel/src/hal/README.md`](../../kernel/src/hal/README.md): the `BlockDevice` contract and which forwarders are used.
- [What happens from power-on to the shell prompt](walkthroughs/boot-to-shell.md): where `platform_init` fits in the boot.
