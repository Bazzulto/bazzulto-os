// identity.rs — POSIX UID/GID and file ownership syscall implementations.
//
// Syscalls: getuid, getgid, geteuid, getegid, setuid, setgid, seteuid,
//           setegid, setreuid, setregid, getgroups, setgroups,
//           chmod, fchmod, chown, fchown
//
// Reference: POSIX.1-2017 §4.12 (Process Identity), setuid(2), setreuid(2),
//            chmod(2), chown(2).

use super::*;

// ---------------------------------------------------------------------------
// UID/GID queries
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_getuid() -> i64 {
    crate::scheduler::with_scheduler(|s| {
        s.current_process().map(|p| p.uid as i64).unwrap_or(0)
    })
}

pub(super) unsafe fn sys_getgid() -> i64 {
    crate::scheduler::with_scheduler(|s| {
        s.current_process().map(|p| p.gid as i64).unwrap_or(0)
    })
}

pub(super) unsafe fn sys_geteuid() -> i64 {
    crate::scheduler::with_scheduler(|s| {
        s.current_process().map(|p| p.euid as i64).unwrap_or(0)
    })
}

pub(super) unsafe fn sys_getegid() -> i64 {
    crate::scheduler::with_scheduler(|s| {
        s.current_process().map(|p| p.egid as i64).unwrap_or(0)
    })
}

// ---------------------------------------------------------------------------
// setuid / setgid — POSIX.1-2017 setuid(2), setgid(2)
//
// Privileged (euid==0):  set uid, euid, AND suid to the new value.
// Unprivileged:          may only set euid to uid or suid.  Real UID unchanged.
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_setuid(new_uid: u32) -> i64 {
    crate::scheduler::with_scheduler(|s| {
        let p = match s.current_process_mut() { Some(p) => p, None => return EPERM };
        if p.euid == 0 {
            p.uid  = new_uid;
            p.euid = new_uid;
            p.suid = new_uid;
            0
        } else if new_uid == p.uid || new_uid == p.suid {
            p.euid = new_uid;
            0
        } else {
            EPERM
        }
    })
}

pub(super) unsafe fn sys_setgid(new_gid: u32) -> i64 {
    crate::scheduler::with_scheduler(|s| {
        let p = match s.current_process_mut() { Some(p) => p, None => return EPERM };
        if p.euid == 0 {
            p.gid  = new_gid;
            p.egid = new_gid;
            p.sgid = new_gid;
            0
        } else if new_gid == p.gid || new_gid == p.sgid {
            p.egid = new_gid;
            0
        } else {
            EPERM
        }
    })
}

// ---------------------------------------------------------------------------
// seteuid / setegid — set effective UID/GID only
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_seteuid(new_euid: u32) -> i64 {
    crate::scheduler::with_scheduler(|s| {
        let p = match s.current_process_mut() { Some(p) => p, None => return EPERM };
        if p.euid == 0 || new_euid == p.uid || new_euid == p.suid {
            p.euid = new_euid;
            0
        } else {
            EPERM
        }
    })
}

pub(super) unsafe fn sys_setegid(new_egid: u32) -> i64 {
    crate::scheduler::with_scheduler(|s| {
        let p = match s.current_process_mut() { Some(p) => p, None => return EPERM };
        if p.euid == 0 || new_egid == p.gid || new_egid == p.sgid {
            p.egid = new_egid;
            0
        } else {
            EPERM
        }
    })
}

// ---------------------------------------------------------------------------
// setreuid / setregid — POSIX.1-2017 setreuid(2), setregid(2)
//
// -1 (u32::MAX) means "no change" for that argument.
//
// Unprivileged rules for setreuid:
//   - ruid: may be set to current uid or euid only
//   - euid: may be set to current uid, euid, or suid only
// If ruid is set OR euid is set to a value != old uid, the saved UID
// is set to the new effective UID.
//
// Privileged (euid==0): any values allowed.
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_setreuid(ruid: u32, euid: u32) -> i64 {
    crate::scheduler::with_scheduler(|s| {
        let p = match s.current_process_mut() { Some(p) => p, None => return EPERM };
        let old_uid  = p.uid;
        let old_euid = p.euid;

        // Validate ruid.
        if ruid != u32::MAX && p.euid != 0 {
            if ruid != p.uid && ruid != p.euid {
                return EPERM;
            }
        }
        // Validate euid.
        if euid != u32::MAX && p.euid != 0 {
            if euid != p.uid && euid != p.euid && euid != p.suid {
                return EPERM;
            }
        }

        if ruid != u32::MAX { p.uid = ruid; }
        if euid != u32::MAX { p.euid = euid; }

        // POSIX: if ruid was set, or euid was set to something other than the
        // old real UID, set the saved UID to the new effective UID.
        if ruid != u32::MAX || (euid != u32::MAX && euid != old_uid) {
            p.suid = p.euid;
        }
        0
    })
}

