// posix_abi.rs — musl/Linux ABI compatibility syscall stubs (numbers 115–161).
// These handlers provide the Linux-ABI interface that musl libc expects.

use super::*;

// ---------------------------------------------------------------------------
// sys_set_tid_address — store tidptr in thread struct, return current TID
// ---------------------------------------------------------------------------

pub unsafe fn sys_set_tid_address(tidptr: u64) -> i64 {
    crate::scheduler::with_scheduler(|scheduler| {
        let tid = scheduler.current_pid().index as i64;
        if let Some(process) = scheduler.current_process_mut() {
            process.clear_child_tid = tidptr;
        }
        tid
    })
}

// ---------------------------------------------------------------------------
// sys_set_robust_list — store the robust futex list head for the calling thread
// ---------------------------------------------------------------------------

pub unsafe fn sys_set_robust_list(head: u64, length: usize) -> i64 {
    // Reference: Linux robust_list(7) — kernel stores head ptr per-thread and
    // walks the list on thread death to unlock any futexes the thread held.
    if length != core::mem::size_of::<u64>() * 3 {
        return EINVAL;
    }
    crate::scheduler::with_scheduler(|scheduler| {
        if let Some(process) = scheduler.current_process_mut() {
            process.robust_list_head = head;
        }
        0i64
    })
}

// ---------------------------------------------------------------------------
// sys_get_robust_list — return the robust futex list head for a pid/tid
// ---------------------------------------------------------------------------

pub unsafe fn sys_get_robust_list(pid: i32, head_ptr: u64, len_ptr: u64) -> i64 {
    if head_ptr == 0 || len_ptr == 0 {
        return EINVAL;
    }
    let head = crate::scheduler::with_scheduler(|scheduler| {
        let target_pid = if pid == 0 {
            scheduler.current_pid()
        } else {
            crate::process::Pid::new(pid as u16, 1)
        };
        match scheduler.process(target_pid) {
            Some(p) => Ok(p.robust_list_head),
            None => Err(ESRCH),
        }
    });
    let head = match head {
        Ok(head) => head,
        Err(error) => return error,
    };
    // Written after the scheduler lock is released.
    if let Err(error) = put_user(head_ptr as *mut u64, head)
        .and_then(|()| put_user(len_ptr as *mut u64, core::mem::size_of::<u64>() as u64 * 3))
    {
        return error;
    }
    0
}

// ---------------------------------------------------------------------------
// sys_exit_group — terminate all threads in the process group (= exit for now)
// ---------------------------------------------------------------------------

pub unsafe fn sys_exit_group(exit_code: i32) -> i64 {
    super::process::sys_exit_raw(exit_code as i64)
}

pub unsafe fn sys_exit_group_raw(exit_code_raw: i64) -> i64 {
    super::process::sys_exit_group_raw(exit_code_raw)
}

// ---------------------------------------------------------------------------
// sys_brk — extend or query the program break (heap end)
// ---------------------------------------------------------------------------

pub unsafe fn sys_brk(new_brk: u64) -> i64 {
    crate::scheduler::with_scheduler(|scheduler| {
        if let Some(process) = scheduler.current_address_space_mut() {
            if new_brk == 0 {
                // Query: return current brk.
                return process.brk_current as i64;
            }
            // Extend: must not shrink below brk_base.
            if new_brk < process.brk_base {
                return process.brk_current as i64;
            }
            process.brk_current = new_brk;
            // Register or grow the anonymous demand region for the heap.
            let brk_base = process.brk_base;
            if let Some(r) = process.mmap_regions.get_mut(&brk_base) {
                r.length = new_brk - brk_base;
            } else {
                let region = crate::process::MmapRegion {
                    base:   brk_base,
                    length: new_brk - brk_base,
                    demand: true,
                    shared: false,
                    protection: crate::process::PROT_READ | crate::process::PROT_WRITE,
                    backing: crate::process::MmapBacking::Anonymous,
                };
                process.mmap_regions.insert(brk_base, region);
            }
            new_brk as i64
        } else {
            ESRCH
        }
    })
}

// ---------------------------------------------------------------------------
// sys_openat — open relative to a directory file descriptor
// ---------------------------------------------------------------------------

pub unsafe fn sys_openat(dirfd: i32, path_ptr: *const u8, flags: i32, mode: u32) -> i64 {
    // AT_FDCWD (-100): use process cwd — delegate to sys_open with cwd resolution.
    // Other dirfd values would require resolving relative to that fd's path.
    // For now: only AT_FDCWD is supported; other dirfd values return EBADF.
    if dirfd != AT_FDCWD && dirfd >= 0 {
        // TODO: resolve relative to open directory fd.
        return EBADF;
    }
    super::io::sys_open(path_ptr, 0, flags, mode)
}

// ---------------------------------------------------------------------------
// sys_fstatat — stat relative to a directory file descriptor
// ---------------------------------------------------------------------------

