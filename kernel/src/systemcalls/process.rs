// process.rs — Process lifecycle syscall implementations.
//
// Syscalls: exit, fork, exec, getpid, getppid, spawn, wait, clone, gettid

use super::*;

// ---------------------------------------------------------------------------
// sys_exit
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_exit(exit_code: i32) -> i64 {
    sys_exit_raw(exit_code as i64)
}

/// exit(): ends the calling thread; for a single-threaded process (or the
/// thread-group leader) it ends the whole process.
pub(super) unsafe fn sys_exit_raw(exit_code_raw: i64) -> i64 {
    let (is_thread, clear_child_tid) = crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process()
            .map(|process| (process.is_thread, process.clear_child_tid))
            .unwrap_or((false, 0))
    });
    if !is_thread {
        return sys_exit_group_raw(exit_code_raw);
    }
    // CLONE_CHILD_CLEARTID: zero *ctid and wake one futex waiter. musl uses this
    // to release its thread-list lock, which the exiting thread still holds.
    // Reference: Linux clone(2), set_tid_address(2).
    // A bad address is ignored, as on Linux: the thread exits anyway.
    if clear_child_tid != 0 && put_user(clear_child_tid as *mut u32, 0).is_ok() {
        super::threads::sys_futex(clear_child_tid, FUTEX_WAKE, 1, 0);
    }
    crate::scheduler::with_scheduler::<_, ()>(|scheduler| {
        scheduler.exit((exit_code_raw & 0xFF) as i32);
    });
    0
}

pub(super) unsafe fn sys_exit_group_raw(exit_code_raw: i64) -> i64 {
    // POSIX.1-2017 _exit(2): only the low 8 bits reach the parent. Negative
    // codes are reserved for the kernel's "killed by signal" encoding.
    terminate_current_process((exit_code_raw & 0xFF) as i32)
}

/// Terminate the current process as if killed by `signal_number`.
pub(crate) unsafe fn kill_current_process(signal_number: u8) -> i64 {
    terminate_current_process(-(signal_number as i32))
}

/// End the whole process (every thread) with `exit_code`. Does not return.
unsafe fn terminate_current_process(exit_code: i32) -> i64 {
    // Close all descriptors (shared by every thread) so pipe write-ends are
    // released promptly; this is the only place fds are released on exit.
    let fd_table_arc = crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process()
            .map(|p| alloc::sync::Arc::clone(&p.file_descriptor_table))
    });
    if let Some(arc) = fd_table_arc {
        // Dropped after the lock: a last close may wake a pipe's reader.
        let closed = arc.lock().close_all();
        drop(closed);
    }
    crate::scheduler::with_scheduler::<_, ()>(|scheduler| {
        scheduler.exit_group(exit_code);
    });
    0
}

