# 0004: System calls are accepted only from the vDSO page

- Status: accepted (implementation in progress, bz-y3f)
- Date: 2026-11-28 (bz-y3f created)
- Deciders: project owner

## Context and problem statement

The kernel maps a vDSO (virtual dynamic shared object) page into every process: slot N holds `svc #N; ret`.
musl, the BSL and libbsl call these slots instead of issuing `svc` themselves.
Before this decision any code could issue `svc`, so injected code could call the kernel directly.
Should the kernel accept a system call from anywhere in the address space?

## Decision drivers

- Injected or hand-written code should not reach the kernel without going through the code the system provides.
- It fits the Binary Permission Model (BPM): the kernel controls the only door.
- Prior art: OpenBSD `pinsyscalls`.

## Considered options

- Accept `svc` from any address
- Accept `svc` only when it lies inside the vDSO page; kill the process with SIGSYS otherwise

## Decision outcome

Chosen option: "Accept `svc` only from the vDSO page", because it closes a direct path from injected code to the kernel at the cost of one range check per syscall.

### Consequences

- Good: a binary with a raw `svc` dies with SIGSYS (signal 31) instead of running.
- Bad: every assembly file in musl that issued `svc` must call the vDSO instead (`clone.s`, `vfork.s`, `restore.s`, `__unmapself.s`, the generic path in `syscall_arch.h`); these live in `userspace/libraries/libc/patches/musl/`.
- Bad: static binaries built for another OS cannot run.

### Confirmation

- `vdso::svc_is_from_vdso` in [`kernel/src/vdso/mod.rs`](../../kernel/src/vdso/mod.rs), called from `exception_handler_sync_el0` in [`kernel/src/arch/arm64/exceptions/mod.rs`](../../kernel/src/arch/arm64/exceptions/mod.rs).
- Test case `pin: raw svc gets SIGSYS` in [`tests/run_qemu.py`](../../tests/run_qemu.py), program `tests/libc/test_rawsvc.c`.
- At the time of writing these files are uncommitted changes in the working tree and bz-y3f is still open.

## More information

The description of bz-y3f says "Not for 1.0", but the issue carries the `1.0` label. See [`docs/releases/1.0.md`](../releases/1.0.md).
Contract: [`docs/specs/syscall-abi.md`](../specs/syscall-abi.md).
