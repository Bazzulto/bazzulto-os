# CLAUDE.md — Bazzulto OS (AArch64 / QEMU virt)

Hobby operating system for AArch64, built to professional standards: correct
boot assumptions, documented hardware contracts, clear subsystem boundaries.
Kernel and native userspace are Rust; C programs run on a patched musl libc.

## Boot path

QEMU `virt` → UEFI (`edk2-aarch64-code.fd`) → Limine (base
revision 6) → `bazzulto.elf` (Rust kernel, entered at EL1, or EL2 with VHE)
→ `bzinit` (PID 1) → `bzdisplayd`, `permissiond`, `sh`. The kernel learns
the machine from the ACPI tables when Limine hands over an RSDP, otherwise
from the devicetree (`firmware/acpi`, `firmware/devicetree`). The suite's
reference configuration is ACPI with PCIe-only devices (virtio-blk-pci,
virtio-keyboard-pci): under ACPI QEMU describes its virtio-mmio devices only
in AML, which is not read. `acpi=off` (a devicetree, with `QEMU_BUS=mmio` for
virtio-mmio devices) is a test-matrix subset (`dt-*`).

This is not a raw `-kernel` boot. The root filesystem is a Btrfs image
(`disk.img`, label `BAZZULTO`); `disk2.img` is mounted at `/home/user`.

## Layout

- `kernel/src/` — `arch/arm64` (boot, exceptions), `memory`, `scheduler`,
  `process`, `systemcalls`, `loader` (ELF, PT_INTERP), `vdso`, `fs` (VFS, Btrfs,
  FAT32, procfs, devfs, tmpfs, BAFS submodule), `ipc`, `permission` (Binary
  Permission Model), `hal` (the only door to hardware: timer, clock, irq,
  platform, power, uart), `arch/arm64` (Generic Timer, GIC, PSCI),
  `firmware/devicetree` (allocation-free DTB reader), `firmware/acpi/iort.rs` (requester ID to ITS DeviceID), `platform` (machine
  discovery and bring-up), `drivers` (`virtio/`, `nvme/`, `pcie/` (ECAM enumeration),
  `pl031.rs`, UART, TTY).
- `userspace/system/` — `bzinit`, `bzdisplayd`, `permissiond`, `bzctl`,
  `bzpermctl`.
- `userspace/programs/` — `sh`, `coreutils`, `edit` (text editor), `sh-tests`
  and `coreutils-tests` (host unit tests).
- `userspace/libraries/bsl/` — Bazzulto Standard Library 1.0 (Rust):
  `Bazzulto.System` (syscalls, process, threads, time, env, diagnostics),
  `Bazzulto.IO`, `Bazzulto.Display`, `Bazzulto.Concurrency` (Mutex, Condvar,
  RwLock), `bsl-tests` (host unit tests).
- `userspace/libraries/libbsl/` — `libbsl.so.1`, the C ABI shared library.
- `userspace/libraries/libc/` — `musl` submodule (never edit it) and
  `patches/musl/`, an overlay copied onto it by `make musl-patch`.
- `tests/` — `libc/` and `dynlink/` C programs, `bsl/` (one Rust program per
  BSL module, installed in `/data/test`), `run_qemu.py` regression runner.
- `tools/` — `mkfs_btrfs`, `mkfatimg` (host tools that build the disk images).
- `docs/` — roadmaps, `DEBT.md` (pending work only), feature specs.

## Build and test

Toolchain: `scripts/setup-macos.sh`, or Homebrew `qemu xorriso aarch64-elf-gcc
rustup`. The Rust nightly is pinned in `rust-toolchain.toml`; `cargo` is taken
from `PATH` (override with `make CARGO=...`).

```bash
make            # kernel + userspace + musl (first time) + disk images
make test       # host unit tests (sh, coreutils, BSL, devicetree), the QEMU suite, then make test-matrix
make test-matrix # boot subsets: el2, smp4, gicv3, gicv3-v2m, el2-gicv3-smp4, uart-only, noncoherent, nvme-512, nvme-4096, nvme-noncoherent, virtio-4096, dt-mmio, dt-gicv3, dt-gicv3-v2m; boot logs: nodisk-*
make test-bsl   # BSL host tests, then only the "bsl:" QEMU cases
make run        # QEMU with a window
make debug-run  # QEMU headless, serial on stdio
make musl       # rebuild musl after changing patches/musl/
make iso        # bazzulto.iso (bootloader + kernel; still needs the disk images)
make test-iso   # the regression suite booted from the ISO
```