pub unsafe fn sys_fstatat(dirfd: i32, path_ptr: *const u8, stat_ptr: *mut u64, flags: i32) -> i64 {
    // AT_FDCWD or absolute path: resolve path and fill stat buffer directly.
    // AT_EMPTY_PATH + dirfd: fstat-by-fd semantics (not yet implemented here).
    // sys_fstat is now fd-based, so we resolve the path to VFS here.
    let _ = dirfd;
    let buf = match copy_path_from_user(path_ptr) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let path_text = crate::fs::decode_name_bytes(&buf);
    let path = path_text.as_str();
    let abs_path = super::vfs::resolve_to_absolute(path);

    // Minimum stat buffer size: 128 bytes for all fields through ctime_nsec.
    const STAT_SIZE: usize = 128;
    if !validate_user_pointer(stat_ptr as u64, STAT_SIZE) {
        return EFAULT;
    }
    // Filled in the kernel and copied out once complete.
    let mut out_buffer = [0u8; STAT_SIZE];
    let out = &mut out_buffer[..];
    let copy_out = |out_buffer: &[u8; STAT_SIZE]| match copy_to_user(stat_ptr as *mut u8, out_buffer) {
        Ok(()) => 0,
        Err(error) => error,
    };

    // Try VFS first. lstat() asks for the link itself.
    const AT_SYMLINK_NOFOLLOW: i32 = 0x100;
    let resolved = if flags & AT_SYMLINK_NOFOLLOW != 0 {
        crate::fs::vfs_resolve_no_follow(&abs_path)
    } else {
        crate::fs::vfs_resolve(&abs_path)
    };
    if let Ok(inode) = resolved {
        let stat = inode.stat();
        out.fill(0);
        out[0..8].copy_from_slice(&super::device_number(&*inode).to_le_bytes());
        out[8..16].copy_from_slice(&stat.inode_number.to_le_bytes());
        out[16..20].copy_from_slice(&(stat.mode as u32).to_le_bytes());
        out[20..24].copy_from_slice(&(stat.nlinks as u32).to_le_bytes());
        out[24..28].copy_from_slice(&stat.uid.to_le_bytes());
        out[28..32].copy_from_slice(&stat.gid.to_le_bytes());
        out[40..48].copy_from_slice(&stat.size.to_le_bytes());
        out[48..56].copy_from_slice(&4096u64.to_le_bytes());
        let blocks = (stat.size + 511) / 512;
        out[56..64].copy_from_slice(&blocks.to_le_bytes());
        super::write_stat_times(out, 72, &inode.times());
        return copy_out(&out_buffer);
    }

    // Fall back to ramfs.
    if let Some(data) = crate::fs::ramfs_find(&abs_path) {
        out.fill(0);
        // S_IFREG | r--r--r-- = 0o100444.
        out[16..20].copy_from_slice(&0o100444u32.to_le_bytes());
        out[20..24].copy_from_slice(&1u32.to_le_bytes());
        out[40..48].copy_from_slice(&(data.len() as u64).to_le_bytes());
        out[48..56].copy_from_slice(&4096u64.to_le_bytes());
        return copy_out(&out_buffer);
    }

    ENOENT
}

// ---------------------------------------------------------------------------
// sys_unlinkat — unlink relative to a directory file descriptor
// ---------------------------------------------------------------------------

pub unsafe fn sys_unlinkat(dirfd: i32, path_ptr: *const u8, flags: i32) -> i64 {
    let _ = dirfd;
    if flags & AT_REMOVEDIR != 0 {
        // rmdir semantics: sys_rmdir now takes only a NUL-terminated path pointer.
        super::vfs::sys_rmdir(path_ptr)
    } else {
        // unlink semantics: sys_unlink now takes only a NUL-terminated path pointer.
        super::io::sys_unlink(path_ptr)
    }
}

// ---------------------------------------------------------------------------
// sys_mkdirat — mkdir relative to a directory file descriptor
// ---------------------------------------------------------------------------

pub unsafe fn sys_mkdirat(dirfd: i32, path_ptr: *const u8, mode: u32) -> i64 {
    let _ = dirfd;
    // sys_mkdir now takes only a NUL-terminated path pointer and mode.
    super::vfs::sys_mkdir(path_ptr, mode)
}

// ---------------------------------------------------------------------------
// sys_ftruncate — truncate an open file by fd
// ---------------------------------------------------------------------------

pub unsafe fn sys_ftruncate(fd: i32, length: u64) -> i64 {
    // Delegate to the existing truncate-by-fd implementation.
    super::vfs::sys_truncate_fd(fd, length)
}

// ---------------------------------------------------------------------------
// sys_fdatasync — flush file data (alias to fsync for now)
// ---------------------------------------------------------------------------

pub unsafe fn sys_fdatasync(fd: i32) -> i64 {
    super::vfs::sys_fsync(fd)
}

// ---------------------------------------------------------------------------
// sys_pipe2 — create a pipe with flags (O_CLOEXEC, O_NONBLOCK)
// ---------------------------------------------------------------------------

pub unsafe fn sys_pipe2(fd_pair_ptr: *mut i32, flags: i32) -> i64 {
    let result = super::io::sys_pipe(fd_pair_ptr);
    if result != 0 {
        return result;
    }
    // Apply O_CLOEXEC and O_NONBLOCK flags to both fds.
    if flags & (O_CLOEXEC | O_NONBLOCK) != 0 {
        // The pair sys_pipe just stored; reading it back can fail only if
        // another thread unmapped the page meanwhile.
        let [read_fd, write_fd] = match get_user(fd_pair_ptr as *const [i32; 2]) {
            Ok(pair) => pair,
            Err(error) => return error,
        };
        let fd_table_arc = crate::scheduler::with_scheduler(|scheduler| {
            scheduler.current_process()
                .map(|p| alloc::sync::Arc::clone(&p.file_descriptor_table))
        });
        if let Some(arc) = fd_table_arc {
            let mut guard = arc.lock();
            for fd in [read_fd as usize, write_fd as usize] {
                if flags & O_CLOEXEC != 0 {
                    crate::fs::vfs::FileDescriptorTable::mask_set(&mut guard.cloexec_mask, fd);
                }
                if flags & O_NONBLOCK != 0 {
                    crate::fs::vfs::FileDescriptorTable::mask_set(&mut guard.nonblock_mask, fd);
                }
            }
        }
    }
    0
}

// ---------------------------------------------------------------------------
// sys_dup3 — dup2 with O_CLOEXEC support
// ---------------------------------------------------------------------------

pub unsafe fn sys_dup3(old_fd: i32, new_fd: i32, flags: i32) -> i64 {
    let result = super::io::sys_dup2(old_fd, new_fd);
    if result < 0 {
        return result;
    }
    if flags & O_CLOEXEC != 0 {
        let fd_table_arc = crate::scheduler::with_scheduler(|scheduler| {
            scheduler.current_process()
                .map(|p| alloc::sync::Arc::clone(&p.file_descriptor_table))
        });
        if let Some(arc) = fd_table_arc {
            let mut guard = arc.lock();
            crate::fs::vfs::FileDescriptorTable::mask_set(&mut guard.cloexec_mask, new_fd as usize);
        }
    }
    result
}

