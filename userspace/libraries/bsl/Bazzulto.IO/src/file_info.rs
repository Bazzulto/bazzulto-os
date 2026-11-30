//! Path-based file operations (`System.IO.FileInfo` in .NET terms).

use alloc::string::String;
use alloc::vec::Vec;
use crate::file::{self, File, Metadata, O_APPEND, O_CREAT, O_WRONLY};
use crate::path::Path;

/// A file named by its path. Holds no descriptor: each method opens and
/// closes what it needs.
///
/// Thread safety: plain value. Stability: stable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileInfo {
    path: String,
}

impl FileInfo {
    /// Refer to the file at `path` (no I/O). Stability: stable.
    pub fn new(path: &str) -> Self {
        FileInfo { path: String::from(path) }
    }

    /// The path. Stability: stable.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Whether something exists at the path. Stability: stable.
    pub fn exists(&self) -> bool {
        file::metadata(&self.path).is_ok()
    }

    /// Last path component. Stability: stable.
    pub fn name(&self) -> &str {
        Path::file_name_of(&self.path)
    }

    /// Text after the last `.` of the name; `None` for dotfiles and names
    /// without a dot. Stability: stable.
    pub fn extension(&self) -> Option<&str> {
        Path::extension_of(self.name())
    }

    /// Parent directory path, or `None` without a `/`. Stability: stable.
    pub fn parent_directory(&self) -> Option<String> {
        Path::new(&self.path).parent().map(|parent| String::from(parent.as_str()))
    }

    /// Open for reading. Errors: as for `File::open`. Stability: stable.
    pub fn open_read(&self) -> Result<File, i32> {
        File::open(&self.path)
    }

    /// Create or truncate, open for writing. Errors: as for `File::create`.
    ///
    /// Stability: stable.
    pub fn open_write(&self) -> Result<File, i32> {
        File::create(&self.path)
    }

    /// Open for appending, creating the file (mode 0666 minus the umask) if
    /// needed. Errors: as for `File::open_with`. Stability: stable.
    pub fn open_append(&self) -> Result<File, i32> {
        File::open_with(&self.path, O_WRONLY | O_CREAT | O_APPEND, 0o666)
    }

    /// Delete the file. Errors: as for `file::unlink`. Stability: stable.
    pub fn delete(&self) -> Result<(), i32> {
        file::unlink(&self.path)
    }

    /// The whole content. Errors: as for `File::read_to_end`.
    ///
    /// Stability: stable.
    pub fn read_all_bytes(&self) -> Result<Vec<u8>, i32> {
        self.open_read()?.read_to_end()
    }

    /// The whole content as UTF-8. Errors: `-EILSEQ` if it is not UTF-8.
    ///
    /// Stability: stable.
    pub fn read_all_text(&self) -> Result<String, i32> {
        self.open_read()?.read_to_string()
    }

    /// Replace the content with `data`. Stability: stable.
    pub fn write_all_bytes(&self, data: &[u8]) -> Result<(), i32> {
        self.open_write()?.write_all(data)
    }

    /// Replace the content with `text`. Stability: stable.
    pub fn write_all_text(&self, text: &str) -> Result<(), i32> {
        self.write_all_bytes(text.as_bytes())
    }

    /// Metadata, following a final symbolic link.
    ///
    /// Errors: as for `file::metadata`. Stability: stable.
    pub fn metadata(&self) -> Result<Metadata, i32> {
        file::metadata(&self.path)
    }

    /// Size in bytes. Stability: stable.
    pub fn length_in_bytes(&self) -> Result<u64, i32> {
        Ok(self.metadata()?.size)
    }

    /// Mode bits (file type and permissions, `st_mode`). Stability: stable.
    pub fn permissions(&self) -> Result<u32, i32> {
        Ok(self.metadata()?.mode)
    }
}