pub(super) unsafe fn sys_setregid(rgid: u32, egid: u32) -> i64 {
    crate::scheduler::with_scheduler(|s| {
        let p = match s.current_process_mut() { Some(p) => p, None => return EPERM };
        let old_gid  = p.gid;

        if rgid != u32::MAX && p.euid != 0 {
            if rgid != p.gid && rgid != p.egid {
                return EPERM;
            }
        }
        if egid != u32::MAX && p.euid != 0 {
            if egid != p.gid && egid != p.egid && egid != p.sgid {
                return EPERM;
            }
        }

        if rgid != u32::MAX { p.gid = rgid; }
        if egid != u32::MAX { p.egid = egid; }

        if rgid != u32::MAX || (egid != u32::MAX && egid != old_gid) {
            p.sgid = p.egid;
        }
        0
    })
}

// ---------------------------------------------------------------------------
// getgroups / setgroups — supplementary group IDs
//
// Reference: POSIX.1-2017 getgroups(2), setgroups(2).
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_getgroups(size: i32, list_ptr: *mut u32) -> i64 {
    // User memory is written after the scheduler lock is released.
    let groups = crate::scheduler::with_scheduler(|s| {
        s.current_process().map(|p| (p.supplemental_groups, p.ngroups))
    });
    let (groups, ngroups) = match groups {
        Some(groups) => groups,
        None => return EPERM,
    };
    if size == 0 {
        // Return the number of supplementary groups.
        return ngroups as i64;
    }
    if (size as usize) < ngroups || list_ptr.is_null() {
        return EINVAL;
    }
    let bytes = core::slice::from_raw_parts(groups.as_ptr() as *const u8, ngroups * core::mem::size_of::<u32>());
    match copy_to_user(list_ptr as *mut u8, bytes) {
        Ok(()) => ngroups as i64,
        Err(error) => error,
    }
}

pub(super) unsafe fn sys_setgroups(size: usize, list_ptr: *const u32) -> i64 {
    if size > 16 {
        return EINVAL;
    }
    if size > 0 && list_ptr.is_null() {
        return EINVAL;
    }
    // User memory is read before the scheduler lock is taken.
    let mut groups = [0u32; 16];
    let bytes = core::slice::from_raw_parts_mut(groups.as_mut_ptr() as *mut u8, size * core::mem::size_of::<u32>());
    if let Err(error) = copy_from_user(list_ptr as *const u8, bytes) {
        return error;
    }
    crate::scheduler::with_scheduler(|s| {
        let p = match s.current_process_mut() { Some(p) => p, None => return EPERM };

        // Only root can set supplementary groups.
        if p.euid != 0 {
            return EPERM;
        }
        p.supplemental_groups[..size].copy_from_slice(&groups[..size]);
        p.ngroups = size;
        0
    })
}

// ---------------------------------------------------------------------------
// chmod / fchmodat / fchmod — set file mode bits
//
// Permission: euid==0 or euid==inode.uid.
// fchmodat with AT_SYMLINK_NOFOLLOW acts on a final symbolic link itself;
// a link has no mode of its own, so that is EOPNOTSUPP, as on Linux.
// Reference: POSIX.1-2017 chmod(2), fchmodat(2), fchmod(2).
// ---------------------------------------------------------------------------

