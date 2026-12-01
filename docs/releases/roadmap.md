# Bazzulto OS Roadmap

This document lists the planned versions of Bazzulto OS, from the v0.1-stable
entry state to v2.0. Each version maps to one milestone with a theme, its main
tasks and its exit criteria. The task lists are condensed. The binding scope of
1.0 is defined in `docs/releases/1.0.md`.

Milestones M1 to M15 lead to v1.0. After 1.0, milestones P1 to P6 make the
system solid on real hardware first; milestones N1 to N11 then lead to v2.0.
The Bazz language has its own roadmap in its repository.

## Design philosophy

The Binary Permission Model (BPM) replaces `sudo` and `su` as the privilege
mechanism. A binary gets privileges through the capabilities it holds for the
namespaces it needs, not by becoming uid 0. A tool that mounts filesystems
holds `//sys:mount/**`; it does not become root.

- The uid 0 user is named `system`, not `root`. System services run as
  `system`. It is not an interactive superuser.
- `su` and `sudo` exist only for POSIX compatibility and are discouraged. An
  administrator runs `mount` (Tier 1, holds `//sys:mount/**`) directly.
- DAC and BPM are orthogonal. `su system` changes the DAC axis: uid 0
  bypasses `chmod`/`chown` checks. The BPM axis does not change: every binary
  is still evaluated by its hash, and an unknown binary run from a `system`
  shell still gets the prompt or the denial.
- `euid == 0` bypasses `vfs_check_access()` (DAC). It never bypasses
  `permission_allows()` (BPM).

## v0.1-stable: entry state

The source roadmap lists this state as complete and stable:

- AArch64 boot through UEFI, edk2 and Limine to `kernel_main()`, with a full
  exception vector table.
- Free-list physical allocator, 4-level page tables, slab heap.
- 40-level round-robin scheduler with fork/exec/wait/exit, CoW, stack ASLR and
  guard page.
- Signals, VFS (FAT32, BAFS v0.1 not default, devfs, procfs, ramfs, tmpfs,
  FIFO), 162 syscalls (about 80% complete).
- IPC: AF_UNIX sockets, pipes, POSIX semaphores and message queues, epoll.
- Static ELF64 loader, vDSO, framebuffer text via `bzdisplayd`, `bzinit`,
  a basic shell, 34 coreutils, BSL, BPM Tier 1 path-based checks.

The source lists these as incomplete or stubbed at entry: `chmod`/`chown`,
`select()`, `SCM_RIGHTS`, `SIGALRM`, FdTable thread sharing, `/proc/self`,
`PT_INTERP`, file-backed `MAP_SHARED`, user pointer checks, per-process
UID/GID, permission bit enforcement, `kill()` permission checks,
`CLOCK_REALTIME`, kernel stack guard pages, ASLR entropy, BPM Tiers 2 to 4,
shell features, musl testing, the dynamic linker, a text editor, the boot
splash, font management and the `bzinit` service set.

## Excluded from v1.0

These items are out of scope for v1.0 and must not block any v1.0 milestone:

- Network stack (TCP/IP, UDP, VirtIO-net, AF_INET sockets).
- SMP and multi-core startup.
- GUI, windowing system or desktop environment.
- Package manager (`baz install`).
- A compiler or toolchain running on the OS.
- seccomp and BPF syscall filtering.
- BPM Tier 3: ELF `.bazzulto_permissions` parsing and the declarative
  per-permission approval dialog.
- BPM Ed25519 runtime signature verification.
- BPM `sys_request_cap()`, Powerbox and `sys_restrict_self()`.
- An `awk` interpreter.
- BSL modules Crypto, Net and Storage.
- Buddy physical allocator, swap, audio, USB, Bluetooth.
- The App Permission Model.
- A VirtualBox installer (live boot from ISO is enough).

## Dependency order to v1.0

```
M1 → M2 → M3 → M4 → M5
               M3 → M9
M1 → M6 → M7 → M10
M1 → M8 → M9 → M10
M5, M9, M10 → M11 → M12
M7, M12, M13 → M14 → M15
```