// ---------------------------------------------------------------------------
// sys_fcntl — file control operations
// ---------------------------------------------------------------------------

/// F_GETFD — get file descriptor flags (FD_CLOEXEC).
const F_GETFD: i32 = 1;
/// F_SETFD — set file descriptor flags (FD_CLOEXEC).
const F_SETFD: i32 = 2;
/// F_GETFL — get file status flags (O_NONBLOCK etc.).
const F_GETFL: i32 = 3;
/// F_SETFL — set file status flags.
const F_SETFL: i32 = 4;
/// F_DUPFD — duplicate fd, allocating the lowest fd >= arg.
const F_DUPFD: i32 = 0;
/// F_DUPFD_CLOEXEC — like F_DUPFD but also sets FD_CLOEXEC.
const F_DUPFD_CLOEXEC: i32 = 1030;
/// FD_CLOEXEC flag bit.
const FD_CLOEXEC: i32 = 1;

pub unsafe fn sys_fcntl(fd: i32, cmd: i32, arg: u64) -> i64 {
    if fd < 0 {
        return EBADF;
    }
    let fd_table_arc = crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process()
            .map(|p| alloc::sync::Arc::clone(&p.file_descriptor_table))
    });
    let fd_table_arc = match fd_table_arc {
        Some(arc) => arc,
        None => return EBADF,
    };
    let mut guard = fd_table_arc.lock();
    // POSIX fcntl: EBADF for a descriptor that is not open. musl's fchdir
    // relies on it (F_GETFD) to tell a closed descriptor from one it can
    // reach through /proc/self/fd.
    if guard.get(fd as usize).is_none() {
        return EBADF;
    }
    match cmd {
        F_GETFD => {
            let cloexec = crate::fs::vfs::FileDescriptorTable::mask_test(&guard.cloexec_mask, fd as usize);
            if cloexec { FD_CLOEXEC as i64 } else { 0 }
        }
        F_SETFD => {
            if arg as i32 & FD_CLOEXEC != 0 {
                crate::fs::vfs::FileDescriptorTable::mask_set(&mut guard.cloexec_mask, fd as usize);
            } else {
                crate::fs::vfs::FileDescriptorTable::mask_clear(&mut guard.cloexec_mask, fd as usize);
            }
            0
        }
        F_GETFL => {
            let nonblock = crate::fs::vfs::FileDescriptorTable::mask_test(&guard.nonblock_mask, fd as usize);
            if nonblock { O_NONBLOCK as i64 } else { 0 }
        }
        F_SETFL => {
            if arg as i32 & O_NONBLOCK != 0 {
                crate::fs::vfs::FileDescriptorTable::mask_set(&mut guard.nonblock_mask, fd as usize);
            } else {
                crate::fs::vfs::FileDescriptorTable::mask_clear(&mut guard.nonblock_mask, fd as usize);
            }
            0
        }
        F_DUPFD | F_DUPFD_CLOEXEC => {
            let min_fd = arg as usize;
            let new_fd = guard.dup_at_or_above(fd as usize, min_fd);
            if new_fd < 0 {
                return EBADF;
            }
            if cmd == F_DUPFD_CLOEXEC {
                crate::fs::vfs::FileDescriptorTable::mask_set(&mut guard.cloexec_mask, new_fd as usize);
            }
            new_fd as i64
        }
        _ => EINVAL,
    }
}

// ---------------------------------------------------------------------------
// sys_access — check file accessibility
// ---------------------------------------------------------------------------

pub unsafe fn sys_access(path_ptr: *const u8, _amode: i32) -> i64 {
    let buf = match copy_path_from_user(path_ptr) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let path_text = crate::fs::decode_name_bytes(&buf);
    let path = path_text.as_str();
    // Check if the file exists (permission bits not yet tracked).
    let exists = crate::fs::vfs_resolve(&super::vfs::resolve_to_absolute(path)).is_ok()
        || crate::fs::ramfs_find(path).is_some();
    if exists { 0 } else { ENOENT }
}

// ---------------------------------------------------------------------------
// sys_clock_nanosleep — sleep with a clock-based absolute or relative timeout
// ---------------------------------------------------------------------------

pub unsafe fn sys_clock_nanosleep(
    _clk_id: i32,
    _flags: i32,
    req: *const u64,
    rem: *mut u64,
) -> i64 {
    // Delegate to nanosleep for all clock IDs and modes for now.
    super::time::sys_nanosleep(req, rem)
}

// ---------------------------------------------------------------------------
// sys_clock_getres — return timer resolution
// ---------------------------------------------------------------------------

pub unsafe fn sys_clock_getres(_clk_id: i32, res: *mut u64) -> i64 {
    if res.is_null() {
        return 0; // query-only: permitted
    }
    // Report 10ms resolution (one scheduler tick).
    // struct timespec { tv_sec=0, tv_nsec=10_000_000 }
    match put_user(res as *mut [u64; 2], [0, 10_000_000]) {
        Ok(()) => 0,
        Err(error) => error,
    }
}

// ---------------------------------------------------------------------------
// sys_waitid — POSIX waitid(2)
// ---------------------------------------------------------------------------

