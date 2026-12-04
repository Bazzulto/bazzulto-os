# Glossary

Terms used across the Bazzulto code and documentation, in alphabetical order.
Each entry says what the term means here and links to where it is used.
For the overall map, see [ARCHITECTURE.md](../ARCHITECTURE.md); for the boot path, see [boot-to-shell](explanation/walkthroughs/boot-to-shell.md).

**AArch64.**
The 64-bit execution state of the ARMv8-A architecture, and the only one Bazzulto supports.
The reference is the ARM Architecture Reference Manual (ARM ARM, DDI 0487).

**AP / BSP (application processor / bootstrap processor).**
The BSP is the CPU core that runs `kernel_main`; the APs are the other cores.
In release 1.1 the APs stay powered off; starting them with PSCI `CPU_ON` is the SMP milestone (roadmap v1.3). See [`kernel/src/smp/README.md`](../kernel/src/smp/README.md).

**ASLR (address space layout randomization).**
Placing the stack, the mmap area and the dynamic linker at random offsets, so attackers cannot predict addresses.
See [`kernel/src/loader/mod.rs`](../kernel/src/loader/mod.rs) `aslr_page_offset` and `Process::new` in [`kernel/src/process/mod.rs`](../kernel/src/process/mod.rs).

**auxv (auxiliary vector).**
Key/value pairs the kernel writes on a new process's stack after `argv` and `envp`, such as `AT_BASE` (where the dynamic linker was loaded).
Written by `build_argv_on_stack` in [`kernel/src/loader/mod.rs`](../kernel/src/loader/mod.rs).

**BAFS.**
A Bazzulto filesystem developed as a git submodule in [`kernel/src/fs/bafs/`](../kernel/src/fs/bafs/README.md), with a kernel driver in [`kernel/src/fs/bafs_driver.rs`](../kernel/src/fs/bafs_driver.rs).
It is not the root filesystem; the kernel mounts BAFS partitions under `/mnt`.

**BAR (Base Address Register).**
A register in a PCI Express function's configuration space that says where the function's registers or memory sit in the address space.
Firmware assigns them; Bazzulto only reads them, and skips a function whose BAR is unassigned ([`kernel/src/drivers/pcie/config.rs`](../kernel/src/drivers/pcie/config.rs) `size_bars`).

**Binary Permission Model (BPM).**
Bazzulto's rule that a program gets access only to what it was granted: path patterns (such as `//user:/**`) and actions (such as `MountFilesystem`).
A program outside `/system/bin` triggers a prompt answered by `permissiond`.
Kernel side: [`kernel/src/permission/`](../kernel/src/permission/README.md) and [`kernel/src/systemcalls/bpm.rs`](../kernel/src/systemcalls/bpm.rs); spec: [Binary Permission Model](specs/binary-permission-model.md).

**Bazzulto Path Model.**
Bazzulto's own path syntax, such as `//dev:diska:1/` (first partition of the first disk) or `//home:user/`, used beside POSIX paths.
It appears in [`userspace/config/disk-mounts`](../userspace/config/disk-mounts) and is translated in [`kernel/src/fs/mount.rs`](../kernel/src/fs/mount.rs).

**BSL (Bazzulto Standard Library).**
The Rust library that native userspace programs link instead of Rust's `std`: `Bazzulto.System` (raw syscalls, start-up), `Bazzulto.IO`, `Bazzulto.Concurrency`, `Bazzulto.Display`.
See [`userspace/libraries/bsl/`](../userspace/libraries/bsl/README.md); programs start with `bazzulto_system::init_with_args_envp`.

**Btrfs.**
A copy-on-write B-tree filesystem, originally from Linux, used for the root disk (`disk.img`, label `BAZZULTO`) and the home disk (`disk2.img`).
The driver is in [`kernel/src/fs/btrfs/`](../kernel/src/fs/btrfs/); the images are built by [`tools/mkfs_btrfs`](../tools/README.md).

**Btrfs chunk.**
A mapping from a range of Btrfs logical addresses to a physical location on disk.
Every tree pointer is a logical address, so the driver translates it through `ChunkMap` in [`kernel/src/fs/btrfs/chunk.rs`](../kernel/src/fs/btrfs/chunk.rs).