M6 can start in parallel with M3. M8 can start in parallel with M6.

## v0.2: M1 Syscall ABI freeze

Theme: freeze syscall numbering forever. musl and any C program depend on it.

- Document all 162 syscalls (0 to 161) in `docs/wiki/System-Calls.md` with
  signature, errno values and a marker: `[STABLE]`, `[PROVISIONAL]` or
  `[RESERVED]`.
- Add a "frozen ABI" header comment in `systemcalls/mod.rs`.
- Add compile-time `abi_frozen!` assertions in the vDSO so a renumbering fails
  the build.
- New syscalls take the next free number at 162 or above.

Exit: the syscall document is complete and any renumbering is a compile error.

## v0.3: M2 Kernel correctness, critical fixes

Theme: close the in-scope items of the security, memory and kernel debt lists.

The source roadmap marks these as complete: kernel stack guard pages, the ASLR
entropy pool, `select()`, FdTable thread sharing, `CLOCK_REALTIME` from the
PL031 RTC, `/proc/self`, and `SIGALRM`/`alarm()`.

Remaining tasks:

- Canonical `copy_from_user` / `copy_to_user` helpers that return `EFAULT`;
  replace ad-hoc pointer checks.
- VMA storage moves from `Vec` to `BTreeMap`, with a 4096-region limit.
- `SCM_RIGHTS` fd passing over `sendmsg`/`recvmsg`, up to 253 fds.
- File-backed `MAP_SHARED`: un-CoW shared pages after fork and write back
  dirty pages on `msync`/`munmap`.
- `kill()` permission check (enabled once M3 adds UIDs).
- IPC inodes stop encoding table indexes in `nlinks` and report `nlinks = 1`.

Exit: `SCM_RIGHTS` passes an fd across a Unix socket, `kill()` from uid 1000
to uid 0 returns `EPERM`, IPC inodes report `nlinks = 1`.

## v0.4: M3 POSIX identity and DAC

Theme: every process has a real UID/GID and the VFS enforces POSIX DAC.

- Identity fields in `Process` (uid, gid, euid, egid, suid, sgid, groups,
  umask), inherited on fork.
- Identity syscalls: `get*id`, `setuid`, `setgid`, `setreuid`, `setregid`,
  `getgroups`, `setgroups`, `umask`.
- `vfs_check_access()` on open, exec, mkdir, unlink and readdir; umask applied
  on create.
- Real `chmod`, `fchmod`, `chown`, `fchown`; setuid/setgid bits on exec.
- `/system/etc/passwd`, `shadow` (plaintext for v1.0), `group` and `hostname`.
- `id`, `whoami` and `su` as a POSIX compatibility shim that does not bypass
  the BPM.

Exit: `ls -l` shows owner and mode, uid 1000 cannot read a `0600` root file,
`chmod 000` blocks `cat`, `su user` drops to uid 1000.

## v0.5: M4 Btrfs as the default root filesystem

Theme: Btrfs is the root filesystem. FAT32 stays only for the EFI System
Partition. BAFS becomes an optional secondary filesystem. The source argues
that Btrfs already provides CoW, checksums and crash safety, so BAFS does not
need to reimplement them for the root.

- Kernel Btrfs read-write driver: single device, no compression, no RAID.
- Host `mkfs_btrfs` tool; `disk.img` and `disk2.img` formatted as Btrfs.
- Probe for the Btrfs superblock and mount it as `/`; ESP at `/boot/efi`.
- Btrfs stress test: 50,000 files, a 500 MiB checksummed file, truncate and
  reclaim, and recovery after killing QEMU mid-write.
- BAFS track (non-gating): freeze and document the on-disk format, fix
  truncate extent freeing, `mkbafs` and `fsck.bafs` tools, mount BAFS on any
  path, run the same stress tests.