/// `path` resolved from `dirfd`, following a final symbolic link unless
/// `flags` holds AT_SYMLINK_NOFOLLOW, which is the only flag allowed.
unsafe fn resolve_user_path_at(dirfd: i32, path_ptr: *const u8, flags: i32) -> Result<alloc::sync::Arc<dyn crate::fs::Inode>, i64> {
    if flags & !AT_SYMLINK_NOFOLLOW != 0 {
        return Err(EINVAL);
    }
    let path = super::vfs::copy_user_path_at(dirfd, path_ptr)?;
    let resolved = if flags & AT_SYMLINK_NOFOLLOW != 0 {
        crate::fs::vfs_resolve_no_follow(&path)
    } else {
        crate::fs::vfs_resolve(&path)
    };
    resolved.map_err(|error| error.to_errno())
}

pub(super) unsafe fn sys_chmod(dirfd: i32, path_ptr: *const u8, mode: u32, flags: i32) -> i64 {
    const EOPNOTSUPP: i64 = -95;
    let inode = match resolve_user_path_at(dirfd, path_ptr, flags) {
        Ok(inode) => inode,
        Err(error) => return error,
    };
    if inode.inode_type() == crate::fs::InodeType::Symlink {
        return EOPNOTSUPP;
    }

    let euid = crate::scheduler::with_scheduler(|s| s.current_process().unwrap().euid);

    let stat = inode.stat();
    // Permission check: must be owner or root.
    if euid != 0 && euid != stat.uid {
        return EPERM;
    }

    // Apply only the permission bits (lower 12 bits: setuid+setgid+sticky+rwxrwxrwx).
    let new_mode = (stat.mode & !0o7777) | (mode as u64 & 0o7777);
    match inode.set_mode(new_mode) {
        Ok(()) => 0,
        Err(e) => e.to_errno(),
    }
}

pub(super) unsafe fn sys_fchmod(fd: i32, mode: u32) -> i64 {
    let (euid, inode) = match get_inode_from_fd(fd) {
        Some(v) => v,
        None => return EBADF,
    };

    let stat = inode.stat();
    if euid != 0 && euid != stat.uid {
        return EPERM;
    }

    let new_mode = (stat.mode & !0o7777) | (mode as u64 & 0o7777);
    match inode.set_mode(new_mode) {
        Ok(()) => 0,
        Err(e) => e.to_errno(),
    }
}

// ---------------------------------------------------------------------------
// utimensat — set access and modification times
//
// `path_ptr` NULL means the file open on `dirfd` (futimens). `times_ptr`
// NULL sets both times to now. Setting a time other than now needs the
// owner or root; setting both to now also allows anyone who may write.
//
// Reference: POSIX.1-2017 futimens(3p)/utimensat(3p), Linux utimensat(2).
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_utimensat(dirfd: i32, path_ptr: *const u8, times_ptr: *const u64, flags: i32) -> i64 {
    const UTIME_NOW: u64 = 0x3fff_ffff;
    const UTIME_OMIT: u64 = 0x3fff_fffe;

    let (now_seconds, now_nanoseconds) = crate::platform::qemu_virt::rtc::wall_clock_now();
    let now = (now_seconds, now_nanoseconds as u32);
    // (time to set or None to keep, explicitly given)
    let mut requested = [(Some(now), false); 2];
    if !times_ptr.is_null() {
        for (index, slot) in requested.iter_mut().enumerate() {
            let seconds = match get_user(times_ptr.add(index * 2)) { Ok(value) => value, Err(error) => return error };
            let nanoseconds = match get_user(times_ptr.add(index * 2 + 1)) { Ok(value) => value, Err(error) => return error };
            *slot = match nanoseconds {
                UTIME_NOW => (Some(now), false),
                UTIME_OMIT => (None, false),
                0..=999_999_999 if (seconds as i64) >= 0 => (Some((seconds, nanoseconds as u32)), true),
                _ => return EINVAL,
            };
        }
    }

    let (euid, inode) = if path_ptr.is_null() {
        match get_inode_from_fd(dirfd) {
            Some(pair) => pair,
            None => return EBADF,
        }
    } else {
        let inode = match resolve_user_path_at(dirfd, path_ptr, flags) {
            Ok(inode) => inode,
            Err(error) => return error,
        };
        let euid = crate::scheduler::with_scheduler(|s| s.current_process().map_or(0, |p| p.euid));
        (euid, inode)
    };

    let stat = inode.stat();
    if euid != 0 && euid != stat.uid {
        if requested.iter().any(|&(_, explicit)| explicit) {
            return EPERM;
        }
        if !super::current_process_may(&stat, crate::fs::inode::ACCESS_WRITE) {
            return EACCES;
        }
    }
    match inode.set_times(requested[0].0, requested[1].0) {
        Ok(()) => 0,
        Err(error) => error.to_errno(),
    }
}

