// fs/mount.rs — VFS mount table and path resolution.
//
// The mount table maps mount points (absolute, canonical paths) to the root
// inodes of mounted filesystems. Path resolution walks a path one component
// at a time from the root of "/", and at every step checks whether a volume
// is mounted on the path walked so far; if so, the walk continues in that
// volume's root instead of the directory the mount covers.
//
// Mount table (see fs/README.md for what boot mounts):
//   "/"      → Btrfs root volume (tmpfs until the disk is mounted)
//   "/dev"   → devfs
//   "/proc"  → procfs
//   "/run"   → tmpfs (runtime sockets and state, empty at every boot)
//   "/tmp"   → tmpfs (temporary files, world-writable, empty at every boot)
//   "/home/user" → second Btrfs volume
//
// Path resolution rules (`MountTable::walk_components`):
//   - Only absolute paths are resolved here. A system call first prefixes a
//     relative path with the process's `cwd_path`, or for an `*at` call
//     with the path of the directory open on `dirfd`
//     (`systemcalls::vfs::resolve_to_absolute[_at]`); that is plain text
//     joining, nothing is folded there.
//   - "." and empty components are skipped.
//   - Every component before the last must exist and be a directory, also
//     when the next component is "..": `missing/..` is ENOENT, `file/..`
//     ENOTDIR (POSIX.1-2017 §4.13 Pathname Resolution).
//   - ".." is physical: it goes to the parent of the directory really
//     reached, so after a symbolic link it is the parent of the link's
//     target, and from the root of a mounted volume it climbs to the
//     directory that holds the mount point. The walk keeps the stack of
//     directories it entered, and ".." pops it.
//   - A symbolic link is replaced by its target, an absolute target from
//     "/" and a relative one from the directory that holds the link (with
//     ".." in it working like anywhere else).
//   - The names on the stack form the canonical path of where the walk
//     stands, which is what `chdir` stores and `getcwd` reports.
//
// Reference: Linux fs/namei.c `path_lookup()`, `link_path_walk()`.

extern crate alloc;

use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::UnsafeCell;

use super::inode::{FsError, Inode, InodeType};

// ---------------------------------------------------------------------------
// Kernel-exec-only path registry
// ---------------------------------------------------------------------------

/// Static list of paths that userspace is not allowed to exec().
///
/// Entries are added by `vfs_mark_kernel_exec_only()` during boot and are
/// checked by `sys_exec()` before loading the binary.
///
/// Invariant: only written during boot (single-threaded, IRQs disabled).
struct SyncKernelExecOnlyPaths(UnsafeCell<Vec<String>>);
unsafe impl Sync for SyncKernelExecOnlyPaths {}

static KERNEL_EXEC_ONLY_PATHS: SyncKernelExecOnlyPaths =
    SyncKernelExecOnlyPaths(UnsafeCell::new(Vec::new()));

/// Mark `path` as kernel-exec-only: `sys_exec(path)` from userspace returns `EPERM`.
///
/// # Safety
/// Must be called single-threaded with IRQs disabled (boot path only).
pub unsafe fn vfs_mark_kernel_exec_only(path: &str) {
    (*KERNEL_EXEC_ONLY_PATHS.0.get()).push(String::from(path));
}

/// Return `true` if `path` has been marked kernel-exec-only.
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn vfs_is_kernel_exec_only(path: &str) -> bool {
    (*KERNEL_EXEC_ONLY_PATHS.0.get()).iter().any(|p| p == path)
}

// ---------------------------------------------------------------------------
// MountEntry
// ---------------------------------------------------------------------------

struct MountEntry {
    /// Absolute path prefix (e.g. "/", "/dev", "/proc").
    prefix: String,
    /// Root inode of the mounted filesystem.
    root: Arc<dyn Inode>,
    /// Source device path in Bazzulto Path Model (e.g. "//dev:diska:1/").
    /// Empty string for virtual filesystems (tmpfs, devfs, procfs).
    source: String,
    /// Filesystem type string (e.g. "fat32", "bafs", "tmpfs", "devfs", "procfs").
    fstype: String,
}