**Btrfs leaf / node.**
A Btrfs tree block: a node holds keys and pointers to child blocks, a leaf holds keys and item data.
Searched by `search_slot` and read by `get_item_data` in [`kernel/src/fs/btrfs/btree.rs`](../kernel/src/fs/btrfs/btree.rs).

**Btrfs superblock.**
The fixed-position block (64 KiB into the partition) that names the root trees and holds the magic `_BHRfS_M`, the label and the chunk bootstrap array.
See `BtrfsSuperblock` in [`kernel/src/fs/btrfs/ondisk.rs`](../kernel/src/fs/btrfs/ondisk.rs) and `read_superblock` in [`kernel/src/fs/btrfs/superblock.rs`](../kernel/src/fs/btrfs/superblock.rs).

**Btrfs transaction.**
One atomic change to the filesystem: every touched tree block is rewritten at a new address, and the new roots become live when the superblock is written.
All changes go through `BtrfsVolume::apply` in [`kernel/src/fs/btrfs/tree.rs`](../kernel/src/fs/btrfs/tree.rs), which changes the tree in memory; `BtrfsVolume::commit` writes every operation applied since the last commit as one transaction (on fsync, sync, shutdown, or every `commit=` seconds). Old blocks are released with `free_after_commit`, never directly.

**Capability.**
A bit in `Process::capabilities` that allows a privileged operation: `CAP_DISPLAY` (map the framebuffer) and `CAP_SETCAP` (grant capabilities).
Defined in [`kernel/src/process/mod.rs`](../kernel/src/process/mod.rs); service files grant them with `capabilities = [...]`.

**Context switch.**
Saving one execution context's callee-saved registers and stack pointer and loading another's.
Implemented by `context_switch` in [`kernel/src/process/context_switch.S`](../kernel/src/process/context_switch.S), called from `Scheduler::schedule_on_core`.

**Copy-on-write (CoW).**
After `fork`, parent and child share the same physical pages, marked read-only; the first write faults and the kernel copies the page for the writer.
The software bit `PAGE_COW` in the page-table entry marks such a page, and a per-frame reference count says when the last sharer is gone. See `handle_page_fault` in [`kernel/src/memory/mod.rs`](../kernel/src/memory/mod.rs) and `cow_copy_user` in [`kernel/src/memory/virtual_memory.rs`](../kernel/src/memory/virtual_memory.rs).

**devfs / procfs / tmpfs.**
Filesystems that exist only in memory: `devfs` at `/dev` (devices), `procfs` at `/proc` (process and kernel information), `tmpfs` for temporary files and the boot-time root.
Mounted by `vfs_init` in [`kernel/src/fs/mount.rs`](../kernel/src/fs/mount.rs).

**Display pipe.**
One of the two pipes `bzinit` creates at boot: `bzdisplayd` reads the stdout one on fd 0 and the stderr one on fd 3, and services with `display_output = "true"` write to them on fd 1 and fd 2. bzdisplayd draws text from the stderr one in red unless its program chose a color. The kernel also writes into the stdout one what programs write to the terminal (`/dev/tty`) and the echo of typed keys, once bzdisplayd has registered it (`BZ_TIOCSDISPLAYPIPE`).
See `DisplayPipe` in [`userspace/system/bzinit/src/supervisor.rs`](../userspace/system/bzinit/src/supervisor.rs).

**Display keys.**
Keys the kernel terminal passes to `bzdisplayd` instead of the foreground program: Shift-PgUp and Shift-PgDn (scrollback), plus a note for every other key.
See "Display keys" in [`kernel/src/drivers/README.md`](../kernel/src/drivers/README.md).

**DTB (device tree blob).**
A binary description of the hardware (memory, interrupt controller, devices) that the firmware passes to the kernel.
Parsed by `parse_dtb` in [`kernel/src/platform/dtb.rs`](../kernel/src/platform/dtb.rs).

**ECAM (Enhanced Configuration Access Mechanism).**
The memory-mapped window through which PCI Express configuration space is read: 4 KiB per function, 1 MiB per bus.
The firmware describes it (ACPI MCFG or a devicetree `pci-host-ecam-generic` node); see [`kernel/src/drivers/pcie/README.md`](../kernel/src/drivers/pcie/README.md).