// ---------------------------------------------------------------------------
// sys_spawn
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_spawn(name_ptr: *const u8, capability_mask: u64) -> i64 {
    let name_buf = match copy_path_from_user(name_ptr) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let name_text = crate::fs::decode_name_bytes(&name_buf);
    let name = name_text.as_str();

    // Try VFS first (FAT32 disk), fall back to legacy ramfs for built-ins.
    // This mirrors the pattern used by sys_exec.
    // Also collect cwd_path so the child inherits the working directory.
    let parent_cwd_path = crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process()
            .map(|p| p.cwd_path.clone())
            .unwrap_or_else(|| alloc::string::String::from("/"))
    });
    // The canonical path (no symbolic link, `.` or `..` left in it) names the
    // file that really runs; the trust tier is decided on it, never on the
    // text the caller passed (bz-hb4).
    let (canonical_path, vfs_inode) =
        match crate::fs::vfs_resolve_with_path(&super::vfs::resolve_to_absolute(name)) {
            Ok((path, inode)) => (Some(path), Some(inode)),
            Err(_) => (None, None),
        };
    // A built-in from the kernel's ramfs is found by its exact name.
    let trust_path = canonical_path.as_deref().unwrap_or(name);

    // DAC execute permission check (POSIX.1-2017 exec(2)).
    if let Some(ref inode) = vfs_inode {
        // Outside the scheduler lock: stat() may sleep on the disk.
        let inode_stat = inode.stat();
        let denied = crate::scheduler::with_scheduler(|scheduler| {
            match scheduler.current_process() {
                Some(p) => crate::fs::vfs_check_access(
                    &inode_stat, p.euid, p.egid,
                    &p.supplemental_groups, p.ngroups,
                    crate::fs::ACCESS_EXECUTE,
                ).is_err(),
                None => false, // kernel boot context — no check needed
            }
        });
        if denied { return EACCES; }
    }

    let owned_elf: alloc::vec::Vec<u8>;
    let elf_data: &[u8] = if let Some(ref inode) = vfs_inode {
        let size = inode.stat().size as usize;
        owned_elf = {
            let mut buf = alloc::vec![0u8; size];
            let _ = inode.read_at(0, &mut buf);
            buf
        };
        &owned_elf
    } else if let Some(data) = crate::fs::ramfs_find(name) {
        data
    } else {
        return ENOENT;
    };

    // Collect the parent's environ so the child inherits it on the initial stack.
    // We build a Vec<Vec<u8>> of "KEY=VALUE" byte strings first, then build
    // &[&[u8]] slices for load_elf.
    let (parent_environ, spawn_uid, spawn_gid): (alloc::vec::Vec<alloc::vec::Vec<u8>>, u32, u32) =
        crate::scheduler::with_scheduler(|scheduler| {
            match scheduler.current_process() {
                Some(p) => (
                    p.environ.iter().map(|s| crate::fs::encode_name_text(s)).collect(),
                    p.uid,
                    p.gid,
                ),
                None => (alloc::vec::Vec::new(), 0, 0),
            }
        });
    let envp_slices: alloc::vec::Vec<&[u8]> =
        parent_environ.iter().map(|v| v.as_slice()).collect();

    // For spawn the child inherits the parent's identity unchanged (no exec setuid).
    let spawn_identity = crate::loader::ProcessIdentity {
        uid:  spawn_uid,
        euid: spawn_uid,
        gid:  spawn_gid,
        egid: spawn_gid,
    };

    // Load the ELF into a new address space.
    //
    // POSIX exec convention: argv[0] = program name. musl ldso dereferences
    // argv[0] very early during dynamic-linker init, so passing an empty argv
    // crashes any dynamically-linked binary.
    let argv0: &[u8] = name.as_bytes();
    let argv_slices: [&[u8]; 1] = [argv0];
    let loaded = crate::memory::with_physical_allocator(|phys| {
        crate::loader::load_elf(elf_data, phys, &argv_slices, &envp_slices, spawn_identity)
    });

    let loaded = match loaded {
        Ok(image) => image,
        Err(_) => return ENOMEM,
    };
    // Box the page table outside of with_physical_allocator to avoid
    // re-entrant access to the physical allocator via GlobalAlloc.
    let loaded_page_table = alloc::boxed::Box::new(loaded.page_table);

    // The child's descriptors: the parent's, less those marked FD_CLOEXEC.
    // spawn is fork + exec in one call, so it closes them exactly as exec
    // does (POSIX posix_spawn: "file descriptors that have FD_CLOEXEC set
    // are closed"); without this a service would inherit bzinit's
    // listening control socket. Built here, outside the scheduler lock:
    // the table lock is never taken inside it on this path, and the
    // descriptions dropped are still the parent's, so no close happens.
    let child_descriptor_table = super::current_descriptor_table().map(|table| {
        let mut child_table = table.lock().clone_for_fork();
        drop(child_table.close_on_exec());
        child_table
    });

    // Create the new process.
    let child_pid = crate::scheduler::with_scheduler(|scheduler| {
        let parent_pid = scheduler.current_pid();

        // Capability check: if the caller is requesting capabilities, it must
        // hold CAP_SETCAP.  It may only grant capabilities it already holds.
        if capability_mask != 0 {
            let parent_caps = scheduler.current_process()
                .map(|p| p.capabilities)
                .unwrap_or(0);

            if parent_caps & crate::process::CAP_SETCAP == 0 {
                return None; // caller lacks CAP_SETCAP → EPERM
            }
            // Cannot grant capabilities not held by the parent.
            if capability_mask & !parent_caps != 0 {
                return None; // EPERM
            }
        }

        let (parent_identity, parent_bpm) = match scheduler.current_process() {
            Some(p) => {
                let identity = (p.uid, p.gid, p.euid, p.egid, p.suid, p.sgid,
                                p.supplemental_groups, p.ngroups);
                let bpm = (p.granted_permissions.clone(), p.granted_actions.clone());
                (Some(identity), Some(bpm))
            }
            None => (None, None),
        };

        let child_pid = match scheduler.create_process(Some(parent_pid)) {
            Some(pid) => pid,
            None => return None,
        };

        let child = match scheduler.process_mut(child_pid) {
            Some(process) => process,
            None => return None,
        };

        // Install the new page table.
        child.page_table = Some(loaded_page_table);
        // Register the demand-paged stack region.
        let stack_region = crate::process::MmapRegion {
            base:   loaded.stack_demand_base,
            length: loaded.stack_demand_top - loaded.stack_demand_base,
            demand: true,
            shared: false,
            protection: crate::process::PROT_READ | crate::process::PROT_WRITE,
            backing: crate::process::MmapBacking::Anonymous,
        };
        child.mmap_regions.insert(loaded.stack_demand_base, stack_region);
        // Grant requested capabilities (already validated above).
        child.capabilities = capability_mask;
        // Set initial program break for musl brk()/malloc().
        child.brk_base = loaded.brk_start;
        child.set_name_from_path(name);
        child.brk_current = loaded.brk_start;
        // Inherit the parent's environment.
        child.environ = parent_environ.iter()
            .map(|v| crate::fs::decode_name_bytes(v))
            .collect();

        // Inherit the parent's working directory.
        child.cwd_path = parent_cwd_path.clone();

        // POSIX identity: child inherits parent's UID/GID fields.
        if let Some((uid, gid, euid, egid, suid, sgid, groups, ngroups)) = parent_identity {
            child.uid = uid;
            child.gid = gid;
            child.euid = euid;
            child.egid = egid;
            child.suid = suid;
            child.sgid = sgid;
            child.supplemental_groups = groups;
            child.ngroups = ngroups;
        }

        // Replace the fresh fd table with the inherited one (pipe ends that
        // bzinit redirected with dup2 before spawn among them). The fresh
        // table holds only terminal descriptors, whose drop does nothing.
        if let Some(table) = child_descriptor_table {
            *child.file_descriptor_table.lock() = table;
        }

        // Binary Permission Model — resolve tier and apply to child.
        // NOTE: This block runs INSIDE the scheduler closure where `child`
        // is borrowed mutably.  `elf_data` and `name` are captured from
        // the outer scope and must still be valid.
        {
            let (pp, pa) = parent_bpm.clone().unwrap_or_default();
            let has_perm_section = crate::permission::elf_has_bazzulto_permissions_section(elf_data);
            if let Some((new_perms, new_actions)) = crate::permission::resolve_exec_permissions(
                trust_path, has_perm_section, &pp, &pa, name,
            ) {
                child.granted_permissions = new_perms;
                child.granted_actions = new_actions;
            }
        }

        // Build the initial ExceptionFrame on the child's kernel stack.
        let frame_ptr = (child.kernel_stack.top as usize
            - core::mem::size_of::<ExceptionFrame>()) as *mut ExceptionFrame;
        core::ptr::write_bytes(frame_ptr as *mut u8, 0, core::mem::size_of::<ExceptionFrame>());
        // ELR_EL1 = entry point, SPSR_EL1 = EL0 (0x0), SP_EL0 = user stack.
        (*frame_ptr).elr = loaded.entry_point;
        (*frame_ptr).spsr = 0; // EL0 state
        (*frame_ptr).sp = loaded.initial_stack_pointer;
        // AArch64 SYSV ABI: x0 = argc, x1 = argv[] VA, x2 = envp[] VA.
        (*frame_ptr).x[0] = loaded.argc as u64;
        (*frame_ptr).x[1] = loaded.argv_va;
        (*frame_ptr).x[2] = loaded.envp_va;

        child.cpu_context.stack_pointer = frame_ptr as u64;
        child.cpu_context.link_register = crate::process::process_entry_trampoline_el0 as *const () as u64;

        scheduler.make_ready(child_pid);
        Some(child_pid)
    });

    match child_pid {
        Some(pid) => pid.index as i64,
        None => ENOMEM,
    }
}

