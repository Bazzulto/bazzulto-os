# Memory

This folder manages physical pages, page tables and the kernel heap. It builds the kernel's own page table at boot, gives every user process a separate page table, serves user page faults (demand paging and copy-on-write), and backs Rust's `alloc` (`Box`, `Vec`, `BTreeMap`) with a kernel heap. It does not decide which regions a process has: the `mmap` system calls and the ELF loader record those in `Process::mmap_regions`, and this folder reads them.

Read [ARCHITECTURE.md](../../../ARCHITECTURE.md) first. The [glossary](../../../docs/glossary.md) defines HHDM, TTBR0/TTBR1, copy-on-write and demand paging. Boot order is in [What happens from power-on to the shell prompt](../../../docs/explanation/walkthroughs/boot-to-shell.md).

## Start reading here

1. `mod.rs` `memory_init`: the four boot steps (physical allocator, kernel page table, activate, heap) in one function.
2. `virtual_memory.rs` `PageTable`: a 4-level AArch64 translation table. Read `PageTable::map`, then `PageTable::activate` for the `MAIR_EL1` and `TCR_EL1` values.
3. `mod.rs` `handle_page_fault`: what happens when a user access faults.
4. `virtual_memory.rs` `PageTable::cow_copy_user`: how `fork` shares pages instead of copying them.
5. `physical.rs` `PhysicalAllocator::alloc_contiguous`: a run of physically contiguous, aligned pages for hardware tables (the GICv3 ITS tables); it scans the reference counts and unlinks the run from the free list in one pass, so use it at boot only.
6. `physical.rs` `PhysicalAllocator::free_page`: frames are reference counted; read "Frame lifecycle" below.

## Address space layout

AArch64 splits the 64-bit address space in two (ARM ARM DDI 0487 §D5.2). `TCR_EL1.T0SZ = T1SZ = 16` gives each half 48 bits. `TTBR0_EL1` translates the lower half (the current process), and `TTBR1_EL1` translates the upper half (the kernel, the same in every process).

```text
upper half (TTBR1_EL1, kernel, shared by all processes)
  HHDM                  every physical page at physical + hhdm_offset (from Limine),
                        plus the GIC, PL011 and virtio-mmio pages
  kernel image          _text_start.._text_end executable, rest up to _kernel_end not
                        executable; boot_stack_guard left unmapped
  kernel heap           starts one unmapped guard page above _kernel_end, grows upward;
                        each KernelStack (64 KiB) lives here with its own unmapped guard page

lower half (TTBR0_EL1, one table per process)
  0x0000_0000_0000_0000  null page, never mapped
  0x0000_0000_0000_1000  vDSO code page          (vdso::VDSO_BASE_VA)
  0x0000_0000_0000_3000  vDSO data page          (vdso::VDSO_DATA_VA)
  0x0000_0000_0040_0000  ELF image               (loader USER_IMAGE_BASE; + ASLR for PIE)
       ...               program break (brk) right after the last PT_LOAD segment
  0x0000_0002_0000_0000  mmap area               (process::MMAP_USER_BASE + ASLR)
  0x0000_0004_0000_0000  dynamic linker          (INTERP_LOAD_BASE in loader::load_elf, + ASLR)
       ...
  0x0000_7FFF_FFFF_F000  stack top               (loader USER_STACK_TOP_BASE - ASLR),
                         8 MiB below it demand-paged
  0x0001_0000_0000_0000  process::USER_ADDR_LIMIT (2^48), end of the lower half
```

`PhysicalAddress` and `VirtualAddress` (`address.rs`) are distinct types so a virtual address cannot be written into a page table entry by mistake. The kernel reaches any physical page through the HHDM (higher-half direct map): `PhysicalAddress::to_virtual(hhdm_offset)`.

## The page-fault path

```mermaid
flowchart TD
    A[EL0 data or instruction abort] --> B[exception_handler_sync_el0]
    B --> C[handle_page_fault]
    C --> D{DFSC = translation fault?}
    D -- yes --> E{address in a demand region of mmap_regions?}
    E -- yes --> F[allocate page, zero it or read the file, PageTable::map]
    E -- no --> X[return false: SIGSEGV]
    D -- no --> G{permission fault on a write, PAGE_COW set, region writable?}
    G -- no --> X
    G -- yes --> H[PageTable::break_copy_on_write]
```

The fault status code (DFSC) is `ESR_EL1.ISS[5:0]` (ARM ARM §D13.2.36). A kernel access to a user page that faults (for example `copy_to_user` into a fresh `mmap` buffer) takes the same path from `exception_handler_sync_el1`, as long as the scheduler lock is free. If the fault cannot be served, the copy routine reports it and the system call returns `EFAULT` (`arch/arm64/user_access.rs`).