**EL0 / EL1 (Exception Level 0 / 1).**
AArch64 privilege levels: user programs run at EL0, the kernel at EL1.
The CPU moves to EL1 on an exception (syscall, fault, interrupt) and back to EL0 with `eret`.

**ELR_EL1 (Exception Link Register, EL1).**
Holds the address to return to after an exception taken to EL1: the faulting instruction, or the one after an `svc`.
Saved as `ExceptionFrame::elr`; correlate it with `objdump` or `addr2line` when debugging.

**`eret` (exception return).**
The instruction that restores PSTATE from SPSR_EL1 and jumps to ELR_EL1.
A new process reaches EL0 this way, through `process_entry_trampoline_el0` in [`kernel/src/process/context_switch.S`](../kernel/src/process/context_switch.S).

**ESP (EFI System Partition).**
The FAT partition from which UEFI firmware loads boot programs.
Here it is the [`esp/`](../esp/) directory, holding Limine (`EFI/BOOT/BOOTAA64.EFI`), `limine.conf` and `bazzulto.elf`.

**ESR_EL1 (Exception Syndrome Register, EL1).**
Says why an exception happened: bits 31:26 are the exception class (EC), bits 24:0 the instruction-specific syndrome (ISS).
Decode it first when debugging a crash; see `esr_exception_class` in [`kernel/src/arch/arm64/exceptions/mod.rs`](../kernel/src/arch/arm64/exceptions/mod.rs).

**ExceptionFrame.**
The block of saved user registers (`x0`-`x30`, `sp`, `elr`, `spsr`, `esr`, `far`) that the vector code pushes on the kernel stack on every exception.
Defined in [`kernel/src/arch/arm64/exceptions/mod.rs`](../kernel/src/arch/arm64/exceptions/mod.rs); its layout must match `vectors.S` and `context_switch.S`.

**FP/SIMD state.**
The floating-point and vector registers `v0`-`v31` plus FPCR and FPSR.
`vectors.S` saves them directly below the `ExceptionFrame` (`FP_STATE_BYTES` in [`kernel/src/arch/arm64/exceptions/mod.rs`](../kernel/src/arch/arm64/exceptions/mod.rs)).

**Futex (fast user-space mutex).**
A syscall that lets a thread sleep until a word in user memory changes (`FUTEX_WAIT`) and wake sleepers (`FUTEX_WAKE`); locks are taken in user space without a syscall when uncontended.
Implemented by `sys_futex` in [`kernel/src/systemcalls/threads.rs`](../kernel/src/systemcalls/threads.rs).

**DeviceID.**
The number a GICv3 ITS knows a message-signalled interrupt source by. The platform derives it from the PCIe requester ID: ACPI's IORT or a devicetree `msi-map` give the mapping, so a device cannot pick another's.
See [`kernel/src/firmware/acpi/iort.rs`](../kernel/src/firmware/acpi/iort.rs) `Iort::its_route` and the [walkthrough](explanation/walkthroughs/message-signalled-interrupt.md).

**IORT (IO Remapping Table).**
The ACPI table (Arm DEN0049) that maps device identifiers to the interrupt controller (ITS DeviceIDs) and to IOMMUs. Bazzulto reads it only to find a PCIe function's ITS and DeviceID.
See [`kernel/src/firmware/acpi/iort.rs`](../kernel/src/firmware/acpi/iort.rs).

**ITS (Interrupt Translation Service) and LPI.**
The GICv3 block that turns "device d wrote EventID e" into a Locality-specific Peripheral Interrupt (an INTID from 8192) through tables in memory (device table, per-device ITT, collection table) that software fills with commands.
See [`kernel/src/arch/arm64/gic/its.rs`](../kernel/src/arch/arm64/gic/its.rs) and the [walkthrough](explanation/walkthroughs/message-signalled-interrupt.md).

**GICv2m.**
A frame (4 KiB) for GICv2, or a GICv3 without an ITS, whose `MSI_SETSPI_NS` register makes a written SPI number pending: the simple way to receive MSIs.
See [`kernel/src/arch/arm64/gic/v2m.rs`](../kernel/src/arch/arm64/gic/v2m.rs).

