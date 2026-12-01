// fs/btrfs/mod.rs — Btrfs filesystem driver for the Bazzulto kernel.
//
// A single-device, uncompressed Btrfs read-write driver that integrates with
// the kernel VFS via the `Inode` trait.
//
//   - `superblock`, `chunk`: mount-time parsing, logical → physical mapping.
//   - `tree`:  FS tree range queries and copy-on-write transactions.
//   - `ops`:   files, directories, links and attributes on top of `tree`.
//   - `write`: block allocator and node serialization.
//
// Not supported: compression, RAID / multi-device, subvolumes other than the
// default one, reflinks, timestamps, and the on-disk extent tree (free space
// is recomputed from the live trees at mount).
//
// Reference: btrfs on-disk format, Linux kernel fs/btrfs/.

pub mod btree;
pub mod chunk;
pub mod crc32c;
mod mount_options;
pub mod ondisk;
mod ops;
pub mod superblock;
mod tree;
pub mod write;

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::sync::{Arc, Weak};
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::fs::inode::{
    DirEntry, FileTime, FsError, Inode, InodeStat, InodeType,
};
use crate::hal::disk::BlockDevice;
use crate::sync::{Mutex, SpinLock};

use self::chunk::ChunkMap;
use self::ondisk::*;
use self::write::ChunkAllocator;

const MODE_REGULAR_FILE: u32 = 0o100644;
const MODE_DIRECTORY: u32 = 0o040755;
const MODE_SYMLINK: u32 = 0o120777;
const MODE_TYPE_MASK: u32 = 0o170000;
/// Named pipe and socket: on disk they are bare inodes (owner, mode,
/// times); what they lead to lives in memory (`fs::fifo`, `ipc::socket`).
const MODE_FIFO: u32 = 0o010000;
const MODE_SOCKET: u32 = 0o140000;

/// All mutable state for a mounted Btrfs volume.
///
/// Shared across all `BtrfsInode` instances via `Arc<Mutex<…>>`: a
/// sleeping lock, because operations and commits do disk I/O while they
/// hold it, and disk I/O sleeps.
pub struct BtrfsVolume {
    disk: Arc<dyn BlockDevice>,
    partition_start_lba: u64,
    superblock: BtrfsSuperblock,
    chunk_map: ChunkMap,
    /// Generation of the transaction being built.
    generation: u64,
    root_tree_root: u64,
    root_tree_level: u8,
    fs_tree_root: u64,
    fs_tree_level: u8,
    allocator: ChunkAllocator,
    next_objectid: u64,
    /// Recently used tree nodes by logical address.
    node_cache: Vec<(u64, Vec<u8>)>,
    /// Blocks allocated by the running operation, released if it fails.
    pending_allocations: Vec<(u64, u64)>,
    /// Blocks the running operation stops using (see `end_operation`).
    pending_frees: Vec<(u64, u64)>,
    /// Blocks allocated since the last commit, by address: no committed
    /// tree refers to them, so they may be released as soon as they are dropped.
    uncommitted: BTreeMap<u64, u64>,
    /// Blocks the committed tree still refers to, released after the next commit.
    freed_by_commit: Vec<(u64, u64)>,
    /// Tree nodes written since the last commit, by address; only in memory.
    dirty_nodes: BTreeMap<u64, Vec<u8>>,
    /// `commit=` mount option, in timer ticks.
    commit_interval_ticks: u64,
    /// Tick by which the oldest uncommitted change must be committed;
    /// `u64::MAX` when there is none. Read without the volume lock by
    /// `commit_due_volumes`.
    commit_due_tick: Arc<AtomicU64>,
    /// Superblock commits since mount (`/proc/btrfs`).
    commits: u64,
    /// Objects some `BtrfsInode` refers to. Dropping a `BtrfsInode` only
    /// releases its `Arc`, so a drop never takes the volume lock or does I/O.
    handles: BTreeMap<u64, Weak<()>>,
}

impl BtrfsVolume {
    fn nodesize(&self) -> u32 {
        self.superblock.nodesize
    }

