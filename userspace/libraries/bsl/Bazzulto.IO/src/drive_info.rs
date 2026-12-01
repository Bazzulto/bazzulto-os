//! Mounted filesystems as drives (`System.IO.DriveInfo` in .NET terms).

use alloc::vec::Vec;
use crate::records::MountInfo;

/// Kind of storage behind a mounted filesystem.
///
/// Stability: stable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DriveType {
    /// Unknown filesystem type.
    Unknown,
    /// A block device (`btrfs`, `fat32`, `bafs`, ...).
    Fixed,
    /// Memory or kernel-generated (`tmpfs`, `devfs`, `procfs`).
    Ram,
    /// A network filesystem.
    Network,
}

/// One mounted filesystem.
///
/// Thread safety: plain value. Stability: stable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveInfo {
    mount: MountInfo,
}

impl DriveInfo {
    /// Every mounted filesystem.
    ///
    /// Errors: as for `crate::getmounts`. Stability: stable.
    pub fn get_drives() -> Result<Vec<DriveInfo>, i32> {
        Ok(crate::getmounts()?.into_iter().map(|mount| DriveInfo { mount }).collect())
    }

    /// Mountpoint path. Stability: stable.
    pub fn name(&self) -> &str {
        &self.mount.mountpoint
    }

    /// Kind of storage, from the filesystem type. Stability: stable.
    pub fn drive_type(&self) -> DriveType {
        match self.mount.fstype.as_str() {
            "tmpfs" | "devfs" | "procfs" | "ramfs" => DriveType::Ram,
            "nfs" | "cifs" | "smbfs" => DriveType::Network,
            "" => DriveType::Unknown,
            _ => DriveType::Fixed,
        }
    }

    /// Capacity in bytes (0 when unknown). Stability: stable.
    pub fn total_size(&self) -> u64 {
        self.mount.total_blocks.saturating_mul(512)
    }

    /// Free bytes (0 when unknown). Stability: stable.
    pub fn available_free_space(&self) -> u64 {
        self.mount.free_blocks.saturating_mul(512)
    }

    /// Used bytes. Stability: stable.
    pub fn used_space(&self) -> u64 {
        self.total_size().saturating_sub(self.available_free_space())
    }

    /// Whether the filesystem reports a capacity. Stability: stable.
    pub fn is_ready(&self) -> bool {
        self.mount.total_blocks > 0
    }

    /// Source device path. Stability: stable.
    pub fn volume_label(&self) -> &str {
        &self.mount.source
    }

    /// Filesystem type. Stability: stable.
    pub fn drive_format(&self) -> &str {
        &self.mount.fstype
    }
}