`make test` must pass before a change is considered done. It boots headless,
types commands through the QEMU monitor and reads the serial log, where the
kernel mirrors every write to fd 1 / fd 2 as `[stdout]` / `[stderr]` lines
(`sys_write` in `systemcalls/io.rs`). Add cases to `CASES` in
`tests/run_qemu.py`; `CASE_PREFIX=<name prefix>` runs a subset. A program outside `/system/bin` triggers the Binary
Permission Model prompt and needs the `"yes"` option; `"interrupt"` presses
Ctrl-C while the command runs and `"end-of-file"` presses Ctrl-D. The mirror also shows output that was
redirected to a file, so assert on what a later command reads back.

Run a single sh unit test crate from the repo root (not from `userspace/`,
whose cargo config forces the bare-metal target):
`cargo test --manifest-path userspace/Cargo.toml -p sh-tests`.
The BSL API docs must build without warnings:
`cargo doc --no-deps --target aarch64-unknown-none --manifest-path
userspace/Cargo.toml -p bazzulto-system -p bazzulto-io -p bazzulto-display
-p bazzulto-concurrency`.

## Contracts that are easy to break

- **System calls come only from the vDSO**: vDSO slot N (`0x1000 + N*8`) is
  `svc #N; ret`, and the syscall number is the SVC immediate. An `svc`
  anywhere else kills the process with SIGSYS (logged as `[svc] SIGSYS`).
  Userspace branches to the slot (`blr`); musl's assembly that used to trap
  (`clone`, `vfork`, `__unmapself`, `__restore_rt`, `__syscall_cp_asm`) is
  patched in `patches/musl/src/` to do so, keeping x30 in x17 where the stack
  cannot be used. Signal handlers return to the sigreturn slot (23).
- **Syscall ABI is frozen** (`vdso/abi_verify.rs`): never renumber.
- **TPIDR_EL0** is set by userspace without a syscall; the scheduler saves it
  on every switch-out.
- **Threads** have no page table of their own: every address-space access goes
  through `Scheduler::current_address_space[_mut]()`, never
  `current_process()`.
- **Physical frames are reference counted** (`PhysicalAllocator`): a frame
  leaves a page table only through `free_page`, which frees it when its last
  mapping goes. Drop a `PageTable` only after it left TTBR0 (`exit_group`
  clears TTBR0, `exec` activates the new table first): it is freed at the
  next allocator entry. See `kernel/src/memory/README.md`.
- **User memory from the kernel** goes only through `copy_from_user`,
  `copy_to_user`, `get_user`, `put_user` and the string helpers in
  `systemcalls/mod.rs`, never through a slice or a dereference of a user
  pointer. Their two access instructions (`arch/arm64/user_access.rs`) are the
  only ones whose fault becomes `EFAULT`; any other kernel fault halts. A fault
  on a user page is served on demand only while the scheduler lock is not
  held, so copy before or after `with_scheduler`, never inside it.
- **The descriptor table lock is never held across I/O**: a slot holds
  an `Arc<FileDescriptor>` (the open file description, shared by `dup`,
  `fork` and SCM_RIGHTS). Take it with `current_file(fd)` /
  `get_shared`, release the table, then read, write, stat or wait; drop
  what `close` returns after unlocking. A thread sleeping with the
  spinlock held stops the CPU when a sibling touches the table (bz-7fk).
- **PCIe is read, never configured**: `drivers/pcie` enumerates every bus of
  every ECAM window (MCFG or `pci-host-ecam-generic`, 32-bit accesses only),
  sizes BARs with Command decode off and restores them, and refuses a function
  whose BAR firmware left at 0 or outside the host bridge windows: there is no
  BAR allocator. An ECAM window is 1 MiB per bus, mapped Device-nGnRE as 2 MiB
  blocks.