    /// The token every `BtrfsInode` of `objectid` holds while it exists.
    fn handle(&mut self, objectid: u64) -> Arc<()> {
        if let Some(handle) = self.handles.get(&objectid).and_then(Weak::upgrade) {
            return handle;
        }
        // Forget dead entries now and then so lookups do not grow the map forever.
        if self.handles.len().is_power_of_two() {
            self.handles.retain(|_, handle| handle.strong_count() > 0);
        }
        let handle = Arc::new(());
        self.handles.insert(objectid, Arc::downgrade(&handle));
        handle
    }

    /// Whether a descriptor, mapping or working directory still uses the object.
    fn is_open(&self, objectid: u64) -> bool {
        self.handles.get(&objectid).is_some_and(|handle| handle.strong_count() > 0)
    }
}

/// A VFS inode backed by a Btrfs FS tree object.
pub struct BtrfsInode {
    btrfs_objectid: u64,
    volume: Arc<Mutex<BtrfsVolume>>,
    /// Keeps the object alive after its last name is removed (orphan).
    _handle: Arc<()>,
}

unsafe impl Send for BtrfsInode {}
unsafe impl Sync for BtrfsInode {}

impl BtrfsInode {
    /// `state` is the locked `volume`, so the object cannot be deleted
    /// between finding it and registering the new inode.
    fn new(btrfs_objectid: u64, volume: Arc<Mutex<BtrfsVolume>>, state: &mut BtrfsVolume) -> Arc<dyn Inode> {
        Arc::new(BtrfsInode {
            btrfs_objectid,
            _handle: state.handle(btrfs_objectid),
            volume,
        })
    }

    fn volume_identity(&self) -> usize {
        Arc::as_ptr(&self.volume) as usize
    }
}

impl Inode for BtrfsInode {
    fn inode_type(&self) -> InodeType {
        match self.volume.lock().inode(self.btrfs_objectid) {
            Some(inode) if inode.is_directory() => InodeType::Directory,
            Some(inode) if inode.is_symlink() => InodeType::Symlink,
            Some(inode) if inode.mode & MODE_TYPE_MASK == MODE_FIFO => InodeType::Fifo,
            // The inode model has no socket type; sockets pass as devices.
            Some(inode) if inode.mode & MODE_TYPE_MASK == MODE_SOCKET => InodeType::CharDevice,
            _ => InodeType::RegularFile,
        }
    }

