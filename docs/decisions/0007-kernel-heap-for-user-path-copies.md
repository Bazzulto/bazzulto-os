# 0007: Copy user paths into kernel heap buffers, up to PATH_MAX 4096

- Status: accepted, implemented in the working tree (`copy_path_from_user`, bz-1yo)
- Date: 2026-11-28 (bz-1yo created)
- Deciders: project owner

## Context and problem statement

A syscall that takes a path copies it from user memory into the kernel before resolving it.
Today the copies go into `[u8; 512]` buffers on the kernel stack, at about 15 call sites in `systemcalls/io.rs`, `posix_abi.rs`, `vfs.rs` and `identity.rs`.
This caps paths at 511 bytes, below the POSIX `PATH_MAX` of 4096, and spends kernel stack, which is small and has no guard against overflow in every case (see [Large stack frames outside the hot paths](../debt/kernel-memory.md)).

## Decision drivers

- POSIX.1-2017 programs expect paths up to `PATH_MAX` (4096 bytes, including the terminating NUL).
- Kernel stack usage must stay small and predictable.
- One copy routine instead of fifteen.

## Considered options

- Keep `[u8; 512]` stack buffers
- Grow the stack buffers to 4096 bytes
- One helper that copies into a heap `Vec<u8>`, limit 4096

## Decision outcome

Chosen option: "One heap-backed helper", named `copy_path_from_user` in the issue, returning `Vec<u8>`.
A path longer than 4096 bytes fails with `ENAMETOOLONG`; an allocation failure returns `ENOMEM`.

### Consequences

- Good: POSIX path lengths; kernel stack usage drops.
- Bad: one heap allocation per path syscall; the kernel allocator's out-of-memory behaviour must return an error instead of panicking (to check before implementing, per bz-1yo).

### Confirmation

Not implemented yet: no `copy_path_from_user` or `PATH_MAX` exists in `kernel/src` at the time of writing. [`kernel/src/fs/README.md`](../../kernel/src/fs/README.md) lists the limitation.