Exit: `make run` boots with `/` on Btrfs, all four Btrfs stress tests pass,
BAFS mounts as a secondary filesystem.

## v0.5.1: M5 Binary Permission Model, Tiers 1, 2 and 4

Theme: complete Tier 1, add the Tier 2 policy store keyed by binary hash, and
add Tier 4 for unknown binaries. Tier 3 is post-v1.0.

- Tier 1: binaries under `//system:/bin/` and `//system:/sbin/` get the
  system capabilities; document the prefixes in `docs/wiki/Permission-Model.md`.
- Tier 2: one policy file per binary, named by the SHA-256 of its `PT_LOAD`
  segments.
- `permissiond` service answers exec queries with granted, denied, prompt
  required or auto-denied.
- Tier 4 with a TTY: an interactive prompt with a 30 s timeout; yes runs the
  binary with inherited capabilities, anything else is `EPERM`.
- Tier 4 without a TTY: automatic denial, logged.
- Scripts never reach the prompt: the BPM evaluates the interpreter, not the
  script.
- `bzpermctl` (list, add, remove, verify) and a build step that pre-populates
  the system policy.
- Deferred within M5: connecting the policy store to exec so a grant is
  remembered, and routing prompts to the blocked process's TTY (deferred to M8).

Exit: a binary with a policy runs without a prompt, a denied one gets `EPERM`,
an unknown one prompts on a TTY and is auto-denied without one, scripts never
prompt, `bzpermctl list` works.

## v0.6: M6 musl libc integration and test

Theme: musl builds against the Bazzulto syscall ABI and passes conformance
tests.

- Audit every syscall musl uses and record it in
  `docs/wiki/Musl-Syscall-Coverage.md`; close any gap.
- Finalize the musl patch overlay; it builds with no errors or warnings.
- Build `libc.a`, `libc.so.6` and the `ld-bazzulto.so.1` dynamic linker.
- Install the libraries and headers to `/system/lib` and `/system/include`.
- Six C test programs: stdio, stdlib, string, signal, time, pthread.

Exit: `make test-libc` passes all six tests and the coverage document has no
gaps.

## v0.6.1: M7 Dynamic linker

Theme: `PT_INTERP` loading works, musl's `ld-bazzulto.so.1` is the dynamic
linker, and BSL ships as `libbsl.so.1` with a C ABI. Rust system binaries stay
static; C programs become dynamic. C++ uses only the BSL C ABI, with
`-fno-exceptions -fno-rtti` and no C++ standard library.

- Kernel `PT_INTERP` support: load the interpreter, set the entry point and
  fill the auxiliary vector.
- Build BSL as a `cdylib` named `libbsl.so.1` that exports only `extern "C"`
  symbols.
- Install the BSL C/C++ headers and the library, with a `libbsl.so` symlink.
- Test relocation types and `hello_bsl` in C and C++.
- Switch the C coreutils to dynamic linking.

Exit: `hello_bsl` and `hello_bsl_cpp` run, `ldd` shows both libraries, all C
coreutils run dynamically.

## v0.7: M8 Terminal experience and shell completeness

Theme: `bzdisplayd` supports ANSI/VT100/xterm-256color, errors print in red,
and the shell is complete for POSIX interactive use.

- VT100 parser: SGR with 256 and true color, cursor movement, erase, cursor
  show/hide, cursor position report.
- `TIOCGWINSZ` from the framebuffer and glyph size; a 2000-line scrollback.
- Color helpers in BSL Diagnostics; the shell colors child stderr red.
- `TERM=xterm-256color` and `COLORTERM=truecolor`.
- Shell builtins and features: `test`/`[`, `printf`, `local`, `trap`, POSIX
  `set -e`, globbing, `(( ))` arithmetic.
- History, line editing, tab completion and job control (`bg`, `fg`, `jobs`).
- A `tput` coreutil.

Exit: every shell debt item is done, the 256-color palette renders, a 50-case
POSIX shell script passes, failing stderr appears in red.

