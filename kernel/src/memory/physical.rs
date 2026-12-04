// memory/physical.rs — Physical page allocator.
//
// Algorithm: free list (LIFO) threaded through the HHDM.
//
// Each free page stores a pointer to the next free page at the beginning of
// its own HHDM-mapped memory.  This keeps the free list accessible regardless
// of which TTBR1 page table is active, as long as the HHDM is mapped.
//
// Compared to the C implementation:
// - State is encapsulated in `PhysicalAllocator`; no module-level statics.
// - `alloc()` returns `Option<PhysicalAddress>` — OOM is explicit, not a NULL cast.
// - `init()` uses PFN_UP/PFN_DOWN rounding — the same conservative approach as
//   Linux mm/memblock.c — to skip partial pages on malformed firmware tables.
// - The HHDM offset is a constructor argument, not an implicit global.
//
// Reference: ARM ARM DDI 0487, B4 "Translation Table Walk".
// Reference: Linux kernel mm/page_alloc.c (free list threading concept).

use super::address::{align_down, align_up, PhysicalAddress, VirtualAddress};
use crate::limine::{MemmapResponse, MEMMAP_USABLE};

// AArch64 supports 4 KiB, 16 KiB, and 64 KiB granules.
// We detect the active granule at runtime from TCR_EL1.TG1 in `read_page_size()`.
// However, at the time physical_memory_init() runs, the MMU is still configured
// by Limine with 4 KiB pages, so we use the Limine-set page size for init.
// After we activate our own page table, `PAGE_SIZE` should match TCR_EL1.TG1.

/// Read the active kernel-side page size from TCR_EL1.TG1.
///
/// TCR_EL1.TG1 [31:30]:
///   0b01 = 16 KiB
///   0b10 =  4 KiB  (AArch64 default; Limine sets this)
///   0b11 = 64 KiB
///
/// Reference: ARM ARM DDI 0487, D13.2.120 TCR_EL1.
pub fn read_page_size() -> u64 {
    let tcr: u64;
    unsafe { core::arch::asm!("mrs {}, tcr_el1", out(reg) tcr) };
    match (tcr >> 30) & 0b11 {
        0b01 => 16 * 1024,
        0b11 => 64 * 1024,
        _ => 4 * 1024, // 0b10 is 4 KiB; treat unknown as 4 KiB
    }
}

// Node threaded through each free page (stored at the page's HHDM virtual address).
struct FreePage {
    next: Option<PhysicalAddress>,
}

/// Reference count of a frame the allocator does not own: kernel image, vDSO
/// pages, framebuffer, MMIO. `free_page` and `share` leave such frames alone,
/// so a page table may map them without ever handing them to the free list.
const UNMANAGED_FRAME: u16 = u16::MAX;

/// Physical page allocator with one reference count per frame.
///
/// The count of a frame is the number of owners that will each call
/// `free_page` on it once: every page-table entry that maps it (one per
/// address space after a copy-on-write `fork`), or the kernel structure that
/// allocated it. `alloc` returns a frame with count 1, `share` adds an owner,
/// and `free_page` drops one; the frame goes back to the free list when the
/// last owner drops it. The rules are in `memory/README.md`.
pub struct PhysicalAllocator {
    free_list_head: Option<PhysicalAddress>,
    free_page_count: usize,
    total_bytes: u64,
    usable_bytes: u64,
    hhdm_offset: u64,
    /// One `u16` per frame in `[first_frame, first_frame + frame_count)`,
    /// reached through the HHDM; the array lives in frames taken from the
    /// first usable region large enough to hold it.
    reference_counts: *mut u16,
    first_frame: u64,
    frame_count: u64,
}

impl PhysicalAllocator {
    pub const fn new(hhdm_offset: u64) -> Self {
        Self {
            free_list_head: None,
            free_page_count: 0,
            total_bytes: 0,
            usable_bytes: 0,
            hhdm_offset,
            reference_counts: core::ptr::null_mut(),
            first_frame: 0,
            frame_count: 0,
        }
    }

