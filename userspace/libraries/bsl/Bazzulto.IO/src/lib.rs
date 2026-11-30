//! Bazzulto.IO — files, directories, streams and mounts.
//!
//! Conventions (shared with `bazzulto_system`):
//! - Fallible calls return `Result<T, i32>` with a negative errno.
//! - Paths are `&str`; text decoded from non-UTF-8 names (see
//!   `bazzulto_system::name_bytes`) is turned back into the original bytes
//!   before it reaches the kernel. Paths are never truncated.
//! - Every public item is stable unless its documentation says provisional.
//!
//! Thread safety: types hold no shared state; each documents its own rules.

#![no_std]
#![warn(missing_docs)]

extern crate alloc;

pub(crate) use bazzulto_system::name_bytes;

pub mod binary_reader;
pub mod binary_writer;
pub mod directory;
pub mod directory_info;
pub mod drive_info;
pub mod file;
pub mod file_info;
pub mod io_traits;
pub mod memory_stream;
pub mod path;
pub mod records;
pub mod stream;
pub mod stream_reader;
pub mod stream_writer;

pub use binary_reader::BinaryReader;
pub use binary_writer::BinaryWriter;
pub use directory::{Directory, DirectoryEntry, EntryKind};
pub use directory_info::DirectoryInfo;
pub use drive_info::{DriveInfo, DriveType};
pub use file::{File, Metadata};
pub use file_info::FileInfo;
pub use io_traits::{Read, Seek, SeekFrom, Write};
pub use memory_stream::MemoryStream;
pub use path::Path;
pub use records::MountInfo;
pub use stream::{stderr, stdin, stdout, Stream};
pub use stream_reader::StreamReader;
pub use stream_writer::StreamWriter;

use alloc::vec::Vec;
use bazzulto_system::errno::EEXIST;
use bazzulto_system::{c_string, check, raw};

/// Mount filesystem `fstype` (`"btrfs"`, `"fat32"`, `"tmpfs"`, ...) from the
/// device path `source` (`"//dev:diskb:1/"`) at `target`.
///
/// Errors: `-ENOENT`, `-EINVAL`, `-EPERM`. Stability: stable.
pub fn mount(source: &str, target: &str, fstype: &str) -> Result<(), i32> {
    let (source, target, fstype) = (c_string(source)?, c_string(target)?, c_string(fstype)?);
    check(raw::raw_mount(source.as_ptr(), target.as_ptr(), fstype.as_ptr())).map(|_| ())
}

/// The mounted filesystems.
///
/// The kernel caps each string at 255 bytes.
/// Errors: kernel errors of `getmounts`. Stability: stable.
pub fn getmounts() -> Result<Vec<MountInfo>, i32> {
    let mut buffer: Vec<u8> = Vec::new();
    loop {
        let needed = check(raw::raw_getmounts(core::ptr::null_mut(), 0))? as usize;
        buffer.resize(needed.max(1), 0);
        let written = check(raw::raw_getmounts(buffer.as_mut_ptr(), buffer.len()))? as usize;
        // A mount added between the two calls makes the second ask for more.
        if written <= buffer.len() {
            return Ok(records::parse_mounts(&buffer[..written]));
        }
    }
}

/// Create the directory `path` and every missing parent (mode 0755).
///
/// Accepts POSIX paths and Bazzulto canonical paths (`//home:user/` is
/// `/home/user`). Directories that already exist are not an error.
///
/// Errors: the first `mkdir` failure other than `-EEXIST`.
/// Stability: stable.
pub fn create_dir_all(path: &str) -> Result<(), i32> {
    let posix = canonical_to_posix(path);
    let trimmed = posix.trim_end_matches('/');
    if trimmed.is_empty() {
        return Ok(());
    }
    for (index, _) in trimmed.match_indices('/').filter(|(index, _)| *index > 0).chain(core::iter::once((trimmed.len(), ""))) {
        let prefix = c_string(&trimmed[..index])?;
        let result = raw::raw_mkdir(prefix.as_ptr(), 0o755);
        // Existing directories may answer EEXIST or, as mountpoints or
        // read-only parents, another error; only a missing one is a failure.
        if result < 0 && result != -(EEXIST as i64) && !file::metadata(&trimmed[..index]).is_ok_and(|metadata| metadata.is_dir()) {
            return Err(result as i32);
        }
    }
    Ok(())
}

/// `//home:user/` → `/home/user`; other paths unchanged.
fn canonical_to_posix(path: &str) -> alloc::string::String {
    match path.strip_prefix("//") {
        Some(rest) => {
            let mut posix = alloc::string::String::from("/");
            posix.push_str(&rest.replace(':', "/"));
            posix
        }
        None => alloc::string::String::from(path),
    }
}