## v0.7.1: M9 Coreutils completeness

Theme: every listed utility is installed, tested and POSIX-correct.

- Audit the 34 existing coreutils for exit codes, options and messages.
- File tools: `ln`, `stat`, `chmod`, `chown`, `find`, `xargs`, `tee`, `dd`.
- Text and binary tools: `sed`, `tar` (ustar), `od`, `strings`, `more`.
- Terminal and system tools: `tty`, `stty`, `uname`, `hostname`, `uptime`,
  `which`, `sync`, `clear`.
- Verify `id` and `su` from M3; install `mkfs.bafs` and `fsck.bafs`.
- New syscalls `sethostname` (162) and `sync` (163) if not present.

Exit: 57 coreutils present, `find ... -exec grep ... {} +` works, `sed`
substitution works, `tar` round-trips a directory.

## v0.8: M10 Text editor (kibi)

Theme: users can open, edit, save and search files from the terminal. The
source picks kibi over nano because it needs no ncurses and writes ANSI
sequences directly.

- Add kibi to the userspace workspace.
- Adapt it to the no_std target, or build it against musl if that is too
  invasive.
- Enable syntax highlighting for Rust, C, shell and Markdown, line numbers, a
  modified flag and a help bar.
- Ship a config file and syntax files under `/system/etc/kibi/`.
- Install as `/system/bin/kibi` and `/system/bin/edit`.

Exit: kibi opens a file, edits it, saves with Ctrl+S and quits with Ctrl+Q
without corrupting the terminal.

## v0.8.1: M11 bzinit full service definitions

Theme: `bzinit` starts a full set of supervised, logged services in
dependency order. `bzinit` sets the hostname itself; there is no hostname
daemon because v1.0 has no network.

- `bzlogd`: system log daemon on `/dev/log` with rotation.
- `bztimed`: sets the wall clock from the RTC and re-syncs every 30 minutes.
- `bztty`: PTY allocator for tty0 to tty3.
- Service definitions and restart policies for `permissiond`, `bzdisplayd` and
  the shell.
- Boot graph in levels: logging and time, then `permissiond`, then the
  display, then `bztty`, then the shell.
- Health checks (`PING`/`PONG`) and `bzctl` status, restart, stop and logs.

Exit: the six services start in order and show as running, a killed
`bzdisplayd` restarts within 10 s, the log has timestamped entries, `uname -n`
returns the configured hostname.

## v0.9: M12 Boot splash and font system

Theme: the Bazzulto logo shows from kernel start, a progress bar follows
service startup, and a daemon manages fonts.

- Embed the logo in the kernel and draw an early splash; buffer kernel log
  output instead of drawing over it.
- `bzsplash` service with a progress bar driven by `bzinit` and a fade-out.
- Hide the Limine menu during normal boot.
- JetBrainsMono font family on disk and `/system/etc/fonts.conf`.
- A binary font cache format and a `fontmanager` daemon that serves glyphs.
- `bzdisplayd` takes its glyphs from `fontmanager`.

Exit: the splash shows within 2 s, the bar names each service, the terminal
appears after the fade-out, a font size change applies after a reload.

## v0.9.1: M13 BSL 1.0 API freeze

Theme: the five frozen BSL modules (System, IO, Display, Concurrency,
Diagnostics) are documented, stable and versioned 1.0.0.

- Remove the placeholder modules Crypto, Net and Storage.
- Document every public symbol and mark each function stable or provisional.
- Complete `RwLock` and `Condvar` on futex.
- Remove the `FileSystemWatcher` stub.
- Set the BSL version to 1.0.0 and add one integration test per module.

Exit: `cargo doc` has no warnings, no `todo!` or `unimplemented!` in frozen
modules, BSL integration tests pass.

## v1.0-rc: M14 Integration testing

Theme: the full system test matrix passes inside QEMU.

