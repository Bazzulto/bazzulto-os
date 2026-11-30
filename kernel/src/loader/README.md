# ELF loader

The loader turns an ELF64 executable into a fresh user address space. It checks the ELF header, copies every `PT_LOAD` segment into new pages, loads the dynamic linker named by `PT_INTERP` if there is one, maps the vDSO, and builds the initial user stack (argc, argv, envp, auxiliary vector) that musl's `_start` expects. It returns a `LoadedImage`: the new page table, the entry point and the initial stack pointer. It does not replace the running process; `sys_exec` and `sys_spawn` in [`systemcalls/process.rs`](../systemcalls/process.rs) install the result, and it does not read files except the interpreter (the caller passes the ELF bytes).

See [ARCHITECTURE.md](../../../ARCHITECTURE.md) and the [glossary](../../../docs/glossary.md) (ELF, PT_LOAD, PT_INTERP, auxiliary vector, ASLR, PIE). The first program loaded is `/system/bin/bzinit`; see [What happens from power-on to the shell prompt](../../../docs/explanation/walkthroughs/boot-to-shell.md).

## Start reading here

1. `mod.rs` `load_elf`: the whole job in numbered steps (validate, new page table, scan program headers, map `PT_LOAD`, load the interpreter, stack, auxiliary vector).
2. `mod.rs` `LoadedImage`: what the caller gets back.
3. `mod.rs` `build_argv_on_stack`: the AArch64 System V initial stack layout.
4. `mod.rs` `spawn_from_vfs`: how boot uses `load_elf` to create `bzinit`, including the first `ExceptionFrame` and `CpuContext`.

## What `load_elf` builds

```text
initial user stack (lowest address = initial SP)
  [sp + 0]        argc
  [sp + 8]        argv[0] .. argv[argc-1], NULL
                  envp[0] .. envp[n-1], NULL
                  auxv pairs (AT_PAGESZ, AT_RANDOM, AT_UID, ..., AT_SECURE,
                  and for a dynamic binary AT_PHDR, AT_PHNUM, AT_PHENT, AT_ENTRY, AT_BASE),
                  AT_NULL
                  strings "arg0\0...KEY=VAL\0" and the 16 AT_RANDOM bytes
stack_top       (USER_STACK_TOP_BASE minus a random number of pages)
```

The pages that hold this header are mapped at once. The rest of the 8 MiB stack (`USER_STACK_PAGES`) is returned as `stack_demand_base`..`stack_demand_top`; the caller registers it as a demand-paged region, so the [page-fault handler](../memory/README.md#the-page-fault-path) maps each page on first touch. The full user address-space layout is in the [memory README](../memory/README.md#address-space-layout).

**Dynamic binaries.** If the executable has `PT_INTERP` (the path of musl's dynamic linker), `load_elf` reads that file through the VFS, maps it at `INTERP_LOAD_BASE` (16 GiB) plus a random offset, and makes its entry point the process entry point. The interpreter finds the main program through `AT_PHDR` and `AT_ENTRY`, as on Linux (`fs/binfmt_elf.c`).

**ASLR (address space layout randomization).** Position-independent executables (`ET_DYN`) load at `USER_IMAGE_BASE` plus up to 65,536 random pages; fixed executables (`ET_EXEC`) load at their link address, because their absolute addresses cannot move. The stack top and the interpreter are always randomized. Entropy comes from `read_aslr_entropy`, which mixes the counter `CNTPCT_EL0`, `CNTFRQ_EL0`, `TTBR1_EL1` and a call counter through Xorshift64. It is not cryptographically strong. (The header comment of `mod.rs` mentions the `RNDR` instruction, but the code does not use it.)

## Who calls it, and what it calls

- Called by: `kernel_main` (`spawn_from_vfs("/system/bin/bzinit")`), `sys_spawn` and `sys_exec` (`load_elf`, `argument_bytes`, `ARG_MAX`).
- Calls: `memory` (`PageTable::new`, `PageTable::map`, `PhysicalAllocator::alloc`), `vdso::vdso_map_into_process` and `vdso_map_data_into_process`, `fs::vfs_resolve` for the interpreter and for `spawn_from_vfs`, and the scheduler (`create_process`, `make_ready`) in the spawn helpers.

## Contracts

- **Call it with IRQs masked and the physical allocator borrowed.** `load_elf` takes `&mut PhysicalAllocator`, so callers run it inside `memory::with_physical_allocator`. It returns the `PageTable` by value so the caller can `Box` it after leaving that closure (no heap use inside it).
- **Entry registers.** The caller must set `x0 = argc`, `x1 = argv_va`, `x2 = envp_va`, `SP_EL0 = initial_stack_pointer`, `ELR_EL1 = entry_point` and `SPSR_EL1 = 0` (EL0t) in the `ExceptionFrame` it returns through. `sys_exec` patches the current frame; `spawn_from_vfs` builds a new one under `process_entry_trampoline_el0`.
- **Argument size.** argv plus envp may not exceed `ARG_MAX` (128 KiB); `load_elf` returns `LoaderError::ArgumentListTooLong` (E2BIG) beyond that.
- **The vDSO addresses are fixed** (`0x1000`, `0x3000`) and are mapped last. `PageTable::map` overwrites an existing entry without an error, so an ELF segment placed on those pages would be silently replaced. See [vdso](../vdso/README.md).

## Files

| File | Role |
|---|---|
| [`mod.rs`](mod.rs) | ELF and auxiliary-vector constants, `LoaderError`, `LoadedImage`, `load_elf`, `build_argv_on_stack`, ASLR helpers, `spawn_from_vfs`, `spawn_from_ramfs`. |

## Limitations

- Limitation: segments are copied into memory eagerly at load time; nothing is paged in from the file.
- Limitation: segment permissions are coarse. An executable segment (`PF_X`) is mapped read-only and executable; every other segment is mapped read-write, even without `PF_W`.
- Limitation: `spawn_from_ramfs` has no caller; boot uses `spawn_from_vfs`.