// ---------------------------------------------------------------------------
// chown / lchown / fchownat / fchown — change file owner/group
//
// Only root (euid==0) can change the owner UID.
// Owner or root can change the group to a group in their supplementary groups.
// u32::MAX (-1) means "no change" for that argument.
// lchown and AT_SYMLINK_NOFOLLOW change a final symbolic link itself.
//
// Reference: POSIX.1-2017 chown(2), lchown(2), fchownat(2), fchown(2).
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_chown(dirfd: i32, path_ptr: *const u8, new_uid: u32, new_gid: u32, flags: i32) -> i64 {
    let inode = match resolve_user_path_at(dirfd, path_ptr, flags) {
        Ok(inode) => inode,
        Err(error) => return error,
    };

    let (euid, inode_uid, groups, ngroups) = crate::scheduler::with_scheduler(|s| {
        let p = s.current_process().unwrap();
        (p.euid, p.uid, p.supplemental_groups, p.ngroups)
    });

    chown_impl(&*inode, new_uid, new_gid, euid, inode_uid, &groups, ngroups)
}

pub(super) unsafe fn sys_fchown(fd: i32, new_uid: u32, new_gid: u32) -> i64 {
    let result = crate::scheduler::with_scheduler(|s| {
        let p = s.current_process()?;
        let euid = p.euid;
        let groups = p.supplemental_groups;
        let ngroups = p.ngroups;
        let fd_table = p.file_descriptor_table.lock();
        let descriptor = fd_table.get(fd as usize)?;
        match descriptor {
            crate::fs::FileDescriptor::InoFile { inode, .. } => {
                Some((euid, groups, ngroups, inode.clone()))
            }
            _ => None,
        }
    });

    let (euid, groups, ngroups, inode) = match result {
        Some(v) => v,
        None => return EBADF,
    };

    chown_impl(&*inode, new_uid, new_gid, euid, euid, &groups, ngroups)
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Common chown implementation for sys_chown and sys_fchown.
fn chown_impl(
    inode: &dyn crate::fs::Inode,
    new_uid: u32,
    new_gid: u32,
    euid: u32,
    _caller_uid: u32,
    groups: &[u32; 16],
    ngroups: usize,
) -> i64 {
    let stat = inode.stat();

    // Changing UID: root only.
    if new_uid != u32::MAX && new_uid != stat.uid {
        if euid != 0 {
            return EPERM;
        }
    }

    // Changing GID: root, or owner if new_gid is in their groups.
    if new_gid != u32::MAX && new_gid != stat.gid {
        if euid != 0 {
            if euid != stat.uid {
                return EPERM;
            }
            // Check if new_gid is in the caller's supplementary groups.
            let mut found = false;
            for i in 0..ngroups {
                if groups[i] == new_gid { found = true; break; }
            }
            if !found {
                return EPERM;
            }
        }
    }

    let uid = if new_uid != u32::MAX { new_uid } else { stat.uid };
    let gid = if new_gid != u32::MAX { new_gid } else { stat.gid };

    match inode.set_owner(uid, gid) {
        Ok(()) => {
            // POSIX: chown clears setuid/setgid bits if the caller is not root.
            if euid != 0 {
                let cleared_mode = stat.mode & !0o6000; // clear SUID + SGID
                let _ = inode.set_mode(cleared_mode);
            }
            0
        }
        Err(e) => e.to_errno(),
    }
}

/// Get the inode and caller's euid from an fd.
pub(super) unsafe fn get_inode_from_fd(fd: i32) -> Option<(u32, alloc::sync::Arc<dyn crate::fs::Inode>)> {
    crate::scheduler::with_scheduler(|s| {
        let p = s.current_process()?;
        let euid = p.euid;
        let fd_table = p.file_descriptor_table.lock();
        let descriptor = fd_table.get(fd as usize)?;
        match descriptor {
            crate::fs::FileDescriptor::InoFile { inode, .. } => {
                Some((euid, inode.clone()))
            }
            _ => None,
        }
    })
}
