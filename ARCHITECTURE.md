# Bazzulto OS architecture

Bazzulto is a hobby operating system for 64-bit ARM (AArch64). It boots on UEFI machines that follow the Arm generic platform standards and learns the machine from the firmware at boot; it is tested on the QEMU `virt` machine ([Arm platform baseline](docs/specs/arm-platform-baseline.md)).
The kernel and the native userspace are written in Rust; C programs run on a patched musl libc.
This file is the map: one short section per layer, with links to the README of every part.

Start reading at [`kernel/src/main.rs`](kernel/src/main.rs) `kernel_main`.
It runs every boot step in order, from the first UART line to starting PID 1.
The walkthrough [What happens from power-on to the shell prompt](docs/explanation/walkthroughs/boot-to-shell.md) follows that function step by step.
Unfamiliar terms (EL1, vDSO, HHDM, BPM, ...) are defined in the [glossary](docs/glossary.md).

```mermaid
flowchart TB
    subgraph Programs["Programs (EL0)"]
        sh["sh"] --- coreutils["coreutils"] --- edit["edit"]
    end
    subgraph Services["System services (EL0)"]
        bzinit["bzinit (PID 1)"] --- bzdisplayd["bzdisplayd"] --- permissiond["permissiond"]
    end
    subgraph Libraries["Userspace libraries"]
        bsl["BSL (Rust)"] --- libbsl["libbsl.so.1 (C ABI)"] --- musl["musl libc (patched)"]
    end
    vdso["vDSO page (one svc stub per syscall)"]
    subgraph Kernel["Kernel (EL1): kernel/src"]
        systemcalls["systemcalls::dispatch"] --- subsystems["scheduler / memory / fs / process / ipc / permission"] --- hal["hal (timer, clock, irq, platform, power, disk)"]
    end
    boot["UEFI (edk2) + Limine"]
    Programs --> Libraries
    Services --> Libraries
    Libraries --> vdso --> Kernel
    boot --> Kernel
```

The arrows mean "calls into".
Userspace reaches the kernel only through the `svc` instruction, usually through the vDSO page that the loader maps into every process.

## Layer 1: boot

QEMU starts the edk2 UEFI firmware, which runs the Limine bootloader from the EFI System Partition in [`esp/`](esp/).
Limine reads [`esp/limine.conf`](esp/limine.conf), loads `bazzulto.elf` and jumps to `_start` in [`kernel/src/arch/arm64/boot/start.S`](kernel/src/arch/arm64/boot/start.S) with the MMU on, at EL1 or, when the firmware ran at EL2 and the CPU has VHE, at EL2 (Limine base revision 6).
`_start` only enables FP/SIMD, sets up a stack and calls `kernel_main`.
`kernel_main` then reads the machine from the firmware's ACPI tables, or from its devicetree when there is no ACPI ([`kernel/src/firmware/acpi/`](kernel/src/firmware/acpi/README.md), [`kernel/src/firmware/devicetree/`](kernel/src/firmware/devicetree/README.md), [`kernel/src/platform/`](kernel/src/platform/README.md)), before it maps any device.
The Limine request and response structures live in [`kernel/src/limine/`](kernel/src/limine/README.md).

## Layer 2: kernel subsystems

`kernel_main` brings the subsystems up in this order: machine discovery (ACPI or devicetree), memory, serial console, platform (GIC, timer, clock, exceptions), scheduler, virtio devices, VFS and filesystems, then PID 1.
Each folder below has its own README with a "Start reading here" list.

