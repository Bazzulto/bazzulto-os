# Bazzulto OS

Bazzulto is an operating system for 64-bit Arm (AArch64), written from scratch
in Rust. It boots through UEFI on QEMU, runs its own init system, shell,
display server and tools, and runs ordinary C programs on a patched musl libc.

It is an academic project with a real goal: to become an operating system
you can actually use, and to be one you can learn from while it gets there.

## Why Bazzulto exists

**To learn how an operating system really works, by building one end to
end.** Not a toy that prints "hello" and halts, but a system that boots
through real firmware, manages memory and processes, has a file system that
survives a power cut, schedules, handles signals and job control, and runs
software written for POSIX. Every subsystem is built here, so every
subsystem can be understood here.

**To be read, not only run.** The code is written like an annotated textbook:
comments explain why a register is written, what the standard says and what
would break otherwise (in the spirit of xv6). Every subsystem has a README,
decisions are recorded as ADRs, and contracts are written as specs. If you
want to know how a key press reaches the shell, or how a write reaches the
disk, the answer is meant to be findable.

**To be built to professional standards.** Hobby does not mean careless.
Hardware facts are cited from the Arm Architecture Reference Manual and the
platform specifications, never guessed; the system call ABI is frozen; every
change passes a regression suite of more than 300 cases that boots the
system in QEMU and types commands into it. From 1.1 on, no code may assume
hardware it did not discover at run time.

**To try ideas, not only copy Unix.** Bazzulto is POSIX-compatible where
programs expect it, and its own where there is a better idea to explore:

- the **Binary Permission Model**, where a program outside the system
  directories must be approved before it runs, and the answer is remembered
  by the program's identity, not its name;
- system calls that can only be made through the **vDSO**, so a program that
  traps into the kernel from anywhere else is killed;
- the **Bazzulto Standard Library (BSL)**, a Rust library with a .NET-like
  shape (`File`, `Directory`, `Stream`, `DateTime`) and a stability promise;
- **Bazz**, a programming language for the system, developed in its own
  repository ([Bazzulto/bazz](https://github.com/Bazzulto/bazz)).

## Where it is today

**1.0 (release candidate):** runs on QEMU `virt`. The
[1.0 release notes](docs/releases/1.0.md) list what works, each item backed
by a test case. In short:

- UEFI and Limine boot, a Rust kernel at EL1, `bzinit` as PID 1 with service
  restart policies, logs and a control tool (`bzctl`);
- processes, threads, signals, job control, pipes, FIFOs, Unix sockets,
  `poll` and `epoll`;
- Btrfs as the root file system, with a write cache and crash-safe commits;
- a POSIX-style shell, coreutils, a text editor and account tools (`passwd`,
  `useradd`, `su`);
- a terminal display with colors, scrollback and xterm-style escape
  sequences;
- static and dynamically linked C programs on musl, and native Rust programs
  on the BSL.

**1.1 (in progress):** run on generic Arm machines, not only QEMU. The kernel
learns the machine from the firmware (ACPI or a devicetree) following the Arm
platform standards (BSA and BBR), and gains PCIe, NVMe, SATA and USB keyboard
support. See the [1.1 plan](docs/releases/1.1.md) and the
[roadmap](docs/releases/roadmap.md) for what comes after: networking, a
windowed display and a toolchain on the system.

## How it boots

```mermaid
flowchart LR
    FW["UEFI firmware"] --> L["Limine bootloader"]
    L --> K["bazzulto.elf (Rust kernel, EL1)"]
    K --> I["bzinit (PID 1)"]
    I --> D["bzdisplayd"]
    I --> P["permissiond"]
    I --> S["sh"]
```

Start reading at [ARCHITECTURE.md](ARCHITECTURE.md), then the
[boot walkthrough](docs/explanation/walkthroughs/boot-to-shell.md), which
follows the code from the firmware to the shell prompt.

## Try it

Download `bazzulto.qcow2` from the
[latest release](https://github.com/Bazzulto/bazzulto-os/releases) and boot it
with QEMU; the exact command, default users and known limits are in the
[1.0 release notes](docs/releases/1.0.md#installing-and-running).

## Build it

**Prerequisites** (macOS: `bash scripts/setup-macos.sh`, or
`brew install qemu xorriso aarch64-elf-gcc rustup`):

- `aarch64-elf-gcc` and `aarch64-elf-ld` (cross toolchain, also builds musl);
- `rustup` (the nightly toolchain is pinned in `rust-toolchain.toml`);
- QEMU (`qemu-system-aarch64`) with `edk2-aarch64-code.fd`;
- `xorriso` (only for `make iso`).

```bash
git submodule update --init

make              # kernel, userspace, musl (first time) and disk images
make run          # boot it in QEMU, with a window
make test         # host unit tests, then the QEMU regression suite
make release      # the self-contained bazzulto.qcow2 and its checksum
make test-release # the regression suite booted from that image alone
```

More in [docs/guides/build-and-run.md](docs/guides/build-and-run.md) and
[docs/guides/run-the-tests.md](docs/guides/run-the-tests.md). To write your
first program for Bazzulto, see
[docs/guides/write-a-first-program.md](docs/guides/write-a-first-program.md).

## Project layout

| Path | What lives there |
|---|---|
| `kernel/` | The Rust kernel: boot, memory, scheduler, system calls, file systems, IPC, drivers, the permission model |
| `userspace/system/` | `bzinit`, `bzdisplayd`, `permissiond`, `bzctl`, `bzpermctl` |
| `userspace/programs/` | `sh`, coreutils, the `edit` text editor, account tools and their host tests |
| `userspace/libraries/bsl/` | The Bazzulto Standard Library (Rust) |
| `userspace/libraries/libbsl/` | `libbsl.so.1`, the BSL's C interface |
| `userspace/libraries/libc/` | The musl submodule and Bazzulto's patch overlay |
| `tests/` | C and Rust test programs, firmware fixtures and the QEMU regression runner |
| `tools/` | Host tools that build the disk images |
| `esp/` | The UEFI boot partition (Limine configuration) |
| `docs/` | Releases and roadmap, ADRs, specs, guides, walkthroughs, known debt |

## Documentation

- [ARCHITECTURE.md](ARCHITECTURE.md): the map of the system.
- [docs/decisions/](docs/decisions/): why things are the way they are (ADRs).
- [docs/specs/](docs/specs/): the contracts (system call ABI, permission
  model, BSL stability, the Arm platform baseline).
- [docs/debt/](docs/debt/): what is known to be missing or wrong.

## Third-party components

- [musl](https://musl.libc.org/), the C standard library, as a git submodule
  at `userspace/libraries/libc/musl/`, unchanged; Bazzulto's changes are an
  overlay in `userspace/libraries/libc/patches/musl/` copied on at build time.
  MIT licence (`userspace/libraries/libc/musl/COPYRIGHT`).
- [Limine](https://limine-bootloader.org/), the bootloader. BSD-2-Clause.
- [fontdue](https://github.com/mooman219/fontdue), the font rasterizer used by
  the BSL. MIT or Apache-2.0.
- Firmware table fixtures under `tests/firmware/` come from QEMU, Linux and
  the Raspberry Pi 4 UEFI firmware, each under its own licence; see
  [tests/firmware/README.md](tests/firmware/README.md).

## License

MIT, see [LICENSE](LICENSE).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).