// ---------------------------------------------------------------------------
// MountTable
// ---------------------------------------------------------------------------

pub struct MountTable {
    entries: Vec<MountEntry>,
}

// SAFETY: single-core, IRQs disabled during all accesses.
unsafe impl Send for MountTable {}
unsafe impl Sync for MountTable {}

impl MountTable {
    fn new() -> Self {
        Self { entries: Vec::new() }
    }

    /// Mount `root` at `path`.
    ///
    /// `source` is the device path (e.g. "//dev:diska:1/") or empty for virtual filesystems.
    /// `fstype` is the filesystem type string (e.g. "fat32", "tmpfs", "procfs").
    ///
    /// Longer paths take precedence over shorter ones (longest-match).
    /// Re-mounting an existing path replaces the previous entry.
    pub fn mount(&mut self, path: &str, root: Arc<dyn Inode>, source: &str, fstype: &str) {
        // Remove any existing entry for this path.
        self.entries.retain(|entry| entry.prefix != path);
        self.entries.push(MountEntry {
            prefix: path.to_string(),
            root,
            source: source.to_string(),
            fstype: fstype.to_string(),
        });
        // Sort longest-prefix first so resolve() finds the best match quickly.
        self.entries.sort_by(|a, b| b.prefix.len().cmp(&a.prefix.len()));
    }

    /// Call `callback` once for each mount entry, passing `(prefix, source, fstype, root)`.
    ///
    /// Used by `sys_getmounts` to enumerate all mounted filesystems.
    pub fn for_each_mount<F>(&self, mut callback: F)
    where
        F: FnMut(&str, &str, &str, &Arc<dyn Inode>),
    {
        for entry in &self.entries {
            callback(&entry.prefix, &entry.source, &entry.fstype, &entry.root);
        }
    }

    /// The root inode of the volume mounted exactly at `path`, if any.
    fn mount_root_at(&self, path: &str) -> Option<Arc<dyn Inode>> {
        self.entries.iter().find(|entry| entry.prefix == path).map(|entry| entry.root.clone())
    }

    /// A walk standing at `/`.
    fn start_walk(&self) -> Result<PathWalk, FsError> {
        let root = self.mount_root_at("/").ok_or(FsError::NotFound)?;
        Ok(PathWalk { names: Vec::new(), inodes: alloc::vec![root], symlinks_followed: 0 })
    }

    /// Look `name` up in the directory the walk stands in. When a volume is
    /// mounted on that name, its root is the answer, not the directory of
    /// this volume that the mount covers.
    fn lookup_child(&self, walk: &PathWalk, name: &str) -> Result<Arc<dyn Inode>, FsError> {
        let directory = walk.top();
        if directory.inode_type() != InodeType::Directory {
            return Err(FsError::NotDirectory);
        }
        if let Some(mounted_root) = self.mount_root_at(&walk.child_path(name)) {
            return Ok(mounted_root);
        }
        directory.lookup(name).ok_or(FsError::NotFound)
    }

    /// Walk the components on the `pending` stack (the next one on top).
    ///
    /// - A name must exist (`NotFound`), and must be a directory when more
    ///   components follow (`NotDirectory`), even when the next one is `..`:
    ///   `missing/..` and `file/..` fail as on Linux.
    /// - `..` pops the walk. Because the walk only ever holds directories it
    ///   really entered, this is the physical parent: after a symbolic link
    ///   to a directory it is the target's parent, and at the root of a
    ///   mounted volume it is the directory that holds the mount point.
    /// - A symbolic link is replaced by its target's components (pushed on
    ///   `pending`): an absolute target restarts at `/`, a relative one goes
    ///   on from the directory holding the link, so `..` in a target works
    ///   too. A link in the last component is followed only with
    ///   `follow_final` (lstat, readlink and rename pass false).
    fn walk_components(
        &self,
        walk: &mut PathWalk,
        pending: &mut Vec<String>,
        follow_final: bool,
    ) -> Result<(), FsError> {
        while let Some(component) = pending.pop() {
            if component == ".." {
                if walk.names.pop().is_some() {
                    walk.inodes.pop();
                }
                continue;
            }
            let child = self.lookup_child(walk, &component)?;
            let is_last = pending.is_empty();
            if child.inode_type() == InodeType::Symlink && (follow_final || !is_last) {
                walk.symlinks_followed += 1;
                if walk.symlinks_followed > MAX_SYMLINKS_PER_PATH {
                    return Err(FsError::TooManyLinks);
                }
                let target = read_symlink_target(&child)?;
                if target.starts_with('/') {
                    walk.names.clear();
                    walk.inodes.truncate(1);
                }
                push_components(pending, &target);
                continue;
            }
            if !is_last && child.inode_type() != InodeType::Directory {
                return Err(FsError::NotDirectory);
            }
            walk.names.push(component);
            walk.inodes.push(child);
        }
        Ok(())
    }