| Folder | What it owns |
|---|---|
| [`arch`](kernel/src/arch/README.md) | AArch64 entry (`start.S`), exception vectors (`vectors.S`), exception handlers. |
| [`memory`](kernel/src/memory/README.md) | Physical page allocator, page tables, kernel heap, page faults and copy-on-write. |
| [`scheduler`](kernel/src/scheduler/README.md) | Process pool, ready queues, `schedule_on_core`, fork, stop/continue. |
| [`process`](kernel/src/process/README.md) | `Process` struct, kernel stacks, `context_switch.S`, signals state. |
| [`systemcalls`](kernel/src/systemcalls/README.md) | `dispatch` and one file per syscall family (I/O, VFS, process, signals, threads, BPM). |
| [`vdso`](kernel/src/vdso/README.md) | The user-visible syscall trampoline page and its frozen ABI (`abi_verify.rs`). |
| [`loader`](kernel/src/loader/README.md) | ELF loading, `PT_INTERP` (dynamic linker), initial stack, `spawn_from_vfs`. |
| [`sync`](kernel/src/sync/README.md) | Ticket spinlock; sleeping mutex for state held across disk I/O. |
| [`smp`](kernel/src/smp/README.md) | Per-CPU data (`PerCpuData` through `TPIDR_EL1`); only the boot CPU runs in 1.1. |
| [`fs`](kernel/src/fs/README.md) | VFS and mount table, open file descriptions, Btrfs, FAT32, BAFS, tmpfs, devfs, procfs, pipes, poll readiness, epoll. |
| [`drivers`](kernel/src/drivers/README.md) | Serial console (PL011 / Generic UART, 16550), framebuffer console, TTY, PTY, PL031 clock, [virtio disks and keyboard](kernel/src/drivers/virtio/README.md) (virtio-mmio on a devicetree, virtio 1.x over PCIe on ACPI machines; [walkthrough](docs/explanation/walkthroughs/virtio-pci-device.md)), [NVMe disks](kernel/src/drivers/nvme/README.md) ([walkthrough](docs/explanation/walkthroughs/nvme-disk.md); logical blocks of 512 to 4096 bytes on every disk driver), [PCIe enumeration and MSI/MSI-X](kernel/src/drivers/pcie/README.md) (ECAM, BARs as firmware assigned them, message-signalled interrupts through a GICv3 ITS or GICv2m frame; [walkthrough](docs/explanation/walkthroughs/message-signalled-interrupt.md)). |
| [`hal`](kernel/src/hal/README.md) | The only way the rest of the kernel reaches hardware: tick, wall clock, interrupt handler table, discovery and bring-up, power, disks, keyboard, serial console. |
| [`firmware`](kernel/src/firmware/acpi/README.md) | The firmware's description of the machine: the ACPI reader (static tables, no AML) and the [devicetree reader](kernel/src/firmware/devicetree/README.md), both producing the values of `firmware/description.rs`, host-tested on `tests/firmware/`. |
| [`platform`](kernel/src/platform/README.md) | Discovery (which machine, refused or accepted) and bring-up order, from the firmware description; no board constants (`tools/check_hardware_boundary.py`). The Arm-architected GIC, Generic Timer and PSCI drivers are in [`arch`](kernel/src/arch/README.md). |
| [`ipc`](kernel/src/ipc/README.md) | POSIX message queues, semaphores, sockets. |
| [`permission`](kernel/src/permission/README.md) | Binary Permission Model: path and action permissions, the permissiond channel. |
| [`crypto`](kernel/src/crypto/README.md) | SHA-256 and the binary hash shared with `bzpermctl`. |
| [`display`](kernel/src/display/README.md) | Boot framebuffer description handed to `bzdisplayd`. |
| [`limine`](kernel/src/limine/README.md) | Limine boot protocol structures. |

## Layer 3: userspace libraries

[BSL, the Bazzulto Standard Library](userspace/libraries/bsl/README.md) is the Rust library every native program links: `Bazzulto.System` (raw syscalls, process start-up), `Bazzulto.IO`, `Bazzulto.Concurrency` and `Bazzulto.Display`.
[`libbsl`](userspace/libraries/libbsl/README.md) builds `libbsl.so.1`, a C ABI over the same services.
[`libc`](userspace/libraries/libc/README.md) holds the `musl` submodule (never edited) and `patches/musl/`, an overlay that `make musl-patch` copies onto it so musl uses Bazzulto syscall numbers.

## Layer 4: system services

