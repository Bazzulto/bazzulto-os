# 0005: Native programs use the BSL (Rust, `no_std`); C programs use musl through a patch overlay

- Status: accepted
- Date: 2026-04-14 for the musl overlay (commit `a456945`); unknown for the BSL, which predates it
- Deciders: project owner

## Context and problem statement

Userspace needs a standard library.
Rust's `std` has no Bazzulto target, and C programs expect a POSIX libc.
The syscall numbers are Bazzulto's own and frozen ([ADR 0003](0003-frozen-syscall-abi.md)), so no upstream libc works unchanged.
What do native programs and C programs link against?

## Decision drivers

- Native system programs (`bzinit`, `sh`, `coreutils`, `edit`) are written in Rust.
- C programs should build from unmodified source where possible.
- Upstream code must stay upgradeable: Bazzulto changes must not be mixed into vendored sources.

## Considered options

- Port Rust `std` to a Bazzulto target
- Write a Rust `no_std` library (BSL) on top of raw syscalls
- Write a C library from scratch
- Use musl, with Bazzulto changes kept in an overlay

## Decision outcome

Chosen options: "BSL in Rust `no_std`" for native programs, and "musl with an overlay" for C.
The BSL ([`userspace/libraries/bsl/`](../../userspace/libraries/bsl/README.md)) is a set of `#![no_std]` crates (`Bazzulto.System`, `Bazzulto.IO`, `Bazzulto.Concurrency`, `Bazzulto.Display`) that call the vDSO.
musl stays an unmodified git submodule; every change lives in `userspace/libraries/libc/patches/musl/`, which `make musl-patch` copies over it before `make musl` builds it ([`userspace/libraries/libc/README.md`](../../userspace/libraries/libc/README.md)).
[`libbsl.so.1`](../../userspace/libraries/libbsl/README.md) exposes Bazzulto-only services to C.

### Consequences

- Good: no dependency on a Rust `std` port; the BSL controls every allocation and syscall.
- Good: musl upgrades are a submodule bump plus re-checking the overlay.
- Bad: two userspace libraries to keep consistent with the kernel ABI.
- Bad: Rust programs cannot use crates that need `std` (a path to `std` is discussed in [RFC 0001](../rfcs/0001-developer-experience.md), section 3.5).

### Confirmation

`grep '#!\[no_std\]' userspace/libraries/bsl/*/src/lib.rs`; `Makefile` targets `musl-patch` and `musl`.

## More information

BSL stability: [`docs/specs/bsl-stability.md`](../specs/bsl-stability.md). The BSL 1.0 API is frozen (bz-xj2).
