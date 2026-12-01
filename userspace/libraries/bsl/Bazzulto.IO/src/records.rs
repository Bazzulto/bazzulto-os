//! Parsers for the binary records the kernel returns (`getdents64`,
//! `getmounts`). Pure functions, also built by the host tests.

use alloc::string::String;
use alloc::vec::Vec;
use crate::name_bytes::decode_name_bytes;

/// Kind of a directory entry, from `d_type`.
///
/// Stability: stable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EntryKind {
    /// Regular file.
    File,
    /// Directory.
    Directory,
    /// Symbolic link.
    Symlink,
    /// Anything else, or a filesystem that does not report the type.
    Other,
}

/// One entry of a directory.
///
/// Stability: stable.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct DirectoryEntry {
    /// Bare name (no directory part).
    pub name: String,
    /// Entry kind.
    pub kind: EntryKind,
}

// linux_dirent64: d_ino u64 at 0, d_off u64 at 8, d_reclen u16 at 16,
// d_type u8 at 18, NUL-terminated d_name at 19.
const DIRENT_NAME_OFFSET: usize = 19;
const DT_DIR: u8 = 4;
const DT_REG: u8 = 8;
const DT_LNK: u8 = 10;

/// Append the entries of one `getdents64` buffer to `entries`.
pub(crate) fn parse_dirents(buffer: &[u8], entries: &mut Vec<DirectoryEntry>) {
    let mut offset = 0usize;
    while offset + DIRENT_NAME_OFFSET <= buffer.len() {
        let record_length = u16::from_le_bytes([buffer[offset + 16], buffer[offset + 17]]) as usize;
        if record_length < DIRENT_NAME_OFFSET || offset + record_length > buffer.len() {
            break;
        }
        let name = &buffer[offset + DIRENT_NAME_OFFSET..offset + record_length];
        let name = &name[..name.iter().position(|&byte| byte == 0).unwrap_or(name.len())];
        if !name.is_empty() && name != b"." && name != b".." {
            let kind = match buffer[offset + 18] {
                DT_REG => EntryKind::File,
                DT_DIR => EntryKind::Directory,
                DT_LNK => EntryKind::Symlink,
                _ => EntryKind::Other,
            };
            entries.push(DirectoryEntry { name: decode_name_bytes(name), kind });
        }
        offset += record_length;
    }
}

/// One mounted filesystem, as reported by `getmounts`.
///
/// Stability: stable.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct MountInfo {
    /// Mountpoint path (e.g. `"/"`, `"/home/user"`).
    pub mountpoint: String,
    /// Source device in the Bazzulto Path Model (e.g. `"//dev:diska:1/"`);
    /// empty for virtual filesystems.
    pub source: String,
    /// Filesystem type (e.g. `"btrfs"`, `"tmpfs"`).
    pub fstype: String,
    /// Capacity in 512-byte blocks; 0 when the filesystem does not report it.
    pub total_blocks: u64,
    /// Free 512-byte blocks; 0 when the filesystem does not report it.
    pub free_blocks: u64,
}

/// Parse a `getmounts` buffer. A truncated last record is dropped.
pub(crate) fn parse_mounts(data: &[u8]) -> Vec<MountInfo> {
    fn text(data: &[u8], position: &mut usize) -> Option<String> {
        let length = *data.get(*position)? as usize;
        let bytes = data.get(*position + 1..*position + 1 + length)?;
        *position += 1 + length;
        Some(decode_name_bytes(bytes))
    }
    fn number(data: &[u8], position: &mut usize) -> Option<u64> {
        let bytes = data.get(*position..*position + 8)?;
        *position += 8;
        Some(u64::from_le_bytes(bytes.try_into().ok()?))
    }
    let mut mounts = Vec::new();
    let mut position = 0usize;
    while position < data.len() {
        let parsed = (|| Some(MountInfo {
            mountpoint: text(data, &mut position)?,
            source: text(data, &mut position)?,
            fstype: text(data, &mut position)?,
            total_blocks: number(data, &mut position)?,
            free_blocks: number(data, &mut position)?,
        }))();
        match parsed {
            Some(mount) => mounts.push(mount),
            None => break,
        }
    }
    mounts
}