    /// Populate the free list from the Limine memory map.
    ///
    /// Pass 1: compute `total_bytes` (ceiling of physical address space),
    ///         `usable_bytes` (sum of USABLE entry lengths) and the span of
    ///         usable frames that the reference counts cover.
    ///
    /// Pass 2: carve the reference-count array out of the first usable
    ///         region that can hold it.
    ///
    /// Pass 3: add every other USABLE page to the free list using
    ///         PFN_UP/PFN_DOWN rounding so we never add a page that is only
    ///         partially usable.
    pub fn init(&mut self, memmap: &MemmapResponse) {
        let page_size = read_page_size();
        let usable_entries = || (0..memmap.entry_count as usize)
            .map(|i| unsafe { &**memmap.entries.add(i) })
            .filter(|entry| entry.entry_type == MEMMAP_USABLE)
            .map(|entry| (align_up(entry.base, page_size), align_down(entry.base + entry.length, page_size)))
            .filter(|(base, end)| end > base);

        // Pass 1: metrics.
        for i in 0..memmap.entry_count as usize {
            let entry = unsafe { &**memmap.entries.add(i) };
            let entry_end = entry.base + entry.length;
            if entry_end > self.total_bytes {
                self.total_bytes = entry_end;
            }
            if entry.entry_type == MEMMAP_USABLE {
                self.usable_bytes += entry.length;
            }
        }
        let lowest = usable_entries().map(|(base, _)| base).min().unwrap_or(0);
        let highest = usable_entries().map(|(_, end)| end).max().unwrap_or(0);
        self.first_frame = lowest / page_size;
        self.frame_count = (highest - lowest) / page_size;

        // Pass 2: the reference-count array. Frames between usable regions
        // (kernel image, framebuffer, firmware) stay UNMANAGED_FRAME.
        let array_bytes = align_up(self.frame_count * core::mem::size_of::<u16>() as u64, page_size);
        let array_base = usable_entries()
            .find(|(base, end)| end - base >= array_bytes)
            .map(|(base, _)| base)
            .expect("no usable region can hold the frame reference counts");
        self.reference_counts = PhysicalAddress::new(array_base).to_virtual(self.hhdm_offset).as_ptr::<u16>();
        for frame in 0..self.frame_count as usize {
            unsafe { *self.reference_counts.add(frame) = UNMANAGED_FRAME };
        }

        // Pass 3: build free list.
        for (base, end) in usable_entries() {
            let mut address = base;
            while address < end {
                if address < array_base || address >= array_base + array_bytes {
                    let frame = (address / page_size - self.first_frame) as usize;
                    unsafe { *self.reference_counts.add(frame) = 0 };
                    // Safety: HHDM maps all usable physical memory.
                    unsafe { self.push_free(PhysicalAddress::new(address)) };
                }
                address += page_size;
            }
        }
    }

    /// The reference count of `page`, or `None` when the allocator does not
    /// own it.
    fn reference_count_slot(&self, page: PhysicalAddress) -> Option<*mut u16> {
        let frame = (page.as_u64() / read_page_size()).checked_sub(self.first_frame)?;
        if frame >= self.frame_count {
            return None;
        }
        let slot = unsafe { self.reference_counts.add(frame as usize) };
        if unsafe { *slot } == UNMANAGED_FRAME { None } else { Some(slot) }
    }

    /// Number of owners of `page`; `None` for a frame the allocator does not
    /// own (it is never freed, so it behaves as permanently shared).
    pub fn reference_count(&self, page: PhysicalAddress) -> Option<u16> {
        self.reference_count_slot(page).map(|slot| unsafe { *slot })
    }

    /// Add an owner to a frame that is already in use, e.g. the child's
    /// page-table entry when `fork` shares the frame copy-on-write.
    pub fn share(&mut self, page: PhysicalAddress) {
        if let Some(slot) = self.reference_count_slot(page) {
            unsafe {
                assert!(*slot != 0 && *slot < UNMANAGED_FRAME - 1, "share of a free or saturated frame");
                *slot += 1;
            }
        }
    }

    /// Allocate one physical page. Returns `None` if no pages are available (OOM).
    ///
    /// The returned `PhysicalAddress` is suitable for page table entries and
    /// has one owner (reference count 1).
    /// Call `PhysicalAddress::to_virtual(hhdm_offset)` to access the page contents.
    pub fn alloc(&mut self) -> Option<PhysicalAddress> {
        let head = self.free_list_head?;

        // Read the next pointer from the node stored at the HHDM virtual address.
        let node_virt = head.to_virtual(self.hhdm_offset);
        let node = unsafe { &*(node_virt.as_ptr::<FreePage>()) };
        self.free_list_head = node.next;
        self.free_page_count -= 1;

        if let Some(slot) = self.reference_count_slot(head) {
            // A free frame with owners means the free list is corrupt.
            assert!(unsafe { *slot } == 0, "free list holds a frame that is in use");
            unsafe { *slot = 1 };
        }
        Some(head)
    }