- A shell-script test suite in `tests/v1.0/` run by `tests/run_all.sh`.
- Kernel tests: syscalls, clocks, memory, signals, VFS, permissions.
- Filesystem, shell conformance, IPC and per-coreutil tests.
- BPM tests for Tiers 1, 2 and 4; service and restart tests.
- Dynamic linker, musl conformance and editor tests.
- Final checks: no reachable stubs, consistent Btrfs root, no kernel panic in
  the log.

Exit: `tests/run_all.sh` exits 0, no kernel panics, the Btrfs root is
consistent.

## v1.0: M15 ISO packaging and release

Theme: `make iso` produces `bazzulto-1.0.iso`, a UEFI-bootable ISO that boots
to a shell in QEMU and in VirtualBox 7.x AArch64.

- ISO layout with the Limine UEFI stub, the kernel and both disk images.
- Limine config and a dedicated `make iso` target; the ISO stays under 3 GiB.
- Boot checks in QEMU and in VirtualBox 7.1+ on Apple Silicon, documented in
  `docs/virtualbox.md`.
- Print the version and build date at boot.
- Release notes in `docs/releases/1.0.md`.

Exit: the ISO boots to the shell in QEMU, and the test suite passes from the
ISO boot. VirtualBox needs PCIe and ACPI, which P1 adds.

The source's v1.0 definition of done also requires every `[STABLE]` syscall to
have a passing test, the wiki documents to be complete, and BSL 1.0.0 with no
`TODO` in frozen modules.

## After 1.0: foundations first (P1 to P6)

Before the network and the toolchain, Bazzulto has to run on more than one
emulated board, keep its data honest, use every core and protect its secrets.
These six milestones come first, in this order, because each one is something
the later work stands on.

```mermaid
flowchart LR
    P1["P1 Real hardware"] --> P3["P3 SMP"]
    P2["P2 Btrfs checksums"]
    P4["P4 Strong cryptography"] --> P5["P5 BSL 1.x additions"]
    P5 --> P6["P6 Windowed display"]
    P3 --> N["N1 to N11"]
    P6 --> N
```

### v1.1: P1 Full HAL and real hardware (PCIe and ACPI)

Design target: the Arm generic platform standards, BSA and BBR (the machines
certified as Arm SystemReady), not any one machine
([ADR 0011](../decisions/0011-generic-arm-platform-baseline.md)). QEMU,
VirtualBox and real boards are validation targets only.

Theme: the main goal of 1.1 is a complete hardware abstraction layer that
learns the machine at boot, so Bazzulto can start running on real PCs. The
kernel stops knowing it is on QEMU `virt`: every address, interrupt, memory
range, core count, clock, screen size and pixel format is read from what the
firmware and the devices report, never assumed.

The rule, binding from 1.1 on: **no code may hardcode a resolution or assume
any hardware it did not discover at run time.** A value that cannot be read
from the machine is either negotiated with the device or refused with a clear
message; it is never guessed.

- Full HAL: every driver and subsystem reaches hardware only through `hal/`;
  ARM-standard drivers (Generic Timer, GIC, PL011/Generic UART; PL031 is
  not a BSA device and stays a devicetree-only option) move out of
  `platform/qemu_virt`, and a check in `make test` forbids board-specific
  code outside the platform layer (bz-cu2).
- Hardware discovery from ACPI (MADT, MCFG, SPCR, GTDT) as well as the DTB.
- PCIe enumeration through ECAM; MSI/MSI-X where the platform has it.
- virtio-pci transport (block, keyboard, later net) next to virtio-mmio.
- NVMe for disks and xHCI for a USB keyboard.
- GIC and timer taken from ACPI; console from SPCR.
- Nothing hardcoded: every address and interrupt comes from firmware tables.

- Plan, phases P0 to P10 and owner decisions: [release 1.1](1.1.md).
- First step (P0, bz-i35.1): the normative baseline
  [arm-platform-baseline.md](../specs/arm-platform-baseline.md), what
  Bazzulto requires, supports and never assumes, taken from BSA, BBR, ACPI,
  the devicetree specification and PSCI; and ACPI/devicetree dumps of QEMU
  `virt`, the Arm FVP and the Raspberry Pi 4 kept as parser fixtures in
  [`tests/firmware/`](../../tests/firmware/README.md).