pub unsafe fn sys_waitid(
    which: i32,
    id: i32,
    infop: *mut u8,
    options: i32,
    _rusage: u64,
) -> i64 {
    // Delegate to the existing wait mechanism; WSTOPPED and WCONTINUED have
    // the values of WUNTRACED and WCONTINUED, and WEXITED is implied.
    // which: P_ALL=0, P_PID=1, P_PGID=2
    let pid_arg = match which {
        0 => -1i32,
        1 => id,
        2 => -id,
        _ => return EINVAL,
    };
    let mut status: i32 = 0;
    let result = super::process::wait_for_child(pid_arg, &mut status, options);
    if result < 0 {
        return result;
    }
    // siginfo_t: si_signo(4), si_errno(4), si_code(4), pad(4), si_pid(4),
    // si_uid(4), si_status(4). si_code from Linux: CLD_EXITED=1, CLD_KILLED=2,
    // CLD_STOPPED=5, CLD_CONTINUED=6.
    if result > 0 && !infop.is_null() {
        let (code, child_status) = match status {
            0xFFFF => (6, 18),
            status if status & 0xFF == 0x7F => (5, (status >> 8) & 0xFF),
            status if status & 0x7F != 0 => (2, status & 0x7F),
            status => (1, (status >> 8) & 0xFF),
        };
        let mut out = [0u8; 128];
        out[0..4].copy_from_slice(&17i32.to_le_bytes()); // SIGCHLD
        out[8..12].copy_from_slice(&(code as i32).to_le_bytes());
        out[16..20].copy_from_slice(&(result as i32).to_le_bytes());
        out[24..28].copy_from_slice(&(child_status as i32).to_le_bytes());
        if let Err(error) = copy_to_user(infop, &out) {
            return error;
        }
    }
    0
}

// ---------------------------------------------------------------------------
// sys_tkill — send signal to a specific thread
// ---------------------------------------------------------------------------

pub unsafe fn sys_tkill(tid: i32, sig: i32) -> i64 {
    super::signals::sys_kill(tid, sig)
}

// ---------------------------------------------------------------------------
// sys_tgkill — send signal to a thread in a thread group
// ---------------------------------------------------------------------------

pub unsafe fn sys_tgkill(_tgid: i32, tid: i32, sig: i32) -> i64 {
    // For single-threaded processes, tgid check is not enforced.
    super::signals::sys_kill(tid, sig)
}

// ---------------------------------------------------------------------------
// sys_mremap — remap a virtual memory region
//
// Full page-table remap is not yet implemented (requires a VM remap API).
// Returns ENOSYS per POSIX when the feature is absent.
// ---------------------------------------------------------------------------

pub unsafe fn sys_mremap(_old_addr: u64, _old_size: u64, _new_size: u64, _flags: i32, _new_addr: u64) -> i64 {
    ENOSYS
}

// ---------------------------------------------------------------------------
// sys_madvise — advise the kernel about memory usage patterns
//
// Bazzulto uses demand paging without a page cache; all hints are no-ops.
// Returns 0 per POSIX (advisory, not mandatory).
// ---------------------------------------------------------------------------

pub unsafe fn sys_madvise(_addr: u64, _len: usize, _advice: i32) -> i64 { 0 }

// ---------------------------------------------------------------------------
// sys_msync — flush memory-mapped changes to the backing store
//
// Bazzulto does not yet have a dirty-page writeback path for file-backed mmaps.
// Returns 0 (success) — the pages will be consistent on next VFS access anyway.
// ---------------------------------------------------------------------------

pub unsafe fn sys_msync(_addr: u64, _len: usize, _flags: i32) -> i64 { 0 }

// ---------------------------------------------------------------------------
// sys_symlink — create a symbolic link
// ---------------------------------------------------------------------------

pub unsafe fn sys_symlink(target_ptr: *const u8, linkpath_ptr: *const u8) -> i64 {
    if target_ptr.is_null() || linkpath_ptr.is_null() {
        return EINVAL;
    }
    let target_buf = match copy_path_from_user(target_ptr) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let link_buf = match copy_path_from_user(linkpath_ptr) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let target_text = crate::fs::decode_name_bytes(&target_buf);
    let target = target_text.as_str();
    let linkpath_text = crate::fs::decode_name_bytes(&link_buf);
    let linkpath = linkpath_text.as_str();
    let abs_link = super::vfs::resolve_to_absolute(linkpath);
    let (parent, link_name) = match crate::fs::vfs_resolve_parent(&abs_link) {
        Ok(pair) => pair,
        Err(err) => return err.to_errno(),
    };
    if !super::current_process_may(&parent.stat(), PARENT_MODIFY_ACCESS) { return EACCES; }
    // Allocate a SymlinkInode pointing at `target`.
    // SymlinkInode::new returns Arc<SymlinkInode>; coerce to Arc<dyn Inode> for link_child.
    let symlink_inode = crate::fs::SymlinkInode::new(alloc::string::String::from(target));
    let symlink_dyn: alloc::sync::Arc<dyn crate::fs::inode::Inode> = symlink_inode;
    match parent.link_child(&link_name, symlink_dyn) {
        Ok(()) => {
            if let Some(created) = parent.lookup(&link_name) {
                super::give_to_current_process(&*created);
            }
            0
        }
        Err(err) => err.to_errno(),
    }
}

// ---------------------------------------------------------------------------
// sys_link — create a hard link
// ---------------------------------------------------------------------------

/// Copy a NUL-terminated path from user space and make it absolute.
unsafe fn user_path(path_ptr: *const u8) -> Result<alloc::string::String, i64> {
    if path_ptr.is_null() { return Err(EFAULT); }
    let path = copy_path_from_user(path_ptr)?;
    Ok(super::vfs::resolve_to_absolute(&crate::fs::decode_name_bytes(&path)))
}

/// Creating or removing a name needs write and search permission on its directory.
const PARENT_MODIFY_ACCESS: u32 = crate::fs::ACCESS_WRITE | crate::fs::ACCESS_EXECUTE;