- **Readiness is announced**: whatever makes a file readable or writable
  or closes an end calls `Readiness::changed(POLLIN or POLLOUT)` on that
  file's own `fs::poll::Readiness` (every pipe, FIFO, socket, PTY side and
  the terminal has one, returned by `Inode::readiness`), and a file whose
  I/O can block answers `Inode::poll_events`; otherwise `poll`, `select`
  and `epoll_wait` sleep through the event. Only pollers of that file wake.
- **Wait status** is POSIX-encoded: exit code in bits 15:8, death by signal N
  as N in bits 6:0 (the kernel stores it as exit code `-N`).
- **Signal masks** use bit `n` for signal `n` in the kernel and bit `n-1` in
  user `sigset_t`; they are shifted at the syscall boundary.
- **FP/SIMD state**: `vectors.S` parks v0–v31, FPCR and FPSR directly below
  the `ExceptionFrame` on every entry from EL0 and on EL1 IRQs
  (`FP_STATE_BYTES`). `fork` copies that block for the child and signal
  delivery copies it to and from the user signal frame. Anything that builds
  a kernel stack to return to EL0 must account for it. A new image starts
  with it zeroed: `exec` clears the block and
  `process_entry_trampoline_el0` clears the registers, so no program sees
  another's v0–v31.
- **Kernel stacks are 64 KiB** (`KERNEL_STACK_SIZE`) with an unmapped guard
  page below; rustc's inline stack probes make every frame touch it in
  order. Keep large buffers (argv, ELF images, Btrfs nodes) on the heap:
  the deepest syscall measured in the suite uses about 8 KiB. `check_kernel_stack` in
  `vectors.S` tests SP with `AT S1E1W` on every exception taken at EL1 and
  reports a stack in its guard page as "kernel stack overflow" from a
  per-CPU emergency stack; it borrows `TPIDRRO_EL0` (zeroed again) and
  `PAR_EL1`, so neither may be used elsewhere.
- **Exception return runs with IRQs masked**: `restore_exception_frame[_el0]`
  in `vectors.S` sets `DAIF.I` before writing `ELR_EL1`/`SPSR_EL1`, because a
  handler may return with IRQs unmasked and an IRQ there would overwrite them.
- **exec arguments**: argv and envp together may take `ARG_MAX` = 128 KiB
  (`loader::ARG_MAX`, each string plus its NUL and 8-byte pointer); beyond
  that exec fails with E2BIG and `sh` reports "Argument list too long", 126.
- **The terminal belongs to one process group**: the one set with
  `tcsetpgrp` (`TIOCSPGRP`; `setfgpid` wraps it). Ctrl-C / Ctrl-Z go to that
  group, and a read of the terminal from another group of the same session
  sends SIGTTIN to the reader's group. `fork` keeps the parent's group; the
  interactive shell leads its own group, ignores SIGTSTP/SIGTTIN/SIGTTOU and
  runs every job (a command, or a process that runs a pipeline) in a group
  of its own. A signal key typed while the foreground group has no live
  process (a job just exited) is held and sent to the next group made the
  foreground (`tty_foreground_changed`), so it is not lost.
- **Stops happen on the way back to EL0**: a stop signal with the default
  action is acted on in `deliver_pending_signals` (`Scheduler::stop_current`),
  never by the sender. SIGCONT and SIGKILL resume a stopped process.
- **Blocking calls return EINTR** when `Process::has_actionable_signal()`,
  which includes stop signals; `dispatch` restarts the call (ELR back to the
  SVC, x0 restored) when the process was only stopped and continued. A new
  blocking call must check it too, or the process cannot stop there.
  Exception: the uninterruptible disk and `sync::Mutex` waits below.
- **Btrfs writes are transactions**: every change goes through
  `BtrfsVolume::apply` (`fs/btrfs/tree.rs`), which rewrites the path to each
  touched leaf at new addresses in memory (`dirty_nodes`; reads see it).
  `BtrfsVolume::commit` writes them and the superblock, on fsync/fdatasync/
  syncfs, sync, power-off/reboot and every `commit=N` seconds
  (`rootflags=commit=N` on the kernel command line, default 5). Blocks
  are freed with `free_after_commit`, never directly: one the last commit
  still uses is released only after the next commit. The volume lock is a
  sleeping `sync::Mutex` held across disk I/O; the commit flushes the disk
  cache (`BlockDevice::flush`, `VIRTIO_BLK_T_FLUSH`) after the nodes and
  after the superblock. The idle loop and the EL0 tick commit with
  `try_lock` only. Mount a partition once. Free space exists only in
  memory, rebuilt at mount.
