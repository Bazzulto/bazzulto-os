# Build and run Bazzulto

This guide takes a fresh clone on macOS to a shell prompt in QEMU.
Every command runs from the repository root. The targets are defined in the root [`Makefile`](../../Makefile).

## 1. Install the toolchain

```bash
bash scripts/setup-macos.sh
```

The script installs QEMU (with the edk2 UEFI firmware), `xorriso`, `aarch64-elf-gcc` and Rust through `rustup`.
The Rust nightly is pinned in [`rust-toolchain.toml`](../../rust-toolchain.toml).
Instead of the script you can run `brew install qemu xorriso aarch64-elf-gcc rustup`.

Limitation: the `Makefile` expects the firmware at `/opt/homebrew/share/qemu/edk2-aarch64-code.fd` (`UEFI_FW`) and opens the window with `-display cocoa`, so `make run` works on Apple Silicon macOS as is. On other hosts, override `UEFI_FW` (`make UEFI_FW=...`) and use `make debug-run`.

`cargo` is taken from `PATH`; override it with `make CARGO=/path/to/cargo`.

## 2. Build

```bash
make
```

This builds the kernel, the userspace programs, `libbsl.so.1` and the C test programs, then writes two Btrfs disk images:
`disk.img` (label `BAZZULTO`, mounted at `/`) and `disk2.img` (mounted at `/home/user`).
On a fresh clone the first build also patches and builds musl (`make musl`), because the C tests need its sysroot.
After you change a file in `userspace/libraries/libc/patches/musl/`, run `make musl` yourself.

## 3. Run

| Command | What it does |
|---|---|
| `make run` | Boots QEMU in a window. Keyboard input goes to the window. |
| `make debug-run` | Boots without a window; the serial console is on your terminal. |
| `make debug-gdb` | Like `debug-run`, but QEMU waits for GDB on port 1234 (`-s -S`). |
| `make run-release` | Boots a release (optimized) kernel. |

Every run target attaches both disks with `snapshot=on`: changes made inside the guest are discarded when QEMU exits.

The boot path is UEFI firmware, then Limine, then the kernel, then `bzinit`, which starts `bzdisplayd`, `permissiond` and `sh`.
The walkthrough [boot-to-shell](../explanation/walkthroughs/boot-to-shell.md) explains each step.

## 4. Boot from the ISO

```bash
make iso        # bazzulto.iso: Limine and the kernel only
make run-iso    # boots the ISO; disk.img is still attached as the root disk
```

Limitation: the ISO does not contain the root filesystem (bz-mi0). See [ADR 0006](../decisions/0006-single-gpt-qcow2-release-image.md).

## Next

- [Run the tests](run-the-tests.md)
- [Write a first program](write-a-first-program.md)
