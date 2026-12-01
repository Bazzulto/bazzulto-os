// vfs.rs — VFS-related syscall implementations.
//
// Syscalls: chdir, getcwd, umask, mkdir, rmdir, rename, getdents64,
//           truncate_fd, fsync, mkfifo, mount, getmounts
// Helpers:  resolve_to_absolute, resolve_to_absolute_at, copy_user_path_at,
//           change_working_directory, follow_renamed_directories

use super::*;

// ---------------------------------------------------------------------------
// sys_poll — wait for events on file descriptors
//
// ABI: poll(fds, nfds, timeout_ms)
//
// struct pollfd (3 × u32 = 12 bytes each, but we use u64 layout for simplicity):
//   fds[i*2+0]: fd (lower 32 bits) | events (upper 32 bits)
//   fds[i*2+1]: revents (lower 32 bits, filled in by kernel)
//
// Events supported:
//   POLLIN  (0x0001) — data available to read
//   POLLOUT (0x0004) — space available to write
//
// Simplified implementation:
//   - Returns immediately with all requested events satisfied (always ready).
//   - Proper blocking poll requires an event queue (Fase 9).
// ---------------------------------------------------------------------------

const POLLIN:  u16 = 0x0001;
const POLLOUT: u16 = 0x0004;
const POLLERR: u16 = 0x0008;
const POLLHUP: u16 = 0x0010;
const POLLNVAL: u16 = 0x0020;

// ---------------------------------------------------------------------------
// Phase 9 — VFS syscalls
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// sys_chdir — change working directory
//
// The working directory is the path string `Process::cwd_path` and nothing
// else (see its comment). chdir resolves the new path exactly the way every
// other system call will resolve a relative path afterwards, through
// `resolve_to_absolute` and the mount table, so a directory chdir accepts is
// the directory that `open`, `mkdir`, `rename` and `chmod` then use.
//
// The path stored is the canonical one the walk produced: no `.`, `..` or
// symbolic links. chdir is physical, as POSIX requires of the system call
// (the shell's `cd -L` is a shell feature; Bazzulto's sh does `cd -P`).
// So `cd link; cd ..` lands in the parent of the link's target.
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_chdir(path_ptr: *const u8) -> i64 {
    let buf = match copy_path_from_user(path_ptr) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let path_text = crate::fs::decode_name_bytes(&buf);
    let (canonical_path, inode) = match crate::fs::vfs_resolve_with_path(&resolve_to_absolute(path_text.as_str())) {
        Ok(found) => found,
        Err(err) => return err.to_errno(),
    };
    change_working_directory(canonical_path, &inode)
}

/// Make the directory `inode`, whose canonical path is `canonical_path`,
/// the working directory of the current process (chdir, fchdir).
pub(super) unsafe fn change_working_directory(
    canonical_path: alloc::string::String,
    inode: &alloc::sync::Arc<dyn crate::fs::Inode>,
) -> i64 {
    if inode.inode_type() != crate::fs::InodeType::Directory {
        return -20; // ENOTDIR
    }
    crate::scheduler::with_scheduler(|scheduler| {
        if let Some(process) = scheduler.current_process_mut() {
            process.cwd_path = canonical_path;
            0
        } else {
            ESRCH
        }
    })
}

/// Turn a user path into an absolute path for the mount table: a relative
/// path is put after the process's `cwd_path`.
///
/// The result is also made canonical as far as it exists: every component
/// but the last is resolved physically (`vfs_resolve_parent_with_path`), so
/// callers that compare the text (`/dev/ptmx`, kernel-exec-only paths, the
/// Binary Permission Model) see one spelling for one file. The last
/// component is kept as written, which is what lstat, readlink, rename,
/// unlink and create need. When the walk fails, the joined text is returned
/// unchanged, `..` included, so that the caller's own resolution fails with
/// the same error. Folding `..` as text here would make `missing/..`
/// succeed.
pub(crate) fn resolve_to_absolute(path: &str) -> alloc::string::String {
    let cwd = unsafe { crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process()
            .map(|p| p.cwd_path.clone())
            .unwrap_or_else(|| alloc::string::String::from("/"))
    }) };
    absolute_from(&cwd, path)
}

/// `resolve_to_absolute` for the `*at` system calls: a relative path starts
/// at the directory open on `dirfd` instead of the working directory, unless
/// `dirfd` is `AT_FDCWD`. An absolute path ignores `dirfd` altogether, even
/// an invalid one (POSIX.1-2017 openat: "If path is absolute, fd is
/// ignored").
///
/// Errors (POSIX.1-2017 openat, fstatat, ...):
/// - an empty path is `ENOENT` (`AT_EMPTY_PATH` is handled by the callers
///   that accept it, before they get here);
/// - a relative path with a `dirfd` that is not open is `EBADF`;
/// - a relative path with a `dirfd` open on something other than a
///   directory is `ENOTDIR`.
///
/// The directory is named by the canonical path `open` recorded in the
/// descriptor (`FileDescriptor::InoFile::directory_path`, kept current by
/// `rename`), the same one `fchdir` uses. The path is resolved from `/`
/// through the mount table like any other: a walk starting at the
/// directory's inode would not enter a volume mounted below it, nor climb
/// out of its own volume with `..`.
pub(crate) fn resolve_to_absolute_at(dirfd: i32, path: &str) -> Result<alloc::string::String, i64> {
    if path.is_empty() {
        return Err(ENOENT);
    }
    if path.starts_with('/') {
        return Ok(absolute_from("/", path));
    }
    let base = unsafe { starting_directory(dirfd) }?;
    Ok(absolute_from(&base, path))
}

