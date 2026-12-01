# libc: musl, patched for Bazzulto

C programs on Bazzulto use [musl](https://musl.libc.org/), an upstream POSIX C library, adapted with a small overlay of replacement files.
musl lives here as an unmodified git submodule (`musl/`); every Bazzulto change lives in `patches/musl/`, a tree that mirrors musl's own layout.
`make musl-patch` copies the overlay onto the submodule, and `make musl` builds `libc.a`, `libc.so` (which is also the dynamic linker) and the `crt*.o` start files into `musl-sysroot/`.
This directory does not hold the Rust library for native programs; that is the BSL ([`../bsl/README.md`](../bsl/README.md)).
Bazzulto-only C calls are in [`../libbsl/README.md`](../libbsl/README.md).

See [`ARCHITECTURE.md`](../../../ARCHITECTURE.md), [`docs/glossary.md`](../../../docs/glossary.md) and [`docs/explanation/walkthroughs/boot-to-shell.md`](../../../docs/explanation/walkthroughs/boot-to-shell.md).

## Start reading here

1. `patches/musl/arch/aarch64/syscall_arch.h` `__syscall3`: how every musl system call reaches the kernel. Instead of Linux's `svc #0` with the number in x8, it branches to vDSO slot `0x1000 + n * 8` with `blr x16`.
2. `patches/musl/arch/aarch64/bits/syscall.h.in`: the `__NR_*` numbers. They are Bazzulto's numbers, not Linux's, and Section 4 maps Linux calls Bazzulto lacks.
3. `patches/musl/src/thread/aarch64/clone.s` `__clone`: an assembly file that had its own `svc` and now calls the vDSO; the other patched `.s` files follow the same pattern.
4. `Makefile` targets `musl-patch` and `musl`: how the overlay is applied and built.

## How a C call reaches the kernel

```mermaid
sequenceDiagram
    participant P as C program
    participant L as musl write()
    participant S as syscall_arch.h __syscall3
    participant V as vDSO slot 1 (0x1000 + 1*8)
    participant K as kernel systemcalls::dispatch
    P->>L: write(1, buf, n)
    L->>S: __syscall3(SYS_write, 1, buf, n)
    S->>V: x16 = 0x1000 + 1*8; blr x16
    V->>K: svc #1
    K-->>V: x0 = count or -errno
    V-->>S: ret
    S-->>L: x0
    L-->>P: count, or -1 with errno set
```

`SYS_write` is `__NR_write`, which `bits/syscall.h.in` defines as 1, the Bazzulto number.
The kernel takes the number from the SVC immediate and kills with SIGSYS any `svc` outside the vDSO page (`kernel/src/vdso/mod.rs` `svc_is_from_vdso`).
That is why no musl file may keep a local `svc` instruction.

## The overlay, and why the submodule is never edited

```
patches/musl/<path>   --make musl-patch (cp)-->   musl/<path>
```

- `musl/` is pinned to an upstream commit (`.gitmodules`, `url = git://git.musl-libc.org/musl`). The superproject records only that commit id, not file contents. An edit inside `musl/` is therefore lost on a fresh clone or `git submodule update`, and it is overwritten by the next `make musl-patch`.
- `.gitmodules` sets `ignore = dirty`, so `git status` at the top level does not show the patched files as changes. Run `git -C userspace/libraries/libc/musl status` to see them.
- To change musl: edit or add the file under `patches/musl/`, then run `make musl` (it runs `musl-patch` first). `bsl`, `kernel` and `kernel-release` also depend on `musl-patch`.
- Updating musl to a newer upstream commit means checking every overlay file against the new upstream version, because the overlay replaces whole files.

## Patched files and why

| File | Why it is replaced |
|---|---|
| `arch/aarch64/syscall_arch.h` | `__syscall0`..`__syscall6` branch to the vDSO slot instead of `svc #0`. Also disables musl's ELF vDSO lookup (`#undef VDSO_USEFUL`): Bazzulto's vDSO is not an ELF image. |
| `arch/aarch64/bits/syscall.h.in` | Bazzulto syscall numbers. Linux calls with no equivalent map to slot 447, which the kernel never assigns and answers with ENOSYS. `open`, `stat` and `lstat` are left undefined so musl falls back to `openat` and `newfstatat`. |
| `arch/aarch64/kstat.h` | The kernel's 128-byte stat buffer, which differs from Linux from `st_rdev` on. Mirrored by `kernel/src/systemcalls/io.rs`. |
| `src/thread/aarch64/clone.s` | `__clone` calls vDSO slot 67 (`clone`); the child exits through slot 0. x17 keeps the return address. |
| `src/process/aarch64/vfork.s` | `vfork` calls slot 67. The child shares the parent's stack, so the return address is kept in x17, not on the stack. |
| `src/thread/aarch64/__unmapself.s` | Calls slots 14 (`munmap`) and 0 (`exit`) without touching the stack it is unmapping. |
| `src/thread/aarch64/syscall_cp.s` | `__syscall_cp_asm` (cancellable syscalls) tail-calls slot `nr`. |
| `src/signal/aarch64/restore.s` | `__restore`/`__restore_rt` jump to slot 23 (`sigreturn`). The kernel ignores `sa_restorer` and returns handlers there anyway; this is only a fallback. |
| `src/unistd/faccessat.c`, `linkat.c`, `symlinkat.c` | Call the kernel's `FACCESSAT`, `LINKAT`, `SYMLINKAT` (173-175), which take a directory descriptor. `faccessat` passes its flags as Linux's `faccessat2` does, so musl's emulation of `AT_EACCESS` in a child process is not used. They replace older overlays, so a musl tree patched before them keeps no stale copy. |
| `src/unistd/pause.c` | No `pause` syscall: it uses `poll` with no descriptors and a negative timeout. |
| `src/process/system.c`, `src/stdio/popen.c` | The shell is `/system/bin/sh`; there is no `/bin`. |
| `src/passwd/*.c` | User and group files are `/system/config/passwd`, `/system/config/group` and `/system/config/shadow`, not `/etc`. |
| `include/paths.h` | `_PATH_*` constants point into `/system/config`. |

## Who calls it, and what it calls

- Callers: C programs in `tests/libc/` (static, linked with `libc.a` and `userspace/bsl.ld`) and `tests/dynlink/` (dynamic, through `/system/lib/ld-bazzulto.so.1`). See [`tests/README.md`](../../../tests/README.md).
- Install: `make disk` copies `libc.so` to `/system/lib/ld-bazzulto.so.1` (musl's `libc.so` is the dynamic linker too), plus `libc.a`, `crt1.o`, `crti.o`, `crtn.o` and the headers under `/system/include`. `userspace/config/ld-musl-aarch64.path` sets the library search path to `/system/lib`.
- It calls: only the vDSO page.

## Contracts

- **No `svc` outside the vDSO.** Any new musl assembly that makes a system call must branch to `0x1000 + N * 8`.
- **Slot 447 is reserved** for ENOSYS (`kernel/src/vdso/mod.rs` `VDSO_SLOT_COUNT`). Never assign it.
- **Syscall numbers are frozen** (`kernel/src/vdso/abi_verify.rs`). `bits/syscall.h.in` must agree with `kernel/src/systemcalls/mod.rs` `numbers`.
- **`kstat` layout is frozen ABI.** Change it only together with the kernel's stat writer.
- **`bits/syscall.h.in` is filtered line by line into the `SYS_` list**, so its comments must never contain the `__NR_` prefix.

## Files

| Path | Role |
|---|---|
| `musl/` | Upstream submodule. Never edit. |
| `patches/musl/` | The overlay (table above). |
| `musl-sysroot/` | Build output of `make musl`: `include/`, `lib/libc.a`, `lib/libc.so`, `crt*.o`. Ignored by git. |
| `../../../Makefile` `musl-patch`, `musl` | Apply the overlay; configure (`--target=aarch64-elf --syslibdir=/system/lib`) and build. |

## Limitations

- Asynchronous thread cancellation is not detected at the `svc` itself, because that `svc` is in the vDSO and not between `__cp_begin` and `__cp_end` (`syscall_cp.s`).
- `*at` calls accept only `AT_FDCWD` for relative paths (bz-65y).
- `SA_SIGINFO` and `sa_mask` are not supported by the kernel (bz-23t).
- Restricting syscalls to the vDSO page is tracked as bz-y3f.