// ---------------------------------------------------------------------------
// sys_wait — wait for a child process to exit
// ---------------------------------------------------------------------------

/// `wait4(pid, status, options, rusage)`: pid > 0 is that child, -1 any
/// child, 0 any child in the caller's process group, < -1 any child in the
/// group -pid. Besides exits it reports stops (WUNTRACED) and continues
/// (WCONTINUED); a signal that would run a handler or stop the caller ends
/// the wait with EINTR.
///
/// Reference: POSIX.1-2017 waitpid(2), sys/wait.h status encoding.
pub(super) unsafe fn sys_wait(pid_arg: i32, status_ptr: *mut i32, options: i32, _rusage: u64) -> i64 {
    let mut status = 0;
    let result = wait_for_child(pid_arg, &mut status, options);
    // The child is reaped either way; like Linux, a status that cannot be
    // stored makes the call fail with EFAULT.
    if result > 0 && !status_ptr.is_null() {
        if let Err(error) = put_user(status_ptr, status) {
            return error;
        }
    }
    result
}

/// The wait itself, for `sys_wait` and `sys_waitid`: returns the pid index
/// of the child that changed state (its status in `status_out`), 0 with
/// WNOHANG when none did, or a negative errno.
pub(super) unsafe fn wait_for_child(pid_arg: i32, status_out: &mut i32, options: i32) -> i64 {
    use crate::process::JobControlReport;
    use crate::scheduler::WaitTarget;
    // Linux values, as musl's <sys/wait.h>.
    const WNOHANG: i32 = 1;
    const WUNTRACED: i32 = 2;
    const WCONTINUED: i32 = 8;

    let (current_pid, target) = crate::scheduler::with_scheduler(|scheduler| {
        let caller_pgid = scheduler.current_process().map_or(0, |process| process.pgid);
        let target = match pid_arg {
            -1 => WaitTarget::Any,
            0 => WaitTarget::Group(caller_pgid),
            pid if pid < 0 => WaitTarget::Group(pid.unsigned_abs()),
            pid => WaitTarget::Process(crate::process::Pid::new(pid as u16, 1)),
        };
        (scheduler.current_pid(), target)
    });
    let for_pid = match target {
        WaitTarget::Process(pid) => Some(pid),
        _ => None,
    };

    // POSIX.1-2017 wait(2): if the calling process has no existing unwaited-for
    // child processes, return ECHILD immediately rather than blocking forever.
    if !crate::scheduler::with_scheduler(|scheduler| scheduler.has_children(current_pid, target)) {
        return ECHILD;
    }

    loop {
        // Status encoding: exit code in bits 15:8; death by signal N (kept by
        // the kernel as exit code -N) as N in bits 6:0; stopped by signal N as
        // N << 8 | 0x7f; continued as 0xffff.
        let result = crate::scheduler::with_scheduler(|scheduler| {
            if let Some((pid, exit_code)) = scheduler.reap(current_pid, target) {
                let status = if exit_code < 0 { (-exit_code) & 0x7F } else { (exit_code & 0xFF) << 8 };
                return Some((pid, status));
            }
            scheduler.take_job_control_report(current_pid, target, |report| match report {
                JobControlReport::Stopped { .. } => options & WUNTRACED != 0,
                JobControlReport::Continued => options & WCONTINUED != 0,
            }).map(|(pid, report)| match report {
                JobControlReport::Stopped { signal } => (pid, (signal as i32) << 8 | 0x7F),
                JobControlReport::Continued => (pid, 0xFFFF),
            })
        });

        if let Some((pid, status)) = result {
            *status_out = status;
            return pid.index as i64;
        }

        if options & WNOHANG != 0 {
            return 0;
        }

        let interrupted = crate::scheduler::with_scheduler(|scheduler| {
            let interrupted = scheduler.current_process()
                .map_or(false, |process| process.has_actionable_signal());
            if !interrupted {
                if let Some(process) = scheduler.current_process_mut() {
                    process.state = crate::process::ProcessState::Waiting { for_pid };
                }
                scheduler.schedule_no_requeue();
            }
            interrupted
        });
        if interrupted {
            return EINTR;
        }
    }
}