/// Copy a path argument from user memory, decode it (`decode_name_bytes`)
/// and make it absolute relative to `dirfd` (`resolve_to_absolute_at`).
/// Every path-taking system call starts with this; the ones without a
/// `dirfd` of their own pass `AT_FDCWD`.
pub(super) unsafe fn copy_user_path_at(dirfd: i32, path_ptr: *const u8) -> Result<alloc::string::String, i64> {
    let bytes = copy_path_from_user(path_ptr)?;
    resolve_to_absolute_at(dirfd, &crate::fs::decode_name_bytes(&bytes))
}

/// The canonical path of the directory a relative `*at` path starts from:
/// the working directory for `AT_FDCWD`, else the directory open on `dirfd`.
unsafe fn starting_directory(dirfd: i32) -> Result<alloc::string::String, i64> {
    crate::scheduler::with_scheduler(|scheduler| {
        let process = scheduler.current_process().ok_or(ESRCH)?;
        if dirfd == AT_FDCWD {
            return Ok(process.cwd_path.clone());
        }
        if dirfd < 0 {
            return Err(EBADF);
        }
        let table = process.file_descriptor_table.lock();
        match table.get(dirfd as usize) {
            None => Err(EBADF),
            // `open` records a path only for a directory.
            Some(crate::fs::vfs::FileDescriptor::InoFile { directory_path: Some(path), .. }) => Ok(path.lock().clone()),
            // A directory opened by a `//scheme:` path has no path in the
            // tree to start from, as for fchdir.
            Some(crate::fs::vfs::FileDescriptor::InoFile { inode, .. })
                if inode.inode_type() == crate::fs::InodeType::Directory => Err(EBADF),
            // A file, pipe, socket or terminal.
            Some(_) => Err(ENOTDIR),
        }
    })
}

/// Put `path` after `base` unless it is absolute, then make every component
/// but the last canonical (see `resolve_to_absolute`).
fn absolute_from(base: &str, path: &str) -> alloc::string::String {
    let joined = if path.starts_with('/') {
        alloc::string::String::from(path)
    } else {
        alloc::format!("{}/{}", base.trim_end_matches('/'), path)
    };
    match unsafe { crate::fs::vfs_resolve_parent_with_path(&joined) } {
        Ok((_, parent_path, name)) => join_path(&parent_path, &name),
        Err(_) => joined,
    }
}

/// `parent/name`, where the name `"."` stands for the parent itself (how
/// `vfs_resolve_parent_with_path` reports `/` and mount points).
fn join_path(parent_path: &str, name: &str) -> alloc::string::String {
    if name == "." {
        alloc::string::String::from(parent_path)
    } else if parent_path == "/" {
        alloc::format!("/{}", name)
    } else {
        alloc::format!("{}/{}", parent_path, name)
    }
}

/// After directories moved, rewrite every path that went through them: the
/// working directory of every process and the path remembered by every
/// open directory (`FileDescriptor::InoFile::directory_path`). Without this
/// a process inside the directory, or holding it open for fchdir, would
/// keep the old name, which no longer exists or is now another file.
/// POSIX: the working directory and an open directory follow the directory.
///
/// `moves` holds (old canonical path, new canonical path) pairs: one for a
/// rename, two for RENAME_EXCHANGE, where each directory takes the other's
/// name. A path is rewritten by the first pair it lies under, and only
/// once: threads share a descriptor table, and descriptors share an open
/// directory (`dup`, `fork`), so the same path is reached several times,
/// and a second rewrite would undo an exchange.
unsafe fn follow_renamed_directories(moves: &[(&str, &str)]) {
    let rename_in = |path: &mut alloc::string::String| {
        for &(old_path, new_path) in moves {
            let below = path.len() > old_path.len()
                && path.starts_with(old_path)
                && path.as_bytes()[old_path.len()] == b'/';
            if path.as_str() == old_path || below {
                *path = alloc::format!("{}{}", new_path, &path[old_path.len()..]);
                return;
            }
        }
    };
    crate::scheduler::with_scheduler(|scheduler| {
        let mut paths_done: alloc::vec::Vec<*const ()> = alloc::vec::Vec::new();
        for process in scheduler.processes_mut() {
            rename_in(&mut process.cwd_path);
            process.file_descriptor_table.lock().for_each_directory_path(|path| {
                let address = alloc::sync::Arc::as_ptr(path) as *const ();
                if !paths_done.contains(&address) {
                    paths_done.push(address);
                    rename_in(&mut path.lock());
                }
            });
        }
    });
}

// ---------------------------------------------------------------------------
// sys_getcwd — return working directory path