- **Disk I/O sleeps**: a task waiting for a virtio-blk or NVMe request blocks until
  the completion interrupt wakes it; the idle task (boot, idle loop) and
  code under the scheduler lock poll instead. So never do file system I/O
  inside `with_scheduler` (take `stat()` before it) or with a `SpinLock`
  held that another task could need: use `sync::Mutex`. Disk and mutex
  waits are uninterruptible (Linux D state): a signal does not end them,
  and `exit_group` waits for such threads instead of retiring them.
- **The block layer speaks 512-byte sectors, drivers speak logical blocks**:
  `BlockDevice::read_sectors/write_sectors/sector_count` count 512-byte
  sectors whatever the device is. A disk driver (virtio-blk, NVMe) implements
  `hal::block_translate::NativeBlocks` (whole logical blocks of 512 to 4096
  bytes, decision D12) and `hal::disk::StorageDriver`; `hal::disk::LogicalDisk`
  aligns every request (a partial-block write is a read-modify-write under a
  lock). Anything that reads addresses in the device's own blocks (GPT, MBR,
  the FAT BPB) multiplies by `BlockDevice::logical_block_size() / 512`
  (`fs/partition.rs`, `fs/fat32.rs`). A size outside 512 to 4096, NVMe
  metadata or protection information is refused with a message.
- **NVMe**: `drivers/nvme/`. The page size is the controller's
  (`CAP.MPSMIN`, never assumed 4 KiB), queues are physically contiguous and
  page aligned, MDTS is in units of `CAP.MPSMIN`, data goes through a 128 KiB
  bounce buffer with PRP entries (`format.rs` `build_prps`), interrupts come
  only from `hal::pcie::enable_interrupts` (called first: it turns on memory
  decode and bus mastering), DMA uses `hal::dma` unless the firmware says
  coherent, every doorbell write follows a `DSB ST`, a polled wait has a
  timeout and checks `CSTS.CFS`, and `hal::power` asks every controller for a
  normal shutdown (`CC.SHN`) before PSCI. `format.rs` is pure and host tested;
  the NVMe sections it cites are from Base 2.0c.
- **New files belong to their creator**: after `create`/`mkdir` call
  `give_to_current_process`; check the parent directory with
  `current_process_may` first.
- **The working directory is a path**, `Process::cwd_path`, and the VFS
  resolves only absolute paths: a system call passes every user path
  through `resolve_to_absolute` (`systemcalls/vfs.rs`) before
  `vfs_resolve`/`vfs_resolve_parent`. Do not walk a relative path from a
  directory inode: it does not enter volumes mounted below it
  (`/home/user`) and cannot climb `..` out of its own. `cwd_path` and the
  path an open directory keeps for `fchdir` (`InoFile::directory_path`)
  are canonical; a `rename` of a directory rewrites both in every process.
- **`..` is physical**: the walk (`MountTable::walk_components`) checks
  that each component before `..` exists and is a directory, and pops the
  directories it entered, so `..` after a symlink is the target's parent.
  Never fold `..` as text.
- **Path resolution follows a final symlink**; use `vfs_resolve_no_follow`
  for lstat, readlink and rename.
- **BSL errors and paths**: fallible BSL calls return `Err(-errno)`. Paths
  and names cross to the kernel through `bazzulto_system::c_string`, which
  undoes the `name_bytes` mapping and never truncates; names, arguments and
  environment read back are decoded with `name_bytes`, so nothing is lost.
  `bazzulto_system::raw`, `vdso` and `Bazzulto.Display::surface` are
  provisional; the rest is frozen 1.0 under SemVer
  (`docs/specs/bsl-stability.md`): a break needs a major, an unwanted
  `stable` item is `#[deprecated]` until 2.0. `BSL_VERSION`, `BZL_VERSION`
  (`include/bazzulto/diagnostics.h`) and the crate versions must agree.
