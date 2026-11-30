# RFC 0001: Bazzulto Developer Experience 1.0

- Status: draft
- Start date: unknown
- Tracking issue: none

Note: this RFC predates the template and keeps its own numbered sections instead of the template's headings.

**Status:** Proposal (design spec). Nothing in this document is implemented
unless it is marked **[exists]**.
**Area:** host tooling (`bzdev`, SDK), `userspace/system/permissiond`,
`userspace/system/bzpermctl`, new `bzinstall` / `bztrust`,
`kernel/src/crypto/binary_hash.rs`, `kernel/src/permission/`, `Makefile`.
**Related:** [Binary Permission Model](../specs/binary-permission-model.md),
[App Permission Model](../specs/app-permission-model.md),
[Bazzulto.Crypto](../specs/bazzulto-crypto.md),
[System Files and Folder Structure](../specs/system-files-and-folders.md),
[Roadmap](../releases/roadmap.md) (M13-M15, N4, N6, N8, N9, N10).

Markers used throughout:

| Marker | Meaning |
|---|---|
| **[exists]** | Present in the repository today; file cited. |
| **[partial]** | Some of it exists; the gap is stated. |
| **[proposed]** | New in this spec. |
| **[unverified]** | I could not confirm it from code or a primary source. |

---

## 1. Goals, non-goals, glossary

### 1.1 Why this document

Today the only way to get a program onto Bazzulto is to add it to the
repository and to the `DISK_FILES` list in the `Makefile`, which bakes it
into `disk.img` at `/system/bin` or `/data/test` **[exists]** (`Makefile`,
`_BSL_BIN_MAPPINGS` and `DISK_FILES`). There is no SDK, no app format, no
installer and no notion of who wrote a binary. A third party cannot ship
anything without forking the OS.

The owner likes Apple's model: Developer ID, code signing, notarization,
entitlements, `.app` bundles, Gatekeeper, sandbox. This spec takes the ideas
that make sense on a single offline machine and drops the ones that need a
vendor's online service.

### 1.2 Goals

1. A developer on macOS or Linux can go from nothing to a running "hello"
   on Bazzulto in under 15 minutes, in Rust or C.
2. A developer can ship a **signed package** that another Bazzulto machine
   can verify **offline**, and the user sees *who* made it before running it.
3. Updates from the same developer keep the user's grants; a package from a
   different key cannot impersonate an installed app.
4. Every new trust decision builds on the Binary Permission Model (BPM) that
   is already in the kernel and `permissiond`, instead of a parallel system.
5. Binary compatibility rules are written down and tied to things that are
   already frozen: syscall numbers and the vDSO address.
6. Each decision states why, and which alternatives were rejected.

### 1.3 Non-goals for DX 1.0

- An app store, online notarization, or any network service (the guest has
  no network until v1.1-v1.3, [roadmap](../releases/roadmap.md) N1-N3).
- A GUI app model. There is no compositor before v3.0 (Roadmap-v2,
  "What is left for v3.0"); "apps" in 1.0 are terminal programs.
- Kernel-side signature verification at every `exec`. That is N9.1 (v1.9)
  and is designed here as a later phase (section 9).
- Rust `std`. 1.0 stays `no_std` + `alloc` (section 2.5).
- Hardware-backed keys (TPM, secure enclave). QEMU `virt` has no TPM
  (BPM doc, "Future - TPM binding").

### 1.4 Glossary

| Term | Meaning in Bazzulto |
|---|---|
| **SDK** | Versioned host-side bundle: sysroot, BSL sources, linker script, tools, runtime images, docs. |
| **`bzdev`** | Host CLI that drives the SDK (`new`, `build`, `package`, `sign`, `run`, `test`, `debug`). |
| **Bundle** | Directory `<Name>.bzapp/` holding a manifest, executables, resources and `_CodeSignature/`. |
| **Package (`.bpkg`)** | A bundle archived as a tar file; the unit you copy to another machine. Name taken from Roadmap-v2 N6.1. |
| **App ID** | Reverse-DNS identifier, e.g. `dev.ada.hello`. Unique per machine. |
| **ELF identity** | SHA-256 over the bytes of an executable that decide how it is loaded. Today: `binary_hash` over `PT_LOAD` segments **[exists]** (`kernel/src/crypto/binary_hash.rs`). |
| **Code Directory (BZCD)** | Signed, canonical list of every file in a bundle with its hash. Named after Apple's CodeDirectory. |
| **Signature (BZSG)** | Ed25519 signature over a Code Directory plus the certificate chain. |
| **Certificate (BZCT)** | A key statement: "this Ed25519 public key belongs to developer X, valid for these uses", signed by an issuer. |
| **System root** | The Bazzulto owner's offline Ed25519 key. Its public half ships in the OS. |
| **Developer ID** | A BZCT issued by the system root to a developer key. |
| **Local developer key** | A self-signed developer key that an admin trusted on one machine. |
| **Permission** | A path pattern the *user* grants (`//user:/documents/**`). From the App Permission Model. |
| **Entitlement** | A capability the *signer* vouches for and the user cannot grant alone (e.g. mount). Maps to `ActionPermission` **[exists]** (`kernel/src/permission/mod.rs`). |
| **Policy record** | File in `/system/config/policies/` that remembers a decision about an executable **[exists]** (`userspace/system/permissiond/src/main.rs`). |
| **Receipt** | Installer record of what a package put on disk, for uninstall and update. |

---

## 2. Where we start: what exists today

Grounding for everything below. Each line was checked in the code.

| Area | State | Evidence |
|---|---|---|
| Rust target | `aarch64-unknown-none`, `no_std`, `build-std = core, alloc, compiler_builtins` | `userspace/.cargo/config.toml` |
| Toolchain pin | `nightly-2026-05-01`, components `rust-src`, `llvm-tools` | `rust-toolchain.toml` |
| Linker script | `userspace/bsl.ld`: base `0x200000`, three `PT_LOAD` (R, RX, RW), 4 KiB alignment, **discards `.note*`** | `userspace/bsl.ld` |
| How a crate gets `bsl.ld` | A per-crate `build.rs` emits `-T.../bsl.ld`. Crates without one link without it: `bzpermctl` has no `build.rs` and its segments sit at `0x21169c` (not 4 KiB aligned) while `sh` and `hello` start at `0x200000` | `aarch64-elf-readelf -l` on `userspace/target/aarch64-unknown-none/release/{bzpermctl,sh,hello}` |
| Program entry | `_start(argc, argv, envp) -> !`, then `bazzulto_system::init_with_args_envp` | `userspace/system/permissiond/src/main.rs`, `Bazzulto.System/src/lib.rs` |
| BSL crates | `Bazzulto.System`, `.IO`, `.Display`, `.Concurrency`, version `1.0.0`; every public item carries `Stability: stable` or `provisional` (`raw`, `vdso` are provisional) | `userspace/libraries/bsl/*/Cargo.toml`, `Bazzulto.System/src/lib.rs` header |
| C toolchain | `aarch64-elf-gcc -nostdlib` + musl sysroot + `crt1.o/crti.o/crtn.o` + `libgcc`; static with `-T userspace/bsl.ld`, dynamic with `-dynamic-linker /system/lib/ld-bazzulto.so.1` | `Makefile`, `TEST_CC` and the `tests/libc/%` / `tests/dynlink/%` rules |
| C Bazzulto API | `libbsl.so.1` + `include/bazzulto/{system,diagnostics}.h`, calls the vDSO at `0x1000 + 8*N` | `userspace/libraries/libbsl/libbsl.c` |
| Syscall rule | Only the vDSO page may execute `svc`; anything else gets SIGSYS | `kernel/src/vdso/mod.rs` header, `kernel/src/arch/arm64/exceptions/mod.rs:374` |
| ABI freeze | Compile-time asserts on every syscall number; vDSO VA `0x1000` "permanent" | `kernel/src/vdso/abi_verify.rs`, `VDSO_BASE_VA` in `kernel/src/vdso/mod.rs` |
| Getting files into the guest | Baked into `disk.img` by `tools/mkfs_btrfs` (`host:target`, `DIR:`, `TREE:`) | `Makefile` `disk-image` |
| Persistence | QEMU attaches both disks with `snapshot=on`: **every write in the guest is lost at power-off** | `Makefile` `QEMU_COMMON` |
| Directories ready for apps | `/apps`, `/home/user/.bin`, `/home/user/.lib`, `/system/config/policies` are created empty | `Makefile` `BSL_DIRS` |
| BPM at exec | Kernel reads the whole ELF into memory, hashes `PT_LOAD` segments, Tier 1 by path prefix `/system/bin`, otherwise asks `permissiond` (or Tier 4 if it is not running) | `kernel/src/systemcalls/process.rs:513-612` |
| permissiond | Answers only **allow (inherit parent permissions) or deny**; asks `yes/No/always/never` on the terminal; persists `always`/`never` | `userspace/system/permissiond/src/main.rs` |
| Policy record | `/system/config/policies/<64 hex>`: first line `allow` or `deny`, second line the binary path | same file; `bzpermctl` writes the same format |
| Kernel policy store | `PolicyStore` with a `key = value` text format exists but is **not used** | `kernel/src/permission/policy_store.rs`, `docs/debt/security-permissions.md` |
| Granting patterns | Kernel accepts `decision = 1` with comma-separated patterns from permissiond, but permissiond never sends it | `kernel/src/systemcalls/bpm.rs:108-133` |
| Path enforcement | Pattern check runs only when the path string starts with `//`; an empty grant set means allow all | `kernel/src/systemcalls/io.rs:213`, `permission_allows` in `kernel/src/permission/mod.rs` |
| Crypto | Kernel has SHA-256 only; no Ed25519, no SHA-512, no `Bazzulto.Crypto` crate in the workspace | `kernel/src/crypto/`, `userspace/Cargo.toml` |
| Crash output | `[fault] SIGSEGV pid=...` on the UART only | `kernel/src/arch/arm64/exceptions/mod.rs:421` |
| GDB | `make debug-gdb` runs QEMU with `-s -S` for the kernel | `Makefile` |
| Test harness | `tests/run_qemu.py` types commands through the QEMU monitor and reads `[stdout]`/`[stderr]` lines from serial; `CASES` table | `tests/run_qemu.py` |
| `tar` | Exists in coreutils and is tested round-trip | `userspace/programs/coreutils/src/bin/tar.rs`, `tests/run_qemu.py:81` |
| TOML parser | A small one exists in bzinit | `userspace/system/bzinit/src/toml_parser.rs` |