pub(super) unsafe fn sys_getcwd(buf_ptr: *mut u8, buf_len: usize) -> i64 {
    if buf_len == 0 {
        return EINVAL;
    }
    if !validate_user_pointer(buf_ptr as u64, buf_len) {
        return EFAULT;
    }

    let cwd_path = crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process()
            .map(|p| p.cwd_path.clone())
            .unwrap_or_else(|| alloc::string::String::from("/"))
    });

    let path_bytes = crate::fs::encode_name_text(&cwd_path);
    // Write path bytes + NUL terminator into the user buffer.
    let copy_len = path_bytes.len().min(buf_len - 1);
    let mut terminated = path_bytes;
    terminated.truncate(copy_len);
    terminated.push(0); // NUL terminator
    match copy_to_user(buf_ptr, &terminated) {
        Ok(()) => (copy_len + 1) as i64, // return length including NUL
        Err(error) => error,
    }
}

// ---------------------------------------------------------------------------
// sys_umask — set and return the file creation mask
// ---------------------------------------------------------------------------
//
// umask(mask) → old_mask
//
// Sets the per-process file creation mask.  New files and directories have the
// bits in `mask` cleared from the mode argument passed to open() and mkdir().
// Returns the previous umask value.
//
// Only the lower 9 permission bits (0o777) of mask are significant; the
// upper bits (file type) are always ignored.
//
// Reference: POSIX.1-2017 §2.5.3.3 (File Creation Mask).

pub(super) unsafe fn sys_umask(mask: u32) -> i64 {
    crate::scheduler::with_scheduler(|scheduler| {
        match scheduler.current_process_mut() {
            Some(process) => {
                let old = process.umask;
                process.umask = mask & 0o777;
                old as i64
            }
            None => 0,
        }
    })
}

// ---------------------------------------------------------------------------
// sys_mkdir — create directory (mkdir, and mkdirat with a `dirfd`)
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_mkdir(dirfd: i32, path_ptr: *const u8, mode: u32) -> i64 {
    let path_abs = match copy_user_path_at(dirfd, path_ptr) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let path = path_abs.as_str();

    let (parent, dir_name) = match crate::fs::vfs_resolve_parent(path) {
        Ok(pair) => pair,
        Err(err) => return err.to_errno(),
    };

    // DAC: POSIX mkdir(2) requires write+execute on the parent directory.
    {
        // Outside the scheduler lock: stat() may sleep on the disk.
        let parent_stat = parent.stat();
        let denied = crate::scheduler::with_scheduler(|scheduler| {
            match scheduler.current_process() {
                Some(p) => crate::fs::vfs_check_access(
                    &parent_stat, p.euid, p.egid,
                    &p.supplemental_groups, p.ngroups,
                    crate::fs::ACCESS_WRITE | crate::fs::ACCESS_EXECUTE,
                ).is_err(),
                None => false,
            }
        });
        if denied { return EACCES; }
    }

    let umask = crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process().map(|p| p.umask).unwrap_or(0o022)
    });
    // Directory type bits (0o040000) | permission bits with umask applied.
    let effective_mode = (0o040000u64)
        | (((mode as u64) & 0o777) & !((umask as u64) & 0o777));

    match parent.mkdir(&dir_name) {
        Ok(inode) => {
            let _ = inode.set_mode(effective_mode);
            super::give_to_current_process(&*inode);
            0
        }
        Err(err) => err.to_errno(),
    }
}

// ---------------------------------------------------------------------------
// sys_rmdir — remove directory (rmdir, and unlinkat with AT_REMOVEDIR)
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_rmdir(dirfd: i32, path_ptr: *const u8) -> i64 {
    let path_abs = match copy_user_path_at(dirfd, path_ptr) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let (parent, dir_name) = match crate::fs::vfs_resolve_parent(&path_abs) {
        Ok(pair) => pair,
        Err(err) => return err.to_errno(),
    };

    // DAC: POSIX rmdir(2) requires write+execute on the parent directory.
    {
        // Outside the scheduler lock: stat() may sleep on the disk.
        let parent_stat = parent.stat();
        let denied = crate::scheduler::with_scheduler(|scheduler| {
            match scheduler.current_process() {
                Some(p) => crate::fs::vfs_check_access(
                    &parent_stat, p.euid, p.egid,
                    &p.supplemental_groups, p.ngroups,
                    crate::fs::ACCESS_WRITE | crate::fs::ACCESS_EXECUTE,
                ).is_err(),
                None => false,
            }
        });
        if denied { return EACCES; }
    }

    // Verify the target is a directory before unlinking.
    let target = match parent.lookup(&dir_name) {
        Some(inode) => inode,
        None => return ENOENT,
    };
    if target.inode_type() != crate::fs::InodeType::Directory {
        return -20; // ENOTDIR
    }
    // Held across the unlink, it would keep the directory as an orphan.
    drop(target);

    match parent.unlink(&dir_name) {
        Ok(()) => 0,
        Err(err) => err.to_errno(),
    }
}

