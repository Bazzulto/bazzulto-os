# BSL stability

This spec records what is actually promised today about the stability of the Bazzulto Standard Library (BSL, `userspace/libraries/bsl`) and its C library `libbsl.so.1`. BSL 1.0 is frozen: the system call numbers under BSL never change, every public BSL item carries a `Stability:` note, items marked `stable` keep source compatibility for all of 1.x, and the version, break and deprecation rules below decide what each kind of change does to the version.

Start reading at `userspace/libraries/bsl/Bazzulto.System/src/lib.rs`, the "Conventions" section of the crate documentation, which defines the `stable` and `provisional` notes.

## Source of truth

| What | Where |
|---|---|
| Stability levels | `userspace/libraries/bsl/Bazzulto.System/src/lib.rs` crate docs ("Every public item is documented with a `Stability:` note") |
| Provisional modules | `Bazzulto.System/src/raw.rs` and `Bazzulto.System/src/vdso.rs` module docs |
| Version string | `Bazzulto.System/src/lib.rs` `BSL_VERSION`; `include/bazzulto/diagnostics.h` `BZL_VERSION`; `userspace/libraries/libbsl/libbsl.c` `bzl_version` |
| Crate versions | `version = "1.0.0"` in each `Cargo.toml` under `userspace/libraries/bsl/` |
| Shared library name | `Makefile` `$(LIBBSL_OUT)` rule: `-Wl,-soname,libbsl.so.1` |
| Frozen system call numbers | `kernel/src/vdso/abi_verify.rs`; see [syscall-abi.md](syscall-abi.md) |
| Statement in prose | `userspace/libraries/bsl/README.md` "Contracts", `userspace/libraries/libbsl/README.md` "Contracts" and "Limitations" |

## Example

```rust
/// Thread safety: safe. Stability: stable.
pub fn args() -> impl Iterator<Item = &'static str>   // lib.rs: frozen for BSL 1.x

//! Stability: **provisional**. The syscall numbers behind these functions are
//! frozen, but the Rust signatures may still change in a 1.x release.
pub fn raw_open(name: *const u8, flags: i32, mode: u32) -> i64   // raw.rs: may change in 1.x
```

## The contract

### What is stated

| Layer | Rule | Where it is stated | Enforced by |
|---|---|---|---|
| System call numbers | Never renumbered; slot N is call N | `abi_verify.rs`, BSL and libbsl READMEs | build-time `abi_frozen!` assertions (not all numbers, see syscall-abi.md) |
| vDSO address and slot size | `0x1000`, 8 bytes per slot | `kernel/src/vdso/mod.rs` `VDSO_BASE_VA` doc ("This value is permanent") | nothing; the value is compiled into BSL, libbsl and musl |
| BSL items marked `stable` | Frozen for BSL 1.x | `Bazzulto.System/src/lib.rs` crate docs, BSL README | review only |
| BSL items marked `provisional` (`raw`, `vdso`, `Bazzulto.Display::surface`) | May change in a 1.x release | `raw.rs`, `vdso.rs`, `surface.rs`, crate docs | n/a |
| Items with no note | Inherit their module's note | `Bazzulto.System/src/lib.rs` crate docs | `#![warn(missing_docs)]` checks that docs exist, not the note |
| Version | `BSL_VERSION = "1.0.0"`; `BZL_VERSION` and the crate versions must equal it | `lib.rs`, `diagnostics.h`, libbsl README | `bsl-tests` host test `version_strings_agree` |
| Shared library | soname `libbsl.so.1`, installed as `/system/lib/libbsl.so.1` | `Makefile`, libbsl README | the dynamic linker matches the soname |

### What "frozen for 1.x" means

BSL 1.0 is frozen (bz-xj2). The policy is RFC 0001 section 3.8, adopted as written, plus the rules below that the RFC left open.

- **Versioning is SemVer.** `BSL_VERSION`, `BZL_VERSION` and the `version` of every BSL crate carry the same `MAJOR.MINOR.PATCH`; a host test (`bsl-tests`, `version_strings_agree`) fails when they differ. A bug fix is a patch, an addition is a minor, a break is a major.
- **What is a break** follows the Cargo SemVer reference (Rust RFC 1105). For a `stable` item these are major changes:
  - removing or renaming an item, or changing a function signature or a trait;
  - adding a public field to a struct, or a variant to an enum, that is not `#[non_exhaustive]`;
  - changing documented behaviour. The documentation is part of the contract: what an item's docs promise, it keeps.
  Adding functions, methods, types, modules or trait implementations that cannot clash is a minor change.
- **Items that may grow** are `#[non_exhaustive]`, so adding a variant or a field to them is a minor change: a `match` on them needs a `_` arm and they cannot be built with a struct literal outside the BSL. Enums: `EntryKind`, `DriveType`, `Signal`, `SpecialFolder`, `SpecialFile`, `FontError`, `ClockId`. Structs: `DirectoryEntry`, `MountInfo`, `Metadata`, `CpuTimes`, `DateTimeLocal`, `GlyphBitmap`. Closed by definition, so exhaustive: `SeekFrom` (POSIX whence), console `Color` (the 16 ANSI colors), `FontWeight`, `FontStyle`, and the value types `Point`, `Size`, `Rect`, `Color`/`ColorF` (Display), `TimeSpec`, `SystemTime`, `Duration`.
- **Retiring an item**: a `stable` item that should go is marked `#[deprecated]` with its replacement in the note during 1.x, and removed only in 2.0.
- **`libbsl.so`**: any break bumps the soname major (`libbsl.so.1` to `libbsl.so.2`), together with the BSL major. `libc.so` follows the same rule.
- **System calls**: numbers are never renumbered or reused; a syscall marked `[STABLE]` keeps its behaviour within a major version. New behaviour needs a new number or a new flag.
- **Binary compatibility**: Rust programs link BSL statically, so a BSL change never breaks an installed binary, only rebuilding it. What a built program depends on at run time is the kernel interface: syscall numbers and semantics, the vDSO at `0x1000`, and the static load layout (RFC 0001 section 3.8).
- **Provisional items** (`raw`, `vdso`, `Bazzulto.Display::surface`) may change in a minor release. `Surface` stays provisional until the display protocol (bz-3ef) gives it a way to the screen.

## Limitations

- Limitation: `libbsl.c` does not include `system.h`, so the compiler does not check the `system.h` signatures against the definitions (libbsl README).
- Limitation: the provisional `raw` module still has the unused length argument of the kernel `open` behind `raw_open`, and its functions take raw pointers without being `unsafe fn`. It stays out of the 1.x promise instead of being cleaned up first.