pub unsafe fn sys_link(oldpath: *const u8, newpath: *const u8) -> i64 {
    const EPERM: i64 = -1;
    const EXDEV: i64 = -18;
    let (old_path, new_path) = match (user_path(oldpath), user_path(newpath)) {
        (Ok(old_path), Ok(new_path)) => (old_path, new_path),
        (Err(error), _) | (_, Err(error)) => return error,
    };
    let source = match crate::fs::vfs_resolve(&old_path) {
        Ok(inode) => inode,
        Err(error) => return error.to_errno(),
    };
    if source.inode_type() == crate::fs::InodeType::Directory { return EPERM; }
    let (parent, name) = match crate::fs::vfs_resolve_parent(&new_path) {
        Ok(pair) => pair,
        Err(error) => return error.to_errno(),
    };
    if parent.lookup(&name).is_some() { return EEXIST; }
    if !super::current_process_may(&parent.stat(), PARENT_MODIFY_ACCESS) { return EACCES; }
    match parent.link_child(&name, source) {
        Ok(()) => 0,
        // The directory cannot adopt an inode of another filesystem.
        Err(crate::fs::FsError::NotSupported) => EXDEV,
        Err(error) => error.to_errno(),
    }
}

// ---------------------------------------------------------------------------
// sys_readlinkat — read a symbolic link's target relative to a dirfd
// ---------------------------------------------------------------------------

pub unsafe fn sys_readlinkat(
    _dirfd: i32,
    path_ptr: *const u8,
    buf: *mut u8,
    bufsiz: usize,
) -> i64 {
    sys_readlink(path_ptr, buf, bufsiz)
}

// ---------------------------------------------------------------------------
// sys_readlink — read a symbolic link target
// ---------------------------------------------------------------------------

pub unsafe fn sys_readlink(path_ptr: *const u8, buf_ptr: *mut u8, bufsiz: usize) -> i64 {
    if bufsiz == 0 {
        return EINVAL;
    }
    if !validate_user_pointer(buf_ptr as u64, bufsiz) {
        return EFAULT;
    }
    let path_buf = match copy_path_from_user(path_ptr) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let path_text = crate::fs::decode_name_bytes(&path_buf);
    let path = path_text.as_str();
    let abs_path = super::vfs::resolve_to_absolute(path);
    let inode = match crate::fs::vfs_resolve_no_follow(&abs_path) {
        Ok(i) => i,
        Err(_) => return ENOENT,
    };
    if inode.inode_type() != crate::fs::InodeType::Symlink {
        return EINVAL; // EINVAL: not a symlink (POSIX requires EINVAL here)
    }
    // Read the symlink target by reading the inode's data.
    // The stored target is text; non-UTF-8 bytes go back out as raw bytes.
    let mut target_buf = alloc::vec![0u8; 4096];
    let read_len = inode.read_at(0, &mut target_buf).unwrap_or(0);
    let target = crate::fs::encode_name_text(&crate::fs::decode_name_bytes(&target_buf[..read_len]));
    let copy_len = target.len().min(bufsiz);
    match copy_to_user(buf_ptr, &target[..copy_len]) {
        Ok(()) => copy_len as i64,
        Err(error) => error,
    }
}

// ---------------------------------------------------------------------------
// sys_fchownat / sys_fchmodat — change ownership/mode relative to a dirfd
//
// Only AT_FDCWD and absolute paths are supported, like the other *at calls.
// ---------------------------------------------------------------------------

pub unsafe fn sys_fchownat(dirfd: i32, path: *const u8, uid: u32, gid: u32, _flags: i32) -> i64 {
    if dirfd != AT_FDCWD && dirfd >= 0 { return EBADF; }
    super::identity::sys_chown(path, uid, gid)
}

pub unsafe fn sys_fchmodat(dirfd: i32, path: *const u8, mode: u32, _flags: i32) -> i64 {
    if dirfd != AT_FDCWD && dirfd >= 0 { return EBADF; }
    super::identity::sys_chmod(path, mode)
}

// ---------------------------------------------------------------------------
// sys_fchdir — change working directory to a directory fd
// ---------------------------------------------------------------------------

pub unsafe fn sys_fchdir(fd: i32) -> i64 {
    if fd < 0 {
        return EBADF;
    }
    // The working directory is a path (`Process::cwd_path`). `open` records
    // the canonical path of a directory in its descriptor, and `rename`
    // keeps that path current, so it names this directory even after it or
    // a directory above it moved (POSIX: fchdir follows the directory).
    // A directory removed since it was opened keeps its last path: relative
    // paths then fail with ENOENT, as they do on Linux in a removed working
    // directory.
    let found: Option<(alloc::sync::Arc<dyn crate::fs::Inode>, Option<alloc::string::String>)> =
        crate::scheduler::with_scheduler(|scheduler| {
            let process = scheduler.current_process()?;
            let table = process.file_descriptor_table.lock();
            match table.get(fd as usize) {
                Some(crate::fs::vfs::FileDescriptor::InoFile { inode, directory_path, .. }) => {
                    Some((alloc::sync::Arc::clone(inode), directory_path.clone()))
                }
                _ => None,
            }
        });
    let (inode, directory_path) = match found {
        Some(pair) => pair,
        None => return EBADF,
    };
    match directory_path {
        Some(path) => super::vfs::change_working_directory(path, &inode),
        // Not a directory, or not opened by path (no way to name it).
        None if inode.inode_type() != crate::fs::InodeType::Directory => -20, // ENOTDIR
        None => EBADF,
    }
}

// ---------------------------------------------------------------------------
// sys_statx — extended file status
//
// Returns a statx struct with the fields that Bazzulto tracks.
// Missing fields (timestamps, block size, dev) are zeroed.
//
// Reference: Linux statx(2), struct statx layout (kernel/include/uapi/linux/stat.h).
// ---------------------------------------------------------------------------

/// Minimum statx mask bits Bazzulto can satisfy.
const STATX_TYPE:  u32 = 0x0001;
const STATX_MODE:  u32 = 0x0002;
const STATX_NLINK: u32 = 0x0004;
const STATX_UID:   u32 = 0x0008;
const STATX_GID:   u32 = 0x0010;
const STATX_SIZE:  u32 = 0x0200;
const STATX_INO:   u32 = 0x0100;
const STATX_ATIME: u32 = 0x0020;
const STATX_MTIME: u32 = 0x0040;
const STATX_CTIME: u32 = 0x0080;