- **BSL futex wakes wake all**: kernel futex keys are virtual addresses
  shared across processes, so every BSL wake (`futex::wake_all`, Mutex,
  Condvar, RwLock) wakes all waiters and they re-check. `Thread::spawn`
  maps the stack with the thread-ID word in its first page
  (`CLONE_PARENT_SETTID | CLONE_CHILD_CLEARTID`); `join` waits for the
  kernel to clear it before unmapping.
- **BSL `raw_open`** takes `(name, flags, mode)`; the kernel ABI has an unused
  length argument in between, which the wrapper fills in.
- **Policy records**: `permissiond` and `bzpermctl` share
  `/system/config/policies/<hash>`; the hash is `crypto/binary_hash.rs`
  (identity v2: ELF header, program headers and `PT_LOAD` contents),
  compiled into both the kernel and `bzpermctl`. Changing what it hashes
  changes the `BZID` tag and orphans every record.
- **Tier 1 is the canonical path**: `exec` and `spawn` classify the file
  that runs by its path after `vfs_resolve_with_path` (links, `.` and `..`
  resolved), never by the text the caller passed.
- **virtio-pci is modern only and MSI-X only**: `drivers/virtio/pci.rs` drives
  virtio 1.x functions (vendor 0x1AF4, ID 0x1040-0x107F, or a transitional ID
  that also has the 1.x capabilities) and refuses, with `[virtio-pci] <function>:
  <reason>: device refused`, a legacy-only device, one without
  `VIRTIO_F_VERSION_1`, one whose capabilities do not fit its BARs
  (`capability.rs` checks every offset and length) and one without MSI-X
  (INTx is not in 1.1). Every driver calls `Transport::attach_interrupt`
  first (it also enables memory decode and bus mastering), then `negotiate`,
  `setup_queue`, `start`. Fields of the common configuration are accessed at
  their natural width, 64-bit ones as two 32-bit writes, low half first.
- **DMA is non-coherent unless the firmware says so** (decision D14): the
  IORT root complex's Cache Coherent Attribute or a devicetree
  `dma-coherent` (`hal::platform::pci_dma_coherent`, the `virtio,mmio` node)
  makes a device coherent; otherwise, or with `dma=noncoherent` on the kernel
  command line, a driver cleans (`hal::dma::sync_for_device`) what the device
  reads and invalidates (`sync_for_cpu`) what it writes. Memory the device
  writes shares no cache line with memory the CPU writes (`virtio/queue.rs`
  `DEVICE_AREA_ALIGN`).
- **MSI and MSI-X come through `hal::pcie::enable_interrupts`**: a driver
  never programs an ITS, a GICv2m frame or a capability. The firmware gives the
  route (IORT or `msi-map`), `gic::msi` the vectors (a GICv3 ITS or a GICv2m
  frame; LPIs are INTIDs from 8192 with their own handler table), `drivers/pcie/msi.rs`
  the capability. The function needs Bus Master Enable (it writes the message);
  write only the Command half of its dword, because Status is write-1-to-clear.
  Handlers are registered before a vector is enabled, and a vector before the
  function is told to use it. Tables the ITS and redistributor read are
  physically contiguous (`alloc_contiguous`) and Inner Shareable; hardware
  that refuses that is refused. `selftest.rs` proves delivery on QEMU's `edu`
  and virtio-rng and is checked on all three paths by `make test-matrix`.