// ---------------------------------------------------------------------------
// sys_pipe — create a pipe
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// sys_fork
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_fork(frame: *mut ExceptionFrame) -> i64 {
    crate::scheduler::with_scheduler(|scheduler| {
        match scheduler.fork(frame) {
            Ok(child_pid) => child_pid.index as i64,
            // POSIX.1-2017 fork(2): EAGAIN if process/resource limit reached,
            // ENOMEM if insufficient memory.  InternalError is an OOM-class
            // failure, not a "process not found" situation, so ESRCH is wrong.
            Err(crate::scheduler::ForkError::OutOfPids) => EAGAIN,
            Err(crate::scheduler::ForkError::OutOfMemory) => ENOMEM,
            Err(crate::scheduler::ForkError::InternalError) => ENOMEM,
        }
    })
}

// ---------------------------------------------------------------------------
// sys_exec — replace current process image with a VFS or ramfs binary
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// copy_user_string_array — read a NULL-terminated argv/envp pointer array
// ---------------------------------------------------------------------------

/// Copy a NULL-terminated array of NUL-terminated user strings into `strings`.
///
/// Each string is charged with its NUL and its 8-byte pointer slot against
/// `budget` (what is left of `ARG_MAX`); E2BIG once it runs out, EFAULT for
/// a pointer outside user space.
unsafe fn copy_user_string_array(
    array_ptr: u64,
    strings: &mut alloc::vec::Vec<alloc::vec::Vec<u8>>,
    budget: &mut usize,
) -> Result<(), i64> {
    if array_ptr == 0 {
        return Ok(());
    }
    const POINTER_BYTES: usize = 8;
    for index in 0u64.. {
        let slot = array_ptr.checked_add(index * POINTER_BYTES as u64).ok_or(EFAULT)?;
        let string_ptr = get_user(slot as *const u64)?;
        if string_ptr == 0 {
            break;
        }
        // The string, its NUL and its pointer slot must fit in the budget.
        if *budget < POINTER_BYTES + 1 {
            return Err(E2BIG);
        }
        let string = copy_string_from_user(string_ptr as *const u8, *budget - POINTER_BYTES)
            .map_err(|error| if error == ENAMETOOLONG { E2BIG } else { error })?;
        *budget -= string.len() + 1 + POINTER_BYTES;
        strings.push(string);
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// sys_exec
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_exec(
    frame: *mut ExceptionFrame,
    name_ptr: *const u8,
    argv_ptr: u64,
    envp_ptr: u64,
) -> i64 {
    let name_buf = match copy_path_from_user(name_ptr) {
        Ok(path) => path,
        Err(error) => return error,
    };
    let name_text = crate::fs::decode_name_bytes(&name_buf);
    let name = name_text.as_str();

    // argv and envp live in the image exec replaces: copy them to the heap
    // first, bounded by ARG_MAX.
    let mut argv_strings = alloc::vec::Vec::new();
    let mut envp_strings = alloc::vec::Vec::new();
    let mut budget = crate::loader::ARG_MAX;
    if let Err(error) = copy_user_string_array(argv_ptr, &mut argv_strings, &mut budget)
        .and_then(|()| copy_user_string_array(envp_ptr, &mut envp_strings, &mut budget))
    {
        return error;
    }

    // Resolve via VFS first; fall back to legacy ramfs.
    //
    // The canonical path (absolute, no symbolic link, `.` or `..` left in
    // it) names the file that really runs. Every decision about trust below
    // uses it: deciding on the text the caller passed would trust
    // `/system/bin/../../home/user/x`, or a symbolic link placed in
    // /system/bin that points anywhere (bz-hb4). A relative path is taken
    // from the working directory, as POSIX exec requires.
    let absolute_name = if name.starts_with("//") {
        alloc::string::String::from(name)
    } else {
        super::vfs::resolve_to_absolute(name)
    };
    let (canonical_path, vfs_inode) = match crate::fs::vfs_resolve_with_path(&absolute_name) {
        Ok((path, inode)) => (Some(path), Some(inode)),
        Err(_) => (None, None),
    };
    let ramfs_data = if vfs_inode.is_none() { crate::fs::ramfs_find(name) } else { None };
    // A built-in from the kernel's ramfs is found by its exact name.
    let trust_path = canonical_path.as_deref().unwrap_or(name);

    // INODE_KERNEL_EXEC_ONLY check: reject userspace exec of kernel-only binaries.
    if crate::fs::vfs_is_kernel_exec_only(trust_path) {
        return EPERM;
    }

    // DAC execute permission check (POSIX.1-2017 exec(2)).
    // The caller must have execute permission on the binary.
    if let Some(ref inode) = vfs_inode {
        // Outside the scheduler lock: stat() may sleep on the disk.
        let inode_stat = inode.stat();
        let denied = crate::scheduler::with_scheduler(|scheduler| {
            match scheduler.current_process() {
                Some(p) => crate::fs::vfs_check_access(
                    &inode_stat, p.euid, p.egid,
                    &p.supplemental_groups, p.ngroups,
                    crate::fs::ACCESS_EXECUTE,
                ).is_err(),
                None => false,
            }
        });
        if denied { return EACCES; }
    }

    // We need owned data for the VFS path because the inode may be backed by a
    // Vec<u8> whose lifetime is tied to the inode Arc — we copy it to avoid
    // borrowing through the scheduler lock.
    let owned_elf: alloc::vec::Vec<u8>;
    let elf_data: &[u8] = if let Some(ref inode) = vfs_inode {
        let size = inode.stat().size as usize;
        owned_elf = {
            let mut buf = alloc::vec![0u8; size];
            let _ = inode.read_at(0, &mut buf);
            buf
        };
        &owned_elf
    } else if let Some(data) = ramfs_data {
        data
    } else {
        return ENOENT;
    };

    // Binary Permission Model — tier dispatch at exec time.
    //
    // 1. Compute the binary identity (SHA-256 over the ELF header, the
    //    program header table and the PT_LOAD segments; crypto::binary_hash).
    // 2. Check Tier 1 (canonical path under /system/bin → full trust).
    // 3. If permissiond is available, check Tier 2 (policy exists).
    // 4. If no policy, check Tier 3/4 via permissiond IPC or inheritance.
    //
    // Reference: docs/features/Binary Permission Model.md §Tier Dispatch.
    let binary_hash = crate::crypto::binary_hash(elf_data);
    let has_perm_section = crate::permission::elf_has_bazzulto_permissions_section(elf_data);

    let exec_permission_tier_result = {
        let (parent_perms, parent_actions) = crate::scheduler::with_scheduler(|scheduler| {
            scheduler.current_process()
                .map(|p| (p.granted_permissions.clone(), p.granted_actions.clone()))
                .unwrap_or_default()
        });

        // Tier 1: system binary — unconditional full trust.
        if crate::permission::is_system_binary_path(trust_path) {
            Some(crate::permission::resolve_exec_permissions(
                trust_path, has_perm_section, &parent_perms, &parent_actions, name,
            ).unwrap_or_else(|| (parent_perms.clone(), parent_actions.clone())))
        }
        // Tier 2: check permissiond policy store (if permissiond available).
        else if crate::permission::ipc_channel::is_permissiond_available() {
            if let Some(ref hash) = binary_hash {
                let mut hex_buf = [0u8; 64];
                crate::crypto::hex_digest(hash, &mut hex_buf);
                let hex_str = core::str::from_utf8(&hex_buf).unwrap_or("");

                // Submit request to permissiond and let it decide.
                let (caller_uid, has_tty) = crate::scheduler::with_scheduler(|s| {
                    s.current_process()
                        .map(|p| (p.uid, crate::systemcalls::session_has_terminal(p.sid)))
                        .unwrap_or((0, false))
                });
                let request = crate::permission::ipc_channel::PermRequest {
                    blocked_pid: crate::scheduler::with_scheduler(|s| s.current_pid()),
                    // The file that runs, which is what the user is asked about.
                    binary_path: alloc::string::String::from(trust_path),
                    hash_hex: alloc::string::String::from(hex_str),
                    has_elf_section: has_perm_section,
                    caller_uid,
                    has_tty,
                };

                if crate::permission::ipc_channel::submit_request(request).is_some() {
                    // Block until permissiond answers. Any signal wakes a
                    // blocked process, so a wake-up alone proves nothing:
                    // the loop sleeps again unless a decision arrived. A
                    // signal the process must act on (Ctrl-C, a stop)
                    // withdraws the request and ends exec with EINTR;
                    // treating that wake-up as "no answer" would grant the
                    // permissions without the user ever saying yes.
                    let current_pid = crate::scheduler::with_scheduler(|s| s.current_pid());
                    let outcome = loop {
                        let step = crate::scheduler::with_scheduler(|scheduler| {
                            if let Some(decision) = crate::permission::ipc_channel::take_response(current_pid) {
                                return Some(Ok(decision));
                            }
                            if scheduler.current_process().map_or(false, |process| process.has_actionable_signal()) {
                                crate::permission::ipc_channel::withdraw_request(current_pid);
                                return Some(Err(EINTR));
                            }
                            // SAFETY: IRQs are disabled inside with_scheduler.
                            unsafe { scheduler.block_current() };
                            None
                        });
                        if let Some(outcome) = step {
                            break outcome;
                        }
                    };
                    match outcome {
                        Err(error) => return error,
                        Ok(crate::permission::ipc_channel::PermDecision::Granted(patterns)) => {
                            Some((patterns, parent_actions.clone()))
                        }
                        Ok(crate::permission::ipc_channel::PermDecision::GrantedInherited) => {
                            Some((parent_perms.clone(), parent_actions.clone()))
                        }
                        Ok(crate::permission::ipc_channel::PermDecision::Denied) => {
                            return EPERM;
                        }
                    }
                } else {
                    // Queue full — fall back to Tier 4.
                    crate::permission::emit_tier4_warning(name);
                    Some((parent_perms.clone(), parent_actions.clone()))
                }
            } else {
                // Can't compute hash — fall back to Tier 4.
                crate::permission::emit_tier4_warning(name);
                Some((parent_perms.clone(), parent_actions.clone()))
            }
        }
        // Tier 4 (no permissiond): inherit from parent.
        else {
            crate::permission::resolve_exec_permissions(
                trust_path, has_perm_section, &parent_perms, &parent_actions, name,
            )
        }
    };

    // POSIX-defensive: when the caller hands us an empty argv (or argv = NULL),
    // inject the resolved program name as argv[0].  musl ldso dereferences
    // argv[0] very early during dynamic-linker init.
    let argv: alloc::vec::Vec<&[u8]> = if argv_strings.is_empty() {
        alloc::vec![name.as_bytes()]
    } else {
        argv_strings.iter().map(|string| string.as_slice()).collect()
    };
    let envp: alloc::vec::Vec<&[u8]> = envp_strings.iter().map(|string| string.as_slice()).collect();

    // Compute process identity for the auxiliary vector.
    //
    // The new process's effective UID/GID after exec depends on whether the
    // binary has setuid/setgid bits.  musl's dynlink.c uses AT_UID/AT_EUID/
    // AT_GID/AT_EGID/AT_SECURE to decide whether to trust LD_LIBRARY_PATH.
    // Without these entries, musl sets libc.secure=1 and ignores LD_LIBRARY_PATH,
    // so shared libraries in non-standard paths (e.g. /system/lib) are not found.
    //
    // Reference: musl ldso/dynlink.c `libc.secure` init, Linux fs/binfmt_elf.c.
    let exec_identity = {
        let (current_uid, current_gid, current_euid, current_egid) =
            crate::scheduler::with_scheduler(|scheduler| {
                scheduler.current_process()
                    .map(|p| (p.uid, p.gid, p.euid, p.egid))
                    .unwrap_or((0, 0, 0, 0))
            });
        // New effective UID/GID after exec: if the inode has setuid/setgid bits,
        // the effective ID becomes the file's owner/group; otherwise unchanged.
        let (new_euid, new_egid) = vfs_inode.as_ref().map(|inode| {
            let stat = inode.stat();
            let s_isuid = stat.mode & 0o4000 != 0;
            let s_isgid = stat.mode & 0o2000 != 0;
            (
                if s_isuid { stat.uid } else { current_euid },
                if s_isgid { stat.gid } else { current_egid },
            )
        }).unwrap_or((current_euid, current_egid));
        crate::loader::ProcessIdentity {
            uid:  current_uid,
            euid: new_euid,
            gid:  current_gid,
            egid: new_egid,
        }
    };

    let loaded = crate::memory::with_physical_allocator(|phys| {
        crate::loader::load_elf(elf_data, phys, &argv, &envp, exec_identity)
    });

    let loaded = match loaded {
        Ok(image) => image,
        Err(crate::loader::LoaderError::NotAnElf)
        | Err(crate::loader::LoaderError::UnsupportedFormat)
        | Err(crate::loader::LoaderError::NotExecutable)
        | Err(crate::loader::LoaderError::UnalignedSegment)
        | Err(crate::loader::LoaderError::Truncated) => {
            // POSIX.1-2017 exec(2) §ERRORS: ENOEXEC if the file has the
            // appropriate access permission but an unrecognised format.
            return ENOEXEC;
        }
        Err(crate::loader::LoaderError::ArgumentListTooLong) => return E2BIG,
        Err(_) => return ENOMEM,
    };
    // Box the page table outside with_physical_allocator to avoid re-entrant
    // access to the physical allocator via GlobalAlloc.
    let loaded_page_table = alloc::boxed::Box::new(loaded.page_table);

    // Close the FD_CLOEXEC descriptors before replacing the address space
    // (POSIX.1-2017 exec: "file descriptors open in the calling process
    // image shall remain open in the new process image, except for those
    // whose close-on-exec flag FD_CLOEXEC is set"). Outside the scheduler
    // lock: a last close may wake another task.
    let fd_table_arc = crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process()
            .map(|p| alloc::sync::Arc::clone(&p.file_descriptor_table))
    });
    if let Some(arc) = fd_table_arc {
        let closed = {
            let mut guard = arc.lock();
            let closed = guard.close_on_exec();
            guard.nonblock_mask = [0u64; 16];
            closed
        };
        drop(closed);
    }

    // Setuid/setgid on exec: check inode mode bits and adjust identity.
    //
    // POSIX.1-2017 exec(2): if the new program file has the S_ISUID bit set,
    // the effective UID of the process is set to the owner of the file.
    // Similarly for S_ISGID.  The saved UID/GID are set to the new effective
    // values.  If neither bit is set, suid/sgid are set to euid/egid (clearing
    // any previous saved set-id state).
    let setuid_identity: Option<(u32, u32, u32, u32)> = vfs_inode.as_ref().map(|inode| {
        let stat = inode.stat();
        let mode = stat.mode;
        let s_isuid = mode & 0o4000 != 0;
        let s_isgid = mode & 0o2000 != 0;
        let new_euid = if s_isuid { stat.uid } else { u32::MAX }; // MAX = no change
        let new_egid = if s_isgid { stat.gid } else { u32::MAX };
        let new_suid = if s_isuid { stat.uid } else { u32::MAX }; // will be set to euid
        let new_sgid = if s_isgid { stat.gid } else { u32::MAX };
        (new_euid, new_egid, new_suid, new_sgid)
    });

    crate::scheduler::with_scheduler(|scheduler| {
        if let Some(process) = scheduler.current_process_mut() {

            // Apply setuid/setgid identity changes.
            if let Some((new_euid, new_egid, new_suid, new_sgid)) = setuid_identity {
                if new_euid != u32::MAX {
                    process.euid = new_euid;
                    process.suid = new_euid;
                } else {
                    // No setuid: saved UID becomes current effective UID.
                    process.suid = process.euid;
                }
                if new_egid != u32::MAX {
                    process.egid = new_egid;
                    process.sgid = new_egid;
                } else {
                    process.sgid = process.egid;
                }
            }

            // Replace address space. Switch TTBR0 to the new table before
            // the old one is dropped: a dropped table is freed (and the frames
            // it alone maps with it) at the next allocator entry, so it must
            // not be live by then. Its copy-on-write state goes with it: the
            // PAGE_COW bits live in the old entries, not in the process.
            let old_page_table = process.page_table.replace(loaded_page_table);
            if let Some(page_table) = &process.page_table {
                page_table.activate_el0();
            }
            drop(old_page_table);
            process.mmap_next_va = crate::process::MMAP_USER_BASE;
            process.mmap_regions.clear();
            // POSIX exec: caught signals go back to the default action
            // (their handlers lived in the old image); ignored ones stay ignored.
            for action in process.signal_handlers.iter_mut() {
                if matches!(action, crate::process::SignalAction::Handler { .. }) {
                    *action = crate::process::SignalAction::Default;
                }
            }
            // Set initial program break for musl brk()/malloc().
            process.brk_base = loaded.brk_start;
            process.set_name_from_path(name);
            process.brk_current = loaded.brk_start;
            // Register the demand-paged stack region for the new image.
            let stack_region = crate::process::MmapRegion {
                base:   loaded.stack_demand_base,
                length: loaded.stack_demand_top - loaded.stack_demand_base,
                demand: true,
                shared: false,
                protection: crate::process::PROT_READ | crate::process::PROT_WRITE,
                backing: crate::process::MmapBacking::Anonymous,
            };
            process.mmap_regions.insert(loaded.stack_demand_base, stack_region);

            // Apply Binary Permission Model tier result.
            // Tier 1/4: replace both sets.
            // Tier 2/3 (None): leave sets untouched — permissiond will set them.
            if let Some((new_perms, new_actions)) = exec_permission_tier_result.clone() {
                process.granted_permissions = new_perms;
                process.granted_actions = new_actions;
            }

            // Patch the exception frame in-place to redirect to the new entry.
            (*frame).elr = loaded.entry_point;
            (*frame).spsr = 0; // EL0 state
            (*frame).sp = loaded.initial_stack_pointer;
            // Clear GP registers x0–x30, then set AArch64 SysV ABI entry args:
            //   x0 = argc, x1 = argv VA, x2 = envp VA.
            // x0 is written by dispatch() using this function's return value.
            // x1 and x2 are set here because dispatch() only forward-writes x0.
            // Reference: AArch64 SYSV ABI §3.4.1 — initial stack and register state.
            for reg in (*frame).x.iter_mut() {
                *reg = 0;
            }
            (*frame).x[1] = loaded.argv_va;
            (*frame).x[2] = loaded.envp_va;
            // The FP/SIMD block that vectors.S parked below the frame at the
            // svc is restored on the way out: zero it, or the new image starts
            // with v0-v31 of the program it replaced (bz-3xv). FPCR = FPSR = 0
            // as well, the state Linux gives a new image (fpsimd_flush_thread).
            use crate::arch::arm64::exceptions::FP_STATE_BYTES;
            core::ptr::write_bytes((frame as *mut u8).sub(FP_STATE_BYTES), 0, FP_STATE_BYTES);

            // Store the new environment in the process for getenv/putenv/execve.
            process.environ.clear();
            for env_entry in envp {
                process.environ.push(crate::fs::decode_name_bytes(env_entry));
            }
        }
    });

    // exec() does not return to userspace on success — ELR/SP were redirected.
    // dispatch() writes this return value into x0, which _start receives as argc.
    // Reference: AArch64 SYSV ABI — _start(x0=argc, x1=argv, x2=envp).
    loaded.argc as i64
}