    fn stat(&self) -> InodeStat {
        match self.volume.lock().inode(self.btrfs_objectid) {
            Some(inode) => InodeStat {
                inode_number: self.btrfs_objectid,
                size: inode.size,
                mode: inode.mode as u64,
                nlinks: inode.nlink as u64,
                uid: inode.uid,
                gid: inode.gid,
            },
            None => InodeStat {
                inode_number: self.btrfs_objectid,
                size: 0,
                mode: MODE_REGULAR_FILE as u64,
                nlinks: 0,
                uid: 0,
                gid: 0,
            },
        }
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<usize, FsError> {
        self.volume.lock().read_file(self.btrfs_objectid, offset, buf)
    }

    fn write_at(&self, offset: u64, buf: &[u8]) -> Result<usize, FsError> {
        self.volume.lock().write_file(self.btrfs_objectid, offset, buf)
    }

    fn truncate(&self, new_size: u64) -> Result<(), FsError> {
        self.volume.lock().truncate_file(self.btrfs_objectid, new_size)
    }

    /// Commits the whole volume: a Btrfs transaction is volume-wide, so
    /// fsync, fdatasync and syncfs all mean "commit now".
    fn fsync(&self) -> Result<(), FsError> {
        self.volume.lock().commit()
    }

    fn lookup(&self, name: &str) -> Option<Arc<dyn Inode>> {
        let mut volume = self.volume.lock();
        let entry = volume.lookup_entry(self.btrfs_objectid, name)?;
        let node = BtrfsInode::new(entry.objectid, Arc::clone(&self.volume), &mut volume);
        drop(volume);
        // A FIFO or socket inode is only a name with metadata: hand out the
        // in-memory object that stands for it.
        Some(match entry.file_type {
            BTRFS_FT_FIFO => crate::fs::fifo::FifoInode::attached(node),
            BTRFS_FT_SOCK => crate::ipc::socket::BoundSocketInode::attached(node),
            _ => node,
        })
    }

    fn readdir(&self, index: usize) -> Option<DirEntry> {
        let (_, entry) = self.volume.lock().entries(self.btrfs_objectid).into_iter().nth(index)?;
        Some(DirEntry {
            name: entry.name,
            inode_type: match entry.file_type {
                BTRFS_FT_DIR => InodeType::Directory,
                BTRFS_FT_SYMLINK => InodeType::Symlink,
                BTRFS_FT_FIFO => InodeType::Fifo,
                BTRFS_FT_CHRDEV | BTRFS_FT_SOCK => InodeType::CharDevice,
                _ => InodeType::RegularFile,
            },
            inode_number: entry.objectid,
        })
    }

    fn create(&self, name: &str) -> Result<Arc<dyn Inode>, FsError> {
        let mut volume = self.volume.lock();
        let objectid = volume.create_node(self.btrfs_objectid, name, MODE_REGULAR_FILE, &[])?;
        Ok(BtrfsInode::new(objectid, Arc::clone(&self.volume), &mut volume))
    }

    fn mkdir(&self, name: &str) -> Result<Arc<dyn Inode>, FsError> {
        let mut volume = self.volume.lock();
        let objectid = volume.create_node(self.btrfs_objectid, name, MODE_DIRECTORY, &[])?;
        Ok(BtrfsInode::new(objectid, Arc::clone(&self.volume), &mut volume))
    }

    fn unlink(&self, name: &str) -> Result<(), FsError> {
        self.volume.lock().unlink(self.btrfs_objectid, name)
    }

    fn rename_child(&self, name: &str, new_parent: &Arc<dyn Inode>, new_name: &str, flags: u32) -> Result<(), FsError> {
        match new_parent.btrfs_identity() {
            Some((volume, new_directory)) if volume == self.volume_identity() => {
                self.volume.lock().rename(self.btrfs_objectid, name, new_directory, new_name, flags)
            }
            _ => Err(FsError::NotSupported),
        }
    }

    fn set_mode(&self, mode: u64) -> Result<(), FsError> {
        self.volume.lock().set_attributes(self.btrfs_objectid, Some(mode as u32), None, None)
    }

    fn set_owner(&self, uid: u32, gid: u32) -> Result<(), FsError> {
        let keep_or = |value: u32| if value == u32::MAX { None } else { Some(value) };
        self.volume.lock().set_attributes(self.btrfs_objectid, None, keep_or(uid), keep_or(gid))
    }

    fn times(&self) -> [FileTime; 3] {
        match self.volume.lock().inode(self.btrfs_objectid) {
            Some(inode) => [inode.atime, inode.mtime, inode.ctime].map(|time| (time.sec, time.nsec)),
            None => [(0, 0); 3],
        }
    }

    fn set_times(&self, access: Option<FileTime>, modify: Option<FileTime>) -> Result<(), FsError> {
        let to_disk = |(sec, nsec): FileTime| BtrfsTimespec { sec, nsec };
        self.volume.lock().set_times(self.btrfs_objectid, access.map(to_disk), modify.map(to_disk))
    }

    fn link_child(&self, name: &str, child: Arc<dyn Inode>) -> Result<(), FsError> {
        if let Some((volume, objectid)) = child.btrfs_identity() {
            if volume != self.volume_identity() { return Err(FsError::NotSupported); }
            return self.volume.lock().link(self.btrfs_objectid, name, objectid);
        }
        // A new FIFO or socket arrives as its in-memory object; the disk
        // keeps an inode of that type, which `lookup` turns back into one.
        let mode = child.stat().mode as u32;
        if matches!(mode & MODE_TYPE_MASK, MODE_FIFO | MODE_SOCKET) {
            return self.volume.lock().create_node(self.btrfs_objectid, name, mode, &[]).map(|_| ());
        }
        if child.inode_type() != InodeType::Symlink { return Err(FsError::NotSupported); }
        // A new symlink arrives as an in-memory inode holding only its target.
        let mut target = vec![0u8; child.stat().size as usize];
        let length = child.read_at(0, &mut target)?;
        self.volume.lock()
            .create_node(self.btrfs_objectid, name, MODE_SYMLINK, &target[..length])
            .map(|_| ())
    }

    fn btrfs_identity(&self) -> Option<(usize, u64)> {
        Some((self.volume_identity(), self.btrfs_objectid))
    }

    fn fs_stats(&self) -> Option<(u64, u64)> {
        let (total, used) = self.volume.lock().allocator.usage(BTRFS_BLOCK_GROUP_DATA);
        Some((total / 512, (total - used) / 512))
    }
}

// ---------------------------------------------------------------------------
// Public API: probe and mount
// ---------------------------------------------------------------------------

/// Quick check for Btrfs magic at the given partition.
pub fn btrfs_probe(disk: &Arc<dyn BlockDevice>, partition_start_lba: u64) -> bool {
    superblock::probe_btrfs_magic(&**disk, partition_start_lba)
}

/// A mounted volume, with its `commit_due_tick` readable without the lock.
type VolumeEntry = (Arc<AtomicU64>, Arc<Mutex<BtrfsVolume>>);

/// Every mounted volume, for the `commit=` timer and `/proc/btrfs`.
/// Volumes are never unmounted. A `SpinLock` is enough: it is held only to
/// copy the list, never across a volume lock or disk I/O.
static VOLUMES: SpinLock<Vec<VolumeEntry>> = SpinLock::new(Vec::new());

/// Commit every volume whose oldest uncommitted change is `commit=`
/// seconds old.
///
/// Called on every timer tick taken at EL0 (a CPU busy with user code) and
/// on every pass of the idle loop (an idle CPU); neither holds a kernel
/// lock. The check costs one atomic load per volume.
///
/// The volume is taken with `try_lock`: a volume that some task holds is
/// busy anyway, and the commit runs on a later tick. The idle loop cannot
/// sleep, so there `try_lock` is the only option; at the EL0 tick it keeps
/// the interrupted process, which did not ask for the commit, from queueing
/// behind another task's operation. Once the lock is taken, the commit's
/// disk I/O sleeps at the EL0 tick (that is process context) and is polled
/// in the idle loop (`virtio_blk` picks the wait mode).
pub fn commit_due_volumes() {
    let now = crate::platform::qemu_virt::timer::current_tick();
    // Collected without allocating when nothing is due (the common case).
    let due: Vec<Arc<Mutex<BtrfsVolume>>> = VOLUMES.lock().iter()
        .filter(|(due_tick, _)| now >= due_tick.load(Ordering::Relaxed))
        .map(|(_, volume)| Arc::clone(volume))
        .collect();
    for volume in due {
        if let Some(mut volume) = volume.try_lock() {
            // A failure re-arms the timer; the data stays in memory.
            let _ = volume.commit();
        }
    }
}

/// One line per volume for `/proc/btrfs`: label, `commit=` in seconds,
/// superblock commits since mount, and whether changes wait for a commit.
pub fn proc_status() -> String {
    let mut text = String::new();
    // A copy of the list: never sleep on a volume while holding `VOLUMES`.
    let volumes = VOLUMES.lock().clone();
    for (_, volume) in volumes {
        let volume = volume.lock();
        let end = volume.superblock.label.iter().position(|&b| b == 0).unwrap_or(BTRFS_LABEL_SIZE);
        let label = core::str::from_utf8(&volume.superblock.label[..end]).unwrap_or("?");
        let seconds = volume.commit_interval_ticks * crate::platform::qemu_virt::timer::TICK_INTERVAL_MS / 1000;
        text.push_str(&alloc::format!(
            "{} commit={} commits={} dirty={}\n",
            label, seconds, volume.commits, !volume.uncommitted.is_empty() as u8,
        ));
    }
    text
}

/// Mount a Btrfs filesystem and return the root directory inode.
///
/// `options` is a comma-separated mount option string; only `commit=N`
/// (seconds between automatic commits) is understood.
pub fn btrfs_mount(
    disk: Arc<dyn BlockDevice>,
    partition_start_lba: u64,
    options: &str,
) -> Option<Arc<dyn Inode>> {
    // Read and validate superblock.
    let sb = superblock::read_superblock(&*disk, partition_start_lba).ok()?;
    let nodesize = sb.nodesize;

    // Bootstrap chunk map from sys_chunk_array.
    let mut chunk_map = chunk::parse_sys_chunk_array(
        &sb.sys_chunk_array, sb.sys_chunk_array_size,
    );

    // Load full chunk tree.  We need a temporary clone of the bootstrap map
    // for the read closure because load_chunk_tree mutates chunk_map.
    let chunk_root = sb.chunk_root;
    let chunk_root_level = sb.chunk_root_level;
    let disk_ref = Arc::clone(&disk);
    {
        // Build a snapshot of current mappings for the read closure.
        let bootstrap_map = chunk_map.clone();
        chunk::load_chunk_tree(
            &mut chunk_map, chunk_root, chunk_root_level, nodesize,
            &|logical| {
                let physical = bootstrap_map.logical_to_physical(logical)?;
                let sector = partition_start_lba + physical / 512;
                let sectors = (nodesize as u64 + 511) / 512;
                let mut buf = vec![0u8; nodesize as usize];
                if !disk_ref.read_sectors(sector, sectors as u32, &mut buf) {
                    return None;
                }
                Some(buf)
            },
        );
    }

    // Find FS tree root from root tree.
    let root_tree_root = sb.root;
    let root_tree_level = sb.root_level;
    let fs_tree_key = BtrfsKey::new(BTRFS_FS_TREE_OBJECTID, BTRFS_ROOT_ITEM_KEY, 0);
    let fs_root_item = btree::search_first_ge(
        &*disk, partition_start_lba, &chunk_map, nodesize,
        root_tree_root, root_tree_level, &fs_tree_key,
    )?;

    let (_k, root_item_data) = btree::get_item_data(&fs_root_item.leaf, fs_root_item.slot)?;
    if root_item_data.len() < BtrfsRootItem::SIZE { return None; }
    let root_item = BtrfsRootItem::from_bytes(root_item_data);

    let allocator = ChunkAllocator::new(&chunk_map);
    let mut volume = BtrfsVolume {
        disk,
        partition_start_lba,
        superblock: sb,
        chunk_map,
        generation: root_item.generation,
        root_tree_root,
        root_tree_level,
        fs_tree_root: root_item.bytenr,
        fs_tree_level: root_item.level,
        allocator,
        next_objectid: BTRFS_FIRST_FREE_OBJECTID,
        node_cache: Vec::new(),
        pending_allocations: Vec::new(),
        pending_frees: Vec::new(),
        uncommitted: BTreeMap::new(),
        freed_by_commit: Vec::new(),
        dirty_nodes: BTreeMap::new(),
        commit_interval_ticks: mount_options::commit_interval_seconds(options) * 1000
            / crate::platform::qemu_virt::timer::TICK_INTERVAL_MS,
        commit_due_tick: Arc::new(AtomicU64::new(u64::MAX)),
        commits: 0,
        handles: BTreeMap::new(),
    };
    volume.scan_used_space()?;
    // Files unlinked while open when the system last stopped; nothing has them open now.
    let _ = volume.delete_closed_orphans();

    let due_tick = Arc::clone(&volume.commit_due_tick);
    let shared = Arc::new(Mutex::new(volume));
    VOLUMES.lock().push((due_tick, Arc::clone(&shared)));
    let mut state = shared.lock();
    let root = BtrfsInode::new(BTRFS_FIRST_FREE_OBJECTID, Arc::clone(&shared), &mut state);
    drop(state);
    Some(root)
}

/// Return the filesystem label.
pub fn btrfs_label(disk: &dyn BlockDevice, partition_start_lba: u64) -> Option<String> {
    let sb = superblock::read_superblock(disk, partition_start_lba).ok()?;
    let end = sb.label.iter().position(|&b| b == 0).unwrap_or(BTRFS_LABEL_SIZE);
    let label = core::str::from_utf8(&sb.label[..end]).ok()?;
    Some(String::from(label.trim()))
}