### 2.1 Findings that shape this design

These came out of reading the code. Each one changes a decision below.

1. **The ELF identity does not cover the ELF header or the program headers.**
   `binary_hash` hashes only the file ranges of `PT_LOAD` segments. With
   `bsl.ld`, the first `PT_LOAD` of `hello` starts at file offset `0x10000`,
   so `e_entry`, `p_vaddr`, `p_flags` and `PT_INTERP` are outside the hash.
   Someone can change the entry point or make a segment writable without
   changing the identity, and an existing `allow` record still matches.
   DX 1.0 fixes this with **identity v2** (section 4.3).
2. **Path permissions are not enforced for POSIX paths.** `/home/user/x`
   never reaches the pattern check (`io.rs:213` tests `starts_with("//")`).
   Declared permissions would be cosmetic. DX 1.0 therefore ships signing
   and identity first, and turns on permission enforcement with N8 (section 5).
3. **`bsl.ld` discards `.note*`.** Any plan that stores a signature or a GNU
   build-id in a note section (the BPM doc proposes a `.baz_sig` note) would
   be silently dropped by the linker. Section names in this spec avoid
   `.note`.
4. **A per-crate `build.rs` is a footgun.** `bzpermctl` shows that forgetting
   it changes the binary layout. The SDK injects the linker script from one
   place instead (section 3.3).
5. **The guest disk is snapshot-only.** "Install inside QEMU" disappears on
   reboot unless the run mode says otherwise (section 7.1).
6. **The documents disagree with each other** (section 10.2 lists them). The
   code wins where it exists; this spec picks one answer for the rest.

---

## 3. Toolchain and SDK

### 3.1 What a developer installs

| Host | Packages | Notes |
|---|---|---|
| macOS (Apple Silicon or Intel) | Homebrew `qemu`, `aarch64-elf-gcc`, `aarch64-elf-gdb`, `rustup` | Same set as `scripts/setup-macos.sh` minus `xorriso` (only needed to build ISOs). |
| Linux (Debian/Ubuntu/Fedora) | `qemu-system-aarch64`, `qemu-efi-aarch64` (or `edk2-aarch64`), `gdb-multiarch`, `rustup`, an `aarch64-elf` or `aarch64-linux-gnu` GCC | The Makefile hardcodes `UEFI_FW := /opt/homebrew/share/qemu/edk2-aarch64-code.fd`; the SDK must look the firmware up per host. Firmware paths on Linux distributions are **[unverified]**; `bzdev doctor` probes a list and lets the user override. |
| Windows | Not supported in 1.0. WSL2 with the Linux column should work **[unverified]**. | |

Then one command:

```bash
curl -LO <sdk-url>/bazzulto-sdk-1.0.0-<host>.tar.gz   # or copy it from a USB stick
tar -xzf bazzulto-sdk-1.0.0-<host>.tar.gz -C ~/.bazzulto/sdk
~/.bazzulto/sdk/1.0.0/bin/bzdev doctor                 # checks every tool, prints fixes
```

`bzdev doctor` installs the pinned Rust nightly with `rustup toolchain install`
using the version recorded in the SDK (it must equal `rust-toolchain.toml` of
the OS build that produced the SDK).

**Why a tarball and not a package manager formula.** One artifact works on
both hosts, can be copied offline, and is produced by the same `make` run that
produces the OS, so the sysroot and the OS can never drift. A Homebrew tap
can wrap it later.

### 3.2 SDK layout

```
~/.bazzulto/sdk/1.0.0/
├── VERSION                         # "1.0.0" plus the OS commit it was built from
├── bin/
│   ├── bzdev                       # host CLI (Rust, std)
│   ├── bazzulto-cc                 # C compiler wrapper (shell script)
│   ├── mkfs_btrfs                  # from tools/mkfs_btrfs
│   └── mkfatimg                    # from tools/mkfatimg
├── sysroot/                        # what a C program compiles and links against
│   ├── include/                    # musl headers + include/bazzulto/*.h
│   └── lib/
│       ├── crt1.o crti.o crtn.o
│       ├── libc.a                  # patched musl, static
│       ├── libc.so                 # same file the guest has as /system/lib/ld-bazzulto.so.1
│       └── libbsl.so.1
├── rust/
│   ├── bsl/                        # BSL crate sources, path dependencies
│   │   ├── Bazzulto.System/ Bazzulto.IO/ Bazzulto.Display/ Bazzulto.Concurrency/
│   └── toolchain                   # pinned nightly name, e.g. nightly-2026-05-01
├── lib/
│   └── bsl.ld                      # the one linker script, used by Rust and C
├── runtime/                        # a bootable system to run apps on
│   ├── bazzulto.elf                # kernel
│   ├── esp/                        # Limine + limine.conf
│   ├── disk.img                    # root filesystem, read-only base
│   └── disk2.img                   # home filesystem
├── trust/
│   └── system-root.pub             # public half of the system root (section 4)
├── templates/                      # bzdev new
│   ├── rust-cli/  c-cli/
├── test/
│   └── run_qemu.py                 # the same runner the OS uses
└── docs/                           # developer guide + generated API reference
```

```mermaid
flowchart LR
    subgraph Host["Developer host"]
        SRC["project/ (Bazzulto.toml, src/)"]
        BZDEV["bzdev"]
        CARGO["cargo + pinned nightly"]
        CC["bazzulto-cc (aarch64-elf-gcc)"]
        SYSROOT["sysroot/ + rust/bsl/ + lib/bsl.ld"]
        KEYS["~/.bazzulto/keys/ (developer key)"]
        PKG["Hello-1.0.0.bpkg"]
        DEV["dev.img (FAT32 drop disk)"]
    end
    subgraph Guest["QEMU virt guest"]
        INST["bzinstall"]
        PD["permissiond"]
        K["kernel exec + BPM"]
        APPS["/apps/dev.ada.hello/"]
        POL["/system/config/policies/"]
    end
    SRC --> BZDEV
    BZDEV --> CARGO
    BZDEV --> CC
    CARGO --> SYSROOT
    CC --> SYSROOT
    BZDEV -- "package + sign" --> PKG
    KEYS --> BZDEV
    PKG --> DEV
    DEV -- "virtio-blk, mounted read-only" --> INST
    INST --> APPS
    INST --> POL
    K -- "hash, path" --> PD
    PD --> POL
```

### 3.3 Rust entry point

Rust programs stay on `aarch64-unknown-none` with `build-std`, exactly like
the OS's own programs, so there is one code path to keep working.

**Decision: the SDK injects the linker script; projects carry no `build.rs`.**
`bzdev build` runs `cargo build` with
`CARGO_TARGET_AARCH64_UNKNOWN_NONE_RUSTFLAGS="-C link-arg=-T<sdk>/lib/bsl.ld -C force-frame-pointers=yes"`.

- *Why:* finding 4. Every binary gets the same layout without the developer
  knowing `bsl.ld` exists, and the project stays portable (no absolute path
  in its files). Frame pointers make crash backtraces possible (section 7.3).
- *Alternative: per-crate `build.rs`* (today). Rejected: easy to forget,
  already forgotten once.
- *Alternative: a custom target JSON `aarch64-unknown-bazzulto`.* Cleaner
  long term (it can carry the linker script, `panic=abort`, the OS name for
  `cfg(target_os)`), and it is the natural home for a future `std` port.
  Deferred: it adds a second target to maintain while `aarch64-unknown-none`
  works. Revisit with section 3.5.
- *Alternative: plain `cargo` with a `.cargo/config.toml` holding an absolute
  path.* Works, but breaks when the SDK moves or the project is cloned.

The OS repository should adopt the same injection (one `rustflags` entry in
`userspace/.cargo/config.toml` with a relative path) and delete the copied
`build.rs` files. That is an OS change, listed in section 9.

**BSL as a dependency.** The developer writes `bazzulto-system = "1.0"` in
`Cargo.toml`. `bzdev build` adds
`--config 'patch.crates-io.bazzulto-system.path="<sdk>/rust/bsl/Bazzulto.System"'`
(one entry per BSL crate), so cargo resolves the name to the SDK sources.
Cargo does not expand environment variables in `path =`, so writing the SDK
path into `Cargo.toml` would tie the project to one machine. Building with
plain `cargo` (without `bzdev`) needs the same `[patch.crates-io]` lines in a
git-ignored `.cargo/config.toml`, which `bzdev new` writes. Whether
`[patch.crates-io]` works for a crate name that does not exist on crates.io
under offline mode is **[unverified]**; the fallback is a `path` dependency
written by `bzdev new` into a git-ignored file.

- *Alternative: publish BSL to crates.io.* Rejected for 1.0: the crates only
  build on a nightly with `build-std` for one target, and a public name
  reservation is a commitment the owner has not made.
- *Alternative: a private sparse registry* (static files on any web host;
  cargo supports it). Good for 1.x once there is a website; the host has
  network even though the guest does not.

### 3.4 C entry point: `bazzulto-cc`

A shell wrapper around the exact flags the Makefile already uses for
`tests/libc` (`TEST_CC`), so the SDK and the OS test suite build C the same way.

```sh
#!/bin/sh
# bazzulto-cc: compile and link one C program for Bazzulto (static by default).
SDK="$(cd "$(dirname "$0")/.." && pwd)"
CC="${BAZZULTO_HOST_CC:-aarch64-elf-gcc}"
LIBGCC="$($CC -print-libgcc-file-name)"
exec "$CC" -O2 -g -fno-omit-frame-pointer -nostdlib -static \
    -isystem "$SDK/sysroot/include" \
    -Wl,-z,max-page-size=0x1000 -T "$SDK/lib/bsl.ld" \
    "$SDK/sysroot/lib/crt1.o" "$SDK/sysroot/lib/crti.o" \
    "$@" \
    "$SDK/sysroot/lib/libc.a" "$LIBGCC" "$SDK/sysroot/lib/crtn.o"
```

`bazzulto-cc --dynamic` swaps `-static -T bsl.ld` for
`-Wl,-dynamic-linker,/system/lib/ld-bazzulto.so.1 -Wl,-rpath,/system/lib`
and `-lc -lbsl`, the `tests/dynlink/%` rule.

