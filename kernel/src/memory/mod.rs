// memory/mod.rs — Kernel memory subsystem.
//
// Boot order:
//   1. PhysicalAllocator::init()   — populate free list from Limine memmap.
//   2. PageTable::new() + map()    — build kernel page table.
//   3. PageTable::activate()       — switch TTBR1_EL1 to kernel table.
//   4. KernelHeap::init()          — map first heap page, set up free list.

pub mod address;
pub mod heap;
pub mod physical;
pub mod virtual_memory;

pub use address::{PhysicalAddress, VirtualAddress};
pub use heap::KernelHeap;
pub use physical::PhysicalAllocator;
pub use virtual_memory::{MapError, PageTable};

// ---------------------------------------------------------------------------
// Kernel image base addresses — set once by memory_init(), read by vdso.
// ---------------------------------------------------------------------------

use core::sync::atomic::{AtomicU64, Ordering};

static KERNEL_PHYS_BASE: AtomicU64 = AtomicU64::new(0);
static KERNEL_VIRT_BASE: AtomicU64 = AtomicU64::new(0);
// NOTE: these live in BSS.  A stack overflow can corrupt them — see start.S
// for the boot stack size (must be large enough for the deepest call chain).

/// Translate a kernel virtual address (in the kernel image mapping) to its
/// physical address.  Returns 0 if called before `memory_init`.
pub fn kernel_va_to_pa(va: u64) -> u64 {
    let phys_base = KERNEL_PHYS_BASE.load(Ordering::SeqCst);
    let virt_base = KERNEL_VIRT_BASE.load(Ordering::SeqCst);
    if virt_base == 0 {
        return 0;
    }
    phys_base + (va - virt_base)
}

/// Debug accessor for the stored kernel physical base.
pub fn kernel_phys_base() -> u64 {
    KERNEL_PHYS_BASE.load(Ordering::Relaxed)
}

