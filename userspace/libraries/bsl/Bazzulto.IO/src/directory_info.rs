//! Path-based directory operations (`System.IO.DirectoryInfo` in .NET terms).

use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::{c_string, check, raw};
use crate::directory::{self, join, EntryKind};
use crate::file_info::FileInfo;
use crate::path::Path;

/// A directory named by its path. Holds no descriptor.
///
/// Thread safety: plain value. Stability: stable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirectoryInfo {
    path: String,
}

impl DirectoryInfo {
    /// Refer to the directory at `path` (no I/O). Stability: stable.
    pub fn new(path: &str) -> Self {
        DirectoryInfo { path: String::from(path) }
    }

    /// The path. Stability: stable.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Whether a directory exists at the path. Stability: stable.
    pub fn exists(&self) -> bool {
        crate::file::metadata(&self.path).is_ok_and(|metadata| metadata.is_dir())
    }

    /// Last path component. Stability: stable.
    pub fn name(&self) -> &str {
        Path::file_name_of(self.path.trim_end_matches('/'))
    }

    /// Parent directory, or `None` at the root or without a `/`.
    ///
    /// Stability: stable.
    pub fn parent(&self) -> Option<DirectoryInfo> {
        Path::new(&self.path).parent().map(|parent| DirectoryInfo::new(parent.as_str()))
    }

    /// Create the directory (mode 0755).
    ///
    /// Errors: `-EEXIST`, `-ENOENT` (missing parent), `-EACCES`.
    /// Stability: stable.
    pub fn create(&self) -> Result<(), i32> {
        let path = c_string(&self.path)?;
        check(raw::raw_mkdir(path.as_ptr(), 0o755)).map(|_| ())
    }

    /// Remove the directory, which must be empty.
    ///
    /// Errors: `-ENOTEMPTY`, `-ENOENT`, `-EACCES`. Stability: stable.
    pub fn delete(&self) -> Result<(), i32> {
        let path = c_string(&self.path)?;
        check(raw::raw_rmdir(path.as_ptr())).map(|_| ())
    }

    /// Delete the file `filename` (a bare name) inside this directory.
    ///
    /// Errors: as for `file::unlink`. Stability: stable.
    pub fn delete_file(&self, filename: &str) -> Result<(), i32> {
        crate::file::unlink(&join(&self.path, filename))
    }

    /// The regular files in this directory.
    ///
    /// Errors: as for `directory::entries`. Stability: stable.
    pub fn get_files(&self) -> Result<Vec<FileInfo>, i32> {
        self.children(EntryKind::File, |path| FileInfo::new(path))
    }

    /// The subdirectories of this directory.
    ///
    /// Errors: as for `directory::entries`. Stability: stable.
    pub fn get_directories(&self) -> Result<Vec<DirectoryInfo>, i32> {
        self.children(EntryKind::Directory, |path| DirectoryInfo::new(path))
    }

    /// Names of every entry. Errors: as for `directory::entries`.
    ///
    /// Stability: stable.
    pub fn get_entries(&self) -> Result<Vec<String>, i32> {
        directory::read_dir(&self.path)
    }

    /// The regular files whose name ends with `extension` (e.g. `".txt"`).
    ///
    /// Errors: as for `directory::entries`. Stability: stable.
    pub fn enumerate_files(&self, extension: &str) -> Result<Vec<FileInfo>, i32> {
        Ok(self.get_files()?.into_iter().filter(|file| file.name().ends_with(extension)).collect())
    }

    fn children<T>(&self, kind: EntryKind, make: impl Fn(&str) -> T) -> Result<Vec<T>, i32> {
        Ok(directory::entries(&self.path)?
            .into_iter()
            .filter(|entry| entry.kind == kind)
            .map(|entry| make(&join(&self.path, &entry.name)))
            .collect())
    }
}