    /// Allocate `count` physically contiguous pages whose first one is
    /// `alignment` pages aligned (a power of two), each with one owner.
    /// `None` when no such run is free.
    ///
    /// Most devices take any page, but some tables must be one block in
    /// physical memory: the GICv3 ITS device table and the LPI pending
    /// table (IHI 0069, GITS_BASER, GICR_PENDBASER) are walked by hardware
    /// that has no page table. The free list is in address order only by
    /// accident, so this scans the reference counts (0 means free) for an
    /// aligned run, then unlinks those pages from the free list in one pass.
    /// It is linear in the number of free pages: call it at boot, not in a
    /// hot path.
    pub fn alloc_contiguous(&mut self, count: usize, alignment: usize) -> Option<PhysicalAddress> {
        let page_size = read_page_size();
        assert!(count > 0 && alignment.is_power_of_two(), "alloc_contiguous: bad request");
        let alignment = alignment as u64;
        // The first frame index whose address is aligned, then every
        // `alignment` frames.
        let mut start = (alignment - self.first_frame % alignment) % alignment;
        let start = loop {
            if start + count as u64 > self.frame_count {
                return None;
            }
            // SAFETY: the indexes are below `frame_count`.
            if (start..start + count as u64).all(|frame| unsafe { *self.reference_counts.add(frame as usize) } == 0) {
                break start;
            }
            start += alignment;
        };
        let low = (self.first_frame + start) * page_size;
        let high = low + count as u64 * page_size;
        let mut previous: Option<PhysicalAddress> = None;
        let mut current = self.free_list_head;
        let mut unlinked = 0usize;
        while let Some(node) = current {
            // SAFETY: free pages are HHDM-mapped and hold their `FreePage`.
            let next = unsafe { (*node.to_virtual(self.hhdm_offset).as_ptr::<FreePage>()).next };
            if node.as_u64() >= low && node.as_u64() < high {
                match previous {
                    None => self.free_list_head = next,
                    Some(before) => unsafe { (*before.to_virtual(self.hhdm_offset).as_ptr::<FreePage>()).next = next },
                }
                unlinked += 1;
            } else {
                previous = Some(node);
            }
            current = next;
        }
        assert_eq!(unlinked, count, "free pages with count 0 are not all on the free list");
        self.free_page_count -= count;
        for frame in start..start + count as u64 {
            // SAFETY: as above.
            unsafe { *self.reference_counts.add(frame as usize) = 1 };
        }
        Some(PhysicalAddress::new(low))
    }

    /// Drop one owner of `page`; the last owner returns it to the free list.
    ///
    /// Frames the allocator does not own (kernel image, framebuffer, MMIO)
    /// are ignored, so unmapping them never frees them. Dropping a frame that
    /// is already free is reported and ignored instead of corrupting the list.
    ///
    /// # Safety
    /// The caller must own one reference to `page` (it allocated or shared
    /// it, or holds a page-table entry that maps it) and give it up here.
    pub unsafe fn free_page(&mut self, page: PhysicalAddress) {
        let Some(slot) = self.reference_count_slot(page) else { return };
        match *slot {
            0 => {
                crate::uart::puts("[mem] free of a free frame ignored: ");
                crate::uart::put_hex(page.as_u64());
                crate::uart::puts("\r\n");
            }
            1 => {
                *slot = 0;
                self.push_free(page);
            }
            _ => *slot -= 1,
        }
    }

    /// Put `page` on the free list with no owner.
    unsafe fn push_free(&mut self, page: PhysicalAddress) {
        let node_virt: VirtualAddress = page.to_virtual(self.hhdm_offset);
        let node = &mut *(node_virt.as_ptr::<FreePage>());
        node.next = self.free_list_head;
        self.free_list_head = Some(page);
        self.free_page_count += 1;
    }

    pub fn free_page_count(&self) -> usize {
        self.free_page_count
    }

    pub fn total_bytes(&self) -> u64 {
        self.total_bytes
    }

    pub fn usable_bytes(&self) -> u64 {
        self.usable_bytes
    }

    pub fn hhdm_offset(&self) -> u64 {
        self.hhdm_offset
    }
}