pub unsafe fn sys_statx(
    _dirfd: i32,
    path_ptr: *const u8,
    _flags: i32,
    _mask: u32,
    buf: *mut u8,
) -> i64 {
    // struct statx is 256 bytes on Linux aarch64.
    const STATX_SIZE_BYTES: usize = 256;

    if !validate_user_pointer(buf as u64, STATX_SIZE_BYTES) {
        return EFAULT;
    }
    // Filled in the kernel and copied out once complete.
    let mut statx_buffer = [0u8; STATX_SIZE_BYTES];
    let statx_out = &mut statx_buffer[..];

    let path_buf = match copy_path_from_user(path_ptr) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let path_text = crate::fs::decode_name_bytes(&path_buf);
    let path = path_text.as_str();
    let abs_path = super::vfs::resolve_to_absolute(path);
    let inode = match crate::fs::vfs_resolve(&abs_path) {
        Ok(i) => i,
        Err(_) => match crate::fs::ramfs_find(&abs_path) {
            Some(data) => {
                // Synthesise a minimal statx for ramfs files.
                // stx_mask: SIZE | TYPE | MODE
                let mask = STATX_SIZE | STATX_TYPE | STATX_MODE;
                statx_out[0..4].copy_from_slice(&mask.to_le_bytes());
                // stx_size at offset 40
                let size = data.len() as u64;
                statx_out[40..48].copy_from_slice(&size.to_le_bytes());
                // stx_mode at offset 28 (regular file, 0644)
                let mode: u16 = 0o100644;
                statx_out[28..30].copy_from_slice(&mode.to_le_bytes());
                return match copy_to_user(buf, &statx_buffer) {
                    Ok(()) => 0,
                    Err(error) => error,
                };
            }
            None => return ENOENT,
        },
    };

    let stat = inode.stat();

    // stx_mask: everything we can fill
    let mask = STATX_TYPE | STATX_MODE | STATX_NLINK | STATX_UID | STATX_GID | STATX_SIZE | STATX_INO
        | STATX_ATIME | STATX_MTIME | STATX_CTIME;
    statx_out[0..4].copy_from_slice(&mask.to_le_bytes());

    // stx_nlink at offset 16
    statx_out[16..20].copy_from_slice(&(stat.nlinks as u32).to_le_bytes());

    // stx_uid, stx_gid at offsets 20, 24
    statx_out[20..24].copy_from_slice(&stat.uid.to_le_bytes());
    statx_out[24..28].copy_from_slice(&stat.gid.to_le_bytes());

    // stx_mode at offset 28 (includes file type bits from InodeStat::mode)
    let mode = stat.mode as u16;
    statx_out[28..30].copy_from_slice(&mode.to_le_bytes());

    // stx_ino at offset 32
    statx_out[32..40].copy_from_slice(&stat.inode_number.to_le_bytes());

    // stx_size at offset 40
    statx_out[40..48].copy_from_slice(&stat.size.to_le_bytes());

    // stx_atime at 64, stx_ctime at 96, stx_mtime at 112: { i64 sec; u32 nsec; i32 pad }.
    let [access, modify, change] = inode.times();
    for (offset, time) in [(64, access), (96, change), (112, modify)] {
        super::write_stat_times(statx_out, offset, &[time]);
    }

    match copy_to_user(buf, &statx_buffer) {
        Ok(()) => 0,
        Err(error) => error,
    }
}

// ---------------------------------------------------------------------------
// sys_readv — scatter-gather read
//
// struct iovec { void *iov_base; size_t iov_len; }  — two u64 fields on AArch64.
// ---------------------------------------------------------------------------

/// Copy `count` iovecs (`{ iov_base: u64, iov_len: u64 }`, 16 bytes each)
/// into the kernel as (base, length) pairs. The buffers they point to are
/// copied later, by sys_read / sys_write.
unsafe fn copy_iovec_array_from_user(iov_ptr: u64, count: usize) -> Result<alloc::vec::Vec<(u64, usize)>, i64> {
    const IOVEC_BYTES: usize = 16;
    let bytes = copy_bytes_from_user(iov_ptr as *const u8, count * IOVEC_BYTES)?;
    Ok(bytes.chunks_exact(IOVEC_BYTES).map(|entry| {
        let base = u64::from_le_bytes(entry[0..8].try_into().unwrap_or([0; 8]));
        let length = u64::from_le_bytes(entry[8..16].try_into().unwrap_or([0; 8]));
        (base, length as usize)
    }).collect())
}

pub unsafe fn sys_readv(fd: i32, iov_ptr: u64, iovcnt: i32) -> i64 {
    if fd < 0 || iovcnt < 0 || iovcnt > 1024 {
        return EINVAL;
    }
    let iov_vector = match copy_iovec_array_from_user(iov_ptr, iovcnt as usize) {
        Ok(vector) => vector,
        Err(error) => return error,
    };
    let mut total_read: i64 = 0;
    for (base, len) in iov_vector {
        if len == 0 {
            continue;
        }
        if !validate_user_pointer(base, len) {
            return EFAULT;
        }
        let result = super::io::sys_read(fd, base as *mut u8, len);
        if result < 0 {
            if total_read == 0 { return result; }
            break; // partial read — return bytes read so far
        }
        total_read += result;
        if (result as usize) < len {
            break; // short read — stop (EOF or pipe empty)
        }
    }
    total_read
}

// ---------------------------------------------------------------------------
// sys_writev — scatter-gather write
// ---------------------------------------------------------------------------