- ACPI tables read besides MADT, MCFG, SPCR and GTDT: the FADT (PSCI conduit)
  and the IORT (ITS DeviceIDs, DMA coherency). No AML is interpreted.

Exit: the release image boots on any machine that meets the baseline, checked
on QEMU `virt` with ACPI and PCIe-only devices (where the suite passes) and on
at least one machine from another vendor (a VM or real hardware).

### v1.2: P2 Btrfs checksums (bz-npc)

Theme: every block read from disk is checked against its checksum, and a
mismatch is an I/O error, never silent corruption. Item offsets match what
Linux writes, so Linux `btrfs check` accepts Bazzulto volumes.

Exit: a flipped byte in a test image is reported as EIO with the file and
block in the log; `btrfs check` on the host passes for images Bazzulto wrote.

### v1.3: P3 SMP (bz-2sn, N7 brought forward)

Theme: every core runs processes. Secondary cores load the kernel page table,
the scheduler has per-CPU run queues, and every lock and per-CPU assumption
written for one core is revisited.

Exit: the suite passes with `-smp 4`, and a CPU-bound test runs faster on four
cores than on one.

### v1.4: P4 Strong cryptography

Theme: Bazzulto.Crypto in the BSL with a reviewed, constant-time design: a
CSPRNG fed by the hardware (RNDR where present, timer jitter otherwise),
SHA-2, HMAC, and a memory-hard password hash (Argon2id). Account passwords move
to it; old hashes are upgraded at the next successful login.

Exit: published test vectors pass, and `passwd` writes Argon2id hashes.

### v1.5: P5 BSL 1.x additions

Theme: the additions decided for BSL 1.x, as minor versions under the SemVer
policy: Bazzulto.Text (regex, glob, encodings, moved out of coreutils,
bz-p3k), Diagnostics logging and panic backtraces (bz-67u), and Timers on
epoll and timerfd (bz-7n6).

Exit: coreutils use Bazzulto.Text; every new item has a stability note and
tests.

### v1.6: P6 Windowed display (bz-3ef)

Theme: the foundations for leaving the text terminal behind. Applications get
windows through the display protocol (RFC 0010): shared pixel buffers over
file-backed `MAP_SHARED` (bz-6mm), a compositor in `bzdisplayd`, keyboard
events routed to the focused window, and the console as a terminal-emulator
window over a PTY with a real line discipline (bz-hvx). A TUI toolkit and,
later, a graphical toolkit build on it.

Exit: two applications draw in separate windows at once, focus moves between
them, and the shell runs inside a terminal window.

## Theme of v2.0: connected and buildable

v2.0 makes Bazzulto an OS where you can use a network, write and compile
programs on the system, install software without rebuilding the disk image,
and run on multiple cores.

## Excluded from v2.0

- A desktop environment. P6 provides windows and a compositor; desktop
  applications and a graphical toolkit come after v2.0.
- Audio (v3.0).
- Full USB support.
- `rustc`, GCC and Clang, which are still too complex.
- LLVM as a backend.
- A symbolic debugger.
- Containers and namespaces.
- Virtualization (KVM).
- Filesystem encryption.
- A Bluetooth stack.

## Dependency order to v2.0

```
N1 → N2 → N3
N3 → N6        (baz downloads from a repository)
N4 → N5 → N6   (baz builds from source)
N6 → N8        (baz reads the permission section at install time)
N7             (done early as P3)
N8 → N9
N1, N4 → N10
```

## v1.7: N1 VirtIO-net driver and TCP/IP stack

Theme: the kernel sends and receives packets on the QEMU network, using
smoltcp (pure Rust, no_std) for TCP/IP.

- VirtIO-net driver following the VirtIO block driver pattern: RX and TX
  queues, RX interrupt, MAC address.
