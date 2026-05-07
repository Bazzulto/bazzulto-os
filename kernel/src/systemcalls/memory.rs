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
//   prot:   PROT_READ / PROT_WRITE / PROT_EXEC (stored but not enforced yet).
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
//   MAP_ANONYMOUS | MAP_SHARED   — anonymous shared (registered in SharedRegionTable).
//   fd >= 0 | MAP_PRIVATE        — file-backed CoW (demand, reads from inode on fault).
//   fd >= 0 | MAP_SHARED         — file-backed shared (writes flush to inode on msync/munmap).
//
// Reference: POSIX.1-2017 mmap(2).
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_mmap(
    addr: u64,
    length: u64,
    _prot: i32,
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

    // --- File-backed MAP_PRIVATE ---
    // Resolve the inode now (outside the scheduler lock) so we can store an
    // Arc<dyn Inode> in the MmapRegion backing.
    let file_backing: Option<alloc::sync::Arc<dyn crate::fs::Inode>> = if !is_anonymous {
        // Validate fd and offset alignment.
        if offset % page_size != 0 {
            return EINVAL;
        }
        let inode = crate::scheduler::with_scheduler(|scheduler| {
            scheduler.current_process().and_then(|p| {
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
        let range_end = addr + region_length;
        crate::memory::with_physical_allocator(|phys| {
            crate::scheduler::with_scheduler(|scheduler| {
                let process = match scheduler.current_process_mut() {
                    Some(p) => p,
                    None => return,
                };
                let page_table = match process.page_table.as_mut() {
                    Some(pt) => &mut **pt as *mut crate::memory::virtual_memory::PageTable,
                    None => return,
                };

                // Collect regions that overlap [addr, addr + region_length).
                // A region [r.base, r.base + r.length) overlaps if:
                //   r.base < range_end  AND  r.base + r.length > addr
                let mut to_remove: alloc::vec::Vec<u64> = alloc::vec::Vec::new();
                let mut to_insert: alloc::vec::Vec<crate::process::MmapRegion> = alloc::vec::Vec::new();

                for region in process.mmap_regions.values() {
                    let r_end = region.base + region.length;
                    if region.base < range_end && r_end > addr {
                        to_remove.push(region.base);

                        // If the region extends before the fixed range, keep the left stub.
                        if region.base < addr {
                            to_insert.push(crate::process::MmapRegion {
                                base: region.base,
                                length: addr - region.base,
                                demand: region.demand,
                                shared: region.shared,
                                backing: region.backing.clone(),
                            });
                        }
                        // If the region extends past the fixed range, keep the right stub.
                        if r_end > range_end {
                            let right_base = range_end;
                            let right_length = r_end - range_end;
                            let right_backing = match &region.backing {
                                crate::process::MmapBacking::Anonymous => {
                                    crate::process::MmapBacking::Anonymous
                                }
                                crate::process::MmapBacking::File { inode, file_offset } => {
                                    // Adjust file_offset for the portion we're keeping.
                                    crate::process::MmapBacking::File {
                                        inode: alloc::sync::Arc::clone(inode),
                                        file_offset: file_offset + (range_end - region.base),
                                    }
                                }
                            };
                            to_insert.push(crate::process::MmapRegion {
                                base: right_base,
                                length: right_length,
                                demand: region.demand,
                                shared: region.shared,
                                backing: right_backing,
                            });
                        }
                    }
                }

                // Remove overlapping regions and unmap their pages.
                for key in &to_remove {
                    if let Some(old) = process.mmap_regions.remove(key) {
                        // Only unmap the pages that fall within the fixed range.
                        let unmap_start = addr.max(old.base);
                        let unmap_end = range_end.min(old.base + old.length);
                        if unmap_end > unmap_start {
                            let unmap_pages = ((unmap_end - unmap_start) / page_size) as usize;
                            (*page_table).unmap_range(
                                crate::memory::VirtualAddress::new(unmap_start),
                                unmap_pages,
                                page_size,
                                phys,
                            );
                        }
                    }
                }

                // Re-insert left/right stubs from split regions.
                for stub in to_insert {
                    process.mmap_regions.insert(stub.base, stub);
                }
            });
        });
    }

    // --- Allocate VA space ---
    let base_va_opt = crate::scheduler::with_scheduler(|scheduler| {
        let process = scheduler.current_process_mut()?;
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
        // Register the region so fork() will map it shared rather than CoW.
        let table = &mut *SHARED_REGION_TABLE.0.get();
        table.insert(base_va, SharedRegion {
            phys_base: 0, // tracked by page table; placeholder
            page_count: pages,
            reference_count: 1,
        });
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