pub unsafe fn sys_writev(fd: i32, iov_ptr: u64, iovcnt: i32) -> i64 {
    if fd < 0 || iovcnt < 0 || iovcnt > 1024 {
        return EINVAL;
    }
    let iov_vector = match copy_iovec_array_from_user(iov_ptr, iovcnt as usize) {
        Ok(vector) => vector,
        Err(error) => return error,
    };
    let mut total_written: i64 = 0;
    for (base, len) in iov_vector {
        if len == 0 {
            continue;
        }
        if !validate_user_pointer(base, len) {
            return EFAULT;
        }
        let result = super::io::sys_write(fd, base as *const u8, len);
        if result < 0 {
            if total_written == 0 { return result; }
            break;
        }
        total_written += result;
    }
    total_written
}

// ---------------------------------------------------------------------------
// sys_pread64 — read from fd at a given offset without moving the file position
// ---------------------------------------------------------------------------

pub unsafe fn sys_pread64(fd: i32, buf_ptr: *mut u8, count: usize, offset: u64) -> i64 {
    if fd < 0 {
        return EBADF;
    }
    if !validate_user_pointer(buf_ptr as u64, count) {
        return EFAULT;
    }
    let fd_table_arc = crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process()
            .map(|p| alloc::sync::Arc::clone(&p.file_descriptor_table))
    });
    let fd_table_arc = match fd_table_arc {
        Some(arc) => arc,
        None => return EBADF,
    };
    // Read into a kernel buffer (a bigger request is a short read, as in
    // sys_read), then copy out once the descriptor table is unlocked.
    let mut bounce = match bounce_buffer_for_user(buf_ptr, count.min(1024 * 1024)) {
        Ok(buffer) => buffer,
        Err(error) => return error,
    };
    let guard = fd_table_arc.lock();
    let result = match guard.get(fd as usize) {
        Some(crate::fs::vfs::FileDescriptor::InoFile { inode, .. }) => {
            match inode.read_at(offset, &mut bounce) {
                Ok(n) => n as i64,
                Err(_) => EINVAL,
            }
        }
        Some(crate::fs::vfs::FileDescriptor::RamFsFile { data, .. }) => {
            let start = offset as usize;
            if start >= data.len() {
                return 0;
            }
            let available = &data[start..];
            let copy_len = available.len().min(bounce.len());
            bounce[..copy_len].copy_from_slice(&available[..copy_len]);
            copy_len as i64
        }
        Some(_) => ESPIPE, // pipes, ttys: POSIX says ESPIPE for pread on non-seekable
        None => EBADF,
    };
    drop(guard);
    if result > 0 {
        if let Err(error) = copy_to_user(buf_ptr, &bounce[..result as usize]) {
            return error;
        }
    }
    result
}

// ---------------------------------------------------------------------------
// sys_pwrite64 — write to fd at a given offset without moving the file position
// ---------------------------------------------------------------------------

pub unsafe fn sys_pwrite64(fd: i32, buf_ptr: *const u8, count: usize, offset: u64) -> i64 {
    if fd < 0 {
        return EBADF;
    }
    if !validate_user_pointer(buf_ptr as u64, count) {
        return EFAULT;
    }
    let fd_table_arc = crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process()
            .map(|p| alloc::sync::Arc::clone(&p.file_descriptor_table))
    });
    let fd_table_arc = match fd_table_arc {
        Some(arc) => arc,
        None => return EBADF,
    };
    let source = match copy_bytes_from_user(buf_ptr, count) {
        Ok(source) => source,
        Err(error) => return error,
    };
    let guard = fd_table_arc.lock();
    match guard.get(fd as usize) {
        Some(crate::fs::vfs::FileDescriptor::InoFile { inode, .. }) => {
            match inode.write_at(offset, &source) {
                Ok(n) => n as i64,
                Err(_) => EINVAL,
            }
        }
        Some(_) => ESPIPE,
        None => EBADF,
    }
}

// ---------------------------------------------------------------------------
// sys_renameat — rename relative to directory fds
//
// AT_FDCWD: delegates to existing sys_rename.
// Other dirfds: not yet supported (no path reconstruction from open dirfd).
// ---------------------------------------------------------------------------

pub unsafe fn sys_renameat(
    olddirfd: i32,
    oldpath_ptr: *const u8,
    newdirfd: i32,
    newpath_ptr: *const u8,
) -> i64 {
    // Both must be AT_FDCWD or absolute paths for now.
    if (olddirfd != AT_FDCWD && olddirfd >= 0) || (newdirfd != AT_FDCWD && newdirfd >= 0) {
        return EBADF;
    }
    super::vfs::sys_rename(oldpath_ptr, newpath_ptr)
}

// ---------------------------------------------------------------------------
// sys_times — return process and child times
//
// struct tms { clock_t tms_utime; tms_stime; tms_cutime; tms_cstime; }
// Each field is a u64 tick count.  Child cumulative times are 0 (not tracked).
//
// Reference: POSIX.1-2017 times(2).
// ---------------------------------------------------------------------------

pub unsafe fn sys_times(buf_ptr: *mut u64) -> i64 {
    if buf_ptr.is_null() || !validate_user_pointer(buf_ptr as u64, 4 * core::mem::size_of::<u64>()) {
        return EFAULT;
    }
    let times = crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process()
            .map(|p| [p.user_ticks, p.sys_time_ticks, p.children_user_ticks, p.children_sys_ticks])
            .unwrap_or([0; 4])
    });
    // tms_utime, tms_stime, tms_cutime, tms_cstime.
    if let Err(error) = put_user(buf_ptr as *mut [u64; 4], times) {
        return error;
    }
    // Return value: elapsed real time in ticks since an arbitrary epoch.
    crate::platform::qemu_virt::timer::current_tick() as i64
}

// ---------------------------------------------------------------------------
// sys_getgroups — return supplementary group IDs
//
// Bazzulto uses a single-GID model.  Returns 0 groups (all processes have
// egid as their sole group).  Per POSIX: if size == 0, return number of groups.
// ---------------------------------------------------------------------------

pub unsafe fn sys_getgroups(size: i32, _list: *mut u32) -> i64 {
    // We have 0 supplementary groups beyond the primary gid.
    let _ = size;
    0
}