// ---------------------------------------------------------------------------
// sys_rename — rename or move a file/directory (rename, and renameat with
// a directory descriptor for each path). renameat2 shares the entry; its
// flags (RENAME_NOREPLACE, RENAME_EXCHANGE) are not implemented.
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_rename(
    old_dirfd: i32,
    old_ptr: *const u8,
    new_dirfd: i32,
    new_ptr: *const u8,
    flags: u32,
) -> i64 {
    use crate::fs::inode::{RENAME_EXCHANGE, RENAME_NOREPLACE};
    // renameat2(2): unknown flags, or both of the two that exclude each
    // other, are EINVAL (RENAME_WHITEOUT is an overlayfs flag: unknown here).
    if flags & !(RENAME_NOREPLACE | RENAME_EXCHANGE) != 0
        || flags == RENAME_NOREPLACE | RENAME_EXCHANGE
    {
        return EINVAL;
    }
    let (old_path_abs, new_path_abs) = match (copy_user_path_at(old_dirfd, old_ptr), copy_user_path_at(new_dirfd, new_ptr)) {
        (Ok(old_path), Ok(new_path)) => (old_path, new_path),
        (Err(error), _) | (_, Err(error)) => return error,
    };
    let (old_path, new_path) = (old_path_abs.as_str(), new_path_abs.as_str());

    // Resolve source. A symbolic link is renamed itself, not its target.
    let source_inode = match crate::fs::vfs_resolve_no_follow(old_path) {
        Ok(inode) => inode,
        Err(err) => return err.to_errno(),
    };
    let source_is_directory = source_inode.inode_type() == crate::fs::InodeType::Directory;

    // Resolve source parent to unlink.
    let (old_parent, old_name) = match crate::fs::vfs_resolve_parent(old_path) {
        Ok(pair) => pair,
        Err(err) => return err.to_errno(),
    };

    // Resolve destination parent to link.
    let (new_parent, new_name) = match crate::fs::vfs_resolve_parent(new_path) {
        Ok(pair) => pair,
        Err(err) => return err.to_errno(),
    };

    // POSIX rename(2): write and search permission on both directories.
    let parent_access = crate::fs::ACCESS_WRITE | crate::fs::ACCESS_EXECUTE;
    if !super::current_process_may(&old_parent.stat(), parent_access)
        || !super::current_process_may(&new_parent.stat(), parent_access)
    {
        return EACCES;
    }

    // What the new name holds now. RENAME_EXCHANGE needs it (ENOENT if
    // there is nothing to exchange with); RENAME_NOREPLACE refuses it.
    let existing = new_parent.lookup(&new_name);
    let target_is_directory = existing.as_ref()
        .is_some_and(|inode| inode.inode_type() == crate::fs::InodeType::Directory);
    if flags & RENAME_EXCHANGE != 0 && existing.is_none() {
        return ENOENT;
    }
    if flags & RENAME_NOREPLACE != 0 && existing.is_some() {
        return EEXIST;
    }
    // A directory cannot move below itself, and an exchange cannot swap a
    // directory with something inside it: either would cut a subtree loose
    // from the root, a loop no walk can leave (POSIX.1-2017 rename():
    // EINVAL "The new directory pathname contains a path prefix that names
    // the old directory"; renameat2(2) RENAME_EXCHANGE). Btrfs checks it
    // again under its volume lock; tmpfs relies on this check. Both paths
    // are canonical up to their last name, so comparing them as text is
    // exact.
    let is_below = |path: &str, directory: &str| {
        path.len() > directory.len() && path.starts_with(directory) && path.as_bytes()[directory.len()] == b'/'
    };
    if (source_is_directory && is_below(new_path, old_path))
        || (flags & RENAME_EXCHANGE != 0 && target_is_directory && is_below(old_path, new_path))
    {
        return EINVAL;
    }

    // One atomic step where the filesystem offers it (Btrfs, which also
    // checks the flags again under its volume lock); otherwise link and
    // unlink, which cannot be interrupted on tmpfs: its operations never
    // sleep, so nothing else runs between the check above and the change.
    match old_parent.rename_child(&old_name, &new_parent, &new_name, flags) {
        Ok(()) => {}
        Err(crate::fs::FsError::NotSupported) if flags & RENAME_EXCHANGE != 0 => {
            let Some(target_inode) = existing else { return ENOENT };
            // Each name now leads to the other inode. A file system that
            // cannot link an inode by reference has no way to do this.
            if let Err(err) = new_parent.link_child(&new_name, source_inode) {
                return if err == crate::fs::FsError::NotSupported { EINVAL } else { err.to_errno() };
            }
            if let Err(err) = old_parent.link_child(&old_name, target_inode) {
                return err.to_errno();
            }
        }
        Err(crate::fs::FsError::NotSupported) => {
            match new_parent.link_child(&new_name, source_inode) {
                Ok(()) => {}
                // The destination filesystem cannot take an inode of another one.
                Err(crate::fs::FsError::NotSupported) => return -18, // EXDEV
                Err(err) => return err.to_errno(),
            }
            if let Err(err) = old_parent.unlink(&old_name) {
                return err.to_errno();
            }
        }
        Err(err) => return err.to_errno(),
    }
    // old_path and new_path are canonical up to their last name
    // (resolve_to_absolute), which is how cwd_path and remembered
    // directory paths spell them.
    match (source_is_directory, flags & RENAME_EXCHANGE != 0 && target_is_directory) {
        (true, true) => follow_renamed_directories(&[(old_path, new_path), (new_path, old_path)]),
        (true, false) => follow_renamed_directories(&[(old_path, new_path)]),
        (false, true) => follow_renamed_directories(&[(new_path, old_path)]),
        (false, false) => {}
    }
    0
}