    /// Resolve an absolute path completely. Returns the canonical path
    /// (absolute, no `.`, `..` or symbolic links in it) and the inode.
    /// `follow_final` says whether a symbolic link in the last component is
    /// followed.
    ///
    /// A relative path is resolved from `/`; system calls make paths absolute
    /// first (`systemcalls::vfs::resolve_to_absolute`).
    pub fn resolve_with_path(&self, path: &str, follow_final: bool) -> Result<(String, Arc<dyn Inode>), FsError> {
        let mut walk = self.start_walk()?;
        let mut pending = Vec::new();
        push_components(&mut pending, path);
        self.walk_components(&mut walk, &mut pending, follow_final)?;
        Ok((walk.path(), walk.top().clone()))
    }

    /// Resolve every component of an absolute path but the last, which need
    /// not exist (`open(O_CREAT)`, `mkdir`, `symlink`, `rename`). Returns
    /// `(parent directory, canonical path of the parent, last name)`.
    ///
    /// Special cases, kept from before: a path that names a mount point (or
    /// `/`) returns the mounted root itself with the name `"."` and that
    /// path as the "parent path", so nothing creates, removes or renames a
    /// name over a mount. A path that ends in `..` is walked completely and
    /// then split, so `mkdir a/..` reports that the directory exists.
    pub fn resolve_parent_with_path(&self, path: &str) -> Result<(Arc<dyn Inode>, String, String), FsError> {
        let mut walk = self.start_walk()?;
        let mut pending = Vec::new();
        push_components(&mut pending, path);
        // pending[0] is the last component of the path.
        let last_name = match pending.first() {
            Some(name) if name != ".." => Some(pending.remove(0)),
            _ => None,
        };
        self.walk_components(&mut walk, &mut pending, true)?;
        let name = match last_name {
            Some(name) => name,
            None => match walk.names.pop() {
                Some(name) => {
                    walk.inodes.pop();
                    name
                }
                None => return Ok((walk.top().clone(), String::from("/"), String::from("."))),
            },
        };
        if walk.top().inode_type() != InodeType::Directory {
            return Err(FsError::NotDirectory);
        }
        let full_path = walk.child_path(&name);
        if let Some(mounted_root) = self.mount_root_at(&full_path) {
            return Ok((mounted_root, full_path, String::from(".")));
        }
        Ok((walk.top().clone(), walk.path(), name))
    }

    /// `resolve_parent_with_path` without the parent's path.
    pub fn resolve_parent(&self, path: &str) -> Result<(Arc<dyn Inode>, String), FsError> {
        self.resolve_parent_with_path(path).map(|(parent, _, name)| (parent, name))
    }

    /// Resolve an absolute path to its inode, following a final symlink.
    pub fn resolve_inode(&self, path: &str) -> Result<Arc<dyn Inode>, FsError> {
        self.resolve_with_path(path, true).map(|(_, inode)| inode)
    }

    /// Like `resolve_inode`, but a symbolic link in the last component is
    /// returned itself instead of its target (lstat, readlink).
    pub fn resolve_inode_no_follow(&self, path: &str) -> Result<Arc<dyn Inode>, FsError> {
        self.resolve_with_path(path, false).map(|(_, inode)| inode)
    }
}