- **Display escape sequences**: `bzdisplayd` handles only `ESC[2J`,
  `ESC[H`, `ESC[<row>;<col>H`, `ESC[K`, `ESC[<n>C`/`D`, SGR `ESC[...m`
  (`0`, `1`/`22` bold, `7`/`27` inverse, `30`-`37`/`90`-`97`/`39`
  foreground, `40`-`47`/`100`-`107`/`49` background, `38;5;n`/`48;5;n`
  (xterm's 256) and `38;2;r;g;b`/`48;2;r;g;b`, combined with `;`),
  `ESC[?25l`/`h` and `ESC[?1049h`/`l`
  (alternate screen: `h` saves the text grid and cursor and shows a blank
  screen, `l` brings them back), wraps lines like a VT100 (deferred), and
  drops everything else. Erasing (`2J`, `K`, a line scrolled in, the
  alternate screen) fills with the current SGR background (xterm BCE).
  `tput` emits only these. stdout and stderr reach
  it on two pipes (its fd 0 and fd 3), drawn in write order (the kernel
  numbers pipe writes, ioctl `BZ_PIPE_OLDEST_WRITE`); stderr text is red
  until its program sets a foreground, so every interactive `sh` writes
  `ESC[39m` before its prompt and job notices and `ESC[m` after. A prompt
  that is not the shell's goes to `/dev/tty` (`su`, `passwd`): the kernel
  puts terminal writes and key echo into the stdout display pipe that
  bzdisplayd registers with `BZ_TIOCSDISPLAYPIPE` (`CAP_DISPLAY` only;
  `drivers/tty.rs` "Terminal output"); the kernel never draws on the
  framebuffer except the panic screen. bzdisplayd changes cells and
  paints only what differs at the end of each round (`flush`).
  Shift-PgUp/PgDn never reach programs: the keyboard driver hands them to
  `tty_receive_display_key` for bzdisplayd's scrollback
  (`BZ_TIOCGDISPLAYKEYS`, `CAP_DISPLAY` only), which holds
  `scrollback_screens` (`/system/config/bzdisplayd.conf`, default 10)
  screens of history and none on the alternate screen. A
  full-screen program (`edit`, `less`) enters the alternate screen at start
  and leaves it on every exit path, panic and SIGHUP/SIGINT/SIGQUIT/SIGTERM
  included; after a foreground job dies of any signal, `sh` restores the
  terminal mode and writes `ESC[?1049l ESC[?25h ESC[m` (SIGKILL). It reports its text grid with `TIOCSWINSZ` at start;
  the kernel console's own size is not what is on screen.
- **sh quoting**: the lexer keeps quoting as marker characters inside
  `Token::Word` (`lexer.rs` "Quote markers"); `expand.rs` consumes them.

## Verified machine facts for QEMU `virt`

From the QEMU-generated DTB (`-machine virt,dumpdtb=...`); the kernel reads
all of them from the devicetree when the kernel is booted with `acpi=off`
(the `dt-*` matrix configurations; the reference suite reads ACPI):

- RAM base `0x40000000`
- GIC distributor `0x08000000`, CPU interface `0x08010000`, GICv2M `0x08020000`
- PL011 UART `0x09000000`, PL031 RTC `0x09010000`, fw_cfg `0x09020000`
- PL011 interrupt: `interrupts = <0 1 4>`, SPI 1, level high, GIC INTID 33
  (QEMU `a15irqmap[VIRT_UART] = 1`)
- virtio-mmio window starts at `0x0A000000`

These facts describe the test machine; they are not assumptions for code.
**No code may hardcode a resolution, an address, an interrupt, a memory size,
a core count or any hardware it did not discover at run time** from the
firmware (UEFI, ACPI, DTB, Limine) or the device itself. A value that cannot
be read is negotiated or refused with a clear message, never guessed. Nowhere
in `kernel/src` may code name a machine, a QEMU device address or a literal
INTID: `make test` runs `tools/check_hardware_boundary.py` first and fails on
them (its allow-list holds only the `SA_ONSTACK` false positive).

## Hardware target: the Arm generic platform, never one machine

Design every hardware path against the Arm generic platform standards, not
against a machine ([ADR 0011](docs/decisions/0011-generic-arm-platform-baseline.md)):

- **Arm BSA** (DEN0094) says what hardware a generic system has; **Arm BBR**
  (DEN0044) says what firmware hands the OS (UEFI plus ACPI via SBBR, or a
  devicetree via EBBR); **Arm SystemReady** certifies machines that meet both.
- `docs/specs/arm-platform-baseline.md` lists what Bazzulto requires and what
  it never assumes. Anything optional in the standards (GIC version, ITS, UART
  type, PSCI conduit, storage controller, core count, memory layout, screen)
  is discovered, and an unsupported variant is refused with a message.
- QEMU, VirtualBox, UTM, Parallels, servers and boards are **validation
  targets**, never design targets: plans, phases and exit criteria name the
  standard first and the machines second. Their ACPI and devicetree dumps are
  test fixtures for the parsers.
- When a machine misbehaves, fix it the way the standard says. A
  machine-specific workaround needs its own ADR naming the deviation.
- Cite the standard (BSA, BBR, ACPI, devicetree spec) for every discovered
  value, like the ARM ARM for system registers.

## Documentation

Bazzulto is an academic project: the code is written to be learned from. Use the `bazzulto-docs` skill (`.claude/skills/bazzulto-docs/SKILL.md`).

- **Comments are didactic**, like an annotated textbook (xv6 style). This overrides any global "minimal comments" preference for this repository.
- **Documentation is part of done.** Update the subsystem README, the walkthrough or the spec in the same change as the code.
- **Start reading at `ARCHITECTURE.md`.**

## Standards for low-level code

Source hierarchy: ARM ARM (`DDI 0487`), GIC spec (`IHI 0048`), PL011 TRM
(`DDI 0183`), QEMU `hw/arm/virt.c`, Limine protocol, POSIX.1-2017, Linux as
the reference for the musl-facing ABI.

- Do not guess register meanings, descriptor layouts or reset state. If a
  value cannot be verified from a source, say so.
- Document every system register write; name or cite every magic number.
- When debugging an exception, decode `ESR_EL1` first and correlate `ELR_EL1`
  with `objdump` / `addr2line` before proposing a fix. Treat the exception as
  a symptom.
- Use full, verbose names for files, functions, macros and variables.
- Remove debug traces before finishing; record pending work in `docs/DEBT.md`.


<!-- BEGIN BEADS INTEGRATION v:1 profile:minimal hash:1105d646 -->
## Beads Issue Tracker

This project uses **bd (beads)** for issue tracking. Run `bd prime` to see full workflow context and commands.

### Quick Reference

```bash
bd ready              # Find available work
bd show <id>          # View issue details
bd update <id> --claim  # Claim work
bd close <id>         # Complete work
```

### Rules

- Use `bd` for ALL task tracking — do NOT use TodoWrite, TaskCreate, or markdown TODO lists
- Run `bd prime` for detailed command reference and session close protocol
- Use `bd remember` for persistent knowledge — do NOT use MEMORY.md files

**Architecture in one line:** issues live in a local Dolt DB; sync uses `refs/dolt/data` on your git remote; `.beads/issues.jsonl` is a passive export. See https://github.com/gastownhall/beads/blob/main/docs/core-concepts/sync-concepts.md for details and anti-patterns.

## Agent Context Profiles

The managed Beads block is task-tracking guidance, not permission to override repository, user, or orchestrator instructions.

- **Conservative (default)**: Use `bd` for task tracking. Do not run git commits, git pushes, or Dolt remote sync unless explicitly asked. At handoff, report changed files, validation, and suggested next commands.
- **Minimal**: Keep tool instruction files as pointers to `bd prime`; use the same conservative git policy unless active instructions say otherwise.
- **Team-maintainer**: Only when the repository explicitly opts in, agents may close beads, run quality gates, commit, and push as part of session close. A current "do not commit" or "do not push" instruction still wins.

## Session Completion

This protocol applies when ending a Beads implementation workflow. It is subordinate to explicit user, repository, and orchestrator instructions.

1. **File issues for remaining work** - Create beads for anything that needs follow-up
2. **Run quality gates** (if code changed) - Tests, linters, builds
3. **Update issue status** - Close finished work, update in-progress items
4. **Handle git/sync by active profile**:
   ```bash
   # Conservative/minimal/default: report status and proposed commands; wait for approval.
   git status

   # Team-maintainer opt-in only, unless current instructions forbid it:
   git pull --rebase
   git push
   git status
   ```
5. **Hand off** - Summarize changes, validation, issue status, and any blocked sync/commit/push step

**Critical rules:**
- Explicit user or orchestrator instructions override this Beads block.
- Do not commit or push without clear authority from the active profile or the current user request.
- If a required sync or push is blocked, stop and report the exact command and error.
<!-- END BEADS INTEGRATION -->