- smoltcp integrated with only the features it needs; a `Device` adapter over
  the driver.
- A global network interface with IP, gateway and MTU 1500, polled from the
  scheduler tick.
- An internal kernel socket layer that N2 builds on.
- QEMU runs with a user-mode network; the kernel answers ICMP echo.

Exit: the kernel answers ping from the host and does not panic under packet
load.

## v1.8: N2 BSD socket API for AF_INET and AF_INET6

Theme: the existing socket syscalls support `AF_INET` and `AF_INET6`, so
userspace can open TCP and UDP connections.

- TCP and UDP over smoltcp through `socket`, `bind`, `connect`, `listen`,
  `accept`, `send`, `recv`, plus `sendto`/`recvfrom`.
- `getaddrinfo` in musl with literal IPs only until N3.
- `setsockopt`/`getsockopt` with the common options.
- epoll readiness for network sockets.
- A TCP echo server test.
- A first `Bazzulto.Net` API: `TcpStream`, `TcpListener`, `UdpSocket`.

Exit: an HTTP request to a literal IP returns a response and the echo server
works from the host.

## v1.9: N3 DHCP, DNS and network tools

Theme: the system configures its network by DHCP, resolves names and ships
basic network tools.

- `bzdhcpd` daemon: full DHCP exchange, lease file and renewal.
- A new `ifconfig` syscall to apply the lease.
- DNS through musl's resolver with `/system/etc/resolv.conf` and
  `/system/etc/hosts`.
- Tools: `ping`, `ifconfig`, `netstat`, `wget` (HTTP only), `nc`, `host`.
- `bzdhcpd` joins the boot graph as optional; `bzsplash` shows a network
  phase.

Exit: the system gets an IP by DHCP, `ping 1.1.1.1` works, `host google.com`
resolves, `wget http://example.com/` downloads.

## v1.10: N4 TCC compiler, assembler and ar

Theme: a programmer can write and compile C programs on Bazzulto itself.

- Build TCC (mob branch) for AArch64 against musl, with a sysroot under
  `/system`.
- TCC config and the musl startup objects (`crt1.o`, `crti.o`, `crtn.o`).
- Verify the AArch64 calling convention, stack alignment and relocations.
- Support `tcc -run`; install `tcc`, `libtcc.so` and `tcclib.h`.
- Add `as`, `ar` and GNU `make` built against musl.
- Compiler tests: hello, structs, dynamic linking, libtcc at runtime.

Exit: `tcc -run` prints `ok`, `tcc -o hello hello.c` produces a working
binary, `make` runs a basic Makefile.

## v1.11: N5 Minimal C++ standard library

Theme: basic C++ programs compile and run. The goal is the common cases, not
full C++23.

- Choose uClibc++ for v2.0; a move to full libc++ is post-v2.0.
- Build it against musl as `libstdc++.so.6` and `libstdc++.a`.
- Runtime support: `new`/`delete`, basic RTTI, exceptions through libunwind
  or terminate-on-exception, static initializers.
- BSL C++ headers can now expose C++ classes.
- Test how far TCC's C++ support goes, or document cross-compiling C++ on the
  host.

Exit: a program using `std::string`, `std::vector` and `std::cout` compiles
and runs, and `new`/`delete` do not leak.

## v1.12: N6 Package manager (baz)

Theme: `baz` installs, removes, lists and searches packages from an HTTP
repository, with a BPM permission dialog at install time.

- `.bpkg` format: a zstd tarball with `manifest.toml`, files, optional
  install scripts and `permissions.bpm`.
- A repository index and package URLs, plus a local repository folder.
- `baz install`, `remove`, `update`, `upgrade`, `list`, `search`, `info`.
- A local database of installed packages, without a daemon.
- BPM Tier 3 dialog on install; approval writes a policy entry.
- `baz build` packages a project built with `tcc`/`make`.