// ---------------------------------------------------------------------------
// sys_getdents64 — read directory entries
//
// Kernel-internal dirent64 layout (matches Linux struct linux_dirent64):
//   u64  d_ino         — inode number
//   u64  d_off         — opaque offset (entry index)
//   u16  d_reclen      — size of this record
//   u8   d_type        — file type (DT_REG=8, DT_DIR=4, DT_CHR=2)
//   u8[] d_name        — NUL-terminated name
//
// Total header before name: 8+8+2+1 = 19 bytes; padded to 8-byte alignment.
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_getdents64(fd: i32, buf_ptr: *mut u8, buf_len: usize) -> i64 {
    if fd < 0 {
        return EBADF;
    }
    // Records are built in a kernel buffer and copied out at the end.
    let mut records = match bounce_buffer_for_user(buf_ptr, buf_len) {
        Ok(buffer) => buffer,
        Err(error) => return error,
    };

    // Get the inode and current position from the InoFile descriptor; the
    // directory is read (possibly from disk) with no table lock held.
    let description = current_file(fd);
    let maybe = match description.as_deref() {
        Some(crate::fs::vfs::FileDescriptor::InoFile { inode, position, .. }) => {
            Some((inode.clone(), position.get() as usize))
        }
        _ => None,
    };

    let (inode, start_index) = match maybe {
        Some(pair) => pair,
        None => return EBADF,
    };

    if inode.inode_type() != crate::fs::InodeType::Directory {
        return -20; // ENOTDIR
    }

    let mut written: usize = 0;
    let mut index = start_index;

    loop {
        let entry = match inode.readdir(index) {
            Some(e) => e,
            None => break,
        };

        let name_bytes = crate::fs::encode_name_text(&entry.name);
        // Header: d_ino(8) + d_off(8) + d_reclen(2) + d_type(1) = 19 bytes.
        const HEADER_SIZE: usize = 19;
        let record_size = (HEADER_SIZE + name_bytes.len() + 1 + 7) & !7;

        if written + record_size > buf_len {
            if written == 0 {
                return EINVAL; // buffer too small for even one entry
            }
            break;
        }
        index += 1;

        let record = &mut records[written..written + record_size];
        record[0..8].copy_from_slice(&entry.inode_number.to_le_bytes());
        record[8..16].copy_from_slice(&(index as u64).to_le_bytes());
        record[16..18].copy_from_slice(&(record_size as u16).to_le_bytes());
        let dtype: u8 = match entry.inode_type {
            crate::fs::InodeType::Directory   => 4,
            crate::fs::InodeType::RegularFile => 8,
            crate::fs::InodeType::CharDevice  => 2,
            // DT_FIFO = 1 (Linux d_type value for named pipes).
            crate::fs::InodeType::Fifo        => 1,
            // DT_LNK = 10 (Linux d_type value for symbolic links).
            crate::fs::InodeType::Symlink     => 10,
        };
        record[18] = dtype;
        record[19..19 + name_bytes.len()].copy_from_slice(&name_bytes);
        record[19 + name_bytes.len()..].fill(0); // NUL and padding

        written += record_size;
    }

    // The position moves only once the records reached the caller.
    if let Err(error) = copy_to_user(buf_ptr, &records[..written]) {
        return error;
    }

    // Update position in the FD table.
    if let Some(crate::fs::vfs::FileDescriptor::InoFile { position, .. }) = description.as_deref() {
        position.set(index as u64);
    }

    written as i64
}

// ---------------------------------------------------------------------------
// sys_truncate — truncate a file by path (Linux truncate(2) ABI)
//
// Linux syscall 45 / Bazzulto syscall TRUNCATE:
//   arg0 = path (NUL-terminated C string pointer)
//   arg1 = new length (u64)
//
// Reference: POSIX.1-2017 truncate(2).
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_truncate(path_ptr: *const u8, length: u64) -> i64 {
    let buf = match copy_path_from_user(path_ptr) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let path_text = crate::fs::decode_name_bytes(&buf);
    let path = path_text.as_str();

    let abs_path = resolve_to_absolute(path);
    let inode = match crate::fs::vfs_resolve(&abs_path) {
        Ok(i) => i,
        Err(e) => return e.to_errno(),
    };
    match inode.truncate(length) {
        Ok(()) => 0,
        Err(e) => e.to_errno(),
    }
}