**Copy-on-write (CoW).** At `fork`, `PageTable::cow_copy_user` builds new translation tables for the child that point at the parent's physical pages, and adds the child as an owner of each page (see the reference counts below). For every private writable page it clears write permission in both tables and sets the software bit `PAGE_COW` (descriptor bit 55, ignored by the hardware, ARM ARM §D8.3). The first write by either process faults, and `PageTable::break_copy_on_write` gives the writer its own page: a copy when another address space still maps the old one, or the same page made writable when the writer is its last owner. The bit in the page-table entry is the only record of copy-on-write state. An earlier design also kept a per-process map of shared pages, which `exec` forgot to clear; a record that lives in the entry dies with the entry.

`MAP_SHARED | MAP_ANONYMOUS` regions and the framebuffer (`MmapRegion::shared`) are not copy-on-write: `fork` maps the same pages writable in the child. `sys_mmap` fills a shared anonymous region at once, so every page exists before a `fork` can copy the table.

## Frame lifecycle and reference counts

A frame is one 4 KiB physical page. `PhysicalAllocator` keeps a 16-bit reference count for every frame of usable RAM, in an array it carves out of the first usable region at boot (2 bytes per frame: 1 MiB for the 2 GiB QEMU machine). The count is the number of owners that will each give the frame back once with `free_page`:

- every level 3 page-table entry, in any address space, that maps the frame;
- or the kernel structure that allocated it (a translation table, a heap page).

```mermaid
stateDiagram-v2
    [*] --> Free: PhysicalAllocator::init
    Free --> Owned: alloc (count = 1)
    Owned --> Shared: share (fork, count + 1)
    Shared --> Shared: share / free_page (count > 2)
    Shared --> Owned: free_page (count 2 to 1)
    Owned --> Free: free_page (count 1 to 0)
    Shared --> Owned: break_copy_on_write copies (old frame count - 1)
```

The rules:

1. `alloc` returns a frame with count 1. A frame taken from the free list with a non-zero count is a corrupt free list, and the kernel panics.
2. `share` adds an owner. Only `PageTable::cow_copy_user` calls it, once per entry it copies into the child.
3. `free_page` drops one owner, and the last owner puts the frame on the free list. Every path that removes a mapping calls it: `PageTable::unmap_range` (`munmap`, `mmap(MAP_FIXED)`), `break_copy_on_write` (the writer leaves the shared frame) and `release_user_tables` (exit and exec). Freeing a frame whose count is already 0 is reported on the UART and ignored.
4. Frames outside usable RAM (kernel image, vDSO pages, framebuffer, MMIO) carry the marker `UNMANAGED_FRAME`. `share` and `free_page` ignore them, so a page table may map them and be torn down without ever freeing them.
5. `mprotect` never makes a frame with more than one owner writable in place: it maps it read-only with `PAGE_COW`, so the write that follows copies it (`sys_mprotect`). This covers pages that were read-only or `PROT_NONE` at `fork` time.

A whole address space goes when its `PageTable` is dropped:

```mermaid
flowchart TD
    A["exit_group: clear_ttbr0, then page_table = None"] --> C[PageTable::drop parks the root]
    B["sys_exec: activate the new table, then drop the old one"] --> C
    D["loader or fork failing half-way"] --> C
    C --> E[next entry into the allocator: with_physical_allocator, with_kernel_page_table, with_global_heap_inner]
    E --> F[reclaim_dead_page_tables]
    F --> G["release_user_tables: free_page every leaf frame, then the L3, L2, L1 tables and the root"]
```

`Drop` cannot free the table on the spot: it has no allocator to hand, and it can run inside a `with_physical_allocator` callback (the loader failing half-way), where reaching the allocator again would create a second `&mut` to it. So `Drop` only parks the root in `DEAD_PAGE_TABLE_ROOTS`, a small array of atomics that needs neither the allocator nor the heap, and the next entry into the allocator frees it.

Threads share the leader's page table (`Process::address_space_owner`) and own none, so a thread's exit frees no user memory. The leader's table goes in `Scheduler::exit_group`, after every thread of the group has been retired, so the frames are freed only when the last thread of the address space is gone. Kernel stacks of exited tasks are freed when their parent (or init, for threads) reaps them: `ProcessPool::free_slot` drops the `Process` and its `KernelStack`.

The regression case `memory: no leak on exit, exec` (`tests/libc/test_memory.c`) runs 500 short processes and threads and checks that `MemFree` in `/proc/meminfo` comes back.

## Who calls it, and what it calls

- `kernel_main` calls `memory_init` once.
- `exception_handler_sync_el0` and `exception_handler_sync_el1` call `handle_page_fault`.
- `Scheduler::fork` calls `PageTable::cow_copy_user`; the scheduler calls `PageTable::activate_el0` (defined in `scheduler/mod.rs`) on every switch.
- `loader::load_elf` builds each new user page table with `PageTable::new` and `PageTable::map`.
- `systemcalls/memory.rs` (`sys_mmap`, `sys_munmap`, `sys_mprotect`), `Process::unmap_range` and `Scheduler::munmap_for_current` change user mappings.
- `Scheduler::exit_group` and `sys_exec` drop page tables; `ProcessPool::free_slot` drops what is left of a reaped process.
- `vdso` uses `kernel_va_to_pa`; `process::KernelStack::allocate` unmaps its guard page through `with_kernel_page_table`.
- This folder calls the scheduler (`with_scheduler`, `current_address_space`) to find the faulting process's regions, and reads the Limine memory map.