**MSI / MSI-X (message-signalled interrupts).**
A PCIe function raises an interrupt by writing a value to an address instead of using a shared INTx wire; MSI-X has a table in a BAR with one entry per vector, MSI keeps one message in the capability.
See [`kernel/src/drivers/pcie/msi.rs`](../kernel/src/drivers/pcie/msi.rs) and the [walkthrough](explanation/walkthroughs/message-signalled-interrupt.md).

**GIC (Generic Interrupt Controller).**
ARM's interrupt controller: the distributor routes interrupts, and the CPU interface (GICv2) or redistributor (GICv3) delivers them to a core.
See [`kernel/src/arch/arm64/gic/gicv2.rs`](../kernel/src/arch/arm64/gic/gicv2.rs) and [`gicv3.rs`](../kernel/src/arch/arm64/gic/gicv3.rs); spec IHI 0048.

**HHDM (Higher Half Direct Map).**
A mapping of all physical memory at one fixed virtual offset, set up by Limine and rebuilt by `memory_init`.
Physical address `p` is reachable at `p + hhdm_offset`.

**Idle process.**
The kernel task `Pid::IDLE` (index 0) that runs `wfe` when no process is ready.
Created by `Scheduler::init` in [`kernel/src/scheduler/mod.rs`](../kernel/src/scheduler/mod.rs).

**INTID (interrupt ID).**
The number the GIC gives an interrupt source: SGIs 0-15, PPIs 16-31, SPIs 32-1019. Every INTID the kernel uses comes from the firmware (the devicetree `interrupts` property, decoded in [`kernel/src/firmware/devicetree/machine.rs`](../kernel/src/firmware/devicetree/machine.rs)); on QEMU `virt` the EL1 virtual timer happens to be INTID 27.

**Limine.**
The bootloader that loads the kernel. The kernel declares requests (framebuffer, memory map, HHDM, devicetree, ...) in `.limine_requests`, and Limine fills in the responses before jumping to `_start`.
Configured in [`esp/limine.conf`](../esp/limine.conf); structures in [`kernel/src/limine/`](../kernel/src/limine/README.md).

**MMIO (memory-mapped I/O).**
Device registers accessed as memory addresses, such as the PL011 at `0x09000000`.
The kernel maps them as Device-nGnRnE memory in `memory_init`.

**musl.**
A small C standard library. Bazzulto keeps it as an unmodified submodule and applies an overlay from `userspace/libraries/libc/patches/musl/`; see [`userspace/libraries/libc/`](../userspace/libraries/libc/README.md).

**Mutex (sleeping lock).**
A lock whose waiters sleep in the scheduler instead of spinning, so its owner may itself sleep (wait for the disk) while holding it.
The kernel's `Mutex` in [`kernel/src/sync/mutex.rs`](../kernel/src/sync/mutex.rs).

**Open file description.**
What `open`, `pipe` or `socket` creates: the open file with its offset. A file descriptor is a number in a process's table that refers to one; `dup`, `fork` and SCM_RIGHTS make more numbers refer to the same description (POSIX.1-2017 §3.258).
In the kernel it is `FileDescriptor`, held through an `Arc` in [`kernel/src/fs/vfs.rs`](../kernel/src/fs/vfs.rs) `FileDescriptorTable`.

**PID 1 (init).**
The first user process, `bzinit`, started by the kernel; it starts all services and adopts orphaned processes.
See `set_init_pid` in [`kernel/src/scheduler/mod.rs`](../kernel/src/scheduler/mod.rs) and [`userspace/system/bzinit/`](../userspace/system/bzinit/README.md).

**PL011.**
The ARM UART (serial port) on QEMU `virt` at `0x09000000`; the kernel's first output and the `[stdout]`/`[stderr]` debug mirror go there.
Driver: [`kernel/src/drivers/uart.rs`](../kernel/src/drivers/uart.rs); spec DDI 0183.

**PL031.**
An Arm PrimeCell real-time clock. The kernel reads it once at boot for the wall-clock time, and only when the devicetree has an `arm,pl031` node and the bootloader gave no boot time.
Driver: [`kernel/src/drivers/pl031.rs`](../kernel/src/drivers/pl031.rs).