/// Debug accessor for the stored kernel virtual base.
pub fn kernel_virt_base() -> u64 {
    KERNEL_VIRT_BASE.load(Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// Global state — single instances of each allocator.
//
// We use UnsafeCell to hold mutable state accessed from the GlobalAlloc impl.
// On a single-core kernel this is safe as long as interrupts are off during
// heap operations.  The SMP / interrupt-safe upgrade path is to wrap these in
// a spinlock.
//
// All three globals are initialized together in `memory_init()`.
// ---------------------------------------------------------------------------

use core::cell::UnsafeCell;

struct GlobalMemoryState {
    physical: UnsafeCell<PhysicalAllocator>,
    page_table: UnsafeCell<PageTable>,
    heap: UnsafeCell<KernelHeap>,
    initialized: bool,
}

// SAFETY: single-core, no threads yet.
unsafe impl Sync for GlobalMemoryState {}

// We cannot construct PageTable or KernelHeap as const (they require runtime
// initialization), so we use an Option wrapped in UnsafeCell and initialize
// lazily via `memory_init()`.
/// Newtype that asserts `Sync` for our global memory state.
///
/// SAFETY: single-core kernel; all access is serialized by disabling
/// interrupts before any call into the memory subsystem.  On SMP this must
/// be replaced by a spinlock.
struct SyncUnsafeCell<T>(UnsafeCell<T>);
unsafe impl<T> Sync for SyncUnsafeCell<T> {}

static MEMORY_STATE: SyncUnsafeCell<Option<GlobalMemoryState>> =
    SyncUnsafeCell(UnsafeCell::new(None));

/// Handle a user-space page fault.
///
/// Called from the EL0 data/instruction abort handler with IRQs disabled.
///
/// Handles two classes of faults:
///   1. Translation fault (DFSC=0b000100) within a demand-paged region:
///      allocate a zeroed page, map it R/W, and resume.
///   2. Permission fault (DFSC=0b001100) on a write to a CoW page:
///      `PageTable::break_copy_on_write` gives the page a frame of its own.
///
/// Returns `true` if the fault was handled and execution can resume.
/// Returns `false` if the fault is unrecoverable (caller must deliver SIGSEGV).
///
/// # Safety
/// Must be called with IRQs disabled. Must not be called from within a heap
/// allocation (no re-entrancy through GlobalAlloc).
pub unsafe fn handle_page_fault(fault_address: u64, iss: u32, is_data_abort: bool) -> bool {
    use virtual_memory::PAGE_FLAGS_USER_DATA;

    // DFSC bits [5:0] of ISS.
    // Reference: ARM ARM DDI 0487 D13.2.36, Table D13-5.
    let dfsc = iss & 0x3F;

    // Align fault address to page boundary.
    let page_va = fault_address & !0xFFF;

    // --- Case 1: Translation fault — demand paging --------------------------
    // DFSC 0b000100 = translation fault, level 0
    // DFSC 0b000101 = translation fault, level 1
    // DFSC 0b000110 = translation fault, level 2
    // DFSC 0b000111 = translation fault, level 3
    // We handle all levels: if the page is in a demand region, allocate it.
    let is_translation_fault = (dfsc & 0b111100) == 0b000100;

    if is_translation_fault {
        // Identify the demand region containing the faulting VA, and clone its
        // backing so we can act on it outside the scheduler lock.
        let region_info = crate::scheduler::with_scheduler(|scheduler| {
            scheduler.current_address_space().and_then(|process| {
                process.mmap_regions.values().find(|r| {
                    r.demand && page_va >= r.base && page_va < r.base + r.length
                }).map(|r| (r.base, r.backing.clone(), r.protection))
            })
        });

        if let Some((region_base, backing, protection)) = region_info {
            // PROT_NONE: the access itself is the error.
            if protection == 0 {
                return false;
            }
            // The page is filled through the HHDM, so it needs no user write
            // permission to be populated.
            let page_flags = virtual_memory::user_page_flags(protection);
            let Some((new_phys, dst_ptr)) = with_physical_allocator(|phys_alloc| {
                let new_phys = phys_alloc.alloc()?;
                Some((new_phys, new_phys.to_virtual(phys_alloc.hhdm_offset()).as_ptr::<u8>()))
            }) else {
                return false; // OOM
            };

            // Zero-fill: the whole page for anonymous memory, the part past
            // the end of the file for a file mapping.
            core::ptr::write_bytes(dst_ptr, 0, 4096);
            if let crate::process::MmapBacking::File { ref inode, file_offset } = backing {
                // Fill from the backing file, at the page's offset in it.
                // Outside the allocator closure: the read may sleep on the
                // disk while other tasks use the allocator.
                let page_file_offset = file_offset + (page_va - region_base);
                let buf = core::slice::from_raw_parts_mut(dst_ptr, 4096);
                let _ = inode.read_at(page_file_offset, buf);
                // File-backed MAP_PRIVATE pages are mapped CoW (read-only
                // initially); the write-fault handler will copy on first write.
                // We map with PAGE_FLAGS_USER_DATA for simplicity here;
                // proper CoW flagging is a post-v1.0 refinement.
            }

            return with_kernel_page_table(|_kernel_pt, phys_alloc| -> bool {
                // Map into the process's TTBR0 table, unless the page is
                // already there (another thread of the address space faulted
                // on it first): overwriting it would lose its data and leak
                // its frame.
                let mapped = crate::scheduler::with_scheduler(|scheduler| {
                    let Some(user_pt) = scheduler.current_address_space_mut()
                        .and_then(|process| process.page_table.as_mut()) else { return false };
                    let va = crate::memory::VirtualAddress::new(page_va);
                    user_pt.translate(va).is_none()
                        && user_pt.map(va, new_phys, page_flags, phys_alloc).is_ok()
                });
                if !mapped {
                    phys_alloc.free_page(new_phys);
                }

                true
            });
        }

        // Translation fault outside any demand region → SIGSEGV.
        // Log the fault address and all demand regions to help diagnose misses.
        let sp_el0: u64;
        unsafe { core::arch::asm!("mrs {}, sp_el0", out(reg) sp_el0, options(nostack, nomem)) };
        crate::uart::puts("[mem] demand miss: FAR=");
        crate::uart::put_hex(fault_address);
        crate::uart::puts(" page_va=");
        crate::uart::put_hex(page_va);
        crate::uart::puts(" SP_EL0=");
        crate::uart::put_hex(sp_el0);
        crate::uart::puts("\r\n");
        crate::scheduler::with_scheduler(|scheduler| {
            if let Some(process) = scheduler.current_address_space() {
                for r in process.mmap_regions.values() {
                    if r.demand {
                        crate::uart::puts("  demand region: [");
                        crate::uart::put_hex(r.base);
                        crate::uart::puts(", ");
                        crate::uart::put_hex(r.base + r.length);
                        crate::uart::puts(")\r\n");
                    }
                }
            }
        });
        return false;
    }

    // --- Case 2: Permission fault — CoW write ---------------------------------
    let is_permission_fault = (dfsc & 0b111100) == 0x0C;
    let is_write = is_data_abort && (iss & (1 << 6) != 0);

    if !is_permission_fault || !is_write {
        return false;
    }

    // A write to a copy-on-write page: the PAGE_COW bit in its entry is the
    // record (see `virtual_memory::PAGE_COW`). The private copy gets the
    // protection of its region; a region that is not writable makes the
    // write an error even though the page is shared. No user memory is
    // touched here (the copy goes through the HHDM), so the whole fix-up
    // runs under the scheduler lock.
    with_physical_allocator(|phys_alloc| {
        crate::scheduler::with_scheduler(|scheduler| {
            let Some(process) = scheduler.current_address_space_mut() else { return false };
            let region_protection = process.mmap_regions.range(..=page_va).next_back()
                .filter(|(_, region)| page_va < region.base + region.length)
                .map(|(_, region)| region.protection);
            let private_page_flags = match region_protection {
                Some(protection) if protection & crate::process::PROT_WRITE == 0 => return false,
                Some(protection) => virtual_memory::user_page_flags(protection),
                // Memory mapped by the ELF loader is not tracked as a region.
                None => PAGE_FLAGS_USER_DATA,
            };
            let Some(user_pt) = process.page_table.as_mut() else { return false };
            user_pt.break_copy_on_write(VirtualAddress::new(page_va), private_page_flags, phys_alloc)
        })
    })
}

/// Initialize the entire memory subsystem.
///
/// Must be called exactly once, early in `kernel_main`, before any use of
/// the global heap or virtual memory manager.
///
/// # Safety
/// Must be called from a single-threaded context with interrupts off.
pub unsafe fn memory_init(
    hhdm_offset: u64,
    memmap: &crate::limine::MemmapResponse,
    kernel_phys_base: u64,
    kernel_virt_base: u64,
) -> Result<(), MapError> {
    // Store for vdso_physical_address() and any other caller that needs to
    // translate kernel image virtual addresses to physical addresses.
    KERNEL_PHYS_BASE.store(kernel_phys_base, Ordering::SeqCst);
    KERNEL_VIRT_BASE.store(kernel_virt_base, Ordering::SeqCst);

    use physical::read_page_size;
    use virtual_memory::{
        PAGE_FLAGS_KERNEL_CODE, PAGE_FLAGS_KERNEL_DATA,
    };

    let page_size = read_page_size();

    // --- Step 1: physical allocator ---
    let mut phys = PhysicalAllocator::new(hhdm_offset);
    phys.init(memmap);

    // --- Step 2: kernel page table ---
    let mut page_table = PageTable::new(&mut phys)?;

    // Map the kernel image.
    // We map the full region [_text_start, _kernel_end) with DATA flags
    // conservatively; a production kernel would split .text (RX) from
    // .data/.bss (RW).  This is sufficient for boot correctness.
    // Map the kernel image in two passes:
    //   [_text_start, _text_end)  → KERNEL_CODE (EL1 executable, EL0 cannot execute)
    //   [_text_end,  _kernel_end) → KERNEL_DATA (not executable by anyone)
    // Using _text_end from the linker script is critical: mapping .text as DATA
    // sets PXN=1 which causes a Permission Fault on the first instruction fetch
    // from page 2 onwards, freezing the kernel silently.
    // Reference: ARM ARM DDI 0487 D5.4.4, AP/PXN/UXN descriptor bits.
    extern "C" {
        static _text_start: u8;
        static _text_end: u8;
        static _kernel_end: u8;
        static boot_stack_guard: u8;
    }
    let text_start_virt = unsafe { &_text_start as *const u8 as u64 };
    let text_end_virt   = unsafe { &_text_end   as *const u8 as u64 };
    let kernel_end_virt = unsafe { &_kernel_end as *const u8 as u64 };
    let boot_stack_guard_virt = unsafe { &boot_stack_guard as *const u8 as u64 };

    // .text — executable
    let mut va = text_start_virt;
    while va < text_end_virt {
        let pa = PhysicalAddress::new(va - kernel_virt_base + kernel_phys_base);
        page_table.map(VirtualAddress::new(va), pa, PAGE_FLAGS_KERNEL_CODE, &mut phys)?;
        va += page_size;
    }

    // .rodata / .data / .bss — not executable, except the boot stack's guard
    // page (start.S), which stays unmapped.
    while va < kernel_end_virt {
        if va == boot_stack_guard_virt {
            va += page_size;
            continue;
        }
        let pa = PhysicalAddress::new(va - kernel_virt_base + kernel_phys_base);
        page_table.map(VirtualAddress::new(va), pa, PAGE_FLAGS_KERNEL_DATA, &mut phys)?;
        va += page_size;
    }

    // Map the HHDM the way Limine base revision 6 maps it (PROTOCOL.md
    // "Memory Layout at Entry" and "Caching", aarch64), so every address
    // that worked before the switch works after it, with the same memory
    // type:
    //   usable, bootloader reclaimable, executable and modules, ACPI
    //   reclaimable, ACPI NVS, reserved-mapped (ACPI tables, EFI runtime)
    //                         → Normal write-back (MAIR Attr0)
    //   framebuffer           → the framebuffer's type (MAIR Attr1)
    //   reserved, bad memory  → not mapped: nothing may touch them
    //
    // Device registers are not in the memory map at all; the loop after
    // this one maps the ones the firmware description names.
    use crate::limine::{
        MEMMAP_ACPI_NVS, MEMMAP_ACPI_RECLAIMABLE, MEMMAP_BOOTLOADER_RECLAIMABLE,
        MEMMAP_KERNEL_AND_MODULES, MEMMAP_FRAMEBUFFER, MEMMAP_RESERVED_MAPPED, MEMMAP_USABLE,
    };
    use virtual_memory::{
        PAGE_FLAGS_KERNEL_DEVICE, PAGE_FLAGS_KERNEL_DEVICE_BLOCK, PAGE_FLAGS_KERNEL_FRAMEBUFFER, PAGE_FLAGS_KERNEL_FRAMEBUFFER_BLOCK,
        PAGE_FLAGS_KERNEL_DATA_BLOCK, BLOCK_SIZE_2MIB,
    };

    for i in 0..memmap.entry_count as usize {
        let entry = &**memmap.entries.add(i);
        let (flags_4k, flags_block) = match entry.entry_type {
            MEMMAP_USABLE | MEMMAP_BOOTLOADER_RECLAIMABLE | MEMMAP_KERNEL_AND_MODULES
            | MEMMAP_ACPI_RECLAIMABLE | MEMMAP_ACPI_NVS | MEMMAP_RESERVED_MAPPED => {
                (PAGE_FLAGS_KERNEL_DATA, PAGE_FLAGS_KERNEL_DATA_BLOCK)
            }
            MEMMAP_FRAMEBUFFER => (PAGE_FLAGS_KERNEL_FRAMEBUFFER, PAGE_FLAGS_KERNEL_FRAMEBUFFER_BLOCK),
            _ => continue,
        };

        let base = address::align_down(entry.base, page_size);
        let end = address::align_up(entry.base + entry.length, page_size);
        let mut pa = base;

        while pa < end {
            // Try a 2 MiB block if both VA and PA are 2 MiB aligned and the
            // remaining range covers at least 2 MiB.
            // Reference: ARM ARM DDI 0487 D8.3 — L2 block descriptor.
            if pa & (BLOCK_SIZE_2MIB - 1) == 0
                && pa + BLOCK_SIZE_2MIB <= end
            {
                let phys_addr = PhysicalAddress::new(pa);
                let virt_addr = phys_addr.to_virtual(hhdm_offset);
                page_table
                    .map_block(virt_addr, phys_addr, flags_block, &mut phys)
                    .ok();
                pa += BLOCK_SIZE_2MIB;
                continue;
            }

            // Fall back to 4 KiB page for unaligned or sub-2MiB tail.
            let phys_addr = PhysicalAddress::new(pa);
            let virt_addr = phys_addr.to_virtual(hhdm_offset);
            page_table
                .map(virt_addr, phys_addr, flags_4k, &mut phys)
                .ok();
            pa += page_size;
        }
    }

    // Map the device registers the Limine memory map does not list (the
    // interrupt controller, the UART, the virtio-mmio devices). Which
    // ranges those are is a fact of the machine, read from the firmware
    // (`hal::platform::for_each_device_region`); each is mapped page by
    // page as Device memory, except the 2 MiB-aligned parts of a large
    // range (a PCIe ECAM window), which take one block each.
    crate::hal::platform::for_each_device_region(|region| {
        map_device_range(&mut page_table, &mut phys, hhdm_offset, region.base, region.size);
    });

    // --- Step 3: activate ---
    page_table.activate();

    // --- Step 4: heap ---
    // KernelHeap::new() places the heap base one guard page above _kernel_end
    // (Gap 10).  An unmapped guard page between the kernel image and the heap
    // causes a Data Abort if the kernel stack or BSS overflows, catching
    // corruption before it silently corrupts allocator metadata.
    let mut heap = KernelHeap::new(page_size);
    heap.init(&mut page_table, &mut phys)?;
    heap.log_stats();

    // Store initialized state.
    *MEMORY_STATE.0.get() = Some(GlobalMemoryState {
        physical: UnsafeCell::new(phys),
        page_table: UnsafeCell::new(page_table),
        heap: UnsafeCell::new(heap),
        initialized: true,
    });

    Ok(())
}

/// Map the physical range `base..base + size` as Device-nGnRE at its HHDM
/// address, page by page except for the 2 MiB-aligned parts of a large
/// range, which take one block each.
fn map_device_range(page_table: &mut PageTable, phys: &mut PhysicalAllocator, hhdm_offset: u64, base: u64, size: u64) {
    use virtual_memory::{BLOCK_SIZE_2MIB, PAGE_FLAGS_KERNEL_DEVICE, PAGE_FLAGS_KERNEL_DEVICE_BLOCK};
    let page_size = physical::read_page_size();
    let mut pa = address::align_down(base, page_size);
    while pa < base + size {
        let phys_addr = PhysicalAddress::new(pa);
        let virt_addr = phys_addr.to_virtual(hhdm_offset);
        if pa & (BLOCK_SIZE_2MIB - 1) == 0 && pa + BLOCK_SIZE_2MIB <= base + size {
            page_table.map_block(virt_addr, phys_addr, PAGE_FLAGS_KERNEL_DEVICE_BLOCK, phys).ok();
            pa += BLOCK_SIZE_2MIB;
            continue;
        }
        page_table.map(virt_addr, phys_addr, PAGE_FLAGS_KERNEL_DEVICE, phys).ok();
        pa += page_size;
    }
}

/// Map a device register range that was not known to `memory_init`: a PCIe
/// BAR, whose address is found by enumeration, after the page table is up.
///
/// # Safety
/// Boot context: no other code may be using the kernel page table (same
/// rule as `with_kernel_page_table`). The range must be device memory the
/// kernel is allowed to touch.
pub unsafe fn map_device_region(hhdm_offset: u64, base: u64, size: u64) {
    with_kernel_page_table(|page_table, phys| map_device_range(page_table, phys, hhdm_offset, base, size));
}

/// Provide exclusive access to the heap, page table, and physical allocator.
///
/// # Safety
/// Must be called from a context where no other code can concurrently access
/// these globals (single-core, interrupts off, or under a spinlock).
pub unsafe fn with_global_heap_inner<F, R>(f: F) -> R
where
    F: FnOnce(&mut KernelHeap, &mut PageTable, &mut PhysicalAllocator) -> R,
{
    let state = (*MEMORY_STATE.0.get())
        .as_mut()
        .expect("memory_init() not called");
    virtual_memory::reclaim_dead_page_tables(&mut *state.physical.get());
    let heap = &mut *state.heap.get();
    let page_table = &mut *state.page_table.get();
    let physical = &mut *state.physical.get();
    f(heap, page_table, physical)
}

/// Access the kernel page table and physical allocator without touching the heap.
///
/// Unlike `with_global_heap_inner`, this function does not borrow `state.heap`,
/// making it safe to call from non-heap contexts such as `KernelStack::drop()`.
///
/// # Safety
/// Must be called with interrupts disabled. No other code may concurrently
/// access `state.page_table` or `state.physical`.
pub unsafe fn with_kernel_page_table<F, R>(f: F) -> R
where
    F: FnOnce(&mut PageTable, &mut PhysicalAllocator) -> R,
{
    let state = (*MEMORY_STATE.0.get())
        .as_mut()
        .expect("memory_init() not called");
    virtual_memory::reclaim_dead_page_tables(&mut *state.physical.get());
    f(&mut *state.page_table.get(), &mut *state.physical.get())
}

/// Return `(total_bytes, free_bytes)` from the physical allocator.
///
/// Used by `sys_sysinfo()` to report memory statistics to userspace.
/// Safe to call at any time after `memory_init()`.
pub fn physical_stats() -> (u64, u64) {
    unsafe {
        with_physical_allocator(|phys| {
            let page_size = physical::read_page_size();
            // The RAM the firmware reported as usable, not the highest
            // physical address: on QEMU `virt` RAM starts at 1 GiB, so the
            // highest address of a 2 GiB machine is 3 GiB.
            let total = phys.usable_bytes();
            let free = phys.free_page_count() as u64 * page_size;
            (total, free)
        })
    }
}

/// Access the physical allocator directly (for use before heap is initialized).
///
/// # Safety
/// Same requirements as `with_global_heap_inner`.
pub unsafe fn with_physical_allocator<F, R>(f: F) -> R
where
    F: FnOnce(&mut PhysicalAllocator) -> R,
{
    let state = (*MEMORY_STATE.0.get())
        .as_mut()
        .expect("memory_init() not called");
    virtual_memory::reclaim_dead_page_tables(&mut *state.physical.get());
    f(&mut *state.physical.get())
}
