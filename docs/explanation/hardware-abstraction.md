# Hardware abstraction: how Bazzulto finds and drives hardware

This document explains what a hardware abstraction layer (HAL) is, how Bazzulto learns at boot which hardware the machine has, which drivers are Arm-standard and which are for virtual devices, and what a new machine needs.
The routing through `hal` is decided in [ADR 0009](../decisions/0009-hardware-abstraction-layer.md) and was done in release 1.1 phase P1 (bz-cu2); [ADR 0011](../decisions/0011-generic-arm-platform-baseline.md) replaced per-board modules with run-time discovery, which phase P2 (bz-i35.2) built for devicetree machines.

Start reading at [`kernel/src/platform/mod.rs`](../../kernel/src/platform/mod.rs) `discover`, which `kernel_main` in [`kernel/src/main.rs`](../../kernel/src/main.rs) calls through `hal::platform::discover` before memory is set up, and then `init`, which brings the devices up.
Terms such as GIC, INTID, MMIO and DTB are defined in the [glossary](../glossary.md).

## What a HAL is, and why an OS needs one

An operating system runs on many machines.
The scheduler, the file systems and the system calls are the same on all of them.
What differs is the hardware: where each device sits in the address space, which interrupt number it raises, and even which devices exist.

A hardware abstraction layer is the line between those two worlds.
Above it, code asks for a service by a neutral name: "how many ticks have passed?", "read sector 2048 of disk 0", "what time is it?".
Below it, drivers answer with the real registers, at the addresses the firmware described.
To support a new machine, you add the drivers it needs below the line; nothing above it changes.

Two parts make that work:

- **Discovery**: how the kernel learns what hardware is present and where (a device tree, ACPI tables, or constants compiled in).
- **Dispatch**: how a neutral call reaches the right driver (a direct call chosen at build time, or an indirect call through a function table chosen at boot).

Linux, for example, discovers devices from the device tree at boot and dispatches through tables of function pointers, so one image boots many boards.
Small kernels such as xv6 compile one board's constants in and call drivers directly.
Bazzulto discovers like Linux (the devicetree at boot, one image for every machine) and dispatches like xv6 (direct calls; the one choice made at boot, GICv2 or GICv3, is an `enum`).

## How Bazzulto finds hardware

```mermaid
sequenceDiagram
    participant L as Limine
    participant M as kernel_main
    participant P as platform::discover
    participant A as firmware::acpi
    participant D as firmware::devicetree
    participant MI as memory_init
    participant I as platform::init
    L->>M: RSDP_REQUEST, DEVICE_TREE_BLOB_REQUEST and MEMMAP_REQUEST responses
    M->>P: RSDP?, DTB address?, memory map
    alt RSDP
        P->>A: describe(map, RSDP, boot CPU affinity)
        A-->>P: MachineDescription (CPUs, GIC, timer, UART, PSCI) or a refusal
    else DTB only
        P->>D: Fdt::from_address, describe(boot CPU affinity)
        D-->>P: MachineDescription (CPUs, GIC, timer, UART, PSCI, RTC, virtio) or a refusal
    end
    M->>MI: map every region for_each_device_region names
    M->>I: GIC, timer, PSCI version, clock, UART interrupt, virtio devices, vectors
```

### Step 1: Limine hands over ACPI tables or a devicetree

Where: `kernel/src/main.rs` `DEVICE_TREE_BLOB_REQUEST`, `RSDP_REQUEST`; types in `kernel/src/limine/mod.rs`.

