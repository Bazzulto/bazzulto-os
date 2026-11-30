# Bazzulto OS

Bazzulto is an AArch64 operating system built from scratch in Rust, designed
with professional standards: correct boot assumptions, documented hardware
contracts, and well-defined subsystem boundaries.

## Architecture

```
QEMU virt  →  UEFI (edk2)  →  Limine  →  bazzulto.elf (Rust kernel)
                                              ↓
                                         bzinit (PID 1, service manager)
                                              ↓
                                     bzsh / bzdisplayd / drivers …
```

The kernel is pure Rust (`kernel/`). All userspace — including the init system,
shell, display server, and utilities — is also Rust (`userspace/bin/`), built
against the Bazzulto Standard Library (`userspace/lib/bsl/`).

## Features

- **UEFI boot** via Limine — no BIOS, no legacy hardware
- **Pure Rust kernel** — AArch64 EL1, no C
- **ELF64 loader** with ASLR, guard pages, and 8 MiB user stacks
- **vDSO** — syscall numbers are never baked into compiled binaries
- **VFS** — Btrfs (root), FAT32, tmpfs, devfs, procfs
- **Slab allocator** — 10 power-of-two size classes, 64 KB arenas
- **Round-robin scheduler** with 32 768 PID slots
- **bzinit** — dependency-ordered service manager (PID 1)
- **sh** — POSIX-style interactive shell
- **musl libc** — static and dynamically linked C programs, pthreads, signals
- **bzdisplayd** — userspace display server via framebuffer

## Building

**Prerequisites** (macOS: `bash scripts/setup-macos.sh`, or
`brew install qemu xorriso aarch64-elf-gcc rustup`):

- `aarch64-elf-gcc` / `aarch64-elf-ld` (cross toolchain, also builds musl)
- `rustup` — the nightly toolchain is pinned in `rust-toolchain.toml`
- QEMU (`qemu-system-aarch64`) with `edk2-aarch64-code.fd`
- `xorriso` (only for `make iso`)

```bash
git submodule update --init

# Full build: kernel, userspace, musl (first time) and disk images
make

# Run in QEMU
make run

# Host unit tests + headless QEMU regression suite
make test

# Release build + run
make run-release

# Self-contained release disk (bazzulto.qcow2 + .sha256) and its test run
make release
make test-release

# Build a single userspace crate
make bsl-crate CRATE=bzinit

# Clean everything
make clean
```

## Running a release

`bazzulto.qcow2` boots on its own: bootloader, kernel, root and home are
partitions of one disk. Requirements, the QEMU command, default users and
known limits are in [docs/releases/1.0.md](docs/releases/1.0.md).

## Project layout

```
kernel/          Rust kernel source
userspace/
  system/        bzinit, bzdisplayd, permissiond, bzctl
  programs/      sh, coreutils, sh-tests and coreutils-tests (host unit tests)
  libraries/
    bsl/         Bazzulto Standard Library (Rust)
    libbsl/      libbsl.so.1 (C ABI shared library)
    libc/        musl submodule + Bazzulto patch overlay
  config/        service definitions, passwd, disk mounts
  assets/        fonts
tests/           C test programs and the QEMU regression runner
tools/           host tools that build the disk images
esp/             UEFI boot partition (EFI + Limine config)
docs/            roadmaps, technical debt, feature specs
```

## Third-party components

### musl libc

Bazzulto includes [musl](https://musl.libc.org/) as a git submodule at
`userspace/libraries/libc/musl/`.

musl is an MIT-licensed implementation of the standard C library written by
Rich Felker and contributors. It targets the Linux syscall API; the Bazzulto
port overlays the files in `userspace/libraries/libc/patches/musl/` (syscall
numbers, vDSO syscall entry, raw-`svc` assembly, passwd paths) onto the
submodule at build time and keeps the rest of musl unchanged.

- Homepage: <https://musl.libc.org/>
- Repository: <https://git.musl-libc.org/cgit/musl>
- License: MIT — see `userspace/libraries/libc/musl/COPYRIGHT`

## License

MIT — see [LICENSE](LICENSE).

## Contributing

See [CONTRIBUTING.md](CONTRIBUTING.md).