/// Symbolic links followed while resolving one path, counting every link on
/// the way (not one chain), so the bound is Linux's `MAXSYMLINKS` (40)
/// rather than POSIX's minimum `_POSIX_SYMLOOP_MAX` (8). Past it the
/// resolution fails with `TooManyLinks` (ELOOP), which also ends a loop.
const MAX_SYMLINKS_PER_PATH: usize = 40;

/// A path walk in progress: the names entered from `/` and the inode reached
/// at each level. `inodes[0]` is the root of the `/` mount and `inodes[i]`
/// the inode that `names[..i]` leads to, so `..` is a pop of both stacks.
/// Only directories really entered are pushed, which makes the names a
/// canonical path at every step.
struct PathWalk {
    names: Vec<String>,
    inodes: Vec<Arc<dyn Inode>>,
    symlinks_followed: usize,
}

impl PathWalk {
    fn top(&self) -> &Arc<dyn Inode> {
        self.inodes.last().expect("a walk always holds the root")
    }

    fn path(&self) -> String {
        if self.names.is_empty() {
            return String::from("/");
        }
        let mut path = String::new();
        for name in &self.names {
            path.push('/');
            path.push_str(name);
        }
        path
    }

    fn child_path(&self, name: &str) -> String {
        let mut path = self.path();
        if !self.names.is_empty() {
            path.push('/');
        }
        path.push_str(name);
        path
    }
}

/// Push the components of `path` on a walk's `pending` stack so the first
/// component is on top. Empty components (`//`) and `.` are dropped.
fn push_components(pending: &mut Vec<String>, path: &str) {
    for component in path.rsplit('/').filter(|component| !component.is_empty() && *component != ".") {
        pending.push(component.to_string());
    }
}

/// The target text of a symbolic link.
fn read_symlink_target(link: &Arc<dyn Inode>) -> Result<String, FsError> {
    let mut buffer = [0u8; 512];
    let length = link.read_at(0, &mut buffer)?;
    core::str::from_utf8(&buffer[..length]).map(String::from).map_err(|_| FsError::InvalidArgument)
}

// ---------------------------------------------------------------------------
// Global VFS mount table
// ---------------------------------------------------------------------------

struct SyncMountTable(UnsafeCell<Option<MountTable>>);
unsafe impl Sync for SyncMountTable {}

static VFS_MOUNT_TABLE: SyncMountTable = SyncMountTable(UnsafeCell::new(None));

/// Initialise the global VFS with a tmpfs root and devfs at /dev.
///
/// Must be called once during kernel boot after the heap is available.
///
/// # Safety
/// Must be called single-threaded with IRQs disabled.
pub unsafe fn vfs_init() {
    use super::tmpfs::TmpfsDir;
    use super::devfs::{devfs_create, devfs_seed_entropy};

    let table_slot = &mut *VFS_MOUNT_TABLE.0.get();

    let mut table = MountTable::new();

    // Root filesystem: tmpfs at "/".
    let root = TmpfsDir::new();

    // Create standard top-level directories.
    let _ = root.mkdir("tmp");
    let _ = root.mkdir("mnt");
    let _ = root.mkdir("bin");
    let _ = root.mkdir("etc");

    table.mount("/", root, "", "tmpfs");

    // A mount of its own, so that it survives the disk taking over "/".
    table.mount("/dev", devfs_create(), "", "devfs");

    // Mount the virtual procfs at "/proc".
    table.mount("/proc", super::procfs::ProcfsRootInode::new(), "", "procfs");

    // The runtime directory: sockets, pipes and state that must not outlive
    // the boot (FHS 3.0 §3.15 "/run": "cleared at the beginning of the boot
    // process"; docs/specs/system-files-and-folders.md, "//ram:/run/").
    // A tmpfs of its own, mounted like /dev, so it stays when the disk takes
    // over "/" and is empty at every boot. Owned by root, mode 0755: only
    // root creates entries in it; services make subdirectories as needed.
    table.mount("/run", TmpfsDir::new_with_mode(0o040755), "", "tmpfs");

    // Temporary files (FHS 3.0 §3.18 "/tmp": "programs must not assume that
    // any files or directories in /tmp are preserved between invocations";
    // docs/specs/system-files-and-folders.md, "//ram:/tmp/"). A tmpfs of
    // its own like /run, but every user may create files in it: mode 1777,
    // world-writable with the sticky bit, as on every Unix (the sticky bit
    // is not enforced yet, see docs/debt/filesystems.md). sh sets TMPDIR
    // to it.
    table.mount("/tmp", TmpfsDir::new_with_mode(0o041777), "", "tmpfs");

    // Seed entropy from CNTPCT_EL0 (available after Phase 3).
    let cntpct: u64;
    core::arch::asm!("mrs {}, cntpct_el0", out(reg) cntpct);
    devfs_seed_entropy(cntpct);

    *table_slot = Some(table);
}