// ---------------------------------------------------------------------------
// sys_getpgid — return process group ID of a process
// ---------------------------------------------------------------------------

pub unsafe fn sys_getpgid_syscall(pid: i32) -> i64 {
    crate::scheduler::with_scheduler(|scheduler| {
        let target_pid = if pid == 0 {
            scheduler.current_pid()
        } else {
            crate::process::Pid::new(pid as u16, 1)
        };
        scheduler.process(target_pid)
            .map(|p| p.pgid as i64)
            .unwrap_or(ESRCH)
    })
}

// ---------------------------------------------------------------------------
// sys_clock_settime — set a clock
//
// Only root can set the realtime clock.  Bazzulto does not support setting
// the hardware RTC from userspace yet.  Returns EPERM for all callers.
// ---------------------------------------------------------------------------

pub unsafe fn sys_clock_settime(_clk_id: i32, _tp: *const u64) -> i64 { EPERM }

// ---------------------------------------------------------------------------
// POSIX interval timers (timer_create / timer_settime / timer_gettime / timer_delete)
//
// A full per-process timer queue requires a heap and signal routing infrastructure
// that does not yet exist.  Returns ENOSYS until implemented.
// ---------------------------------------------------------------------------

pub unsafe fn sys_timer_create(_clk: i32, _evp: u64, _timerid: *mut i32) -> i64 { ENOSYS }
pub unsafe fn sys_timer_settime(_id: i32, _flags: i32, _new: u64, _old: u64) -> i64 { ENOSYS }
pub unsafe fn sys_timer_gettime(_id: i32, _cur: u64) -> i64 { ENOSYS }
pub unsafe fn sys_timer_delete(_id: i32) -> i64 { ENOSYS }

// ---------------------------------------------------------------------------
// sys_setitimer / sys_getitimer — BSD interval timers
//
// ITIMER_REAL (0): mapped to the existing alarm_deadline_tick mechanism.
//   Delivers SIGALRM on expiry.  Interval (it_interval) is not yet supported
//   (the timer does not re-arm automatically).
// ITIMER_VIRTUAL (1), ITIMER_PROF (2): require per-tick user-time tracking;
//   not implemented yet.
//
// struct itimerval { timeval it_interval; timeval it_value; }
// struct timeval   { i64 tv_sec; i64 tv_usec; }
// Each itimerval = 32 bytes (4 × i64).
//
// Reference: POSIX.1-2017 setitimer(2).
// ---------------------------------------------------------------------------

const ITIMER_REAL: i32 = 0;

pub unsafe fn sys_setitimer(which: i32, new_ptr: u64, old_ptr: u64) -> i64 {
    if which != ITIMER_REAL {
        return ENOSYS;
    }
    let now_tick = crate::platform::qemu_virt::timer::current_tick();

    // Read the new itimerval from userspace (it_interval then it_value, 32 bytes).
    let (new_sec, new_usec) = if new_ptr != 0 {
        // it_interval.tv_sec, it_interval.tv_usec, it_value.tv_sec, it_value.tv_usec.
        let [_, _, sec, usec] = match get_user(new_ptr as *const [i64; 4]) {
            Ok(value) => value,
            Err(error) => return error,
        };
        (sec.max(0) as u64, usec.max(0) as u64)
    } else {
        (0, 0)
    };

    // User memory is written only after the scheduler lock is released, so a
    // copy-on-write fault on `old_ptr` can be served.
    let remaining_ticks = crate::scheduler::with_scheduler(|scheduler| {
        let process = scheduler.current_process_mut()?;
        let remaining_ticks = process.alarm_deadline_tick.saturating_sub(now_tick);
        if new_sec == 0 && new_usec == 0 {
            process.alarm_deadline_tick = 0; // cancel
        } else {
            let total_ms = new_sec.saturating_mul(1_000)
                .saturating_add(new_usec / 1_000);
            let ticks = (total_ms + crate::platform::qemu_virt::timer::TICK_INTERVAL_MS - 1)
                / crate::platform::qemu_virt::timer::TICK_INTERVAL_MS;
            process.alarm_deadline_tick = now_tick + ticks;
        }
        Some(remaining_ticks)
    });
    let remaining_ticks = match remaining_ticks {
        Some(ticks) => ticks,
        None => return ESRCH,
    };

    if old_ptr != 0 {
        let rem_ms = remaining_ticks * crate::platform::qemu_virt::timer::TICK_INTERVAL_MS;
        // it_interval = {0, 0} (no auto-repeat yet); it_value = remaining.
        let old = [0, 0, (rem_ms / 1_000) as i64, ((rem_ms % 1_000) * 1_000) as i64];
        if let Err(error) = put_user(old_ptr as *mut [i64; 4], old) {
            return error;
        }
    }
    0
}

pub unsafe fn sys_getitimer(which: i32, cur_ptr: u64) -> i64 {
    if which != ITIMER_REAL {
        return ENOSYS;
    }
    if cur_ptr == 0 || !validate_user_pointer(cur_ptr, 32) {
        return EFAULT;
    }
    let now_tick = crate::platform::qemu_virt::timer::current_tick();
    let remaining_ticks = crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process()
            .map(|p| {
                if p.alarm_deadline_tick > now_tick {
                    p.alarm_deadline_tick - now_tick
                } else {
                    0
                }
            })
            .unwrap_or(0)
    });
    let rem_ms   = remaining_ticks * crate::platform::qemu_virt::timer::TICK_INTERVAL_MS;
    let rem_sec  = (rem_ms / 1_000) as i64;
    let rem_usec = ((rem_ms % 1_000) * 1_000) as i64;
    // it_interval = {0, 0}, it_value = remaining.
    match put_user(cur_ptr as *mut [i64; 4], [0, 0, rem_sec, rem_usec]) {
        Ok(()) => 0,
        Err(error) => error,
    }
}