// ---------------------------------------------------------------------------
// sys_truncate_fd — truncate an open file by file descriptor (ftruncate ABI)
//
// Called by posix_abi::sys_ftruncate (syscall FTRUNCATE).
// Reference: POSIX.1-2017 ftruncate(2).
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_truncate_fd(fd: i32, new_size: u64) -> i64 {
    if fd < 0 {
        return EBADF;
    }

    let inode = {
        let fd_table_arc = crate::scheduler::with_scheduler(|scheduler| {
            scheduler.current_process()
                .map(|p| alloc::sync::Arc::clone(&p.file_descriptor_table))
        });
        fd_table_arc.and_then(|arc| {
            let guard = arc.lock();
            if let Some(crate::fs::vfs::FileDescriptor::InoFile { inode, .. }) =
                guard.get(fd as usize)
            {
                Some(inode.clone())
            } else {
                None
            }
        })
    };

    match inode {
        Some(inode) => match inode.truncate(new_size) {
            Ok(()) => 0,
            Err(err) => err.to_errno(),
        },
        None => EBADF,
    }
}

// ---------------------------------------------------------------------------
// sys_sync — flush every mounted file system (POSIX.1-2017 sync(2))
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_sync() -> i64 {
    crate::fs::vfs_sync_all();
    0
}

// ---------------------------------------------------------------------------
// sys_fsync — flush file data to storage
//
// On Btrfs this commits the whole volume (`BtrfsInode::fsync`); fdatasync
// and syncfs reach the same code.
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_fsync(fd: i32) -> i64 {
    if fd < 0 {
        return EBADF;
    }

    let inode = {
        let fd_table_arc = crate::scheduler::with_scheduler(|scheduler| {
            scheduler.current_process()
                .map(|p| alloc::sync::Arc::clone(&p.file_descriptor_table))
        });
        fd_table_arc.and_then(|arc| {
            let guard = arc.lock();
            if let Some(crate::fs::vfs::FileDescriptor::InoFile { inode, .. }) =
                guard.get(fd as usize)
            {
                Some(inode.clone())
            } else {
                None
            }
        })
    };

    match inode {
        Some(inode) => match inode.fsync() {
            Ok(()) => 0,
            Err(err) => err.to_errno(),
        },
        None => EBADF,
    }
}

/// Create a named FIFO or socket at `path`, the way every new name is made:
/// the path is taken relative to the working directory, the caller must be
/// allowed to add an entry to the parent, and the node belongs to the caller
/// with `mode` less the umask.
///
/// `node` is the in-memory object to link. A tmpfs directory stores it as
/// is; a Btrfs directory writes an `S_IFIFO`/`S_IFSOCK` inode to disk
/// instead and hands back a node that finds `node`'s kind of object by that
/// inode (`fs::fifo`, `ipc::socket`). Returns what a lookup of the new name
/// now gives, or a negative errno (`EEXIST` when the name is taken).
pub(crate) unsafe fn make_special_node(
    path: &str,
    node: alloc::sync::Arc<dyn crate::fs::Inode>,
    mode: u32,
) -> Result<alloc::sync::Arc<dyn crate::fs::Inode>, i64> {
    const PARENT_MODIFY_ACCESS: u32 = crate::fs::ACCESS_WRITE | crate::fs::ACCESS_EXECUTE;
    let absolute = resolve_to_absolute(path);
    let (parent, name) = crate::fs::vfs_resolve_parent(&absolute).map_err(|error| error.to_errno())?;
    if !current_process_may(&parent.stat(), PARENT_MODIFY_ACCESS) {
        return Err(EACCES);
    }
    parent.link_child(&name, node).map_err(|error| error.to_errno())?;
    let created = parent.lookup(&name).ok_or(EIO)?;
    let umask = crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process().map(|process| process.umask).unwrap_or(0o022)
    });
    let file_type = created.stat().mode as u32 & 0o170000;
    let _ = created.set_mode((file_type | (mode & 0o777 & !umask)) as u64);
    give_to_current_process(&*created);
    Ok(created)
}

/// `mkfifo(path_ptr, mode) → i64`
///
/// Creates a named pipe. Every `open()` of it shares one ring buffer
/// (`fs::fifo`). Returns 0 on success, negative errno on error.
///
/// # Safety
/// `path_ptr` must be a valid user-space NUL-terminated string pointer.
pub(super) unsafe fn sys_mkfifo(path_ptr: *const u8, mode: u32) -> i64 {
    let buf = match copy_path_from_user(path_ptr) {
        Ok(path) => path,
        Err(error) => return error,
    };
    if buf.is_empty() {
        return ENOENT;
    }
    let path_text = crate::fs::decode_name_bytes(&buf);
    match make_special_node(path_text.as_str(), crate::fs::fifo::FifoInode::new(), mode) {
        Ok(_) => 0,
        Err(error) => error,
    }
}

// ---------------------------------------------------------------------------
// sys_mount — mount a filesystem at a VFS path
//
// Syscall number: 113.
//
// Arguments (x0–x5):
//   x0: source_ptr  — pointer to source path string (Bazzulto Path Model)
//   x1: source_len  — byte length of source path
//   x2: target_ptr  — pointer to target mountpoint path string
//   x3: target_len  — byte length of target path
//   x4: fstype_ptr  — pointer to filesystem type string ("fat32", "bafs", "tmpfs")
//   x5: fstype_len  — byte length of fstype
//
// Source path format (Bazzulto Path Model):
//   "//dev:diska:1/"  → disk index 0 (letter a=0), partition 1 (1-based → part_index 0)
//   "//dev:diskb:2/"  → disk index 1, partition 2 (part_index 1)
//   "//dev:diska/"    → disk index 0, bare disk (no partition table; part_index 0)
//
// Target path: native Bazzulto path ("//home:user/" or POSIX "/home/user").
// The target directory is created if it does not exist.
//
// Returns 0 on success, negative errno on failure.
//
// Required permission: ActionPermission::MountFilesystem.
// ---------------------------------------------------------------------------

