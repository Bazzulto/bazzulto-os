# Debt: kernel memory and user-memory access

Memory management lives in `kernel/src/memory/` (start with its [README](../../kernel/src/memory/README.md)), the ELF loader in `kernel/src/loader/mod.rs`, and the system calls that map memory in `kernel/src/systemcalls/memory.rs`.
What counts as debt, and how to add an item: [README](README.md).

## Mappings

### `mprotect` never merges the regions it splits

- Where: `kernel/src/systemcalls/memory.rs` `sys_mprotect` (`ponytail:` comment).
- Limitation: a region split by `mprotect` stays split, even when the pieces end up with equal attributes.
- Impact: a program that alternates protections over one mapping grows `Process::mmap_regions` without bound.
- Fix: merge adjacent regions with equal attributes after each change.
- Issue: none yet.

### `mprotect` on loader memory changes only present pages

- Where: `kernel/src/loader/mod.rs` (the `PT_LOAD` loop); `sys_mprotect`.
- Limitation: segments mapped by the ELF loader are not tracked in `mmap_regions`, so `mprotect` only remaps their pages that are already present.
- Impact: a page of the executable that is faulted in later does not get the new protection.
- Fix: register every loaded segment as a region, so the loader and `mmap` share one model.
- Issue: none yet.

### The ELF loader maps every segment eagerly

- Where: `kernel/src/loader/mod.rs`, the `PT_LOAD` loop that calls `allocator.alloc()` for every page.
- Limitation: every page of every segment, including all of `.bss`, gets a zeroed physical frame at `exec`. Only the stack and `mmap` regions are demand-paged (`memory/mod.rs` `handle_page_fault`, `LoadedImage::stack_demand_base`).
- Impact: a binary with a large `.bss` uses that much RAM at once, even if it never touches it.
- Fix: register `.bss` (and later file-backed segments) as demand regions served by `handle_page_fault`.
- Issue: none yet.

### File-backed `MAP_SHARED` behaves like `MAP_PRIVATE`

- Where: `kernel/src/systemcalls/memory.rs` `sys_mmap`; `systemcalls/posix_abi.rs` `sys_msync` (returns 0 and does nothing).
- Limitation: writes to a shared file mapping never reach the file, and other processes mapping the same file do not see them.
- Impact: programs that share data through a mapped file silently lose it.
- Fix: share the frames between mappers and write dirty pages back on `msync`, `munmap` and exit.
- Issue: bz-6mm.

### Empty translation tables stay until exit

- Where: `memory/virtual_memory.rs` `PageTable::unmap_range`.
- Limitation: `munmap` clears level 3 entries but never frees a table it leaves empty; `release_user_tables` frees all tables only with the address space.
- Impact: a long-lived process that maps and unmaps across many distinct 2 MiB ranges keeps one 4 KiB table per range until it exits.
- Fix: count valid entries per table, or check the table after `unmap_range` and free it when empty.
- Issue: none yet.

### The ELF loader maps read-only segments writable

- Where: `kernel/src/loader/mod.rs`, the `PT_LOAD` loop (`PAGE_FLAGS_USER_DATA` for every segment without `PF_X`).
- Limitation: `.rodata` and RELRO segments are writable from EL0.
- Impact: a stray write to constant data succeeds instead of raising SIGSEGV.
- Fix: map with `user_page_flags` from the segment's `PF_R`/`PF_W`/`PF_X`.
- Issue: none yet.

### Copy-on-write of loader pages ignores a later `mprotect`

- Where: `memory/mod.rs` `handle_page_fault` (the `None => PAGE_FLAGS_USER_DATA` arm).
- Limitation: loader memory has no region, so the write fault on a copy-on-write page of it grants write access even when `mprotect` made it read-only after `fork`.
- Impact: a program that write-protects its own loader-mapped data (RELRO of a static binary) after `fork` can still write to it once.
- Fix: register loaded segments as regions (see "`mprotect` on loader memory changes only present pages").
- Issue: none yet.

### `exec` from a non-leader thread

- Where: `systemcalls/process.rs` `sys_exec` (`current_process_mut`).
- Limitation: `exec` replaces the calling task's own `page_table`, which a thread never runs on; other threads are not killed.
- Impact: `exec` from a secondary thread runs the new image on the old address space (POSIX requires the other threads to end and the caller to take over).
- Fix: end the other threads, make the caller the leader, then replace the leader's address space.
- Issue: none yet.

## User memory from the kernel

### User copies are slow and staged on the heap

- Where: `kernel/src/arch/arm64/user_access.rs` (`user_access_copy_from`, `user_access_copy_to`); `systemcalls/io.rs` `USER_IO_CHUNK_BYTES`.
- Limitation: every user byte goes through one `LDTRB`/`STTRB`, because whether the boot loader set `SCTLR_EL1.A` is not verified. `read`/`write` stage their data in a heap buffer of up to 1 MiB per call; a bigger `read` returns fewer bytes.
- Impact: large reads and writes cost a few cycles per byte more than a `memcpy`.
- Fix: verify (or set) `SCTLR_EL1.A = 0` and copy aligned doublewords; reuse a per-CPU buffer.
- Issue: none yet.

### Large stack frames outside the hot paths

- Where: `kernel/src/fs/btrfs/mod.rs` `btrfs_mount` (about 11.5 KiB) calling `fs/btrfs/superblock.rs` `read_superblock` (about 9.7 KiB); `ipc/mqueue.rs` `sys_mq_receive` (3 KiB) and `sys_mq_send` (2 KiB).
- Limitation: mounting a Btrfs volume uses more than 21 KiB of the 64 KiB kernel stack (`process::KERNEL_STACK_SIZE`).
- Impact: little headroom; an EL1 data abort with the fault address just above SP was seen once and may be a stack overflow.
- Fix: move these buffers to the heap; provoke the abort deliberately (deep recursion, nested IRQs) to confirm or rule out the overflow.
- Issue: bz-r61.
