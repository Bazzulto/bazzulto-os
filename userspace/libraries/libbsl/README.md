# libbsl: the C ABI of the Bazzulto Standard Library

`libbsl.so.1` is a small shared library that gives C programs the Bazzulto-specific calls that POSIX and musl do not have: diagnostics output, the BSL version, disk information, reboot, power-off and the framebuffer mapping.
It is one C file with no libc dependency (`-nostdlib`); it calls the kernel directly through the vDSO, the same way musl does.
It is not a C port of the Rust BSL ([`../bsl/README.md`](../bsl/README.md)): it exposes only the functions declared in `include/bazzulto/`.
For everything POSIX, C programs use musl ([`../libc/README.md`](../libc/README.md)).

See [`ARCHITECTURE.md`](../../../ARCHITECTURE.md), [`docs/glossary.md`](../../../docs/glossary.md) and [`docs/explanation/walkthroughs/boot-to-shell.md`](../../../docs/explanation/walkthroughs/boot-to-shell.md).

## Start reading here

1. `include/bazzulto/diagnostics.h`: the public API (`bzl_print_info`, `bzl_print_error`, `bzl_version`, `BZL_VERSION`).
2. `userspace/libraries/libbsl/libbsl.c` `vdso_syscall3`: how C reaches the kernel. It loads the slot address `0x1000 + N * 8` into x16 and does `blr x16`.
3. `userspace/libraries/libbsl/libbsl.c` `bzl_print_info`: a complete function, two `write` calls through slot 1.
4. `tests/dynlink/test_bsl.c`: a program that loads `libbsl.so.1` and `libc.so` through the dynamic linker.

## Example

```c
#include <bazzulto/diagnostics.h>

int main(void) {
    bzl_print_info("hello");        /* write(1, "hello", 5); write(1, "\n", 1) */
    return bzl_version()[0] == '1' ? 0 : 1;
}
```

Build it like `tests/dynlink/%` in the `Makefile`: link with `-lbsl -lc` and `-Wl,-dynamic-linker,/system/lib/ld-bazzulto.so.1`.

## Who calls it, and what it calls

- Callers: dynamically linked C programs. In the tree, only `tests/dynlink/test_bsl.c` uses it; `test_bsl_minimal.c` links it without calling it.
- It calls: vDSO slots 1 (`write`), 28 (`disk_info`), 70 (`framebuffer_map`), 100 (`machine_reboot`) and 101 (`machine_poweroff`). The numbers are defined in `libbsl.c` as `SYS_*` and must match `kernel/src/systemcalls/mod.rs` `numbers`.
- Build: the `Makefile` target `libbsl` compiles it with `aarch64-elf-gcc -shared -fPIC -nostdlib` and soname `libbsl.so.1`. `libbsl.so` is a symlink to it so `-lbsl` finds it at link time.
- Install: `make disk` copies it to `/system/lib/libbsl.so.1`, and the headers to `/system/include/bazzulto/`.

## Contracts

- **Syscalls go through the vDSO, never a local `svc`.** The kernel kills with SIGSYS a process whose `svc` lies outside the vDSO page (`kernel/src/vdso/mod.rs` `svc_is_from_vdso`).
- **x16 and x30 are clobbered.** x16 holds the slot address; `blr` overwrites the link register x30. Both are declared in the inline assembly clobbers.
- **Return values** are the kernel's x0: a result `>= 0` or a negative errno. libbsl does not set `errno`.
- **Syscall numbers are frozen** (`kernel/src/vdso/abi_verify.rs`); never renumber them here.
- **`BZL_VERSION` matches the Rust `BSL_VERSION`** (`"1.0.0"`).

## Files

| File | Role |
|---|---|
| `libbsl.c` | The whole library: vDSO helpers and the `bzl_*` functions |
| `libbsl.so.1` | Build output (ignored by git) |
| `libbsl.so` | Symlink to `libbsl.so.1` for the linker's `-lbsl` |
| `../../../include/bazzulto/diagnostics.h` | Declarations of the diagnostics API |
| `../../../include/bazzulto/system.h` | Declarations of `bzl_disk_info`, `bzl_machine_reboot`, `bzl_machine_poweroff`, `bzl_framebuffer_map` |

## Limitations

- `libbsl.c` includes `diagnostics.h` but not `system.h`, so the compiler does not check that the `system.h` signatures (`int64_t`, `uint64_t *`) match the definitions (`long`, `unsigned long *`). They agree on AArch64 LP64 only.
- The `system.h` functions have no test.
- The BSL API, including this C surface, is not frozen yet (bz-xj2).