/// sys_mount — mount a filesystem at a VFS path.
///
/// Linux ABI (AArch64):
///   arg0: source_ptr   — NUL-terminated source path (device path or Bazzulto path)
///   arg1: target_ptr   — NUL-terminated mountpoint path
///   arg2: fstype_ptr   — NUL-terminated filesystem type string
///   arg3: mountflags   — mount flags (currently ignored)
///   arg4: data         — fs-specific data pointer (currently ignored)
///
/// Reference: Linux mount(2), POSIX.1-2017 mount(3p).
pub(super) unsafe fn sys_mount(
    source_ptr: u64,
    target_ptr: u64,
    fstype_ptr: u64,
    _mountflags: u64,
    _data: u64,
) -> i64 {
    const EPERM:   i64 = -1;
    const ENODEV:  i64 = -19;
    const EINVAL:  i64 = -22;
    const ENOMEM:  i64 = -12;

    // --- Permission check ---------------------------------------------------
    let has_permission = crate::scheduler::with_scheduler(|s| {
        s.current_process().map(|p| {
            crate::permission::check_action_permission(
                &p.granted_actions,
                crate::permission::ActionPermission::MountFilesystem,
            ).is_ok()
        }).unwrap_or(false)
    });
    if !has_permission {
        return EPERM;
    }

    let source_buf = match copy_path_from_user(source_ptr as *const u8) { Ok(b) => b, Err(e) => return e };
    let target_buf = match copy_path_from_user(target_ptr as *const u8) { Ok(b) => b, Err(e) => return e };
    let fstype_buf = match copy_path_from_user(fstype_ptr as *const u8) { Ok(b) => b, Err(e) => return e };
    let fstype_len = fstype_buf.len().min(16);

    if source_buf.is_empty() || source_buf.len() > 256 { return EINVAL; }
    if target_buf.is_empty() || target_buf.len() > 256 { return EINVAL; }
    if fstype_len == 0 { return EINVAL; }

    let source = match core::str::from_utf8(&source_buf) { Ok(s) => s, Err(_) => return EINVAL };
    let target = match core::str::from_utf8(&target_buf) { Ok(s) => s, Err(_) => return EINVAL };
    let fstype = match core::str::from_utf8(&fstype_buf[..fstype_len]) { Ok(s) => s, Err(_) => return EINVAL };

    // --- Parse source: "//dev:disk{x}:{y}/" --------------------------------
    // Strip "//dev:disk" prefix.
    let rest = match source.strip_prefix("//dev:disk") {
        Some(r) => r,
        None    => return EINVAL,
    };
    // First character is the disk letter ('a'=0, 'b'=1, ...).
    let letter = match rest.as_bytes().first().copied() {
        Some(ch) if ch.is_ascii_lowercase() => ch,
        _ => return EINVAL,
    };
    let disk_index = (letter - b'a') as usize;
    let after_letter = &rest[1..]; // ":1/" or "/"

    // Partition number: optional ":{N}" suffix.  Absent means bare disk (part 1).
    let part_number_1based: usize = if let Some(colon_rest) = after_letter.strip_prefix(':') {
        // Parse the digits before the trailing '/'.
        let digits = colon_rest.trim_end_matches('/');
        match digits.parse::<usize>() {
            Ok(n) if n >= 1 => n,
            _ => return EINVAL,
        }
    } else {
        1 // bare disk shorthand → partition 1
    };
    let target_part_index = part_number_1based - 1; // convert to 0-based

    // --- Find and mount the partition ---------------------------------------
    let disk = match crate::hal::disk::get_disk(disk_index) {
        Some(d) => d,
        None    => return ENODEV,
    };

    let partitions = crate::fs::partition::enumerate_partitions(disk, disk_index);
    let partition = match partitions.into_iter().find(|p| p.part_index == target_part_index) {
        Some(p) => p,
        None    => return ENODEV,
    };

    // Normalize the target path for the VFS mount table.
    // "//home:user/" → "/home/user" (simple prefix strip + colon → slash replacement).
    // If already a POSIX path ("/home/user"), use as-is.
    let mut posix_target_buf = [0u8; 256];
    let posix_target: &str = if target.starts_with("//") {
        // Bazzulto path model: strip leading '/' → "/home:user/" → replace ':' with '/'
        // then strip trailing '/'.
        let inner = &target[1..]; // "/home:user/"
        let mut out_len = 0usize;
        for b in inner.as_bytes() {
            let ch = if *b == b':' { b'/' } else { *b };
            if out_len >= posix_target_buf.len() { return EINVAL; }
            posix_target_buf[out_len] = ch;
            out_len += 1;
        }
        // Strip trailing slash unless it's just "/".
        while out_len > 1 && posix_target_buf[out_len - 1] == b'/' {
            out_len -= 1;
        }
        match core::str::from_utf8(&posix_target_buf[..out_len]) {
            Ok(s) => s,
            Err(_) => return EINVAL,
        }
    } else {
        target
    };

    // Ensure the mountpoint directory exists (create if needed).
    if let Ok((parent, name)) = crate::fs::vfs_resolve_parent(posix_target) {
        let _ = parent.mkdir(&name);
    }

    // Probe and mount according to the requested filesystem type.
    if fstype.eq_ignore_ascii_case("fat32") {
        if !partition.is_fat32_candidate() {
            return EINVAL;
        }
        let volume = match crate::fs::fat32::fat32_init_partition(partition.disk, partition.start_lba) {
            Some(v) => v,
            None    => return ENODEV,
        };
        let root_inode = match crate::fs::fat32::fat32_root_inode(volume) {
            Some(i) => i,
            None    => return ENOMEM,
        };
        crate::fs::vfs_mount(posix_target, root_inode, source, "fat32");
        0
    } else if fstype.eq_ignore_ascii_case("bafs") {
        if !crate::fs::bafs_driver::bafs_probe(&partition.disk, partition.start_lba) {
            return ENODEV;
        }
        let root_inode = match crate::fs::bafs_driver::bafs_mount_partition(partition.disk, partition.start_lba) {
            Some(i) => i,
            None    => return ENODEV,
        };
        crate::fs::vfs_mount(posix_target, root_inode, source, "bafs");
        0
    } else {
        EINVAL
    }
}