The kernel starts exactly one program, [`bzinit`](userspace/system/bzinit/README.md), as PID 1.
`bzinit` reads the service files in [`userspace/config/services/`](userspace/config/services/) (installed at `/system/config/services`) and starts the rest:
[`bzdisplayd`](userspace/system/bzdisplayd/README.md) draws the terminal on the framebuffer (16, 256 and true colors, stderr in red, scrollback), and
[`permissiond`](userspace/system/permissiond/README.md) answers Binary Permission Model prompts.
[`bzctl`](userspace/system/bzctl/README.md) shows, starts, stops and restarts services and prints their logs, and [`bzpermctl`](userspace/system/bzpermctl/README.md) manages permission policy records.

## Layer 5: programs

[`sh`](userspace/programs/sh/README.md) is the POSIX shell with job control; `bzinit` starts it as the `shell` service.
[`coreutils`](userspace/programs/coreutils/README.md) provides the standard commands (`ls`, `cat`, ...).
[`edit`](userspace/programs/edit/README.md) is a full-screen text editor.
[`accounts`](userspace/programs/accounts/README.md) provides `passwd` (setuid root), `useradd` and `groups`.
`sh-tests`, `coreutils-tests`, `accounts-tests` and `bzdisplayd-tests` are host-side unit tests for `sh`, `coreutils`, `accounts` and the pure parts of `bzdisplayd`.

## Layer 6: build and test tooling

The root [`Makefile`](Makefile) builds the kernel, userspace, musl and the disk images; `make test` runs the hardware boundary check, the host unit tests (the ACPI and devicetree readers included) and the QEMU regression suite on the reference configuration (ACPI, PCIe-only virtio devices), then the boot subset on the other QEMU configurations (`make test-matrix`: EL2, four CPUs, GICv3 with an ITS, GICv3 with GICv2m, no framebuffer, forced non-coherent DMA, and the devicetree path with virtio-mmio and with PCIe; each proves an MSI and an MSI-X reach the CPU) and the boot log of ACPI machines without a data disk, which ends at the storage refusal.
[`tests/`](tests/README.md) holds C test programs (`libc/`, `dynlink/`) and `run_qemu.py`, which boots QEMU headless, types commands and reads the serial log.
[`tools/`](tools/README.md) holds the host tools that build the disk images: `mkfs_btrfs` (root and home disks) and `mkfatimg` (FAT32 images, ISO EFI image).

## How to read this codebase

A suggested order for a newcomer. Each step builds on the one before.

1. [Boot to shell walkthrough](docs/explanation/walkthroughs/boot-to-shell.md): the whole path once, end to end.
2. [`kernel/src/main.rs`](kernel/src/main.rs) `kernel_main`: the same path in code.
3. [`arch`](kernel/src/arch/README.md): how an exception or a syscall enters the kernel (`vectors.S`, `ExceptionFrame`).
4. [`memory`](kernel/src/memory/README.md): page tables, then page faults.
5. [`process`](kernel/src/process/README.md) and [`scheduler`](kernel/src/scheduler/README.md): what a process is and how the CPU switches between them.
6. [`systemcalls`](kernel/src/systemcalls/README.md) and [`vdso`](kernel/src/vdso/README.md): how userspace asks the kernel for work.
7. [`loader`](kernel/src/loader/README.md): how an ELF file becomes a running process.
8. [`fs`](kernel/src/fs/README.md): the VFS, then one filesystem (Btrfs is the root).
9. [`bzinit`](userspace/system/bzinit/README.md), then [`sh`](userspace/programs/sh/README.md): the first programs that run.
10. [`permission`](kernel/src/permission/README.md) and [`permissiond`](userspace/system/permissiond/README.md): the Binary Permission Model.

More walkthroughs live in [`docs/explanation/walkthroughs/`](docs/explanation/walkthroughs/).
Specifications live in [`docs/specs/`](docs/specs/README.md), proposals in [`docs/rfcs/`](docs/rfcs/README.md), decisions in [`docs/decisions/`](docs/decisions/README.md), and technical debt in [`docs/debt/`](docs/debt/README.md).
[`docs/README.md`](docs/README.md) explains every kind of document and where it lives.