Exit: `baz install hello` downloads, verifies and installs, `hello` runs,
`baz remove hello` removes it, `baz search editor` shows results.

## N7 SMP multi-core: moved to P3

SMP is done before the network, as P3 (v1.3); see above.

## v1.14: N8 Binary Permission Model Tier 3

Theme: binaries declare their permissions in an ELF `.bazzulto_permissions`
section and the user sees exactly which namespaces they request.

- Prerequisites carried over from M5: connect the policy store to exec (grant
  once, never ask again) with a new store syscall, and route prompts to the
  blocked process's TTY with new syscalls.
- Parse the `.bazzulto_permissions` section and send it with the hash.
- A `permissiond` dialog that lists each namespace in plain words, with
  Permanent, Session, Once and Never.
- Sensitivity levels: consent, authenticated (password first) and impossible
  (always rejected).
- Persist Permanent and Never as policy entries; keep Session in memory.
- Rust and C macros that emit the section; `baz install` shows the same
  dialog.

Exit: a declaring binary shows the dialog on first run, Permanent survives
reboots, Never gives `EPERM`, `readelf -S` shows the section.

## v1.15: N9 Security hardening

Theme: finish the hardening pieces left out of v1.0.

- Ed25519 signature check for system binaries at exec, signed at build time
  by a host `bzsign` tool.
- `sys_restrict_self()`: an irreversible capability reduction.
- `sys_request_cap()`: runtime capability requests with rate limiting.
- seccomp strict mode only (read, write, exit, sigreturn).
- TOCTOU-safe `copy_from_user` under SMP.
- Thread-safe ASLR entropy with per-CPU mixing.
- A separate security audit log in `/data/logs/security.log`.

Exit: an unsigned system binary gets `EPERM`, `sys_restrict_self()` is
irreversible, seccomp strict blocks other syscalls, the audit log records BPM
events.

## v2.0-rc: N10 BSL v2.0 (Crypto, Net, Storage)

Theme: the three BSL modules left out of v1.0 are complete, documented and
frozen.

- `Bazzulto.Crypto`: SHA-256/512, BLAKE3, HMAC, AES-GCM, ChaCha20-Poly1305,
  Ed25519, X25519, PBKDF2, HKDF, and a secure RNG.
- `/dev/random` and `/dev/urandom` in devfs.
- `Bazzulto.Net`: TCP, UDP, DNS, address types and a minimal HTTP client
  without TLS.
- `Bazzulto.Storage`: block devices, partitions, volume info, mount
  notifications.
- Freeze the three APIs and set the BSL version to 2.0.0, as M13 did for 1.0.

Exit: the APIs are documented and frozen, integration tests pass, SHA-256
matches known vectors, `TcpStream::connect("example.com:80")` connects.

## v2.0: N11 Integration, testing and release

Theme: the full system passes an extended test suite and the v2.0 ISO boots in
QEMU and VirtualBox with networking.

- New tests in `tests/v2.0/`: network, compiler, packages, SMP, BPM Tier 3,
  crypto, seccomp.
- `make iso` produces `bazzulto-2.0.iso` with TCC, make, ar, uClibc++, network
  tools, `baz` and the musl and BSL v2 headers.
- VirtualBox with a NAT adapter gets DHCP and can ping and download.
- Release notes in `docs/release/v2.0.md`.

Exit: `tests/run_all_v2.sh` passes on the ISO build, the network works in QEMU
and VirtualBox, TCC compiles a C program, `baz install` works.

## Beyond v2.0

The v2.0 source lists these as natural v3.0 areas, without commitment: GUI and
compositor, native GCC or Clang, a debugger, audio, USB, filesystem
encryption, TLS/HTTPS and SSH, containers, virtualization, and an installer to
real disks.

## Source documents

The original Spanish roadmaps keep the full task lists, file paths and code
samples:

- `docs/releases/archive/roadmap-1.0.es.md` (milestones M1 to M15).
- `docs/releases/archive/roadmap-2.0.es.md` (milestones N1 to N11).