**Poll / readiness.**
Whether a read or write on an open file would return at once (POLLIN, POLLOUT) or the other end is gone (POLLHUP, POLLERR); `poll`, `select` and `epoll_wait` sleep until a file is ready. Every file whose readiness can change has a `Readiness` whose address is its key; a sleeping poller is woken only by a change announced on a key it watches. See [`kernel/src/fs/poll.rs`](../kernel/src/fs/poll.rs).

**Process group / session.**
A process group is a set of processes that receive terminal signals together (Ctrl-C, Ctrl-Z); a session is a set of process groups sharing one controlling terminal.
The shell puts each job in its own group. See `sys_setpgid` and `sys_setsid` in [`kernel/src/systemcalls/scheduler.rs`](../kernel/src/systemcalls/scheduler.rs).

**PT_INTERP.**
An ELF program header that names the dynamic linker. When present, the kernel loads that program too and starts the process there.
See `load_elf` in [`kernel/src/loader/mod.rs`](../kernel/src/loader/mod.rs); the musl linker is installed as `/system/lib/ld-bazzulto.so.1`.

**ramfb.**
A QEMU device (`-device ramfb`) that gives the firmware a simple framebuffer in RAM. edk2 exposes it through UEFI, Limine hands it to the kernel, and `bzdisplayd` draws on it.

**Service file.**
A `[Service]` file in `/system/config/services/` that tells `bzinit` how to run one program: `binary`, `arguments`, `after`, `restart` and its backoff limits, `stop_timeout_seconds`, `autostart`, `capabilities`, `user`, `display_output`, `is_display_server` (the full table is in `userspace/system/bzinit/README.md`).
Sources: [`userspace/config/services/`](../userspace/config/services/); parser: `ServiceDefinition::from_bytes` in [`userspace/system/bzinit/src/service.rs`](../userspace/system/bzinit/src/service.rs).

**Signal mask.**
The set of signals a process blocks. The kernel uses bit `n` for signal `n`; user `sigset_t` uses bit `n-1`, and the syscalls shift between them.
See `sys_sigprocmask` in [`kernel/src/systemcalls/signals.rs`](../kernel/src/systemcalls/signals.rs).

**Scrollback.**
The lines that scrolled off the top of the terminal's main screen, kept by `bzdisplayd` and shown with Shift-PgUp / Shift-PgDn.
See `Scrollback` in [`userspace/system/bzdisplayd/src/scrollback.rs`](../userspace/system/bzdisplayd/src/scrollback.rs).

**SGR (Select Graphic Rendition).**
The escape sequence `ESC [ n ; ... m` that sets the color and attributes of the text that follows (ECMA-48 §8.3.117).
See [`docs/specs/bzdisplayd-escapes.md`](specs/bzdisplayd-escapes.md).

**SPSR_EL1 (Saved Program Status Register, EL1).**
Holds the processor state (exception level, interrupt masks, flags) at the moment of the exception; `eret` restores it.
A value of 0 means "return to EL0 with interrupts enabled".

**SVC (supervisor call).**
The instruction `svc #imm` that a user program executes to make a syscall.
The syscall number is the immediate, or `x8` when the immediate is 0; dispatched by `dispatch` in [`kernel/src/systemcalls/mod.rs`](../kernel/src/systemcalls/mod.rs).

**Ticket lock.**
A spinlock where each waiter takes a numbered ticket and enters when its number is served, so waiters enter in arrival order (FIFO).
The kernel's `SpinLock` in [`kernel/src/sync/spinlock.rs`](../kernel/src/sync/spinlock.rs).

**TPIDR_EL0.**
A register user code may write without a syscall, used as the thread pointer for thread-local storage.
The scheduler saves it on every switch-out ([`kernel/src/scheduler/mod.rs`](../kernel/src/scheduler/mod.rs)).

**TTBR0_EL1 / TTBR1_EL1 (Translation Table Base Registers).**
TTBR1_EL1 points at the kernel page table (addresses starting `0xFFFF...`); TTBR0_EL1 points at the current process's page table.
TTBR0 walks are enabled by `PageTable::enable_user_space` in [`kernel/src/memory/virtual_memory.rs`](../kernel/src/memory/virtual_memory.rs).

**TTY / PTY (terminal / pseudo-terminal).**
The TTY is the kernel terminal fed by the virtio keyboard: it handles line editing, echo, Ctrl-C and the foreground process group (`TIOCSPGRP`).
A PTY is a master/slave pair that lets a program act as a terminal for another.
See [`kernel/src/drivers/tty.rs`](../kernel/src/drivers/tty.rs) and [`kernel/src/drivers/pty.rs`](../kernel/src/drivers/pty.rs).

