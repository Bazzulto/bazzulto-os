# RFC 0008: Dynamic Libraries (.so / shared objects)

- Status: implemented
- Start date: unknown
- Tracking issue: none

Note: written for the earlier C kernel; paths cited are historical.

Implemented differently: the kernel loader honours `PT_INTERP`
(`kernel/src/loader/mod.rs`), and the dynamic linker is patched musl's
`libc.so` installed as `/system/lib/ld-bazzulto.so.1` (not a minimal custom
`/lib/ld.so` with `BAZZULTO_1.0` symbols), next to `/system/lib/libbsl.so.1`.

## Summary

Load one shared copy of a library into memory and map it into every process
that needs it, through a dynamic linker named by the program's `PT_INTERP`
segment.

Original priority: Low. Implement after static libc, mmap, and a full VFS
with disk support.

## Motivation

Currently all userspace programs statically link every library they use. Each
ELF binary carries its own copy of `string.c`, `stdio.c`, etc. As the number
of programs grows this wastes RAM (multiple copies of the same code in memory)
and disk space. Dynamic libraries solve this by loading one shared copy into
memory and mapping it into every process that needs it.

## Guide-level explanation

### How it works

```
Kernel loads program ELF
  → sees PT_INTERP segment pointing to /lib/ld.so
  → maps ld.so into the process
  → jumps to ld.so entry point

ld.so runs:
  → reads DT_NEEDED entries (list of required .so files)
  → finds each .so on disk
  → mmap()s them into the process address space
  → fills the GOT (Global Offset Table) with real symbol addresses
  → calls the program's _start
```

## Reference-level explanation

### Prerequisites (in order)

1. **`mmap` / `munmap` syscalls**: needed to map `.so` files into process
   address space without copying.
2. **Position Independent Code (PIC)**: `.so` files must work at any load
   address. Requires compiling with `-fPIC` instead of the current `-fno-pic`.
3. **Full VFS with disk**: `.so` files must live on a real filesystem that
   the dynamic linker can search at runtime (`/lib`, `/usr/lib`).
4. **Dynamic linker (`ld.so`)**: a special ELF binary the kernel launches
   before `_start`. It reads the dependency list from the ELF, locates each
   `.so` on disk, maps them with `mmap`, and resolves all symbol addresses via
   the PLT/GOT before handing control to the program.

### Key data structures in ELF

| Structure | Purpose |
|---|---|
| `PT_INTERP` segment | Path to the dynamic linker (`/lib/ld.so`) |
| `DT_NEEDED` entries | List of `.so` dependencies |
| PLT (Procedure Linkage Table) | Stub per imported function, jumps through GOT |
| GOT (Global Offset Table) | Array of pointers filled by `ld.so` at load time |

The ELF loader cited by the original text was `kernel/loader/elf_loader.c`.

## Drawbacks

The dynamic linker is the hardest single component in this list. musl's
`ldso` is ~3000 lines; glibc's is far larger. SerenityOS implemented theirs
over several months.

## Rationale and alternatives

**Recommended approach for Bazzulto:** implement a minimal `ld.so` that
handles only `BAZZULTO_1.0` versioned symbols, ignoring GNU_HASH, versioned
dependencies, and lazy binding initially. Lazy binding and full GNU ABI
compatibility can come later.

## Prior art

- ELF specification: `refspecs.linuxfoundation.org/elf/elf.pdf`
- musl dynamic linker source: `git.musl-libc.org/cgit/musl/tree/ldso`
- How the dynamic linker works (LWN): `lwn.net/Articles/631631`
- SerenityOS dynamic linker, mentioned under Drawbacks

## Unresolved questions

Not written yet.