// ---------------------------------------------------------------------------
// sys_getpid
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_getpid() -> i64 {
    // POSIX: getpid() returns the thread group ID (tgid), not the per-thread PID.
    // All threads in the same group return the same value.
    // Reference: Linux kernel/sys.c sys_getpid() — returns task->tgid.
    crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_process()
            .map(|process| process.tgid as i64)
            .unwrap_or(0)
    })
}

// ---------------------------------------------------------------------------
// sys_getppid
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_getppid() -> i64 {
    crate::scheduler::with_scheduler(|scheduler| {
        match scheduler.current_process() {
            Some(process) => match process.parent_pid {
                Some(ppid) => ppid.index as i64,
                None => 0,
            },
            None => ESRCH,
        }
    })
}

// ---------------------------------------------------------------------------
// sys_clone — Phase 13 (POSIX threads)
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Phase 13 — POSIX threads primitives
// ---------------------------------------------------------------------------

/// Linux-compatible clone flag: share virtual memory (used for thread creation).
const CLONE_VM: u64 = 0x0000_0100;

/// Linux-compatible clone flag: thread group membership.
const CLONE_THREAD: u64 = 0x0001_0000;

/// Linux-compatible clone flag: set TLS base from arg2.
const CLONE_SETTLS: u64 = 0x0008_0000;