// ---------------------------------------------------------------------------
// sys_getmounts — enumerate mounted filesystems
// ---------------------------------------------------------------------------
//
// Syscall number: 114.
//
// Serialises all VFS mount entries into a flat byte buffer for userspace.
//
// Buffer format (packed, variable length):
//   For each mount entry:
//     [0]     u8  — mountpoint length  (bytes)
//     [1..n]  u8* — mountpoint path    (not NUL-terminated)
//     [n]     u8  — source length      (bytes, 0 for virtual filesystems)
//     [n+1..] u8* — source path        (not NUL-terminated)
//     [...]   u8  — fstype length      (bytes)
//     [...]   u8* — fstype string      (not NUL-terminated)
//     [...]   u64 — total 512-blocks   (little-endian)
//     [...]   u64 — free 512-blocks    (little-endian)
//
// Returns the total number of bytes written on success, or -EINVAL / -ENOMEM.
// Pass buf_ptr=0 and buf_len=0 to query the required buffer size.
//
// The caller should allocate a buffer of the returned size and call again.
//
// Reference: Linux /proc/mounts format; POSIX statvfs(3).
pub(super) unsafe fn sys_getmounts(buf_ptr: *mut u8, buf_len: usize) -> i64 {
    use alloc::vec::Vec;

    // Accumulate serialised entries into a heap buffer, then copy to user.
    let mut serialised: Vec<u8> = Vec::new();

    crate::fs::vfs_for_each_mount(|mountpoint, source, fstype, root_inode| {
        // Compute 512-block statistics.
        // For FAT32 we can obtain real stats via the fat32_volume_stats helper.
        // For other filesystem types report 0 (unknown) — userspace shows "-".
        let (total_blocks, free_blocks): (u64, u64) =
            if fstype == "fat32" {
                // Downcast root_inode to Fat32DirInode to reach the volume Arc.
                // We expose a helper on the inode trait for this purpose.
                if let Some(stats) = root_inode.fs_stats() {
                    stats
                } else {
                    (0, 0)
                }
            } else {
                (0, 0)
            };

        // Serialise the entry.
        let mp_bytes = mountpoint.as_bytes();
        let src_bytes = source.as_bytes();
        let fs_bytes  = fstype.as_bytes();

        // Lengths are capped at 255 bytes (single u8 field).
        let mp_len  = mp_bytes.len().min(255) as u8;
        let src_len = src_bytes.len().min(255) as u8;
        let fs_len  = fs_bytes.len().min(255)  as u8;

        serialised.push(mp_len);
        serialised.extend_from_slice(&mp_bytes[..mp_len as usize]);
        serialised.push(src_len);
        serialised.extend_from_slice(&src_bytes[..src_len as usize]);
        serialised.push(fs_len);
        serialised.extend_from_slice(&fs_bytes[..fs_len as usize]);
        serialised.extend_from_slice(&total_blocks.to_le_bytes());
        serialised.extend_from_slice(&free_blocks.to_le_bytes());
    });

    let total_len = serialised.len();

    // Query mode: return required size without writing.
    if buf_ptr.is_null() || buf_len == 0 {
        return total_len as i64;
    }

    if !validate_user_pointer(buf_ptr as u64, buf_len) {
        return EINVAL;
    }

    if buf_len < total_len {
        // Buffer too small — return required size as positive so caller can retry.
        return total_len as i64;
    }

    // Copy serialised data to userspace buffer.
    match copy_to_user(buf_ptr, &serialised[..total_len]) {
        Ok(()) => total_len as i64,
        Err(error) => error,
    }
}
