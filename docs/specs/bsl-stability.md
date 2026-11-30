# BSL stability

This spec records what is actually promised today about the stability of the Bazzulto Standard Library (BSL, `userspace/libraries/bsl`) and its C library `libbsl.so.1`. The promise has three parts: the system call numbers under BSL never change, every public BSL item carries a `Stability:` note, and items marked `stable` are frozen for BSL 1.x. The rest of a compatibility policy has not been decided. This spec says so instead of inventing one.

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
| BSL items marked `provisional` (`raw`, `vdso`) | May change in a 1.x release | `raw.rs`, `vdso.rs`, crate docs | n/a |
| Items with no note | Inherit their module's note | `Bazzulto.System/src/lib.rs` crate docs | `#![warn(missing_docs)]` checks that docs exist, not the note |
| Version | `BSL_VERSION = "1.0.0"`; `BZL_VERSION` must equal it | `lib.rs`, `diagnostics.h`, libbsl README | nothing checks that they agree |
| Shared library | soname `libbsl.so.1`, installed as `/system/lib/libbsl.so.1` | `Makefile`, libbsl README | the dynamic linker matches the soname |

### What "frozen for 1.x" means today

- Source compatibility is implied by "frozen" for `stable` items. Nothing states whether binary compatibility is promised for Rust code, which links BSL statically.
- For `libbsl.so.1`, the soname carries major version 1. No rule says when it changes.

### Not decided

- Not decided: whether the BSL API is frozen at all yet. Issue bz-xj2 ("Freeze BSL API (M13)") is open, and the libbsl README says "The BSL API, including this C surface, is not frozen yet (bz-xj2)". The `stable` notes are a declared intent, not a release commitment.
- Not decided: when the `libbsl.so` soname major is bumped, and whether `libc.so` follows the same rule.
- Not decided: what counts as a breaking change for a `stable` item (behaviour, added struct fields, added enum variants, trait implementations).
- Not decided: how `BSL_VERSION` moves (SemVer or otherwise) and whether the crate versions in `Cargo.toml` track it.
- Not decided: deprecation and removal rules for `stable` items, and a minimum supported Rust nightly.
- Not decided: whether system call semantics, not only numbers, are frozen.
- `docs/rfcs/0001-developer-experience.md` section 3.8 "Version and ABI compatibility rules" proposes answers (soname major bump on any break, `[STABLE]` syscall semantics within a major version, static load layout for 1.x and 2.x). That RFC is marked "Proposal"; none of section 3.8 is adopted.

## Limitations

- Limitation: nothing checks that `BZL_VERSION` in `diagnostics.h` and `BSL_VERSION` in Rust agree.
- Limitation: `libbsl.c` does not include `system.h`, so the compiler does not check the `system.h` signatures against the definitions (libbsl README).
- Limitation: the `raw` module still has the unused length argument of the kernel `open` behind `raw_open` (bz-xj2 lists cleaning it before a freeze).