**Decision: static linking is the default and the only signed form in 1.0.**
The ELF identity covers only the main executable, not the libraries it loads
(`docs/debt/security-permissions.md`, "The hash does not cover shared
libraries"). A signed dynamic app could have its behavior
changed by swapping `/system/lib/libbsl.so.1`. Until identity includes the
library Merkle root (BPM doc, "Merkle root computation"), `bzdev package`
refuses dynamic executables unless `--allow-dynamic` is passed, and the
installer labels them "libraries not covered by signature".

- *Alternative: clang `--target=aarch64-unknown-none`.* Works on both hosts
  without a cross GCC and is a reasonable 1.x option. Not chosen now because
  the OS itself is built and tested with `aarch64-elf-gcc`; two compilers
  double the test matrix. `BAZZULTO_HOST_CC` leaves the door open.

### 3.5 Path to Rust `std`

Three routes, in increasing cost:

| Route | How | Cost | Risk |
|---|---|---|---|
| A. Pretend to be Linux | Build for `aarch64-unknown-linux-musl`, link against Bazzulto's patched `libc.a` | Low | `std` and the `libc` crate also issue raw `syscall(SYS_xxx)` with **Linux numbers** (futex, getrandom, statx). Whether the patched musl `syscall()` maps them to Bazzulto numbers is **[unverified]**. Silent mismatches are likely. |
| B. New tier-3 target `aarch64-unknown-bazzulto` | `std::sys::pal::bazzulto` implemented on BSL (`Bazzulto.System` already has threads, futex, time, process, environment) | High | A rustc fork or upstream tier-3 PR per nightly bump. |
| C. Stay `no_std` | BSL grows to cover what apps need | None | Every crates.io crate that needs `std` is unusable. |

**Recommendation:** C for DX 1.0; spike A in a later phase because it is
cheap to try and would show how far the musl patch layer reaches; B only
if A fails, and only after BSL 2.0 freezes (N10).

### 3.6 Project templates

`bzdev new hello --lang rust` and `bzdev new hello --lang c` produce these
files verbatim (plus a `.gitignore` with `target/` and `.bazzulto/`).

#### Rust

`hello/Cargo.toml`
```toml
[package]
name = "hello"
version = "1.0.0"
edition = "2021"

[[bin]]
name = "hello"
path = "src/main.rs"

[dependencies]
bazzulto-system = "1.0"

[profile.release]
panic = "abort"
opt-level = "s"
debug = true          # bzdev splits debug info out before signing

[profile.dev]
panic = "abort"
```

`hello/rust-toolchain.toml`
```toml
[toolchain]
channel = "nightly-2026-05-01"
components = ["rust-src", "llvm-tools"]
targets = ["aarch64-unknown-none"]
```

`hello/.cargo/config.toml`
```toml
[build]
target = "aarch64-unknown-none"

[unstable]
build-std = ["core", "alloc", "compiler_builtins"]
build-std-features = ["compiler-builtins-mem"]
```

`hello/src/main.rs`
```rust
#![no_std]
#![no_main]

use bazzulto_system::console::Console;
use bazzulto_system::process;

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);

    let name = bazzulto_system::args().nth(1).unwrap_or("world");
    Console::write("Hello, ");
    Console::write(name);
    Console::writeln("!");

    process::exit(0)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    Console::writeln_err("hello: panic");
    process::exit(101)
}
```

Every API used here exists and is marked `Stability: stable`:
`init_with_args_envp` and `args` (`Bazzulto.System/src/lib.rs`),
`Console::{write, writeln, writeln_err}` (`console.rs`), `process::exit`
(`process.rs:241`). The allocator comes from `Bazzulto.System`
(`#[global_allocator]` in `alloc_impl.rs:341`).

`hello/Bazzulto.toml` (the manifest source, section 4.1)
```toml
[app]
id = "dev.ada.hello"
name = "Hello"
version = "1.0.0"
summary = "Prints a greeting."

[requires]
bazzulto = ">=1.0"

[[executable]]
name = "hello"
command = "hello"
```

#### C

`hello/main.c`
```c
#include <stdio.h>

int main(int argc, char **argv) {
    const char *name = argc > 1 ? argv[1] : "world";
    printf("Hello, %s!\n", name);
    return 0;
}
```

`hello/Makefile`
```make
BAZZULTO_SDK ?= $(HOME)/.bazzulto/sdk/1.0.0
CC := $(BAZZULTO_SDK)/bin/bazzulto-cc

hello: main.c
	$(CC) -o $@ main.c

clean:
	rm -f hello
```

`hello/Bazzulto.toml`: same as the Rust one, plus:
```toml
[build]
command = "make"
outputs = ["hello"]
```

### 3.7 The `bzdev` CLI

| Command | Does | 1.0 |
|---|---|---|
| `bzdev doctor` | Checks host tools, firmware, nightly, SDK integrity; prints fixes. | yes |
| `bzdev new <name> --lang rust\|c` | Writes a template (3.6). | yes |
| `bzdev build [--release]` | Rust: `cargo build` with injected flags. C: runs `[build].command`. Then splits debug info: `<exe>` (stripped) + `<exe>.debug`, both named by ELF identity. | yes |
| `bzdev keygen [--name "Ada"]` | Creates an Ed25519 key in `~/.bazzulto/keys/` and a self-signed BZCT. Prints the fingerprint. | yes |
| `bzdev package` | Builds `<Name>.bzapp/` from `Bazzulto.toml` and build outputs, writes the Code Directory, archives `<Name>-<version>.bpkg`. Refuses dynamic executables by default. | yes |
| `bzdev sign <bpkg> [--key ...]` | Signs the Code Directory, embeds the certificate chain. `package` calls it unless `--unsigned`. | yes |
| `bzdev verify <bpkg>` | The installer's checks, on the host. | yes |
| `bzdev run [--persist] [-- args]` | Builds a dev drop disk with the package, boots the SDK runtime, installs and runs the app, streams `[stdout]`/`[stderr]`. | yes |
| `bzdev test` | Runs `tests/*.toml` cases through the QEMU runner (7.5). | yes |
| `bzdev debug` | Boots with the gdbstub and starts GDB with kernel and app symbols loaded (7.4). | yes |
| `bzdev symbolicate <crash.txt>` | Maps crash PCs to source lines using `<exe>.debug` matched by identity. | yes |
| `bzdev request-id` | Writes a certificate signing request file to send to the owner for a Developer ID (4.5). | yes |
| `bzdev publish` | Upload to a `baz` repository. | no (N6) |

**Why one CLI and not "just cargo and make".** Signing, packaging, booting
QEMU with the right disks and attaching GDB are each 5-20 flags long. They
are where a newcomer gives up. The CLI is also where the compatibility rules
live, so they are enforced instead of documented.

### 3.8 Version and ABI compatibility rules

Adopted for BSL 1.0; the binding text, with the rules this section left open, is [`docs/specs/bsl-stability.md`](../specs/bsl-stability.md).

The rules follow from how a Bazzulto program is built: BSL and musl are
**linked statically into the app**, so the only thing an installed binary
shares with the OS at run time is the kernel interface.

| Layer | Rule | Source of the guarantee |
|---|---|---|
| Syscall numbers | Never renumbered, never reused. | `kernel/src/vdso/abi_verify.rs` (build fails otherwise) |
| vDSO location | Code page at VA `0x1000`, data page at `0x3000`, slot N = `svc #N; ret`, forever. | `VDSO_BASE_VA`, `VDSO_DATA_VA` in `kernel/src/vdso/mod.rs` |
| Syscall semantics | A `[STABLE]` syscall keeps its behavior within a major version. New behavior needs a new number or a new flag. | [Roadmap](../releases/roadmap.md) M1 |
| Load layout | Static, non-PIE, base `0x200000`, 4 KiB-aligned `PT_LOAD`. The kernel must keep loading this layout for all of 1.x and 2.x. | `userspace/bsl.ld` |
| BSL `stable` items | Source-compatible for all 1.x. | Stability notes in `Bazzulto.System/src/lib.rs` |
| BSL `provisional` items (`raw`, `vdso`) | May change in 1.x. Because BSL is linked in, a change breaks **rebuilding**, never an installed binary. | same |
| `libbsl.so.1`, `libc.so` | SONAME major bump on any break. Dynamic apps are unsigned-only in 1.0 (3.4). | `Makefile` `-Wl,-soname,libbsl.so.1` |
| App manifest | `requires.bazzulto` is checked by the installer. An app built with SDK 1.N declares `>=1.N` by default; `bzdev` lowers it only if the developer asks. | proposed |

Consequence, stated plainly: **a static app built with SDK 1.0 runs on every
Bazzulto 1.x and 2.x kernel** as long as the kernel honours the rows above.
The single biggest risk to this promise is a kernel change to the ELF loader
or to a syscall's behavior, not BSL. A "compat" test case that runs a binary
built with SDK 1.0 should be added to `tests/run_qemu.py` and never rebuilt.

---

## 4. App format, code signing and trust

### 4.1 Manifest

**Decision: TOML.** The App Permission Model proposes `manifest.xml`; the BPM
doc and Roadmap-v2 N6.1 propose `manifest.toml`. TOML wins because bzinit
already parses TOML (`userspace/system/bzinit/src/toml_parser.rs`) and service
files are TOML (`userspace/config/services/*.service`), so the system keeps one
config syntax and one parser. XML would need a new parser for no gain.

Source file in the project: `Bazzulto.toml`. Copied into the bundle as
`manifest.toml` after `bzdev package` fills in derived fields.

| Key | Type | Required | Meaning |
|---|---|---|---|
| `app.id` | string, reverse-DNS, `[a-z0-9.-]`, 3-128 chars | yes | Identity on this machine. Pinned to the first signing key (4.6). |
| `app.name` | string | yes | Shown in prompts and listings. |
| `app.version` | SemVer | yes | Updates must increase it. |
| `app.summary` | string | no | One line for `bzinstall` and listings. |
| `app.developer` | string | filled by `bzdev sign` | Copied from the certificate; informational only. The installer shows the certificate's name, never this field. |
| `requires.bazzulto` | version requirement | yes | Minimum OS. |
| `requires.bsl` | version requirement | no | Informational; static apps do not need it at run time. |
| `[[executable]]` `name` | path under `bin/` | yes, 1+ | An ELF to install. |
| `[[executable]]` `command` | string | no | Creates `/apps/bin/<command>` pointing at it. |
| `permissions.patterns` | array of BPM path patterns or aliases (`DOCUMENTS`, `INTERNET`) | no | What the user is asked to grant (section 5). |
| `entitlements` | array of entitlement names | no | What the signer vouches for (section 5). |
| `build.command`, `build.outputs` | string, array | C only | How `bzdev build` builds. Stripped from the bundle copy. |

Example of a bundle `manifest.toml`:

```toml
[app]
id = "dev.ada.notes"
name = "Notes"
version = "1.2.0"
summary = "Plain-text notes in your documents folder."
developer = "Ada Lovelace"

[requires]
bazzulto = ">=1.0"

[[executable]]
name = "notes"
command = "notes"

[permissions]
patterns = ["//user:/documents/notes/**", "//ram:/tmp/notes/**"]

entitlements = []
```

### 4.2 Bundle and package layout

```
Notes.bzapp/
├── manifest.toml
├── bin/
│   └── notes                    # static ELF, stripped
├── resources/                   # anything read-only the app ships
│   └── help.txt
└── _CodeSignature/
    ├── CodeDirectory            # BZCD: hashes of everything above
    └── Signature                # BZSG: Ed25519 over the CodeDirectory + certificate chain
```

`Notes-1.2.0.bpkg` is a POSIX ustar archive of `Notes.bzapp/`.

- *Why tar:* `tar` already exists and is tested in the guest
  (`coreutils/src/bin/tar.rs`). Roadmap-v2 N6.1 wants `tar.zst`; zstd
  decompression does not exist yet, so 1.0 uses plain tar and `baz` adds
  compression later. The signature covers the files, not the archive, so
  compression can be added without changing signatures.
- *Why a detached `_CodeSignature/` and not a signature inside the ELF* (the
  BPM doc's `.baz_sig`): a bundle has more than one file to protect; one
  signature over a list of hashes covers all of them. An embedded section
  also has to be excluded from the bytes it signs, and `bsl.ld` would discard
  a `.note` section (finding 3). Embedded signatures for loose binaries are a
  later phase (9.3).

#### Where it lands

| Path | Owner | Contents | Phase |
|---|---|---|---|
| `/apps/<app.id>/` | root, `0755`, files `0644`/`0755` | The bundle, unpacked. `/apps` already exists in the image. | 1.0 |
| `/apps/bin/<command>` | root | Symlink to `/apps/<app.id>/bin/<exe>`. Added to the default `PATH`. | 1.0 |
| `/system/config/apps/<app.id>.receipt` | root | Receipt: version, signer key ID, file list with hashes, ELF identities. | 1.0 |
| `/system/config/policies/<record>` | root | Policy records (4.7). | 1.0 |
| `~/Apps/<app.id>/` | the user | Per-user install without admin rights. | later |
| `/system/bin/` | build system only | OS binaries. Never written by the installer. | n/a |

**Why `/apps/<id>/` and not `/system/bin`.** Tier 1 trust is granted by the
`/system/bin` prefix today (`is_system_binary_path`), so installing there would
hand third-party code full trust. Keeping apps in `/apps` keeps the Tier 1
boundary meaningful. **Why by ID and not by name:** two apps can share a
display name; IDs cannot collide on one machine.

**Why per-user installs are later:** a binary in `~/Apps` can be rewritten by
the user (or by malware running as the user) after verification. That is fine
for the hash-keyed model (a changed binary loses its record), but the receipt
and resources become untrustworthy. It needs the exec-time check of phase 9.3.

### 4.3 ELF identity v2

**Problem** (finding 1): the current identity misses the header and program
headers. **Fix:** hash everything the loader acts on.

```
identity_v2 = SHA-256(
    "BZID2\0"                                   # domain separation, 6 bytes
    || Ehdr[0..64] with e_shoff, e_shnum, e_shstrndx, e_shentsize set to 0
    || the program header table (e_phnum * e_phentsize bytes at e_phoff)
    || for each PT_LOAD in table order: file bytes [p_offset, p_offset + p_filesz)
)
```

- Section headers are zeroed out because the loader never uses them to map
  memory, and tools such as `strip` or a future embedded signature rewrite
  them. **Consequence:** nothing the kernel trusts may come from section
  headers. Today `elf_has_bazzulto_permissions_section` reads section headers
  to decide Tier 3 vs Tier 4. That is fine as a hint for *unsigned* binaries
  (it only changes which prompt appears), but signed declarations come from the
  manifest, which the signature covers.
- `PT_INTERP` is covered through the program header table and the `PT_LOAD`
  that contains its string.
- Library contents are still not covered (3.4).

Change sites: `kernel/src/crypto/binary_hash.rs` (shared with `bzpermctl`
through `#[path]`, so both change together) plus a test vector in `bsl-tests`
style. Existing `allow`/`deny` records are keyed by v1 hashes and stop
matching: users get one prompt per binary again. That is acceptable at this
stage and is the honest outcome of a security fix. The record format (4.7)
carries `identity = v2` so a future v3 can coexist.

- *Alternative: SHA-256 of the whole file.* Simplest, but any `strip`,
  re-signing or section edit changes identity, and it makes embedded
  signatures impossible later. Rejected.
- *Alternative: per-page hashes (Apple, fs-verity).* Lets the kernel verify
  pages lazily as they fault in. Pointless today: `sys_exec` reads the whole
  file into memory before loading (`process.rs:513-521`). Revisit if the loader
  ever maps executables on demand.

### 4.4 Keys and algorithm

**Decision: Ed25519 (RFC 8032) for every signature: code, certificates,
revocation lists, later the `baz` repository index.**

| Option | For | Against |
|---|---|---|
| **Ed25519** (chosen) | Deterministic: signing needs no random number, which matters because the kernel entropy pool is `CNTPCT`-seeded ([Bazzulto.Crypto](../specs/bazzulto-crypto.md)). 32-byte keys, 64-byte signatures. Small, constant-time verifier. Already named by the BPM doc and Roadmap-v2 N9.1/N10.1. | Needs SHA-512 internally; Bazzulto has only SHA-256 today. |
| ECDSA P-256 | Named in [Bazzulto.Crypto](../specs/bazzulto-crypto.md) for packages; needed for TLS anyway. | Signing needs a perfect nonce (bad RNG leaks the key); more code; two signature schemes if Tier 1 uses Ed25519. |
| RSA-2048/4096 | Universal. | Large keys and signatures, slow on QEMU TCG, big verifier. |
| Minisign/signify file format as-is | Proven, tiny, Ed25519. | No certificate chain or entitlements; we would extend it anyway. Borrow its simplicity, not its format. |

This spec resolves the conflict between [Bazzulto.Crypto](../specs/bazzulto-crypto.md) (ECDSA for
packages) and the BPM doc (Ed25519): **Ed25519 for code and packages, P-256
only where TLS needs it.**

**Implementation choice:** verification in `permissiond`/`bzinstall` uses a
vendored, dependency-free `no_std` Ed25519 + SHA-512 implementation checked
against the RFC 8032 test vectors; host signing in `bzdev` uses a mainstream
crate. Writing Ed25519 from scratch is a good learning exercise, but it should
not be the code that protects the system until it has passed the RFC and
Wycheproof vectors. Which crate to vendor is open question Q3.

**Key ID:** first 16 bytes of `SHA-256(public_key)`, shown as
`ABCD-EF01-2345-6789-ABCD-EF01-2345-6789`. Users compare fingerprints over the
phone; 128 bits is plenty against second-preimage, and short enough to read.

### 4.5 Trust hierarchy (offline)

```mermaid
flowchart TB
    ROOT["System root key (offline, owner)<br/>public key in OS image"]
    DEVID["Developer ID certificate<br/>issued by root"]
    LOCAL["Local developer key<br/>self-signed, trusted by an admin on this machine"]
    PKG1["Package signed by Developer ID"]
    PKG2["Package signed by local key"]
    UNS["Unsigned binary<br/>(cargo build, tcc, copied in)"]
    ROOT --> DEVID --> PKG1
    LOCAL --> PKG2
    UNS -. "no install, runs through BPM Tier 3/4 prompt" .-> UNS
```

Three trust levels, shown verbatim in every prompt:

| Level | Prompt says | How a key gets there | Can claim restricted entitlements |
|---|---|---|---|
| **Identified developer** | `Developer: Ada Lovelace (ABCD-EF01-...)`, verified | BZCT issued by the system root | Only those the certificate lists |
| **Local developer** | `Local developer key ABCD-EF01-... trusted on this machine by <admin> on <date>` | `bztrust add <cert>` or TOFU at first install (admin) | No |
| **Unsigned** | `Unidentified program. Bazzulto cannot tell who made it.` | n/a | No |

**How a third party gets a Developer ID without a network.** The developer
runs `bzdev request-id`, which writes `ada.bzcsr` (public key, name, contact,
self-signature proving key possession). They send it to the owner by any
channel. The owner runs `bzdev ca issue ada.bzcsr --valid 2y` on the machine
that holds the root key (ideally offline) and sends back `ada.bzct`. This is
how Apple's Developer ID works minus the web portal: the root vouches for a
key, not for code.

**Why have a root at all, on a single-user hobby OS.** Without it, every
package is "local developer" and users must judge raw fingerprints. With it,
the OS can say "this is the same Ada the Bazzulto project knows". It costs
one offline key and a 100-line signing command.

**Why TOFU for local keys.** It matches how developers already trust SSH host
keys, works offline, and the pin (4.6) prevents a later package from a
different key replacing the app. Its weakness is the first install: if the
first package is malicious, TOFU trusts the attacker. The prompt shows the
fingerprint so a careful user can compare it out of band.

**Root key protection:** the private key never touches a Bazzulto image or
the repository. Its public half is compiled into the image as
`/system/config/trust/roots/<keyid>.pub` (and, in phase 9.3, into the kernel
for Tier 1). Rotating the root requires an OS update; the format allows more
than one root file so old and new can overlap.

**Notarization.** Apple's notarization is an online malware scan whose ticket
the OS checks. There is no equivalent offline, and pretending otherwise would
be theater. When `baz` arrives (N6), the repository index signed by a
repository key (BZCT usage bit 3) plays the same role: "this exact package
hash passed the repository's checks". 1.0 has no notarization.

### 4.6 What exactly is signed

```mermaid
flowchart LR
    M["manifest.toml"] -->|SHA-256| CD
    B["bin/notes"] -->|"SHA-256 file + identity_v2"| CD
    R["resources/help.txt"] -->|SHA-256| CD
    CD["CodeDirectory (BZCD)<br/>app id, version, signer key id,<br/>sorted entries"] -->|SHA-256| MSG
    MSG["message = 'bazzulto-code-signature-v1' 0x00 || sha256(CodeDirectory)"] -->|Ed25519 sign| SIG["Signature (BZSG)<br/>+ certificate chain"]
```

It is a one-level Merkle structure: leaves are file hashes, the root is the
Code Directory hash, the signature is over the root. A deeper tree buys
nothing for bundles of tens of files and complicates the verifier.

Rules the verifier enforces:

1. Every file and directory in the bundle except `_CodeSignature/*` has an
   entry. **Extra files are rejected**, not ignored, so nothing unsigned can
   ride along.
2. Paths are relative, UTF-8, no `..`, no leading `/`, no empty segments,
   sorted by raw bytes, unique.
3. Symlinks are entries of kind 3 whose target is hashed as a string and must
   stay inside the bundle.
4. File mode bits are signed (an attacker must not turn a resource executable).
5. `app.id` and `app.version` in the manifest equal the ones in the Code
   Directory.

#### Byte layouts

All integers little-endian. `str16` = `u16 length` followed by that many UTF-8
bytes, no NUL.

**Code Directory, `_CodeSignature/CodeDirectory`**

| Offset | Size | Field | Value / rule |
|---|---|---|---|
| 0 | 4 | magic | `42 5A 43 44` ("BZCD") |
| 4 | 2 | format_version | 1 |
| 6 | 2 | hash_algorithm | 1 = SHA-256 |
| 8 | 4 | total_length | whole file, bytes |
| 12 | 4 | flags | bit 0: development only (installer warns) ; others 0 |
| 16 | 8 | signing_time | Unix seconds, informational only (no trusted clock) |
| 24 | 16 | signer_key_id | must match the leaf certificate |
| 40 | 4 | entry_count | |
| 44 | var | app_id | str16 |
| . | var | app_version | str16 |
| . | 32 | manifest_sha256 | redundant with its entry; lets tools read identity without walking entries |
| . | var | entries | `entry_count` entries, below |

Entry:

| Size | Field | Value / rule |
|---|---|---|
| 1 | kind | 1 file, 2 executable (ELF), 3 symlink, 4 directory |
| 1 | reserved | 0 |
| 4 | mode | permission bits, e.g. `0o755` |
| var | path | str16 |
| 8 | size | bytes (0 for directory) |
| 32 | content_sha256 | file bytes; symlink target bytes; zeros for directory |
| 32 | elf_identity_v2 | kind 2 only, else zeros |

**Signature, `_CodeSignature/Signature`**

| Offset | Size | Field | Value / rule |
|---|---|---|---|
| 0 | 4 | magic | `42 5A 53 47` ("BZSG") |
| 4 | 2 | format_version | 1 |
| 6 | 2 | signature_algorithm | 1 = Ed25519 |
| 8 | 32 | code_directory_sha256 | |
| 40 | 64 | signature | Ed25519 over `"bazzulto-code-signature-v1\0" || code_directory_sha256` |
| 104 | 2 | certificate_count | 1 (self-signed or local) or 2 (leaf + root-issued) |
| 106 | var | certificates | each: `u16 length` + BZCT bytes, leaf first |

The domain-separation prefix guarantees a code signature can never be replayed
as a certificate or a revocation list, which use different prefixes.

**Certificate, BZCT**

| Offset | Size | Field | Value / rule |
|---|---|---|---|
| 0 | 4 | magic | `42 5A 43 54` ("BZCT") |
| 4 | 2 | format_version | 1 |
| 6 | 2 | key_algorithm | 1 = Ed25519 |
| 8 | 16 | serial | random, unique per issuer |
| 24 | 32 | subject_public_key | |
| 56 | 16 | issuer_key_id | equals own key ID when self-signed |
| 72 | 8 | not_before | Unix seconds |
| 80 | 8 | not_after | Unix seconds |
| 88 | 4 | usage | bit 0 code signing, bit 1 issue certificates (roots only), bit 2 restricted entitlements allowed, bit 3 package repository |
| 92 | var | subject_name | str16, e.g. "Ada Lovelace" |
| . | var | developer_id | str16, e.g. "DEV-0007" (empty for local keys) |
| . | var | allowed_entitlements | `u16 count` + str16 each; only read if usage bit 2 |
| end - 64 | 64 | issuer_signature | Ed25519 over `"bazzulto-certificate-v1\0" ||` all preceding bytes |

**Revocation list, `/system/config/trust/revocations.bzrl`**

| Offset | Size | Field | Value / rule |
|---|---|---|---|
| 0 | 4 | magic | "BZRL" |
| 4 | 2 | format_version | 1 |
| 6 | 2 | reserved | 0 |
| 8 | 8 | sequence | strictly increasing; installer refuses a list older than the last one seen |
| 16 | 8 | issued_at | informational |
| 24 | 16 | issuer_key_id | must be a root |
| 40 | 4 | count | |
| 44 | 32 x count | entries | `issuer_key_id (16) || serial (16)`, sorted |
| end - 64 | 64 | signature | Ed25519 over `"bazzulto-revocation-v1\0" ||` all preceding bytes |

**Why a custom binary format and not X.509, CBOR or signed TOML.**
- X.509/ASN.1 needs a DER parser in the most security-sensitive code, the
  classic source of parser bugs. The owner can learn X.509 later for TLS.
- Signed TOML/JSON needs a canonical form (whitespace, key order, number
  encoding); two parsers that disagree produce signature bypasses.
- CBOR with deterministic encoding is reasonable but still a general parser.
- Fixed fields plus length-prefixed strings parse in about 150 lines of
  `no_std` Rust, with every bound checked, and the layout above is the whole
  specification. The cost is that third-party tools do not understand it; a
  `bzdev inspect` command compensates.

### 4.7 How this evolves the Binary Permission Model

The BPM already has the right shape: the kernel computes an identity at exec,
asks `permissiond`, and `permissiond` remembers decisions in
`/system/config/policies/`. DX 1.0 keeps that loop and changes **who writes the
records and what they contain**. No new kernel round trip is needed.

**Decision: verify at install time in userspace; enforce at exec time in the
kernel by identity lookup.** This is the central design choice.

| Option | Where the signature is checked | For | Against |
|---|---|---|---|
| **A. Install-time verification, exec-time identity lookup** (chosen for 1.0) | `bzinstall` verifies the bundle once and writes one policy record per executable keyed by its identity | Zero kernel crypto; reuses the existing hash lookup; exec stays as fast as today; all parsing in userspace where a bug is a crash, not a kernel compromise | A file changed after install is caught only because its identity no longer matches (it falls back to an unsigned prompt). Resources are not re-checked after install. |
| B. permissiond verifies at every exec | Kernel passes the signature blob with the request | Catches post-install tampering of resources | Every exec pays an Ed25519 verify on QEMU TCG; the request buffer (512 bytes in permissiond) and kernel serialization must grow; still trusts permissiond. |
| C. Kernel verifies at every exec (Apple AMFI-like) | Kernel | Does not trust any userspace daemon | Ed25519, SHA-512, certificate and revocation parsing in the kernel. Right for Tier 1 system binaries (N9.1), too much for third-party apps now. |

Apple uses C plus a cache, and B for Gatekeeper's first-launch assessment. On a
machine where root can already rewrite `/system/bin/permissiond` (Tier 1 is
path-based until N9.1), C adds kernel complexity without closing the real
hole. A is the honest 1.0; C arrives for system binaries in phase 9.3.

#### Policy record v2

Keep the file location and the first line, add `key = value` lines. This is
compatible with both readers that exist today: `permissiond` reads only the
first bytes (`starts_with(b"allow")`), and the unused kernel `PolicyStore`
parser already ignores lines without `=` and understands `key = value`
(`policy_store.rs:load_from_text`).

```
allow
identity = v2
binary_path = /apps/dev.ada.notes/bin/notes
source = install
app_id = dev.ada.notes
app_version = 1.2.0
signer_key_id = abcdef0123456789abcdef0123456789
trust_level = identified
granted_permissions = //user:/documents/notes/**, //ram:/tmp/notes/**
granted_entitlements =
grant_scope = permanent
granted_by_uid = 0
granted_at = 1795000000
```

Record file name stays `<64 hex identity>`, so the exec path is unchanged:
one `open` by hash.

#### Tier dispatch, before and after

```mermaid
flowchart TD
    E["exec(path)"] --> H["kernel: read file, identity_v2 = hash"]
    H --> T1{"path under /system/bin<br/>or /system/sbin?"}
    T1 -- yes --> FULL["Tier 1: full trust<br/>(signature check: phase 9.3)"]
    T1 -- no --> PD{"permissiond running?"}
    PD -- no --> T4K["Tier 4: inherit parent, warn on UART"]
    PD -- yes --> REC{"record /system/config/policies/identity?"}
    REC -- "deny" --> EPERM["EPERM"]
    REC -- "allow, source=install" --> T2S["Tier 2 signed:<br/>grant record's permissions<br/>(inherit in 1.0, see 5)"]
    REC -- "allow, source=user" --> T2U["Tier 2 unsigned: inherit parent"]
    REC -- none --> SEC{".bazzulto_permissions section?<br/>(hint only)"}
    SEC -- yes --> T3["Tier 3 prompt:<br/>'Unidentified program wants ...'"]
    SEC -- no --> T4["Tier 4 prompt (today):<br/>yes / No / always / never"]
```

What is new in 1.0 is the `source=install` branch and the wording; everything
else is the current behavior (`process.rs:546-611`, `permissiond/src/main.rs`).

#### Exec policy setting (Gatekeeper analogue)

`/system/config/security/exec-policy`, one word, root-only:

| Value | Unsigned, unrecorded binaries outside `/system/bin` | Default |
|---|---|---|
| `permissive` | Prompt (today's behavior) | **1.x default**: developers compile and run locally, and `tcc` arrives in v1.4. |
| `identified` | Denied without prompt; only installed signed apps and explicit `bzpermctl add` records run | Opt-in for a "user" machine. |
| `system` | Only `/system/bin` | Kiosk / test images. |

**Why not deny unsigned by default like modern macOS.** Bazzulto's own roadmap
makes it a development machine first (on-device compiler in N4). Blocking
locally built code would push developers to turn the whole thing off, which is
worse than a clear prompt. The setting exists so the default can change when
the user base does.

### 4.8 Updates, pinning and revocation

- **Pinning:** the receipt stores `signer_key_id` for `app.id`. An update
  signed by another key is rejected, even if that key is trusted. This is what
  stops "Mallory signs a package claiming `dev.ada.notes`". Key rotation is a
  later feature: a statement signed by the old key naming the new one.
- **Downgrade:** rejected unless `--allow-downgrade` (admin), because an older
  signed version may contain a fixed vulnerability.
- **Grants carry over** when the new version's permissions are a subset of the
  old grant; otherwise the prompt lists only the additions.
- **Revocation offline:** a new `.bzrl` arrives with an OS update or is
  imported with `bztrust import-revocations file.bzrl` (admin). The installer
  checks it on install and update; `bztrust` also walks receipts and flips
  every record signed by a revoked key or certificate to `deny`, so already
  installed apps stop running. The `sequence` field prevents an attacker from
  restoring an older list.
- **Expiry:** checked at install time against the RTC. The RTC is settable by
  root, and there is no trusted timestamp, so expiry is a hygiene check, not a
  security boundary. An installed app keeps working after its certificate
  expires (Apple behaves the same with a secure timestamp; we lack that, so we
  simply do not re-check). Revocation is the tool for "stop this now".

### 4.9 Threat model

Assumptions: single machine, one or a few local users, no network, the kernel
and Tier 1 binaries are not compromised, the user reads prompts.

| Threat | Protected in 1.0? | How / why not |
|---|---|---|
| Package modified in transit (USB stick, mail) | Yes | Every file hash in the signed Code Directory; extra files rejected. |
| Malicious package claiming an installed app's ID | Yes | Key pinning per `app.id`. |
| Unknown developer pretending to be a known one | Yes, for identified developers | Only a root-issued BZCT shows a verified name; `app.developer` is never displayed. |
| Swapping an installed executable after install | Partly | New identity, no record: falls back to the unsigned prompt. Not silent, but not blocked under `permissive`. |
| Modifying the entry point or segment flags without changing the hash | Yes, after identity v2 | Finding 1. **Not protected today.** |
| Tampering with installed resources | No | Not re-verified after install (option A). Phase 9.3. |
| Swapping a shared library under a dynamic app | No | Identity excludes libraries; dynamic apps are unsigned-only (3.4). |
| A compromised developer key | Partly | Revocation list, delivered by hand; no online check. |
| Root user, or anything running as uid 0 | No | Root can write `/system/config/policies`, `/system/bin/permissiond` and the trust store. Tier 1 is path-based until N9.1. |
| Offline disk modification (mount `disk.img` on the host) | No | Needs measured boot or TPM sealing (BPM doc, "Future - TPM binding"). |
| A signed app misbehaving within its grants | No | Signing proves origin, not intent. Permissions limit damage once enforced (section 5). |
| A signed app reading files it did not declare | **No in 1.0** | Path enforcement misses POSIX paths and empty grants mean "everything" (finding 2). Fixed with N8. |
| Lost or stolen root key | Catastrophic | Mitigation is procedural: offline storage, a second sealed copy, a rotation plan (Q2). |

---

## 5. Permissions and entitlements

Two different questions, kept separate on purpose (Apple mixes them in one
entitlements plist, which is a source of confusion):

| | Permission | Entitlement |
|---|---|---|
| Question | "May this app touch this resource?" | "Is this app allowed to *ask* for a privileged capability at all?" |
| Who decides | The user, at install or first run | The signer's certificate, then the user |
| Expressed as | BPM path patterns, aliases from the App Permission Model | Names that map to `ActionPermission` |
| Approval level | Consent or Authenticated (`NAMESPACE_SENSITIVITY` table) | Authenticated, and only if the certificate allows it |
| Enforced at | `sys_open` pattern check (`io.rs:213`) | The syscall that performs the action (`check_action_permission`) |

Entitlement names for 1.0, mapped 1:1 onto the existing enum in
`kernel/src/permission/mod.rs`:

| Entitlement | `ActionPermission` | Needs certificate usage bit 2 |
|---|---|---|
| `bazzulto.filesystem.mount` | `MountFilesystem` | yes |
| `bazzulto.driver.load` | `LoadKernelDriver` | yes |
| `bazzulto.network.configure` | `ModifyNetworkConfig` | yes |
| `bazzulto.package.install` | `InstallPackage` | yes, root-issued only |
| `bazzulto.kernel.parameters` | `ModifyKernelParams` | yes |
| (none) | `GrantPermissions`, `RegisterPermissiond` | never grantable to apps (Impossible) |

### 5.1 What is enforced when

**Honest status: in DX 1.0 permissions and entitlements are declared, signed,
shown to the user and recorded, but not yet enforced.** permissiond only sends
"inherit" today, and the kernel pattern check skips POSIX paths. Shipping the
declaration first is still worth it: packages built with SDK 1.0 carry correct
declarations, so when enforcement turns on (N8), they work without a rebuild.
The installer prompt must say so in 1.0: "Bazzulto 1.x records these
permissions but does not yet restrict the program."

Enforcement needs these kernel and permissiond changes (phase 2, aligned with
Roadmap-v2 N8):

1. `sys_open` must canonicalize POSIX paths (`/home/user/...` to
   `//home:user/...`, `/tmp` to `//ram:/tmp`, per the mapping table in
   [System Files and Folder Structure](../specs/system-files-and-folders.md)) **before** the pattern check, and the
   check must run for every path, not only `//` ones.
2. An empty grant set must stop meaning "everything". Tier 1 keeps the
   explicit wildcard `//:**`; Tier 4 inherits a concrete set from the terminal.
3. permissiond sends `decision = 1` with the record's patterns (the kernel side
   exists, `bpm.rs:116-133`).
4. `granted_actions` for an app comes from `granted_entitlements` instead of the
   parent's set.
5. The same checks for `stat`, `exec`, `unlink`, `rename`, `mkdir` and every
   other path syscall, or the sandbox has holes.

---

## 6. Install, uninstall, update

### 6.1 Tools in the guest

| Tool | Runs as | Purpose | Phase |
|---|---|---|---|
| `bzinstall <file.bpkg>` | root (via `su`) | Verify, prompt, install, write receipt and records | 1.0 |
| `bzinstall --remove <app.id>` | root | Uninstall | 1.0 |
| `bzinstall --list` | anyone | Installed apps from receipts | 1.0 |
| `bztrust list \| add <cert> \| remove <keyid> \| import-revocations <file>` | root for changes | Trust store management | 1.0 |
| `bzpermctl` | root | Existing record tool; learns to print v2 fields | 1.0 (small change) |
| `baz` | root via `InstallPackage` | Repository client reusing `bzinstall`'s library | N6 (v1.6) |

`bzinstall` and `bztrust` share one Rust library crate (`bazzulto-package`:
formats, verification, receipts). `baz` links the same crate later, so there
is one verifier in the system.

Trust store layout:

```
/system/config/trust/
├── roots/<keyid>.pub          # 32-byte raw Ed25519 public keys of system roots
├── developers/<keyid>.bzct    # locally trusted developer certificates
├── revocations.bzrl           # latest revocation list
└── revocations.sequence       # highest sequence accepted (rollback guard)
/system/config/security/exec-policy
/system/config/apps/<app.id>.receipt
```

### 6.2 Install

```mermaid
sequenceDiagram
    actor Admin
    participant I as bzinstall (root)
    participant T as /system/config/trust
    participant FS as /apps + receipts
    participant P as /system/config/policies
    Admin->>I: bzinstall /mnt/dev/Notes-1.2.0.bpkg
    I->>I: untar into /apps/.staging/<random>/
    I->>I: parse BZSG, BZCD (bounds-checked)
    I->>T: load roots, developers, revocations
    I->>I: verify cert chain, revocation, expiry (warn)
    I->>I: verify Ed25519 over CodeDirectory hash
    I->>I: hash every file, compare, reject extras
    I->>I: parse manifest, check id/version match, requires.bazzulto
    alt unknown self-signed key
        I->>Admin: show fingerprint, "Trust this developer key?"
        Admin-->>I: yes
        I->>T: write developers/<keyid>.bzct
    end
    I->>FS: existing receipt? check pinned key, version increases
    I->>Admin: "Notes 1.2.0 by Ada Lovelace (identified)<br/>wants: documents/notes, tmp. Install?"
    Admin-->>I: Install
    I->>I: compute identity_v2 of each executable
    I->>FS: move staging to /apps/dev.ada.notes/, symlink /apps/bin/notes
    I->>P: write one v2 record per executable (allow, source=install)
    I->>FS: write receipt last
    I-->>Admin: installed
```

**Ordering is the crash-safety story.** The receipt is written last, so a crash
mid-install leaves files without a receipt, which the next `bzinstall` run
detects and cleans. Records are written before the receipt so an installed app
is never left without them. Btrfs `rename` is two or three transactions, not
one (`docs/debt/filesystems.md`, bz-1or), so the staging-to-final move is not atomic;
1.0 accepts that and relies on the receipt check. A versioned layout
(`/apps/<id>/<version>/` + a `current` symlink) is the later fix.

### 6.3 Update

Same as install, plus:

```mermaid
sequenceDiagram
    participant I as bzinstall
    participant R as receipt (old)
    participant P as policies
    I->>R: read pinned signer_key_id, version, old identities, granted set
    I->>I: new signer == pinned? new version > old?
    I->>I: added = new.permissions - old granted
    alt added is empty
        I->>I: no prompt
    else
        I->>I: prompt for added permissions only
    end
    I->>P: write records for new identities (carry granted set)
    I->>P: delete records of old identities
    I->>R: replace receipt
```

### 6.4 Uninstall

`bzinstall --remove dev.ada.notes`: read the receipt, delete the records of
every listed identity, delete `/apps/bin` symlinks that point into the bundle,
delete the bundle, delete the receipt. User data under `~` is never touched;
`--purge-data` is a later option once apps have a defined data directory.

### 6.5 Offline now, `baz` later

| | DX 1.0 | With `baz` (N6, v1.6) |
|---|---|---|
| Transport | Dev drop disk, USB image, `bzdev run` | HTTP repository; local folder repo (`/system/packages/local/`) also supported per N6.2 |
| Archive | ustar | tar.zst (N6.1) |
| Trust | Code signature | Code signature **and** repository index signed by a repository key (notarization analogue) |
| Permission prompt | `bzinstall` | Same library, so same prompt |
| Database | Receipts in `/system/config/apps/` | Same receipts. N6.4 proposes `/system/var/baz/installed.db` on BAFS; this spec suggests reusing receipts on the Btrfs root instead (Q8). |
| Dependencies | None (static apps) | `depends` in manifest |

N6.1 also lists `pre_install.sh`/`post_install.sh`. **Recommendation: no
install scripts in 1.0**, and only declarative actions later. Scripts run as
root during install, which turns every package into full system access and
defeats the permission prompt. Apple dropped them for `.app` drag installs for
the same reason.

---

## 7. Run and debug

### 7.1 Getting a program into a running system

| Option | Exists? | Speed | Persistence | Verdict |
|---|---|---|---|---|
| Rebuild `disk.img` with an extra `host:target` mapping | **[exists]** (`mkfs_btrfs`) | Slow (rebuilds 1 GiB image) | Image-level | Keep for OS developers. |
| **Dev drop disk**: small FAT32 image with the `.bpkg`, attached as an extra virtio-blk drive, mounted read-only at `/mnt/dev` | **[partial]**: `mkfatimg` exists; bzinit mounts extra disks listed in `/system/config/disk-mounts` (fat32 listed as supported) | Seconds | Per run | **1.0 choice.** |
| QEMU `vvfat` (`-drive file=fat:ro:<host dir>`) | **[exists]** for the ESP in `QEMU_BOOT_ESP` | Instant | Live view of a host folder | Tempting; QEMU documents vvfat as fragile, especially read-write. Offer as `bzdev run --live` read-only. |
| virtio-9p shared folder | No driver | Instant | Live | Best long-term dev loop; needs a 9P2000.L client and virtio-9p driver in the kernel. Later. |
| Serial transfer (XMODEM-like over a virtio-console) | No | Slow | n/a | Useful only for real hardware without storage access. Later, maybe never. |
| Network (`scp`, `baz`) | No (v1.1-v1.6) | Fast | n/a | Arrives on its own. |

**Disk letters must be checked.** The ESP is attached after the two data
disks and becomes the third virtio-blk device (comment above `QEMU_BOOT_ESP`
in the `Makefile`), so a dev disk attached last would be the fourth
(`//dev:diskd:1/`). That bzinit actually mounts a FAT32 `diskd` read-only, and
that `exec` works from FAT32 (no Unix mode bits on disk), is **[unverified]**.
`bzinstall` copies into `/apps` before running anything, so only the mount and
read need to work.

**Persistence.** `snapshot=on` discards guest writes. `bzdev run` boots from
the SDK's read-only base images with snapshot on, so each run starts clean and
the app is installed fresh each time; that is the reproducible default.
`bzdev run --persist` copies `disk.img` to `.bazzulto/state/disk.img` once and
boots it without snapshot, so installs and policies survive between runs.

```mermaid
sequenceDiagram
    actor Dev
    participant B as bzdev (host)
    participant Q as QEMU
    participant G as guest (sh, bzinstall)
    Dev->>B: bzdev run -- Bob
    B->>B: build, package, sign (dev key)
    B->>B: mkfatimg dev.img with Hello-1.0.0.bpkg
    B->>Q: boot SDK runtime + dev.img (+ -serial stdio)
    Q-->>B: serial: shell prompt
    B->>Q: monitor sendkey: bzinstall --yes-dev /mnt/dev/Hello-1.0.0.bpkg, then hello Bob
    G->>G: verify, install, record
    G-->>Q: [stdout] Hello, Bob!
    Q-->>B: serial lines
    B-->>Dev: Hello, Bob!  (exit 0)
```

`--yes-dev` auto-accepts prompts only for packages whose Code Directory has
the development flag **and** whose signer is a local key, so the shortcut can
never install a third party's package silently. Typing through `sendkey` is how
`tests/run_qemu.py` already drives the guest; `bzdev` reuses that code.

### 7.2 Logs

- **Today:** the kernel mirrors every write to fd 1 and fd 2 as
  `[stdout]`/`[stderr]` lines on serial (`sys_write` in
  `kernel/src/systemcalls/io.rs`, documented in `CLAUDE.md`). bzinit writes
  service starts and exits to `/data/logs/bazzulto.log` (`userspace/system/bzinit/src/supervisor.rs`).
  There is no `bzlogd` (roadmap M11, bz-dj0).
- **DX 1.0:** `bzdev run` and `bzdev logs` show the serial stream, filtered to
  the app's PID when known, and keep the raw log in
  `.bazzulto/logs/<timestamp>.serial`. No new guest logging API: apps write to
  stderr.
- **Later:** a `bzlogd` with per-app files in `/data/logs/apps/<app.id>.log`
  and a BSL `Diagnostics` logger. N9.7 adds `/data/logs/security.log` for BPM
  events, which `bzinstall` should also feed.

### 7.3 Crash reports

Today a fatal fault prints `[fault] SIGSEGV pid=` on the UART. Proposed
**[proposed]**: one structured line plus a frame-pointer backtrace, still on
the UART, so the host can symbolicate it without any guest storage:

```
[crash] pid=42 name=notes signal=11 esr=0x92000046 far=0x0000000000000000
[crash] pid=42 elr=0x0000000000203a10 sp=0x0000ffffffffe9f0 identity=3f9c...e1
[crash] pid=42 bt 0x0000000000203a10 0x0000000000202f88 0x00000000002011c4
```

- `esr`, `far`, `elr` are what `CLAUDE.md` asks to decode first for any
  exception.
- The backtrace walks `x29` frame records; it is reliable only because the SDK
  builds with frame pointers (3.3, 3.4).
- **Contract to respect:** reading user memory for the walk must not happen
  inside `with_scheduler` (CLAUDE.md, "User memory from the kernel"); bound the
  walk (e.g. 32 frames) and stop on any address outside the process's mapped
  stack.
- `bzdev symbolicate crash.txt` finds `<identity>.debug` in the build output
  and runs `addr2line`. **Why identity and not a GNU build-id:** `bsl.ld`
  discards `.note*`, so `.note.gnu.build-id` never reaches the binary, and the
  identity is already computed by the kernel. This is Apple's dSYM-by-UUID
  idea with the identity hash as the UUID.

Later: a `bzcrashd` that saves crash records to `/data/logs/crash/` and a
`//proc:<pid>/` entry for the last crash, for crashes that happen when no host
is watching.

### 7.4 Debugging with QEMU's gdbstub

`make debug-gdb` already starts QEMU with `-s -S`. `bzdev debug` does the same
with the SDK runtime and starts GDB (`aarch64-elf-gdb` on macOS,
`gdb-multiarch` on Linux) with:

```gdb
target remote :1234
symbol-file <sdk>/runtime/bazzulto.elf
add-symbol-file target/aarch64-unknown-none/release/hello.debug
hbreak hello::_start
continue
```

Things a developer must know, written into the guide:

1. **Every static app is linked at `0x200000`.** A breakpoint address is
   ambiguous across processes. Software breakpoints are written into whatever
   address space is current when GDB inserts them, so they can corrupt another
   process. Use **hardware breakpoints** (`hbreak`) and make them conditional on
   the current process. The kernel symbol to condition on (current PID) still
   has to be chosen and documented **[unverified]**; `bzdev debug` should hide
   this behind `--pid` or `--name`.
2. QEMU's gdbstub stops the whole machine, timers included. Expect timeouts
   in the guest after long pauses.
3. Symbols come from `<exe>.debug`; the installed binary is stripped, and its
   identity is what links the two.

A native debugger (`ptrace`-like syscall and a GDB remote server inside the
guest) is a v3.0 item in Roadmap-v2. It is the only way to debug on real
hardware without JTAG and the only way to debug one process without stopping
the whole system. Out of scope for DX 1.0.

### 7.5 Testing apps

Two levels, mirroring how the OS tests itself:

- **Host unit tests** for pure logic: `cargo test` on modules included with
  `#[path]` into a host test crate, exactly the `bsl-tests` and `sh-tests`
  pattern (`userspace/libraries/bsl/bsl-tests/Cargo.toml`). `bzdev new` adds a
  `tests/host/` crate to the Rust template.
- **System tests in QEMU:** `tests/*.toml` in the project, run by `bzdev test`
  with the SDK's copy of `run_qemu.py`:

```toml
[[case]]
name = "greets by name"
command = "hello Bob"
exit = 0
stdout = ["Hello, Bob!"]

[[case]]
name = "default greeting"
command = "hello"
exit = 0
stdout = ["Hello, world!"]
```

The fields are the columns of the existing `CASES` tuples (name, command,
expected status, expected stdout substrings, options). `run_qemu.py` should
learn to load cases from TOML so the OS and apps share one runner instead of
forking it.

---

## 8. Documentation deliverables

| Document | Content | Source | Phase |
|---|---|---|---|
| **Getting Started** | Install SDK, `doctor`, `new`, `run` in 15 minutes, Rust and C | new, `docs/sdk/getting-started.md` | 1.0 |
| **Developer Guide** | Project layout, manifest reference, packaging, signing, getting a Developer ID, install/update rules, logs, crashes, debugging, testing | new, `docs/sdk/guide.md` | 1.0 |
| **BSL API reference** | Generated HTML | `cargo doc` on the BSL crates; already `#![warn(missing_docs)]` with `Stability:` notes (M13) | 1.0 |
| **C API reference** | `bazzulto/*.h` functions, musl deviations | header comments + `docs/wiki/Musl-Syscall-Coverage.md` (M15 deliverable) | 1.0 |
| **Formats spec** | BZCD, BZSG, BZCT, BZRL, identity v2, manifest schema, receipt, policy record v2, with test vectors | this document, split into `docs/abi/` when implemented | 1.0 |
| **Compatibility policy** | Section 3.8 as a standalone promise | new | 1.0 |
| **Security guide** | Threat model 4.9, what users should and should not trust, root key handling for the owner | new | 1.0 |
| **SDK release notes** | Per SDK version | `docs/release/sdk-<v>.md` | each release |
| Porting guide | Building existing C programs with `bazzulto-cc` | new | later |

The API reference must state each item's stability in the rendered page, not
only in source comments, so developers can see what may change in 1.x.

---

## 9. Phased plan

Effort is in focused hobby days (one person, evenings and weekends count as
fractions). They are rough, meant to compare items, not to schedule them.

### 9.1 DX 1.0: ship a signed app on Bazzulto 1.x, offline

| # | Item | Where | Effort |
|---|---|---|---|
| 1 | Identity v2 in `binary_hash.rs` + test vectors; update `bzpermctl` (shared file) | kernel, userspace | 1-2 d |
| 2 | Inject `bsl.ld` via `rustflags` in `userspace/.cargo/config.toml`; delete per-crate `build.rs` copies (fixes `bzpermctl` layout) | userspace | 0.5 d |
| 3 | `make sdk`: assemble the SDK tree (3.2) from existing build outputs | Makefile | 1-2 d |
| 4 | `bazzulto-cc` wrapper | SDK | 0.5 d |
| 5 | `bzdev` skeleton: `doctor`, `new`, `build` (+ debug info split), templates | host tool | 3-4 d |
| 6 | `bazzulto-package` crate: manifest parser (reuse bzinit TOML parser), BZCD/BZSG/BZCT/BZRL encode/decode, bounds-checked, fuzzed on host | userspace + host (same source) | 4-6 d |
| 7 | Vendored `no_std` Ed25519 + SHA-512, RFC 8032 and Wycheproof vectors on host and in QEMU | userspace | 2-3 d |
| 8 | `bzdev keygen / package / sign / verify / request-id`, `bzdev ca issue` for the owner | host tool | 2-3 d |
| 9 | `bzinstall` (install, update, remove, list) + receipts + policy record v2 writing | userspace | 4-6 d |
| 10 | `bztrust` + trust store layout + roots in the image | userspace, Makefile | 1-2 d |
| 11 | permissiond: read v2 records, show trust level in prompts, honour `exec-policy` | userspace | 1-2 d |
| 12 | `/apps/bin` in default `PATH` | sh / bzinit config | 0.5 d |
| 13 | Dev drop disk: verify FAT32 mount of `diskd`, `bzdev run` (+ `--persist`), reuse `run_qemu.py` sendkey code | host tool, config | 2-3 d |
| 14 | Structured `[crash]` lines + frame-pointer backtrace; `bzdev symbolicate` | kernel, host tool | 2-3 d |
| 15 | `bzdev debug` with hbreak recipe | host tool | 1 d |
| 16 | `bzdev test` + TOML cases in `run_qemu.py` | tests, host tool | 1-2 d |
| 17 | Regression cases: install/update/remove, tampered package rejected, wrong-key update rejected, revoked key denied, SDK-1.0 compat binary | `tests/run_qemu.py` | 2 d |
| 18 | Docs (section 8, 1.0 rows) | docs | 3-4 d |
|   | **Total** | | **~32-47 d** |

Kernel changes in DX 1.0 are deliberately small: items 1 and 14. Everything
else is userspace or host. That keeps the frozen ABI untouched: no new syscall
is required.

### 9.2 DX 1.1: enforcement (with Roadmap-v2 N8, v1.8)

| Item | Where | Effort |
|---|---|---|
| Canonicalize POSIX paths before the permission check; check every path syscall | kernel `systemcalls/io.rs`, `fs/vfs.rs` | 5-8 d |
| Empty grant set no longer means "all"; Tier 4 inherits a concrete terminal set | kernel `permission/mod.rs` | 1-2 d |
| permissiond returns `decision = 1` with recorded patterns; entitlements to `granted_actions` | userspace, kernel `bpm.rs` | 2-3 d |
| Consent vs Authenticated prompts with password (N8.3) | permissiond | 3-5 d |
| Prompt on the blocked process's TTY (N8.0b) | kernel + permissiond | 2-3 d |
| `bazzulto_permissions!` / `BAZZULTO_PERMISSIONS()` macros for unsigned binaries (N8.5) | BSL, headers | 1 d |

### 9.3 DX 1.2+: hardening (with N6 v1.6, N9 v1.9, N10 v2.0)

| Item | Aligns with | Effort |
|---|---|---|
| `baz` on top of `bazzulto-package`; signed repository index; zstd | N6 | per N6 |
| Kernel verifies Ed25519 system-root signatures for `/system/bin` (Tier 1 by signature, not path); requires SHA-512 + Ed25519 in kernel | N9.1 | 4-6 d |
| Embedded signature section for loose CLI binaries (`.bazzulto_signature`, outside every `PT_LOAD`, so identity v2 is unaffected) | N9 | 3-4 d |
| Exec-time check of installed bundles (resources, permissiond cache) | N9 | 3-5 d |
| Library Merkle root in identity; signed dynamic apps | BPM doc item 11 | 4-6 d |
| Ad-hoc signing on device for `tcc` output (identity only, no key, like Apple ad-hoc) | N4 | 1-2 d |
| Move signing primitives into `Bazzulto.Crypto` 2.0 | N10.1 | part of N10 |
| Per-user installs in `~/Apps` | after exec-time check | 2-3 d |
| Developer key rotation statements | | 1-2 d |

### 9.4 Later

virtio-9p shared folders; `bzcrashd`; `bzlogd` per-app logs; Rust `std`
spike (route A, 3.5); custom target JSON; native debugger (v3.0); measured boot
and TPM sealing on real hardware; online revocation and a notarization-like
service once there is network and infrastructure.

```mermaid
flowchart LR
    A["DX 1.0<br/>SDK, bzdev, signed .bpkg,<br/>bzinstall, identity v2"] --> B["DX 1.1<br/>permissions enforced<br/>(N8)"]
    A --> C["baz uses same verifier<br/>(N6)"]
    B --> D["DX 1.2<br/>kernel Tier 1 signatures,<br/>embedded sigs, exec-time checks<br/>(N9)"]
    C --> D
    D --> E["BSL 2.0 Crypto (N10),<br/>std spike, 9p, native debugger"]
```

Note on ordering: Roadmap-v2 puts `baz` (N6) before BPM Tier 3 (N8). DX 1.0
does not depend on either; it gives N6 a ready package format and verifier,
and gives N8 signed declarations to enforce.

---

## 10. Open questions and inconsistencies

### 10.1 Decisions for the owner

| # | Question | Default in this spec |
|---|---|---|
| Q1 | Is there a system root and will you run a Developer ID issuing process, or is every developer "local" forever? | Root exists; issuing by hand. |
| Q2 | Where does the root private key live, and what is the rotation and loss plan? | Offline, two copies, overlapping roots on rotation. |
| Q3 | Which `no_std` Ed25519 implementation to vendor, or write one as a learning project (and accept it is not trusted until it passes Wycheproof)? | Vendor first, write own in parallel for learning. |
| Q4 | Default `exec-policy` for 1.x: `permissive` (developer-friendly) or `identified` (safer)? | `permissive`. |
| Q5 | Is shipping declared-but-unenforced permissions in DX 1.0 acceptable, or should DX 1.0 wait for N8 enforcement? | Ship, with an explicit warning in the prompt. |
| Q6 | Per-app key pinning: allow key rotation in 1.0 or require reinstall? | Reinstall in 1.0. |
| Q7 | App IDs: free reverse-DNS, or a registry the owner assigns with Developer IDs? | Free; pinning prevents hijack. |
| Q8 | Package database: receipts on the Btrfs root (`/system/config/apps/`) or N6.4's `/system/var/baz/installed.db` on BAFS? | Receipts on Btrfs. |
| Q9 | Install scripts (N6.1 `pre_install.sh`/`post_install.sh`): allow, or declarative actions only? | Not allowed. |
| Q10 | Should `/system` become read-only at the scheme level as the docs say, which means moving policies and receipts elsewhere (e.g. `/data/config/`)? Today `bzpermctl` writes `/system/config/policies` as uid 0. | Leave as is in 1.0; decide before N9. |
| Q11 | Rust `std`: is the linux-musl spike (3.5, route A) worth a week, given its unverified syscall-number risk? | Yes, after DX 1.0. |
| Q12 | Linux host support level: first-class from day one, or macOS first? | Both, with `doctor` probing firmware paths. |
| Q13 | Should OS programs in `/system/bin` also be built as bundles and installed by `bzinstall`, to eat our own cooking? | No for 1.0; reconsider with N9.1. |

### 10.2 Inconsistencies found in existing documents

The code wins where it exists. These should be reconciled in the source
documents (not edited here, per scope):

1. **Signature algorithm:** [Bazzulto.Crypto](../specs/bazzulto-crypto.md) says packages use ECDSA P-256;
   BPM doc and Roadmap-v2 N9.1/N10.1 say Ed25519. This spec picks Ed25519.
2. **Manifest format:** App Permission Model uses `manifest.xml`; BPM doc and
   N6.1 use `manifest.toml`. This spec picks TOML.
3. **Policy location:** code uses `/system/config/policies/<hash>`; BPM doc
   uses a kernel virtual namespace `//sys:policy:{merkle_root}` and also
   `~/.config/apps/<hash>.policy`; App Permission Model uses
   `//system:/etc/apps/<app>.policy`; Roadmap M14.7, N6.5 and N8.4 use
   `/system/policy/`.
4. **Section name:** BPM doc and code use `.bazzulto_permissions`;
   [System Files and Folder Structure](../specs/system-files-and-folders.md) uses `.bz_permissions` with an array of
   pointers (which would put addresses, not strings, in the section).
5. **Signature section:** BPM doc proposes a `.baz_sig` ELF **note**, which
   `bsl.ld` discards.
6. **Tier 4 behavior:** BPM doc says Tier 4 runs silently with a warning;
   current permissiond prompts `yes/No/always/never` for every unrecorded
   binary outside `/system/bin`.
7. **N9.1** is titled "BPM Tier 4 completo" but describes Tier 1 signatures.
8. **Syscall count:** Roadmap-v2 says 162 stable syscalls; `vdso/mod.rs` says
   the highest number is 171 (`SETHOSTNAME`).
9. **N6.4** puts the package database on BAFS while the root filesystem is
   Btrfs.
10. **BPM TOCTOU section** says the hash is computed through an open fd; the
    code reads the whole file into a buffer and hashes and loads that buffer
    (`process.rs:513-537`), which achieves the same property.

### 10.3 Things I could not verify

- Whether bzinit mounts a fourth virtio disk with FAT32 and whether `exec`
  works from FAT32 (7.1).
- Linux UEFI firmware paths for `qemu-efi-aarch64` / `edk2` packages (3.1).
- Whether the patched musl maps Linux syscall numbers used through
  `syscall()` (3.5).
- The kernel symbol to condition GDB breakpoints on the current process (7.4).
- How `bzpermctl`, linked without `bsl.ld`, loads correctly despite segments
  that are not 4 KiB aligned (it passes the `bpm: remembered` test case, so the
  loader copes, but `bsl.ld`'s own comment says it should not).
