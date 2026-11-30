# 0003: The syscall numbering is frozen

- Status: accepted
- Date: 2026-04-15 (commit `84de049`, "M1: syscall ABI freeze - numbers 0-161 immutable")
- Deciders: project owner

## Context and problem statement

Programs compile syscall numbers into their binaries: musl's `__NR_*` constants, the BSL `raw` module, and the vDSO page, where slot N is `svc #N; ret`.
If a number changes, every existing binary calls the wrong handler.
When may a syscall number change?

## Decision drivers

- musl and C programs need numbers that never move (roadmap milestone M1 is a prerequisite for M6, musl).
- A renumbering must fail the build, not a test run.

## Considered options

- Numbers may change until 1.0
- Numbers are frozen; new syscalls take the next free number

## Decision outcome

Chosen option: "Numbers are frozen", because binaries built today must keep working.
A syscall is never renumbered. A new syscall takes the next free slot (162 and up at the time of the freeze).

### Consequences

- Good: `abi_frozen!` assertions in [`kernel/src/vdso/abi_verify.rs`](../../kernel/src/vdso/abi_verify.rs) break the build if a constant in `systemcalls::numbers` changes.
- Bad: mistakes in early numbering are permanent; Linux-compatible numbers are impossible, so musl needs its own `syscall.h.in` in the overlay (see [ADR 0005](0005-bsl-no-std-and-musl-overlay.md)).

### Confirmation

The kernel compiles. The contract is described in [`docs/specs/syscall-abi.md`](../specs/syscall-abi.md).

## More information

The source comments in `kernel/src/vdso/abi_verify.rs` and `kernel/src/systemcalls/mod.rs` name `docs/wiki/System-Calls.md` as the authoritative table. That file lives in the `docs/wiki` git submodule (the GitHub wiki), which is not checked out in this tree.
Limitation: `abi_verify.rs` has no `abi_frozen!` line for numbers 164 to 169 (BPM syscalls among them), so renumbering those would not fail the build. No issue tracks this yet.