## Contracts

These repeat the invariants in [CLAUDE.md, "Contracts that are easy to break"](../../../CLAUDE.md#contracts-that-are-easy-to-break).

- **Faults on user memory are served only outside the scheduler lock.** `handle_page_fault` takes the scheduler lock itself. A user copy inside `with_scheduler` that faults is not served: it fails with `EFAULT` even when the page could have been mapped. Copy user data before taking the lock.
- **Threads have no page table of their own.** Find the page table and regions through `Scheduler::current_address_space[_mut]`, never `current_process`.
- **Global state has no lock; IRQs are the lock.** `with_physical_allocator`, `with_kernel_page_table` and `with_global_heap_inner` hand out `&mut` to globals in `MEMORY_STATE`. They are safe only because the kernel runs on one core with IRQs masked during kernel work. `KernelGlobalAllocator` masks IRQs around every heap call.
- **No heap allocation inside a `with_physical_allocator` callback.** The heap reaches the same `MEMORY_STATE`, so allocating there would create a second `&mut` to it. That is why `Scheduler::fork` collects the shared ranges into a `Vec` before it calls `cow_copy_user`.
- **Drop a page table only after leaving it.** A dropped `PageTable` is freed at the next allocator entry, so it must not be live in `TTBR0_EL1`: `exit_group` calls `clear_ttbr0` first, and `exec` activates the new table first.
- **Every frame removed from a page table goes through `free_page`**, never back onto the free list directly, so frames shared with another address space survive.
- **Write order for translation registers.** `PageTable::activate` writes `MAIR_EL1`, then `TCR_EL1`, `isb`, then `TTBR1_EL1`, `isb`, then invalidates the TLB (ARM ARM §D8.11). TTBR0 walks stay disabled (`TCR_EL1.EPD0 = 1`) until `PageTable::enable_user_space`.
- **Memory types follow Limine base revision 6.** `PageTable::activate` sets `MAIR_EL1` Attr0 = `0xFF` (Normal write-back), Attr1 = the value Limine left in Attr1, the framebuffer's memory type for this platform (Limine PROTOCOL.md "Caching"), and Attr2 = `0x04` (Device-nGnRE). `memory_init` maps the memory map's usable, bootloader-reclaimable, executable, ACPI reclaimable, ACPI NVS and reserved-mapped regions write-back, the framebuffer with Attr1 (`PAGE_FLAGS_KERNEL_FRAMEBUFFER`; bzdisplayd's mapping uses the same type, `PAGE_FLAGS_USER_FRAMEBUFFER`, so the two views never disagree), and does not map reserved or bad memory, exactly as Limine's HHDM did.
- **PCIe BARs are mapped after enumeration** (`map_device_region`, boot context only): `drivers::pcie::init` maps every memory BAR of a usable function Device-nGnRE through the same helper `memory_init` uses for firmware-described registers.
- **Device registers come from the firmware.** `memory_init` maps, as Device-nGnRE, every range `hal::platform::for_each_device_region` names: the GIC, the console UART, the RTC and the virtio-mmio windows the devicetree describes. No address is written here.

## Files

| File | Role |
|---|---|
| [`mod.rs`](mod.rs) | `memory_init`, `handle_page_fault`, the `with_*` accessors, `kernel_va_to_pa`. |
| [`physical.rs`](physical.rs) | `PhysicalAllocator`: a LIFO free list of 4 KiB pages threaded through the HHDM, and one reference count per frame. |
| [`virtual_memory.rs`](virtual_memory.rs) | `PageTable` (map, unmap, translate, activate, `cow_copy_user`, `break_copy_on_write`, `Drop`), `release_user_tables`, `reclaim_dead_page_tables`, descriptor bits and `PAGE_FLAGS_*`. |
| [`heap.rs`](heap.rs) | `KernelHeap`: slab classes from 16 to 4096 bytes, first-fit blocks above that; `KernelGlobalAllocator`. |
| [`address.rs`](address.rs) | `PhysicalAddress`, `VirtualAddress`, alignment helpers. |

## Limitations

- Limitation: file-backed `MAP_SHARED` behaves like `MAP_PRIVATE`, and file-backed private pages are mapped writable at once instead of copy-on-write (bz-6mm).
- Limitation: intermediate translation tables are freed only with the whole address space, not when `munmap` empties them, and regions split by `mprotect` are never merged back ([debt](../../../docs/debt/kernel-memory.md)).
- Limitation: the ELF loader maps non-executable segments writable, read-only data included ([debt](../../../docs/debt/kernel-memory.md)).
- Limitation: a copy-on-write page mapped by the ELF loader (no region) gets a writable copy on write even if `mprotect` made it read-only after `fork`; the fault handler has no region to ask ([debt](../../../docs/debt/kernel-memory.md)).
