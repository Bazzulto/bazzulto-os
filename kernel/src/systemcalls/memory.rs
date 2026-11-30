// memory.rs — Memory management syscall implementations.
//
// Syscalls: mmap, munmap

use super::*;

// ---------------------------------------------------------------------------
// sys_mmap — memory mapping (anonymous and file-backed)
//
// ABI: mmap(addr, length, prot, flags, fd, offset)
//   addr:   hint (ignored unless MAP_FIXED is set).
//   length: bytes to map (rounded up to a page boundary).
//   prot:   stored in the region; pages are mapped with exactly these
//           permissions when they are faulted in (see `user_page_flags`).
//   flags:  MAP_ANONYMOUS, MAP_PRIVATE, MAP_SHARED, MAP_FIXED.
//   fd:     file descriptor for file-backed mappings; -1 for anonymous.
//   offset: byte offset into the file (must be page-aligned for file-backed).
//
// MAP_FIXED (0x10):
//   Places the mapping at exactly `addr` (must be page-aligned).
//   Any pre-existing mappings that overlap [addr, addr+length) are silently
//   torn down — their physical pages are freed and regions are split or
//   removed as needed.  This is required by musl's dynamic linker, which
//   reserves VA space with a large anonymous mmap and then overlays each
//   PT_LOAD segment via MAP_FIXED.
//   Reference: POSIX.1-2017 mmap(2), Linux mm/mmap.c do_mmap().
//
// Supported combinations:
//   MAP_ANONYMOUS | MAP_PRIVATE  — zero-filled anonymous (demand).
//   MAP_ANONYMOUS | MAP_SHARED   — anonymous shared (populated at once, shared on fork).
//   fd >= 0 | MAP_PRIVATE        — file-backed CoW (demand, reads from inode on fault).
//   fd >= 0 | MAP_SHARED         — file-backed shared (writes flush to inode on msync/munmap).
//
// Reference: POSIX.1-2017 mmap(2).
// ---------------------------------------------------------------------------

/// POSIX.1-2017 <sys/mman.h>; value matches Linux/musl.
const PROTECTION_MASK: u32 =
    crate::process::PROT_READ | crate::process::PROT_WRITE | crate::process::PROT_EXEC;

