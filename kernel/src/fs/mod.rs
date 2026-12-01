// fs/mod.rs — File system modules.

pub mod bafs_driver;
pub mod btrfs;
pub mod devfs;
pub mod epoll;
pub mod fat32;
pub mod fifo;
pub mod inode;
pub mod mount;
pub mod name_bytes;
pub mod partition;
pub mod pipe;
pub mod poll;
pub mod procfs;
pub mod ramfs;
pub mod tmpfs;
pub mod vfs;

pub use vfs::FileDescriptor;
pub use name_bytes::{decode_name_bytes, encode_name_text};
pub use ramfs::{ramfs_find, ramfs_list, ramfs_register_file};
pub use mount::{vfs_init, vfs_mount, vfs_resolve, vfs_resolve_no_follow, vfs_resolve_parent, with_vfs,
                vfs_resolve_with_path, vfs_resolve_parent_with_path,
                vfs_mark_kernel_exec_only, vfs_is_kernel_exec_only,
                vfs_for_each_mount, vfs_sync_all};
pub use inode::{Inode, InodeType, InodeStat, DirEntry, FileTime, FsError, SymlinkInode,
                vfs_check_access, ACCESS_READ, ACCESS_WRITE, ACCESS_EXECUTE};
