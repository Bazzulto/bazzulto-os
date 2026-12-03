# What happens from power-on to the shell prompt

This walkthrough starts when `make run` launches QEMU and ends when the shell draws `$ ` on the screen.
On the way, the firmware loads the bootloader, the bootloader loads the kernel, the kernel sets up memory, interrupts and filesystems, and then starts one user program: `bzinit`, process 1 (PID 1).
`bzinit` starts the display server, the permission daemon and the shell.

The kernel half is one function: [`kernel/src/main.rs`](../../../kernel/src/main.rs) `kernel_main`.
Read it side by side with steps 4 to 14.
The userspace half starts at [`userspace/system/bzinit/src/main.rs`](../../../userspace/system/bzinit/src/main.rs) `main`.
Terms such as EL1, HHDM or vDSO are defined in the [glossary](../../glossary.md).

```mermaid
sequenceDiagram
    participant QEMU as QEMU virt + edk2
    participant Limine as Limine (BOOTAA64.EFI)
    participant Start as start.S _start
    participant Main as kernel_main
    participant Sched as scheduler
    participant Init as bzinit (PID 1)
    participant Disp as bzdisplayd
    participant Perm as permissiond
    participant Sh as sh

    QEMU->>Limine: run EFI/BOOT/BOOTAA64.EFI from the ESP
    Limine->>Limine: read limine.conf, load bazzulto.elf, fill .limine_requests
    Limine->>Start: jump at EL1, MMU on, IRQs masked
    Start->>Main: bl kernel_main
    Main->>Main: UART, console, memory_init, hal::platform::init
    Main->>Main: scheduler_init, virtio, vfs_init, mount Btrfs root
    Main->>Sched: spawn_from_vfs("/system/bin/bzinit")
    Main->>Sched: schedule_next() loop
    Sched->>Init: process_entry_trampoline_el0, eret to EL0
    Init->>Init: disk-mounts, hostname, load *.service, topological_order
    Init->>Disp: spawn (stdin = display pipe)
    Init->>Perm: spawn (stdout = display pipe)
    Init->>Sh: fork, setuid(1000), exec /system/bin/sh
    Sh->>Disp: write "$ " to fd 2 (the display pipe)
    Disp->>Disp: draw "$ " on the framebuffer
```

## Step 1: QEMU and the UEFI firmware

Where: [`Makefile`](../../../Makefile) `QEMU_COMMON` and `QEMU_BOOT_ESP`.

What happens:
QEMU emulates the `virt` board with a Cortex-A72 CPU and 2 GiB of RAM, with `acpi=off`, so the firmware describes the machine with a devicetree (step 4b). Without `acpi=off` the firmware gives ACPI tables instead and the kernel reads those; `make test-matrix` boots that way too, but QEMU then describes its virtio-mmio disks only in AML, so that boot stops at step 11 until virtio-pci (release 1.1 phase P6).
`-bios` loads edk2, an open-source UEFI firmware (`edk2-aarch64-code.fd`).
`-device ramfb` gives the firmware a simple framebuffer, which later becomes the kernel's screen.
Three virtio block devices are attached: `disk.img` (the Btrfs root, label `BAZZULTO`), `disk2.img` (Btrfs, label `BZZUTHOME`) and the `esp/` directory, which QEMU exposes as a FAT disk (`fat:rw:esp`).
edk2 scans the disks, finds the EFI System Partition (ESP) and runs its default loader, `esp/EFI/BOOT/BOOTAA64.EFI`, which is Limine.

Why it is done this way: booting through real UEFI firmware and a real bootloader keeps the boot assumptions the same as on hardware, unlike QEMU's `-kernel` shortcut.
The disk order does not matter: the kernel finds the root volume by its Btrfs label (step 11).

Note: the default run starts one CPU (`QEMU_SMP=1`); `make test-matrix` also boots with four CPUs, at EL2, with a GICv3, without a framebuffer, and from ACPI (see [`tests/README.md`](../../../tests/README.md)).

## Step 2: Limine loads the kernel

Where: [`esp/limine.conf`](../../../esp/limine.conf); request structures in [`kernel/src/main.rs`](../../../kernel/src/main.rs) (`BASE_REVISION`, `FRAMEBUFFER_REQUEST`, `HHDM_REQUEST`, `MEMMAP_REQUEST`, `KERNEL_ADDRESS_REQUEST`, `BOOTLOADER_INFO_REQUEST`, `DEVICE_TREE_BLOB_REQUEST`, `RSDP_REQUEST`, `DATE_AT_BOOT_REQUEST`, `KERNEL_FILE_REQUEST`) and their types in [`kernel/src/limine/mod.rs`](../../../kernel/src/limine/mod.rs).