pub(super) unsafe fn sys_mmap(
    addr: u64,
    length: u64,
    prot: i32,
    flags: i32,
    fd: i32,
    offset: u64,
) -> i64 {
    if length == 0 {
        return EINVAL;
    }

    let page_size = crate::memory::physical::read_page_size();
    let pages = ((length + page_size - 1) / page_size) as usize;
    let region_length = pages as u64 * page_size;

    let is_anonymous = (flags & MAP_ANONYMOUS != 0) || fd < 0;
    let is_shared = flags & MAP_SHARED != 0;
    let is_fixed = flags & MAP_FIXED != 0;
    let is_shared_anonymous = is_shared && is_anonymous;

    // MAP_FIXED requires page-aligned address.
    if is_fixed && (addr == 0 || addr % page_size != 0) {
        return EINVAL;
    }
    if is_fixed {
        match addr.checked_add(region_length) {
            Some(end) if end <= crate::process::USER_ADDR_LIMIT
                && !crate::vdso::range_overlaps_vdso(addr, end) => {}
            _ => return EINVAL,
        }
    }

    // --- File-backed MAP_PRIVATE ---
    // Resolve the inode now (outside the scheduler lock) so we can store an
    // Arc<dyn Inode> in the MmapRegion backing.
    let file_backing: Option<alloc::sync::Arc<dyn crate::fs::Inode>> = if !is_anonymous {
        // Validate fd and offset alignment.
        if offset % page_size != 0 {
            return EINVAL;
        }
        let inode = crate::scheduler::with_scheduler(|scheduler| {
            scheduler.current_address_space().and_then(|p| {
                let table = p.file_descriptor_table.lock();
                table.get(fd as usize).and_then(|desc| {
                    match desc {
                        crate::fs::vfs::FileDescriptor::InoFile { inode, .. } => {
                            Some(alloc::sync::Arc::clone(inode))
                        }
                        _ => None,
                    }
                })
            })
        });
        match inode {
            Some(inode) => Some(inode),
            None => return EBADF,
        }
    } else {
        None
    };

    // --- MAP_FIXED: tear down any existing mappings in the target range ---
    if is_fixed {
        crate::memory::with_physical_allocator(|phys| {
            crate::scheduler::with_scheduler(|scheduler| {
                if let Some(process) = scheduler.current_address_space_mut() {
                    process.unmap_range(addr, addr + region_length, phys);
                }
            });
        });
    }

    // --- Allocate VA space ---
    let base_va_opt = crate::scheduler::with_scheduler(|scheduler| {
        let process = scheduler.current_address_space_mut()?;
        if process.mmap_regions.len() >= crate::process::MMAP_MAX_REGIONS {
            return None;
        }

        let base = if is_fixed {
            // MAP_FIXED: use the exact requested address.
            addr
        } else {
            // Bump pointer allocation.
            let base = process.mmap_next_va;
            process.mmap_next_va = base + region_length;
            base
        };

        let backing = if let Some(ref inode) = file_backing {
            crate::process::MmapBacking::File {
                inode: alloc::sync::Arc::clone(inode),
                file_offset: offset,
            }
        } else {
            crate::process::MmapBacking::Anonymous
        };

        let region = crate::process::MmapRegion {
            base,
            length: region_length,
            demand: true,
            shared: is_shared,
            protection: prot as u32 & PROTECTION_MASK,
            backing,
        };
        process.mmap_regions.insert(base, region);

        Some(base)
    });

    let base_va = match base_va_opt {
        Some(va) => va,
        None => return ENOMEM,
    };

    if is_shared_anonymous {
        // Every process that maps a MAP_SHARED page must see the same frame,
        // so the pages exist before any fork can copy the page table (a page
        // faulted in later would be private to whoever touched it). `fork`
        // then shares these frames writable instead of copy-on-write.
        let flags = crate::memory::virtual_memory::user_page_flags(prot as u32 & PROTECTION_MASK);
        let populated = crate::memory::with_physical_allocator(|phys| {
            crate::scheduler::with_scheduler(|scheduler| {
                let Some(process) = scheduler.current_address_space_mut() else { return false };
                let mut all_mapped = true;
                for page in 0..pages as u64 {
                    let Some(page_table) = process.page_table.as_mut() else { return false };
                    let Some(frame) = phys.alloc() else { all_mapped = false; break };
                    core::ptr::write_bytes(frame.to_virtual(phys.hhdm_offset()).as_ptr::<u8>(), 0, page_size as usize);
                    let va = crate::memory::VirtualAddress::new(base_va + page * page_size);
                    if page_table.map(va, frame, flags, phys).is_err() {
                        phys.free_page(frame);
                        all_mapped = false;
                        break;
                    }
                }
                if !all_mapped {
                    process.unmap_range(base_va, base_va + region_length, phys);
                }
                all_mapped
            })
        });
        if !populated {
            return ENOMEM;
        }
    }

    base_va as i64
}

// ---------------------------------------------------------------------------
// sys_munmap
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_munmap(addr: u64, length: u64) -> i64 {
    if addr == 0 || length == 0 {
        return EINVAL;
    }

    let page_size = crate::memory::physical::read_page_size();

    // POSIX.1-2017 munmap(2): "The addr argument shall be a multiple of the
    // page size as returned by sysconf(_SC_PAGESIZE)."
    // Linux returns EINVAL for a non-page-aligned addr.
    if addr % page_size != 0 {
        return EINVAL;
    }
    let pages = ((length + page_size - 1) / page_size) as usize;
    match addr.checked_add(pages as u64 * page_size) {
        Some(end) if end <= crate::process::USER_ADDR_LIMIT
            && !crate::vdso::range_overlaps_vdso(addr, end) => {}
        _ => return EINVAL,
    }

    // A range with nothing mapped is not an error (POSIX.1-2017 munmap(2)).
    crate::memory::with_physical_allocator(|phys| {
        crate::scheduler::with_scheduler(|scheduler| {
            if scheduler.munmap_for_current(addr, pages, page_size, phys) {
                0
            } else {
                EINVAL
            }
        })
    })
}

