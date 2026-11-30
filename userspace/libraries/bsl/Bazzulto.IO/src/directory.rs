//! Directory listing through `getdents64`.
//!
//! Entry names are decoded with `bazzulto_system::name_bytes`, so names that
//! are not UTF-8 survive: `name_bytes::encode_name_text(name)` gives back the
//! exact bytes, and the path functions of this crate accept the decoded form.
//! `.` and `..` are never returned.

use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::{check, raw};
use crate::file::{File, O_DIRECTORY, O_RDONLY};
use crate::records::parse_dirents;
pub use crate::records::{DirectoryEntry, EntryKind};

/// Every entry of the directory at `path`.
///
/// Errors: `-ENOENT`, `-ENOTDIR`, `-EACCES`, `-EINVAL`, and read errors.
/// Thread safety: safe. Stability: stable.
pub fn entries(path: &str) -> Result<Vec<DirectoryEntry>, i32> {
    let directory = File::open_with(path, O_RDONLY | O_DIRECTORY, 0)?;
    let mut entries = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let count = check(raw::raw_getdents64(directory.as_raw_fd(), buffer.as_mut_ptr(), buffer.len()))? as usize;
        if count == 0 {
            return Ok(entries);
        }
        parse_dirents(&buffer[..count.min(buffer.len())], &mut entries);
    }
}

/// Names of every entry of the directory at `path`.
///
/// Errors: as for [`entries`]. Thread safety: safe. Stability: stable.
pub fn read_dir(path: &str) -> Result<Vec<String>, i32> {
    Ok(entries(path)?.into_iter().map(|entry| entry.name).collect())
}

/// Directory listing helpers.
///
/// Stability: stable.
pub struct Directory;

impl Directory {
    /// Names of every entry of `dir_path`; see [`read_dir`].
    ///
    /// Stability: stable.
    pub fn read_dir(dir_path: &str) -> Result<Vec<String>, i32> {
        read_dir(dir_path)
    }

    /// Full paths (`dir_path` joined with the name) of the entries of
    /// `dir_path` whose name ends with `suffix`.
    ///
    /// Errors: as for [`entries`]. Stability: stable.
    pub fn list_with_suffix_in(dir_path: &str, suffix: &str) -> Result<Vec<String>, i32> {
        Self::list_matching(dir_path, |name| name.ends_with(suffix))
    }

    /// Full paths of the entries of `dir_path` whose name starts with
    /// `prefix`.
    ///
    /// Errors: as for [`entries`]. Stability: stable.
    pub fn list_with_prefix_in(dir_path: &str, prefix: &str) -> Result<Vec<String>, i32> {
        Self::list_matching(dir_path, |name| name.starts_with(prefix))
    }

    fn list_matching(dir_path: &str, matches: impl Fn(&str) -> bool) -> Result<Vec<String>, i32> {
        Ok(read_dir(dir_path)?
            .into_iter()
            .filter(|name| matches(name))
            .map(|name| join(dir_path, &name))
            .collect())
    }
}

/// `directory` + `/` + `name`, without doubling the slash.
pub(crate) fn join(directory: &str, name: &str) -> String {
    let mut path = String::from(directory);
    if !path.ends_with('/') {
        path.push('/');
    }
    path.push_str(name);
    path
}