/// Access the global VFS mount table.
///
/// # Safety
/// Must be called after `vfs_init()` and with IRQs disabled.
pub unsafe fn with_vfs<F, R>(function: F) -> R
where
    F: FnOnce(&mut MountTable) -> R,
{
    let slot = &mut *VFS_MOUNT_TABLE.0.get();
    function(slot.as_mut().expect("vfs not initialised"))
}

/// Mount an additional filesystem at `path`.
///
/// `source` is the device path in Bazzulto Path Model (e.g. "//dev:diskb:1/"),
/// or empty string for virtual filesystems.
/// `fstype` is the filesystem type (e.g. "fat32", "bafs", "tmpfs").
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn vfs_mount(path: &str, root: Arc<dyn Inode>, source: &str, fstype: &str) {
    with_vfs(|table| table.mount(path, root, source, fstype));
}

/// Enumerate all mount entries.
///
/// Calls `callback` for each entry with `(mountpoint, source, fstype, root_inode)`.
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn vfs_for_each_mount<F>(callback: F)
where
    F: FnMut(&str, &str, &str, &alloc::sync::Arc<dyn Inode>),
{
    with_vfs(|table| table.for_each_mount(callback));
}

/// Flush every mounted file system: `fsync` on the root of each mount, which
/// for a file system that keeps changes in memory (Btrfs) commits the whole
/// volume. Used by sync(2) and before the machine powers off or reboots.
/// The roots are collected first so no flush runs under the mount table lock.
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn vfs_sync_all() {
    let mut roots: Vec<Arc<dyn Inode>> = Vec::new();
    vfs_for_each_mount(|_, _, _, root| roots.push(Arc::clone(root)));
    for root in roots {
        let _ = root.fsync();
    }
}

/// Resolve an absolute path to its canonical path and inode, following a
/// final symbolic link. `chdir` stores that path as the working directory,
/// and `open` remembers it for a directory (`fchdir`).
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn vfs_resolve_with_path(path: &str) -> Result<(String, Arc<dyn Inode>), FsError> {
    with_vfs(|table| table.resolve_with_path(path, true))
}

/// Resolve an absolute path to an inode. A system call passes a user path
/// through `systemcalls::vfs::resolve_to_absolute` first.
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn vfs_resolve(path: &str) -> Result<Arc<dyn Inode>, FsError> {
    with_vfs(|table| table.resolve_inode(path))
}

/// Resolve an absolute path without following a final symbolic link.
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn vfs_resolve_no_follow(path: &str) -> Result<Arc<dyn Inode>, FsError> {
    with_vfs(|table| table.resolve_inode_no_follow(path))
}

/// Resolve a path and return the (parent directory, file name) pair.
///
/// Used by `open(O_CREAT)`, `mkdir`, `unlink`, `rename`.
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn vfs_resolve_parent(path: &str) -> Result<(Arc<dyn Inode>, String), FsError> {
    with_vfs(|table| table.resolve_parent(path))
}

/// `vfs_resolve_parent` that also returns the canonical path of the parent:
/// `(parent, parent path, name)`. See `MountTable::resolve_parent_with_path`.
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn vfs_resolve_parent_with_path(path: &str) -> Result<(Arc<dyn Inode>, String, String), FsError> {
    with_vfs(|table| table.resolve_parent_with_path(path))
}