**Uninterruptible wait (D state).**
A kernel wait that a signal does not end: the task wakes, sees its condition still false and sleeps again. Bazzulto uses it for disk requests and `sync::Mutex`; Linux shows such tasks in state `D`.

**UEFI / edk2.**
UEFI is the firmware interface that loads the bootloader; edk2 is the open-source implementation QEMU runs (`edk2-aarch64-code.fd`, set by `UEFI_FW` in the [`Makefile`](../Makefile)).

**VBAR_EL1 (Vector Base Address Register).**
Holds the address of the exception vector table (`exception_vectors` in `vectors.S`).
Written by `exceptions_init` in [`kernel/src/arch/arm64/exceptions/mod.rs`](../kernel/src/arch/arm64/exceptions/mod.rs).

**vDSO (virtual dynamic shared object).**
A page of kernel-provided code mapped into every process; slot N is `svc #N; ret`. A second, data page holds values such as the boot time, so `clock_gettime` needs no syscall.
See [`kernel/src/vdso/`](../kernel/src/vdso/README.md); the numbering is frozen by `abi_verify.rs`.

**VFS (virtual file system).**
The layer that gives every filesystem the same interface (inodes, paths, mounts) and routes each path to the right mount.
See [`kernel/src/fs/mount.rs`](../kernel/src/fs/mount.rs) `vfs_init`, `vfs_mount`, and [`kernel/src/fs/vfs.rs`](../kernel/src/fs/vfs.rs).

**virtio / virtio-mmio / virtio-pci.**
A standard interface for virtual devices. A virtio-mmio device is a register window and an interrupt, each described by a devicetree `virtio,mmio` node. A virtio-pci device is a PCIe function whose registers are found through vendor-specific capabilities in its configuration space and whose interrupts are MSI-X vectors.
Bazzulto uses virtio-blk (disks) and virtio-input (keyboard) on both; see [`kernel/src/drivers/virtio/`](../kernel/src/drivers/virtio/README.md) and [the walkthrough](explanation/walkthroughs/virtio-pci-device.md).

**NVMe (NVM Express).**
A storage interface for PCIe: the host and the controller share queues in RAM instead of a register protocol. The host writes 64-byte commands into a **submission queue** and rings its **doorbell** (a register holding the queue's new tail index); the controller writes 16-byte results into a **completion queue** and raises an interrupt. Each completion carries a **phase tag** bit that the controller inverts on every pass over the queue, so the host can tell a new entry from an old one without a counter. Data is described by **PRP** (physical region page) entries: the address of each controller memory page, the first two in the command and the rest in a list page.
See [`kernel/src/drivers/nvme/`](../kernel/src/drivers/nvme/README.md) and [the walkthrough](explanation/walkthroughs/nvme-disk.md).

**Logical block.**
The smallest unit a disk reads or writes: 512 bytes on older disks, 4096 on newer ones ("4Kn"). Bazzulto's file systems count 512-byte sectors; `hal::disk::LogicalDisk` and `hal::block_translate` turn that into whole logical blocks of 512 to 4096 bytes (decision D12), reading and rewriting a block when a write covers only part of it (a read-modify-write).

**Cache-coherent DMA.**
A device whose memory accesses go through the same caches as the CPU's, so the CPU need not clean or invalidate cache lines around a transfer. The firmware says whether a device is (IORT Cache Coherent Attribute on ACPI, `dma-coherent` on a devicetree); Bazzulto assumes it is not when the firmware is silent (decision D14) and then calls `hal::dma` around every transfer.

**Wait status.**
The integer `wait` returns: exit code in bits 15:8, or the killing signal in bits 6:0, as POSIX encodes it.
See `sys_wait` in [`kernel/src/systemcalls/process.rs`](../kernel/src/systemcalls/process.rs).

**Write barrier (cache flush).**
A request that returns only when every earlier write is on durable storage, so writes before it cannot reach the disk after writes issued later. virtio-blk's `VIRTIO_BLK_T_FLUSH`; Btrfs issues one before and after the superblock.