// ---------------------------------------------------------------------------
// sys_fork
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// sys_mprotect
// ---------------------------------------------------------------------------

/// Change the access permissions of `[addr, addr + length)`.
///
/// Regions created by `mmap` remember the new protection for pages not yet
/// faulted in; pages already present are remapped at once. Memory mapped by
/// the ELF loader is not tracked as a region and only has its present pages
/// remapped.
///
/// Reference: POSIX.1-2017 mprotect(2).
// ponytail: regions split here are never merged back, so alternating
// protections over one mapping grow `mmap_regions`. Merge adjacent regions
// with equal attributes if a program does that at scale.
pub(super) unsafe fn sys_mprotect(addr: u64, length: usize, prot: i32) -> i64 {
    use crate::memory::VirtualAddress;
    use crate::process::PROT_WRITE;

    if addr & 0xFFF != 0 || prot as u32 & !PROTECTION_MASK != 0 {
        return EINVAL;
    }
    let length = (length as u64 + 0xFFF) & !0xFFF;
    if length == 0 { return 0; }
    let end = match addr.checked_add(length) {
        Some(end) if end <= crate::process::USER_ADDR_LIMIT => end,
        _ => return ENOMEM,
    };
    if crate::vdso::range_overlaps_vdso(addr, end) {
        return EACCES;
    }
    let protection = prot as u32;

    crate::memory::with_kernel_page_table(|_kernel_table, physical_allocator| {
        crate::scheduler::with_scheduler(|scheduler| {
            let Some(process) = scheduler.current_address_space_mut() else { return ENOMEM };
            let Some(page_table) = process.page_table.as_mut() else { return ENOMEM };

            // POSIX: ENOMEM when part of the range is not mapped at all.
            let mut page = addr;
            while page < end {
                let in_region = process.mmap_regions.range(..=page).next_back()
                    .map_or(false, |(_, region)| page < region.base + region.length);
                if !in_region && page_table.translate(VirtualAddress::new(page)).is_none() {
                    return ENOMEM;
                }
                page += 0x1000;
            }

            // Give the covered part of every overlapping region the new
            // protection, splitting regions that are only partly covered.
            let overlapping: alloc::vec::Vec<u64> = process.mmap_regions.values()
                .filter(|region| region.base < end && region.base + region.length > addr)
                .map(|region| region.base)
                .collect();
            for base in overlapping {
                let Some(region) = process.mmap_regions.remove(&base) else { continue };
                let region_end = region.base + region.length;
                let (covered_start, covered_end) = (region.base.max(addr), region_end.min(end));
                if region.base < covered_start {
                    process.mmap_regions.insert(region.base, region.slice(region.base, covered_start));
                }
                if covered_end < region_end {
                    process.mmap_regions.insert(covered_end, region.slice(covered_end, region_end));
                }
                let mut covered = region.slice(covered_start, covered_end);
                covered.protection = protection;
                process.mmap_regions.insert(covered_start, covered);
            }

            // Remap the pages that are present. A frame another address
            // space still maps (copy-on-write after fork, including pages
            // that were not writable at fork time) is never made writable in
            // place: it stays read-only and copy-on-write, and the write
            // fault that copies it applies the region's protection. MAP_SHARED
            // regions are meant to be written in place.
            let mut page = addr;
            while page < end {
                let virtual_address = VirtualAddress::new(page);
                if let Some(physical) = page_table.translate(virtual_address) {
                    let in_shared_region = process.mmap_regions.range(..=page).next_back()
                        .map_or(false, |(_, region)| page < region.base + region.length && region.shared);
                    let copy_on_write = page_table.is_copy_on_write(virtual_address)
                        || (!in_shared_region
                            && physical_allocator.reference_count(physical).map_or(false, |owners| owners > 1));
                    let flags = if copy_on_write {
                        crate::memory::virtual_memory::user_page_flags(protection & !PROT_WRITE)
                            | crate::memory::virtual_memory::PAGE_COW
                    } else {
                        crate::memory::virtual_memory::user_page_flags(protection)
                    };
                    if page_table.map(virtual_address, physical, flags, physical_allocator).is_err() {
                        return ENOMEM;
                    }
                }
                page += 0x1000;
            }
            0
        })
    })
}