/// Linux-compatible clone flag: write child TID to *ptid in parent.
/// Reference: Linux clone(2) man page, CLONE_PARENT_SETTID.
const CLONE_PARENT_SETTID: u64 = 0x0010_0000;

/// Linux-compatible clone flag: clear *ctid in child on thread exit (futex wake).
/// Reference: Linux clone(2) man page, CLONE_CHILD_CLEARTID.
const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;

// ---------------------------------------------------------------------------
// sys_clone — create a new thread or process
// ---------------------------------------------------------------------------

/// `clone(flags, child_stack, ptid, tls, ctid) → child_tid | -errno`
///
/// Implements a subset of Linux clone(2):
///   - `CLONE_VM | CLONE_THREAD`: create a new thread sharing the page table.
///   - Neither flag set: fall back to fork semantics.
///   - `CLONE_PARENT_SETTID`: write child TID to *ptid before returning.
///   - `CLONE_CHILD_CLEARTID`: store ctid in child's clear_child_tid field
///     so the kernel clears it and wakes a futex when the thread exits.
///
/// # Safety
/// `frame` must be the current process's exception frame on the kernel stack.
pub(super) unsafe fn sys_clone(
    frame: *mut ExceptionFrame,
    flags: u64,
    child_stack: u64,
    ptid: u64,
    tls: u64,
    ctid: u64,
) -> i64 {
    let is_thread_clone = (flags & CLONE_VM) != 0 && (flags & CLONE_THREAD) != 0;

    if !is_thread_clone {
        // Non-thread clone (fork, vfork, posix_spawn's CLONE_VM|CLONE_VFORK):
        // the child gets a copy of the address space, so CLONE_VM is not
        // honoured, but it does start on `child_stack` when one is given,
        // where musl's __clone left the function and argument it pops.
        // SAFETY: frame is valid; IRQs are disabled at syscall entry.
        return match crate::scheduler::with_scheduler(|scheduler| {
            let child_pid = scheduler.fork(frame)?;
            if child_stack != 0 {
                scheduler.set_fork_child_stack(child_pid, child_stack);
            }
            Ok::<_, crate::scheduler::ForkError>(child_pid)
        }) {
            Ok(child_pid) => child_pid.index as i64,
            Err(_) => ENOMEM,
        };
    }

    // Thread clone: share address space with parent.
    // SAFETY: frame is valid; IRQs are disabled; clone_thread does not alias.
    let tls_requested = if (flags & CLONE_SETTLS) != 0 { tls } else { 0 };

    let child_pid_result = crate::scheduler::with_scheduler(|scheduler| {
        scheduler.clone_thread(frame, child_stack, tls_requested)
    });

    let child_pid = match child_pid_result {
        Ok(pid) => pid,
        Err(_) => return ENOMEM,
    };

    // Write child TID to *ptid if CLONE_PARENT_SETTID is set.
    // The write happens in the parent before returning to either thread.
    // Reference: Linux clone(2) — CLONE_PARENT_SETTID writes before returning.
    if (flags & CLONE_PARENT_SETTID) != 0 && ptid != 0 {
        let _ = put_user(ptid as *mut u32, child_pid.index as u32);
    }

    // Store ctid in child process for CLONE_CHILD_CLEARTID (futex-on-thread-exit).
    // Reference: Linux clone(2) — CLONE_CHILD_CLEARTID stores addr; set_tid_address
    // also stores it. The kernel zeros *ctid and wakes a futex on thread exit.
    if (flags & CLONE_CHILD_CLEARTID) != 0 && ctid != 0 {
        crate::scheduler::with_scheduler(|scheduler| {
            if let Some(child) = scheduler.process_mut(child_pid) {
                child.clear_child_tid = ctid;
            }
        });
    }

    child_pid.index as i64
}

// ---------------------------------------------------------------------------
// sys_gettid
// ---------------------------------------------------------------------------

pub(super) unsafe fn sys_gettid() -> i64 {
    crate::scheduler::with_scheduler(|scheduler| {
        scheduler.current_pid().index as i64
    })
}