What happens:
Limine reads `limine.conf`.
The single entry, `/Bazzulto OS`, uses the Limine protocol and loads `boot():/bazzulto.elf`, with no resolution of its own (the firmware's mode is kept) and the command line `root=UUID=BA27-0001`.
Limine then scans the kernel's `.limine_requests` section for request structures.
Each request has a fixed ID; Limine writes a pointer to its answer into the request's `response` field.
Finally Limine jumps to the ELF entry point, `_start`.

The kernel asks for Limine base revision 6 (`BASE_REVISION`, Limine 12.11.3 in `esp/EFI/BOOT/BOOTAA64.EFI`), which fixes the machine state at entry (Limine PROTOCOL.md "Machine State at Entry", aarch64).
At that moment the CPU is at Exception Level 1 (EL1, kernel privilege), or at EL2 with the Virtualization Host Extensions on when the firmware itself ran at EL2 and the CPU has FEAT_VHE; the MMU is on with Limine's own page tables, all interrupts are masked, and FP/SIMD instructions trap (`CPACR_EL1` = 0).
The RAM-like regions of the memory map (usable, bootloader and ACPI data, the kernel, the framebuffer) are mapped at a fixed offset, the Higher Half Direct Map (HHDM); device registers are not.

Why it is done this way: the kernel declares what it needs as data (requests) instead of parsing firmware tables itself.
The requests are `static mut` because Limine writes into them before the kernel runs.

## Step 3: `_start` sets up a stack

Where: [`kernel/src/arch/arm64/boot/start.S`](../../../kernel/src/arch/arm64/boot/start.S) `_start`.

What happens:
`msr spsel, #1` selects `SP_EL1` (`SP_EL2` at EL2) as the stack pointer, because exception entry always uses the current level's own (ARM ARM DDI 0487 §D1.8.2).
Then it sets `CPACR_EL1.FPEN` so FP and SIMD instructions no longer trap; Rust code may use them anywhere, so this must come before the first Rust instruction. At EL2 the same name reaches `CPTR_EL2` (VHE register redirection).
`_start` points `sp` at `stack_top`, a 64 KiB stack in `.bss`.
It fills the stack with the pattern `0x5afe5afe5afe5afe` so that `/proc/kstack` can later measure the deepest use.
It clears the frame pointer `x29` so stack traces stop here, and calls `kernel_main`.

Why it is done this way: the stack is 64 KiB because 16 KiB overflowed during Btrfs mount.
A guard page, `boot_stack_guard`, sits below the stack and stays unmapped (step 5), so an overflow faults instead of corrupting `.bss`.

## Step 4: Phase 1, early output

Where: [`kernel/src/main.rs`](../../../kernel/src/main.rs) `kernel_main` ("Step 0" to "Step 6"); [`kernel/src/drivers/uart.rs`](../../../kernel/src/drivers/uart.rs) `early_init`; [`kernel/src/drivers/console.rs`](../../../kernel/src/drivers/console.rs) `init`; [`kernel/src/display/mod.rs`](../../../kernel/src/display/mod.rs) `store`.

What happens:
`kernel_main` reads the HHDM offset first, because every access to physical memory goes through it.
It checks that Limine honoured base revision 6 (the third word of `BASE_REVISION` is 0) and otherwise stops with `[platform] refused: bootloader does not support Limine base revision 6`.
The serial port is not usable yet: the HHDM does not map device registers, so the UART starts only after step 5 has mapped them.
If Limine found a framebuffer in the RGB, 32 bits per pixel format, `console::init` records it for the panic and refusal screens, so fatal errors show on screen too; nothing else in the kernel draws there. Without one (or in another format) the machine boots with the UART as its only console, and the reason is printed once the UART is up (`[display] ...`).
`display::store` saves the framebuffer geometry for `sys_framebuffer_map`, which `bzdisplayd` calls in step 17.
The kernel prints the bootloader name, the HHDM offset, the usable memory and its own load address.

## Step 4b: Phase 1b, which machine is this?

Where: `kernel_main` ("Phase 1b"); [`kernel/src/platform/mod.rs`](../../../kernel/src/platform/mod.rs) `discover`; [`kernel/src/firmware/acpi/`](../../../kernel/src/firmware/acpi/README.md) and [`kernel/src/firmware/devicetree/`](../../../kernel/src/firmware/devicetree/README.md).

What happens:
`kernel_main` passes `discover` what Limine gave: the ACPI RSDP if there is one, the devicetree blob if there is one, and the memory map.
ACPI comes first ([baseline §1](../../specs/arm-platform-baseline.md#1-discovery-where-every-value-comes-from)), and the two are never mixed.
With an RSDP, `acpi::machine::describe` follows the RSDP to the XSDT, checks every checksum, and reads the FADT (PSCI and its conduit), the MADT (CPUs, the GIC and its redistributors), the GTDT (timer interrupts) and the SPCR (console UART); it reads the tables through the HHDM, and only inside the ACPI regions of the memory map.
Without one, `Fdt::from_address` checks the blob and `machine::describe` reads the CPUs, the GIC, the timer interrupts, the console UART (`/chosen` `stdout-path`), PSCI, an optional PL031 and every `virtio,mmio` node.
Both produce the same values (`firmware/description.rs`), kept as one `Machine`.
`discover` refuses the machine, with a `[platform] refused: ...`, `[acpi] refused: ...` or `[dt] refused: ...` line on the framebuffer, if a table or the blob is broken, the boot CPU is not listed, there is no GIC, the timer the kernel needs has no interrupt, or `CNTFRQ_EL0` is 0.

Why it is done this way: nothing in the kernel knows a machine. And it must happen before step 5: Limine maps no device registers, so `memory_init` can map only the ones the description names.

## Step 5: Phase 2, memory

Where: [`kernel/src/memory/mod.rs`](../../../kernel/src/memory/mod.rs) `memory_init`; `PageTable::activate` in [`kernel/src/memory/virtual_memory.rs`](../../../kernel/src/memory/virtual_memory.rs).

What happens:
`memory_init` builds the kernel's own memory setup in four steps.

1. `PhysicalAllocator::init` takes the usable regions of the Limine memory map.
2. A new `PageTable` maps the kernel image: `.text` executable (`PAGE_FLAGS_KERNEL_CODE`), the rest not executable (`PAGE_FLAGS_KERNEL_DATA`), and leaves `boot_stack_guard` unmapped. It maps the HHDM as Limine base revision 6 does (RAM-like regions write-back, the framebuffer with its own type, reserved memory not at all; 2 MiB blocks where aligned), plus every device register range the machine description names (`hal::platform::for_each_device_region`: the GIC, the console UART, the virtio-mmio windows), which are not in the Limine memory map.
After `memory_init`, `hal::uart::init` points the UART driver at the `stdout-path` UART, and the first serial line goes out.
3. `PageTable::activate` writes MAIR_EL1 (Attr0 write-back, Attr1 the framebuffer's type that Limine left there, Attr2 Device-nGnRE), TCR_EL1 and TTBR1_EL1, then flushes the TLB. From here on the kernel runs on its own page table. TTBR0 walks (user space) stay disabled (`EPD0 = 1`).
4. `KernelHeap::init` creates the heap one guard page above the kernel image. After this, `alloc` types (`Box`, `Vec`) work.

Why it is done this way: the kernel cannot rely on Limine's tables, because it needs its own permissions (code not writable, data not executable) and its own allocator to own the table pages.

## Step 6: Phase 3, interrupts and timer

Where: [`kernel/src/hal/platform.rs`](../../../kernel/src/hal/platform.rs) `init`, which forwards to [`kernel/src/platform/mod.rs`](../../../kernel/src/platform/mod.rs) `init`; [`kernel/src/arch/arm64/gic/mod.rs`](../../../kernel/src/arch/arm64/gic/mod.rs) `init`; [`kernel/src/arch/arm64/timer.rs`](../../../kernel/src/arch/arm64/timer.rs) `init`; [`kernel/src/arch/arm64/exceptions/mod.rs`](../../../kernel/src/arch/arm64/exceptions/mod.rs) `exceptions_init`.

```mermaid
sequenceDiagram
    participant Main as kernel_main
    participant P as platform::init
    participant G as gic::init
    participant T as timer::init
    participant S as psci::version
    participant V as virtio::register
    participant E as exceptions_init
    Main->>Main: per_cpu_init(0), the boot CPU's TPIDR_EL1
    Main->>P: hal::platform::init(hhdm_offset, Limine boot time)
    P->>G: the GIC the firmware described (v2, or v3 with this PE's redistributor)
    P->>T: enable the timer INTID from the GTDT or devicetree, arm CNTV (EL1) or CNTHP (EL2)
    P->>S: first PSCI call, through the described conduit
    P->>P: boot time to hal::clock, UART receive interrupt
    P->>V: probe every virtio,mmio window (devicetree only)
    P->>E: VBAR_EL1 = exception_vectors, unmask IRQs
```

What happens:
`platform::init` works only from the machine description that step 4b (`discover`) read from the ACPI tables or the devicetree; it first logs it (`Machine (ACPI, ...)` or `Machine (devicetree)`, then the GIC, timer, console and PSCI lines).
It brings up the Generic Interrupt Controller (GIC) the firmware names: a GICv2 at its distributor and CPU interface, or a GICv3, whose redistributor for this CPU it finds by matching `GICR_TYPER` against `MPIDR_EL1` (in the MADT's GICR ranges, at each GICC's GICR address, or in the devicetree's regions).
It registers the timer's handler (`hal::irq::set_handler`) for the timer interrupt the firmware gives and enables it with its trigger, then `timer::init` arms the EL1 virtual timer, or the EL2 physical timer when the kernel runs at EL2.
It asks the firmware's PSCI its version (the first PSCI call, through the FADT's or `/psci`'s conduit).
The wall-clock time at boot comes from Limine's "Date at Boot" (the firmware read the RTC); `hal::clock::set_boot_time` keeps it and copies it into the vDSO data page (`vdso_set_boot_rtc_seconds`) so `clock_gettime` can run in user space without a syscall.
It registers the console UART's receive handler for the INTID the firmware gives and enables that interrupt, and probes every `virtio,mmio` window of the devicetree so the disk and keyboard can be found in step 9 (under ACPI there are none: QEMU lists them only in AML, which Bazzulto does not interpret).
From now on every interrupt goes through `hal::irq::dispatch`, which calls the handler registered for its INTID.
Last, `exceptions_init` writes the vector table address to VBAR_EL1 and clears the IRQ mask (`msr daifclr, #2`).

Before `hal::platform::init`, `kernel_main` calls `per_cpu_init(0)` for the boot CPU: the timer interrupt handler reaches the scheduler, which reads the per-CPU block through `TPIDR_EL1` (`smp::current_cpu`).

Why it is done this way: the vector table must be installed before IRQs are unmasked, so that the first timer interrupt has a handler, and the per-CPU block must be set before that, so that the handler finds it. It used to be set in Phase 3.5, after IRQs were unmasked: on a slow host the first tick came in between and the kernel panicked ("TPIDR_EL1 is zero").

## Step 7: secondary cores stay off

Where: `kernel_main`, the comment after phase 3; [`kernel/src/smp/mod.rs`](../../../kernel/src/smp/mod.rs).

What happens: nothing. Only the boot CPU runs. The other cores stay powered off exactly as the firmware handed them over (Arm BBR DEN0044 §5): the kernel makes no Limine MP request, because that request starts every core and leaves it spinning in bootloader memory.

Why it is done this way: release 1.1 runs one CPU ([docs/releases/1.1.md](../../releases/1.1.md), decision D10). The Limine MP path used Limine's `processor_id`, an ACPI Processor UID that is always 0 without ACPI, as the per-CPU index, so with more than one core the boot panicked. Starting cores belongs to the SMP milestone (roadmap v1.3), which will use PSCI `CPU_ON` only ([baseline §9](../../specs/arm-platform-baseline.md#9-power-reset-and-cpu-bring-up)).

## Step 8: Phase 4a, scheduler

Where: [`kernel/src/scheduler/mod.rs`](../../../kernel/src/scheduler/mod.rs) `scheduler_init`, `Scheduler::init`.

What happens:
`scheduler_init` constructs the global `Scheduler` and creates the idle process, `Pid::IDLE` (index 0).
Every CPU starts "running" the idle process.
The idle process has no user address space; when nothing else is ready, the CPU waits in `WFI` (`scheduler::idle_wait_for_interrupt`) and then takes the pending interrupt.

## Step 9: Phase 4b, virtio devices

Where: [`kernel/src/hal/disk.rs`](../../../kernel/src/hal/disk.rs) `init`; [`kernel/src/hal/keyboard.rs`](../../../kernel/src/hal/keyboard.rs) `init`.

What happens:
`hal::disk::init` sets up a block device for each virtio-blk device that step 6 found.
`hal::keyboard::init` sets up the virtio keyboard.
Key presses later reach the terminal driver ([`kernel/src/drivers/tty.rs`](../../../kernel/src/drivers/tty.rs) `tty_receive_char`), which is what the shell reads in step 19.

## Step 10: Phase 4c, the VFS

Where: [`kernel/src/fs/mount.rs`](../../../kernel/src/fs/mount.rs) `vfs_init`.

What happens:
The virtual file system (VFS) starts with a tmpfs (in-memory filesystem) at `/` holding `tmp`, `mnt`, `bin` and `etc`.
`devfs` is mounted at `/dev`, `procfs` at `/proc`, and a second tmpfs at `/run` for runtime sockets (bzinit's control socket), empty at every boot.
The random device is seeded from the CPU counter `CNTPCT_EL0`.

Why it is done this way: `/dev` and `/proc` are separate mounts so they survive when the disk replaces the tmpfs at `/` in the next step.

## Step 11: Phase 4d, mount the root disk

Where: `kernel_main` ("4d"); `cmdline_get_value` in the same file; [`kernel/src/fs/partition.rs`](../../../kernel/src/fs/partition.rs) `enumerate_partitions`; [`kernel/src/fs/btrfs/mod.rs`](../../../kernel/src/fs/btrfs/mod.rs) `btrfs_probe`, `btrfs_mount`, `btrfs_label`; `vfs_mount` in [`kernel/src/fs/mount.rs`](../../../kernel/src/fs/mount.rs).

```mermaid
flowchart TD
    A["for each partition (enumerate_partitions)"] --> B{"btrfs_probe?"}
    B -- yes --> C["btrfs_mount, btrfs_label"]
    C --> D{"label matches root=, or is BAZZULTO?"}
    D -- yes --> E["vfs_mount('/', ..., 'btrfs')"]
    D -- no --> F["defer (second pass)"]
    B -- no --> G{"BAFS or FAT32?"}
    G -- "FAT32, no root yet" --> H["vfs_mount('/', ..., 'fat32')"]
    G -- otherwise --> I["mount BAFS under /mnt, or leave FAT32 to bzinit"]
    F --> J["second pass: first non-root Btrfs at /home/user"]
```

What happens:
The kernel reads `root=` from the command line that Limine passed (`KERNEL_FILE_REQUEST`).
It lists the partitions of every disk and probes each one.
A Btrfs partition becomes `/` when its label matches `root=`; when `root=` is a `UUID=` value or absent, the label must be `BAZZULTO`.
With the shipped `limine.conf` (`root=UUID=BA27-0001`), that fallback is what selects `disk.img`.
A second pass mounts the first other Btrfs volume (`disk2.img`, `BZZUTHOME`) at `/home/user`.
FAT32 partitions that are not root, such as the ESP, are left for `bzinit`.
When no partition becomes `/` (no disk, or none with the volume), the kernel stops with `[storage] refused: no disk with a Btrfs volume labelled BAZZULTO on a supported controller` ([baseline §11](../../specs/arm-platform-baseline.md#11-storage)) on the UART and the screen; under ACPI on QEMU this is where the boot ends.

Why it is done this way: Btrfs is the root filesystem from v1.0 on; FAT32 root support is kept for older disk images (`make disk-fat32`).

## Step 12: Phase 4e, create PID 1

Where: `kernel_main` ("4e. Spawn bzinit"); [`kernel/src/fs/mount.rs`](../../../kernel/src/fs/mount.rs) `vfs_mark_kernel_exec_only`; [`kernel/src/loader/mod.rs`](../../../kernel/src/loader/mod.rs) `spawn_from_vfs`, `load_elf`; [`kernel/src/vdso/mod.rs`](../../../kernel/src/vdso/mod.rs) `vdso_map_into_process`.

```mermaid
sequenceDiagram
    participant Main as kernel_main
    participant L as spawn_from_vfs
    participant S as Scheduler
    participant E as load_elf
    Main->>Main: vfs_mark_kernel_exec_only("/system/bin/bzinit")
    Main->>L: spawn_from_vfs(sched, "/system/bin/bzinit")
    L->>L: vfs_resolve + read_at (whole ELF into a Vec)
    L->>S: create_process(parent = idle)
    L->>E: load_elf(argv = ["/system/bin/bzinit"])
    E-->>L: page table, entry point, stack (vDSO mapped)
    L->>L: write ExceptionFrame at top of kernel stack
    L->>S: make_ready(pid)
    Main->>S: set_init_pid, CAP_ALL, uid/gid 0, cwd "/"
```

What happens:
First, `vfs_mark_kernel_exec_only` flags `/system/bin/bzinit` so no user process can ever exec it again (see [Binary Permission Model](../../specs/binary-permission-model.md)).
`spawn_from_vfs` reads the whole ELF file from the Btrfs root and asks the scheduler for a new process (`create_process`).
`load_elf` builds a new user address space: it maps the `PT_LOAD` segments, loads a dynamic linker if the file has a `PT_INTERP` header, writes `argc`, `argv`, `envp` and the auxiliary vector onto the user stack, and maps the vDSO code page and data page.
`spawn_from_vfs` then writes an `ExceptionFrame` at the top of the new process's kernel stack: `elr` is the ELF entry point, `spsr` is 0 (return to EL0), `x0`/`x1` are `argc`/`argv`, and `sp` is the user stack.
It sets the saved link register to `process_entry_trampoline_el0` and calls `make_ready`.
Back in `kernel_main`, `set_init_pid` records PID 1 so orphans are re-parented to it, and the process receives every capability (`CAP_ALL`) and user and group ID 0.

Why it is done this way: a new process looks exactly like one that was interrupted in user mode, so the normal "return from exception" path can start it.
`argv[0]` is always set, because musl's dynamic linker reads it very early.

## Step 13: Phase 4e (second), enable user address spaces

Where: [`kernel/src/memory/virtual_memory.rs`](../../../kernel/src/memory/virtual_memory.rs) `PageTable::enable_user_space`.

What happens:
`enable_user_space` rewrites TCR_EL1 without the `EPD0` bit, so the MMU walks TTBR0_EL1, the table that holds user addresses (ARM ARM DDI 0487 §D17.2.131).
This must happen before the first return to EL0.

## Step 14: hand off to the scheduler

Where: `kernel_main` ("4f"); [`kernel/src/scheduler/mod.rs`](../../../kernel/src/scheduler/mod.rs) `schedule_next`, `Scheduler::schedule_on_core`; [`kernel/src/process/context_switch.S`](../../../kernel/src/process/context_switch.S) `context_switch`, `process_entry_trampoline_el0`.

What happens:
`kernel_main` never returns.
It loops on `schedule_next()`, `fs::btrfs::commit_due_volumes()` and `scheduler::idle_wait_for_interrupt()`.
`schedule_on_core` picks `bzinit`, the only ready process, and calls `context_switch`.
`context_switch` restores the saved registers of `bzinit` and returns to its saved link register, which is `process_entry_trampoline_el0`.
The trampoline loads ELR_EL1, SPSR_EL1, SP_EL0 and `x0`-`x30` from the `ExceptionFrame` built in step 12 and executes `eret`.
The CPU drops to EL0 and starts `bzinit` at its `_start`.

From here on, the timer interrupt from step 6 preempts processes, and every syscall enters through the vector table (`vectors.S`) and `systemcalls::dispatch`.

## Step 15: bzinit starts

Where: [`userspace/system/bzinit/src/main.rs`](../../../userspace/system/bzinit/src/main.rs) `_start`, `main`, `process_disk_mounts`, `load_service_files`; [`userspace/system/bzinit/src/dependency.rs`](../../../userspace/system/bzinit/src/dependency.rs) `topological_order`; [`userspace/system/bzinit/src/supervisor.rs`](../../../userspace/system/bzinit/src/supervisor.rs) `DisplayPipe::create`, `boot_services`.

What happens:
`_start` calls `bazzulto_system::init_with_args_envp` (BSL start-up) and then `main`.
`bzinit` inherits file descriptors 0, 1 and 2 pointing at the kernel terminal (`FileDescriptorTable::new_with_tty` in [`kernel/src/fs/vfs.rs`](../../../kernel/src/fs/vfs.rs)).
It then:

1. mounts the extra disks listed in `/system/config/disk-mounts` (none by default: the kernel already mounted `/home/user`);
2. sets the host name from `/system/config/hostname`;
3. checks the POSIX compatibility translation targets (`compat::validate_compat_targets`);
4. parses every `/system/config/services/*.service` file into a `ServiceDefinition`;
5. orders the services with Kahn's topological sort over their `after` lists;
6. creates the two display pipes (`DisplayPipe::create`), one for stdout and one for stderr, whose read ends will feed `bzdisplayd` (fd 0 and fd 3) and whose write ends will collect the other services' output;
7. starts the services in order (`boot_services`).

The three shipped service files, from [`userspace/config/services/`](../../../userspace/config/services/):

| Service | Binary | `after` | Special keys |
|---|---|---|---|
| `bzdisplayd` | `/system/bin/bzdisplayd` | none | `is_display_server = "true"`, `capabilities = ["display"]` |
| `permissiond` | `/system/bin/permissiond` | none | `display_output = "true"`, `capabilities = ["setcap"]` |
| `shell` | `/system/bin/sh` | `bzdisplayd` | `display_output = "true"`, `user = "user"` |

`bzdisplayd` and `permissiond` have no dependency, so they start first, in the order the directory listing returns them.
`shell` starts after `bzdisplayd`.

Limitation: `after` orders the start, not readiness. `bzinit` does not wait for `bzdisplayd` to map the framebuffer before it starts the shell; the pipe buffers the shell's output until `bzdisplayd` reads it.

## Step 16: how a service is started

Where: [`userspace/system/bzinit/src/supervisor.rs`](../../../userspace/system/bzinit/src/supervisor.rs) `spawn_with_binary`, `spawn_process`; kernel side [`kernel/src/systemcalls/process.rs`](../../../kernel/src/systemcalls/process.rs) `sys_spawn`.

What happens:
`spawn_with_binary` temporarily rewires `bzinit`'s own descriptors so the child inherits the right ones.
For the display server it puts the pipe's read end on fd 0.
For a service with `display_output` it puts the pipe's write end on fd 1 and fd 2.
After the child starts, `bzinit` restores its own descriptors.

`spawn_process` then picks one of two paths:

- No `user` key: `raw_spawn_with_capabilities` calls the `spawn` syscall (`sys_spawn`), which loads the binary and gives the child the capability mask from the service file. The child keeps uid 0.
- With `user`: `bzinit` looks the name up in `/system/config/passwd`, then calls `fork`. The child closes fds 3 to 63, calls `setgid` and `setuid`, and calls `exec` with `PATH=/system/bin`, `HOME=/home/user` and `LD_LIBRARY_PATH=/system/lib`.

Why it is done this way: closing fds 3 to 63 stops the shell from holding extra copies of the display pipe; otherwise a closed copy in a grandchild could make `bzdisplayd` see end-of-file.

## Step 17: bzdisplayd takes the screen

Where: [`userspace/system/bzdisplayd/src/main.rs`](../../../userspace/system/bzdisplayd/src/main.rs) `main`, `publish_window_size`, `render_loop`; [`userspace/system/bzdisplayd/src/framebuffer.rs`](../../../userspace/system/bzdisplayd/src/framebuffer.rs) `FramebufferSurface::open`; kernel side `sys_framebuffer_map` in [`kernel/src/systemcalls/threads.rs`](../../../kernel/src/systemcalls/threads.rs).

What happens:
`FramebufferSurface::open` calls `sys_framebuffer_map`, which maps the boot framebuffer saved in step 4 into `bzdisplayd`'s address space.
`bzdisplayd` loads the JetBrainsMono font, clears the screen, reports its text grid size to the terminal with `TIOCSWINSZ` on `/dev/tty`, and registers its stdout pipe as the terminal's display output (`BZ_TIOCSDISPLAYPIPE`): from then on the kernel puts what programs write to `/dev/tty` and the echo of typed keys into that pipe.
`render_loop` makes fd 0 and fd 3 non-blocking and loops: it reads bytes from the two display pipes in the order they were written, decodes UTF-8 and a small set of ANSI escape sequences (colors included; stderr text is red by default) into its grid of cells, and then paints the cells that changed.
It also collects the Shift-PgUp / Shift-PgDn keys from the terminal and moves the view through the scrollback.
When no data arrives, it blinks the cursor.

If no font is found, it stays resident without drawing (`render_loop_no_font`).
If the machine has no framebuffer, or one in a format it cannot draw, it prints why and exits with status 69 (`EX_UNAVAILABLE`); `bzinit` then marks it `failed` instead of restarting it, and the console is the UART alone.

## Step 18: permissiond registers

Where: [`userspace/system/permissiond/src/main.rs`](../../../userspace/system/permissiond/src/main.rs) `_start`; kernel side [`kernel/src/systemcalls/bpm.rs`](../../../kernel/src/systemcalls/bpm.rs) `sys_register_permissiond`, `sys_bpm_read_request`, `sys_bpm_respond`.

What happens:
`permissiond` registers itself with the kernel as the Binary Permission Model (BPM) daemon (`raw_bpm_register`).
It then loops: it reads one permission request, decides from the stored policy or by asking the user, and answers.
When no request is pending it yields the CPU.
It plays no further part in reaching the prompt, but it must be running before the user starts a program outside `/system/bin`.

## Step 19: the shell prints its prompt

Where: [`userspace/programs/sh/src/main.rs`](../../../userspace/programs/sh/src/main.rs) `_start`, `ShellState::init`, `shell_main`; kernel side [`kernel/src/systemcalls/io.rs`](../../../kernel/src/systemcalls/io.rs) `sys_write`.

```mermaid
sequenceDiagram
    participant Sh as sh shell_main
    participant K as sys_write
    participant UART as PL011 serial
    participant Pipe as display pipe
    participant D as bzdisplayd render_loop
    Sh->>Sh: setpgid(0,0), tcsetpgrp(0, shell_pid)
    Sh->>K: write(1, "Bazzulto sh\r\n")
    Sh->>K: write(2, "$ ")
    K->>UART: "[stderr] $ " (debug mirror)
    K->>Pipe: append "$ "
    D->>Pipe: read
    D->>D: draw "$ " and the cursor
```

What happens:
`_start` sets up BSL, then `ShellState::init` imports the environment and sets `PS1` to `$ ` if it is not already set.
With no arguments, the shell is interactive and `shell_main` runs.
It writes the banner `Bazzulto sh` to stdout.
It sets up job control: it ignores SIGTSTP, SIGTTIN and SIGTTOU, puts itself in its own process group (`setpgid(0, 0)`), and makes that group the terminal's foreground group (`tcsetpgrp` on fd 0).
Then it enters its loop and writes the prompt `$ ` to stderr (fd 2), after `ESC[39m` so that bzdisplayd draws it white rather than in the red it uses for stderr.

fd 1 and fd 2 are the stdout and stderr display pipes (step 16), so `bzdisplayd` draws the banner and the prompt.
fd 0 is still the kernel terminal, so keystrokes come from the virtio keyboard.
The terminal echoes typed characters into the stdout display pipe that `bzdisplayd` registered (step above), so they appear through `bzdisplayd`.

`sys_write` also mirrors every write to fd 1 or fd 2 onto the serial port as `[stdout]` and `[stderr]` lines.
`tests/run_qemu.py` waits for that `[stderr] $ ` line to know the system has booted.

## Step 20: bzinit supervises

Where: [`userspace/system/bzinit/src/main.rs`](../../../userspace/system/bzinit/src/main.rs) `main` (main loop); [`userspace/system/bzinit/src/supervisor.rs`](../../../userspace/system/bzinit/src/supervisor.rs) `reap_children`, `run_due_timers`, `write_state`; [`userspace/system/bzinit/src/control.rs`](../../../userspace/system/bzinit/src/control.rs) `start_control_socket`.

What happens:
`bzinit` writes `/data/logs/services.state`, opens its control socket `/run/bzinit.sock` (for `bzctl start`, `stop` and `restart`; `/run` is the tmpfs the kernel mounted in `vfs_init`) and a child-exit pipe that its SIGCHLD handler writes to, and loops: reap exited children without blocking, start the services whose restart delay has passed, then sleep in `poll` on the pipe, the socket and one output pipe per running service (kept for up to 30 s after a service exits, for children that still write to it) until the next deadline, or with no time limit when none is due. A service's stdout and stderr reach `/data/logs/<service>.log` through that output pipe: `bzinit` reads it and appends to the file, rotating it when it would pass `log_max_bytes`.
When a service exits, `handle_child_exit` applies its `restart` policy; all three shipped services use `always`, so typing `exit` in the shell brings a new shell after 1 s. A service that keeps dying within 10 s of its start waits 1, 2, 4, 8 s between attempts and is marked `failed` at the fifth exit ([bzinit README](../../../userspace/system/bzinit/README.md#the-life-of-a-service)).

## Where to go next

- [ARCHITECTURE.md](../../../ARCHITECTURE.md): the map of all subsystems.
- [Glossary](../../glossary.md).
- Planned walkthroughs (not written yet): a syscall from `write()` to the UART, a page fault and copy-on-write, `fork` + `exec`, a timer tick and context switch, signal delivery, opening a file on Btrfs, the Binary Permission Model prompt.
- READMEs for the code in this walkthrough: [`arch`](../../../kernel/src/arch/README.md), [`memory`](../../../kernel/src/memory/README.md), [`platform`](../../../kernel/src/platform/README.md), [`smp`](../../../kernel/src/smp/README.md), [`scheduler`](../../../kernel/src/scheduler/README.md), [`fs`](../../../kernel/src/fs/README.md), [`loader`](../../../kernel/src/loader/README.md), [`bzinit`](../../../userspace/system/bzinit/README.md), [`bzdisplayd`](../../../userspace/system/bzdisplayd/README.md), [`permissiond`](../../../userspace/system/permissiond/README.md), [`sh`](../../../userspace/programs/sh/README.md).