A devicetree is a data structure that firmware gives the OS to describe the machine: one node per device, each with a `compatible` string (what it is, for example `arm,pl011`), a `reg` property (where its registers are) and `interrupts`.
The binary form is the flattened devicetree, or DTB (Devicetree Specification v0.4 §5).
Arm EBBR §2.4 makes the firmware pass either ACPI tables or a devicetree, never both; QEMU `virt` with `acpi=off` gives a devicetree, edk2 passes it on, and Limine answers the kernel's request with its address.
An RSDP response means ACPI, which wins over a devicetree ([baseline §1](../specs/arm-platform-baseline.md#1-discovery-where-every-value-comes-from)): QEMU `virt` without `acpi=off` gives ACPI tables, as servers and PCs do (the SBBR recipe).

### Step 2a: the ACPI reader describes the machine

Where: `kernel/src/firmware/acpi/` (`tables.rs` `xsdt_address`, `Xsdt::find`; `machine.rs` `describe`; one file per table).

The RSDP leads to the XSDT, the list of every table. `describe` checks each table it reads against its checksum and takes from the FADT whether PSCI exists and its conduit, from the MADT the CPUs (GICC structures), the GIC version and distributor (GICD) and the GICv3 redistributors (GICR, or each GICC's redistributor address), from the GTDT the timer interrupts, and from the optional SPCR the console UART. AML (the DSDT and SSDTs) is never interpreted, so a device described only there, like QEMU's virtio-mmio disks, is not found. Like the devicetree reader, it allocates nothing and uses only `core`; it reads memory only through a `map` callback, which in the kernel accepts only the ACPI regions of the memory map, so it is tested on the host against every ACPI table in `tests/firmware/`. Both readers produce the values of `kernel/src/firmware/description.rs`, kept by the platform layer as one `Machine`.

### Step 2b: the devicetree reader describes the machine

Where: `kernel/src/firmware/devicetree/fdt.rs` (`Fdt`, `Node`) and `machine.rs` (`describe`, `MachineDescription`).

`Fdt::new` checks the whole blob once; `describe` then reads the nodes the kernel needs, each from the property a standard names: `/cpus`, the GIC node, `arm,armv8-timer`, `/chosen` `stdout-path`, `/psci`, `arm,pl031` and every `virtio,mmio` node.
Two generic steps make this work on any machine, not only QEMU's flat tree: `reg` addresses are translated through every parent bus's `ranges`, and `interrupts` are followed through `interrupt-parent` and `interrupt-map` to the GIC.
The reader allocates nothing (the heap does not exist yet) and uses only `core`, so the same files are tested on the host against every DTB in `tests/firmware/`.
`platform::discover` refuses a machine whose boot CPU is not listed, that has no GIC, no interrupt for the timer the kernel will use, or a zero `CNTFRQ_EL0`.

### Step 3: the device registers are mapped

Where: `kernel/src/memory/mod.rs` `memory_init`, through `hal::platform::for_each_device_region`.

Limine base revision 6 maps only RAM-like regions in the HHDM, so the kernel maps every register range the description names (GIC, UART, RTC, virtio windows) as Device memory in its own page table. Only then can the serial console start (`hal::uart::init`).

### Step 4: the devices are started

Where: `kernel/src/platform/mod.rs` `init`.

`gic::init` starts the described GIC: a GICv2 at its distributor and CPU interface, or a GICv3 whose redistributor for the boot CPU is found by affinity.
The timer interrupt the firmware gives is registered and enabled; `timer::init` uses the EL1 virtual timer at EL1 and the EL2 physical timer at EL2.
`psci::version` is the first PSCI call, through the described conduit.
The boot time comes from Limine's "Date at Boot", else a described PL031, else the epoch.
The console UART's receive interrupt is registered when it has one, and every `virtio,mmio` window of a devicetree is probed (`drivers::virtio::register`); the disk and keyboard drivers start later, when `kernel_main` calls `hal::disk::init` and `hal::keyboard::init`.
`exceptions_init` installs the vector table and unmasks interrupts.

From then on, `hal::irq::dispatch` routes each interrupt through a table indexed by INTID; every INTID in it came from the devicetree.

## Which hardware is Arm-standard and which is not

"Arm-standard" means the device's programming model is published by Arm and is the same on every chip that includes it; only its address and interrupt number change, and those come from the firmware.

| Device | Kind | Defined by | Where the code is |
|---|---|---|---|
| Generic Timer (CNTV at EL1, CNTHP at EL2, `CNTFRQ_EL0`) | Part of the CPU architecture | ARM ARM DDI 0487 chapter D11; BSA §3.7 | `arch/arm64/timer.rs` |
| GICv2 / GICv3 | Architected interrupt controller | IHI 0048 (v2), IHI 0069 (v3) | `arch/arm64/gic/` |
| PSCI | Firmware interface | Arm DEN0022 | `arch/arm64/psci.rs` |
| PL011 / Arm Generic UART, 16550 | The two console UART families of BSA RB_PER_05 | PL011 TRM DDI 0183, BSA Appendix B; PC16550D | `drivers/uart.rs` |
| PL031 RTC | Arm PrimeCell peripheral, optional (baseline §10) | PL031 TRM DDI 0224 | `drivers/pl031.rs` |
| virtio-mmio, virtio-blk, virtio-input | Virtual-machine devices | virtio 1.1 §4.2, §5 | `drivers/virtio/` |
| Addresses, interrupt numbers, CPU list, conduit | Facts of one machine | the devicetree | read by `firmware/devicetree/`, nowhere in the code |

## The boundary

```mermaid
flowchart TB
    K["scheduler, systemcalls, fs, exceptions, kernel_main, memory"]
    HAL["hal: timer, clock, irq, platform, power, uart, disk, keyboard"]
    ARCH["arch::arm64: gic, timer, psci, cpu"]
    DRV["drivers: uart, pl031, virtio"]
    P["platform: discover, init"]
    FW["firmware::devicetree"]
    K --> HAL
    HAL --> ARCH
    HAL --> DRV
    HAL --> P
    P --> FW
    P --> ARCH
    P -->|"set_handler, set_boot_time"| HAL
```

Read it from the top:

1. Kernel code calls only `hal` functions: `hal::timer::current_tick`, `hal::clock::wall_clock_now`, `hal::irq::dispatch`, `hal::platform::init`, `hal::power::power_off`.
2. `hal` forwards each call with a direct call the compiler can inline: to the Arm-architected drivers in `arch::arm64`, to the drivers, or to `platform`.
3. `platform` asks `firmware::devicetree` what the machine is and hands each driver its addresses and interrupts. There is no board module.

`tools/check_hardware_boundary.py`, the first step of `make test`, keeps it that way: it fails on a QEMU `virt` device address, an INTID literal or the name of a board module anywhere in `kernel/src/`. Its allow-list, `tools/hardware_boundary_allowlist.txt`, only shrinks.

## What a new machine involves

Take a Raspberry Pi 4 as the example; its devicetree is one of the fixtures (`tests/firmware/raspberry-pi-4/`), and the host tests check what the reader makes of it.

**What already works.**
The Generic Timer is part of the CPU. The Pi's GIC-400 is a GICv2, found under `/soc` at the address `ranges` translates to (the host test checks `0xff841000`). Its PL011 would work as the console once the firmware names it in `stdout-path`.

**What the firmware must supply.**
A UEFI firmware (the community edk2 port) that passes the devicetree or ACPI tables, and PSCI: the Pi's own firmware starts CPUs with a spin table and has no `/psci` node, so without the UEFI port the kernel can neither power off nor reboot.

**What must be written.**

- Storage: the Pi has no virtio; disks are SD cards behind an SDHCI-style controller, or USB, which need new drivers behind `hal::disk::BlockDevice`.
- Keyboard: USB, which needs the xHCI and HID drivers of phase P9.
- Wall clock: a Pi 4 has no real-time clock; the kernel takes the boot time from the firmware, or starts at the epoch with a message.

**What the boot path needs.**
Bazzulto boots through UEFI and Limine ([ADR 0002](../decisions/0002-limine-and-uefi-boot.md)); the Pi needs the edk2 port for that.

## Where to go next

- [ADR 0009: Route the kernel through the HAL](../decisions/0009-hardware-abstraction-layer.md): the options, the choice and the counted coupling.
- [`kernel/src/platform/README.md`](../../kernel/src/platform/README.md): where each value comes from and the bring-up order.
- [`kernel/src/firmware/devicetree/README.md`](../../kernel/src/firmware/devicetree/README.md): the devicetree reader.
- [`kernel/src/hal/README.md`](../../kernel/src/hal/README.md): every HAL service, who calls it and where it forwards.
- [What happens from power-on to the shell prompt](walkthroughs/boot-to-shell.md): where `hal::platform::init` fits in the boot.
