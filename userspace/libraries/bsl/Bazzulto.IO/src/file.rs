//! Files: open, read, write, seek, delete.

use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::errno::EILSEQ;
use bazzulto_system::{c_string, check, raw};

/// Seek from the start of the file. Stability: stable.
pub const SEEK_SET: i32 = 0;
/// Seek from the current offset. Stability: stable.
pub const SEEK_CUR: i32 = 1;
/// Seek from the end of the file. Stability: stable.
pub const SEEK_END: i32 = 2;

/// Open for reading only. Stability: stable.
pub const O_RDONLY: i32 = 0x0;
/// Open for writing only. Stability: stable.
pub const O_WRONLY: i32 = 0x1;
/// Open for reading and writing. Stability: stable.
pub const O_RDWR: i32 = 0x2;
/// Create the file if it does not exist. Stability: stable.
pub const O_CREAT: i32 = 0x40;
/// With `O_CREAT`, fail with `-EEXIST` if the file exists. Stability: stable.
pub const O_EXCL: i32 = 0x80;
/// Truncate the file to length 0. Stability: stable.
pub const O_TRUNC: i32 = 0x200;
/// Every write appends at the end. Stability: stable.
pub const O_APPEND: i32 = 0x400;
/// Fail unless the path is a directory (AArch64 Linux value).
/// Stability: stable.
pub const O_DIRECTORY: i32 = 0x4000;

/// An open file descriptor, closed on drop.
///
/// I/O takes `&self`: the file offset lives in the kernel, as with POSIX
/// descriptors. Thread safety: `Send` and `Sync`; concurrent calls share
/// the offset. Stability: stable.
pub struct File {
    fd: i32,
}

impl File {
    /// Open the existing file at `path` for reading.
    ///
    /// Errors: `-ENOENT`, `-EACCES`, `-EINVAL` (NUL in `path`).
    /// Stability: stable.
    pub fn open(path: &str) -> Result<File, i32> {
        File::open_with(path, O_RDONLY, 0)
    }

    /// Create `path` (mode 0666 minus the umask), or truncate it, and open
    /// it for writing.
    ///
    /// Errors: `-ENOENT` (missing parent), `-EACCES`, `-EINVAL`.
    /// Stability: stable.
    pub fn create(path: &str) -> Result<File, i32> {
        let path = c_string(path)?;
        check(raw::raw_creat(path.as_ptr(), 0o666)).map(|fd| File { fd: fd as i32 })
    }

    /// Open `path` with `O_*` `flags`; `mode` sets the permissions of a file
    /// that `O_CREAT` creates.
    ///
    /// Errors: as for [`File::open`], plus `-EEXIST` with `O_EXCL`.
    /// Stability: stable.
    pub fn open_with(path: &str, flags: i32, mode: u32) -> Result<File, i32> {
        let path = c_string(path)?;
        check(raw::raw_open(path.as_ptr(), flags, mode)).map(|fd| File { fd: fd as i32 })
    }

    /// Take ownership of an open descriptor; it is closed on drop.
    ///
    /// # Safety
    /// `fd` must be open and not owned by anything else.
    ///
    /// Stability: stable.
    pub unsafe fn from_raw_fd(fd: i32) -> File {
        File { fd }
    }

    /// The descriptor, still owned by this `File`. Stability: stable.
    pub fn as_raw_fd(&self) -> i32 {
        self.fd
    }

    /// Give up ownership of the descriptor without closing it.
    ///
    /// Stability: stable.
    pub fn into_raw_fd(self) -> i32 {
        let fd = self.fd;
        core::mem::forget(self);
        fd
    }

    /// Read up to `buf.len()` bytes; 0 means end of file.
    ///
    /// Errors: `-EBADF`, `-EINTR`, `-EIO`. Stability: stable.
    pub fn read(&self, buf: &mut [u8]) -> Result<usize, i32> {
        check(raw::raw_read(self.fd, buf.as_mut_ptr(), buf.len())).map(|count| count as usize)
    }

    /// Write up to `buf.len()` bytes; returns how many were written.
    ///
    /// Errors: `-EBADF`, `-EPIPE`, `-ENOSPC`, `-EIO`. Stability: stable.
    pub fn write(&self, buf: &[u8]) -> Result<usize, i32> {
        check(raw::raw_write(self.fd, buf.as_ptr(), buf.len())).map(|count| count as usize)
    }

    /// Move the offset to `offset` relative to `whence` ([`SEEK_SET`],
    /// [`SEEK_CUR`], [`SEEK_END`]); returns the new offset.
    ///
    /// Errors: `-EINVAL`, `-ESPIPE` on pipes. Stability: stable.
    pub fn seek(&self, offset: i64, whence: i32) -> Result<i64, i32> {
        check(raw::raw_seek(self.fd, offset, whence))
    }

    /// Read from the current offset to end of file.
    ///
    /// Errors: as for [`File::read`]. Stability: stable.
    pub fn read_to_end(&self) -> Result<Vec<u8>, i32> {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let count = self.read(&mut chunk)?;
            if count == 0 {
                return Ok(buffer);
            }
            buffer.extend_from_slice(&chunk[..count]);
        }
    }

    /// Read from the current offset to end of file as UTF-8 text.
    ///
    /// Errors: as for [`File::read`]; `-EILSEQ` if the content is not UTF-8.
    /// Stability: stable.
    pub fn read_to_string(&self) -> Result<String, i32> {
        String::from_utf8(self.read_to_end()?).map_err(|_| -EILSEQ)
    }

    /// Write all of `buf`, retrying short writes.
    ///
    /// Errors: as for [`File::write`]; `-EIO` if a write makes no progress.
    /// Stability: stable.
    pub fn write_all(&self, mut buf: &[u8]) -> Result<(), i32> {
        while !buf.is_empty() {
            let written = self.write(buf)?;
            if written == 0 {
                return Err(-bazzulto_system::errno::EIO);
            }
            buf = &buf[written..];
        }
        Ok(())
    }

    /// Flush the file's data to its device.
    ///
    /// Errors: `-EBADF`, `-EIO`. Stability: stable.
    pub fn sync(&self) -> Result<(), i32> {
        check(raw::raw_fsync(self.fd)).map(|_| ())
    }
}

impl Drop for File {
    fn drop(&mut self) {
        raw::raw_close(self.fd);
    }
}

/// Delete the file at `path`.
///
/// Errors: `-ENOENT`, `-EACCES`, `-EISDIR`, `-EINVAL`. Stability: stable.
pub fn unlink(path: &str) -> Result<(), i32> {
    let path = c_string(path)?;
    check(raw::raw_unlink(path.as_ptr())).map(|_| ())
}

/// Metadata of the file at `path`, following a final symbolic link.
///
/// Errors: `-ENOENT`, `-EACCES`, `-EINVAL`. Stability: stable.
pub fn metadata(path: &str) -> Result<Metadata, i32> {
    let path = c_string(path)?;
    let mut record = [0u8; 128];
    check(raw::raw_fstatat(raw::AT_FDCWD, path.as_ptr(), record.as_mut_ptr(), 0))?;
    Ok(Metadata::from_stat_record(&record))
}

/// File metadata (a subset of `struct stat`).
///
/// Stability: stable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Metadata {
    /// File type and permission bits (`st_mode`).
    pub mode: u32,
    /// Size in bytes.
    pub size: u64,
    /// Owner user ID.
    pub user_id: u32,
    /// Owner group ID.
    pub group_id: u32,
    /// Modification time, seconds since the Unix epoch (0 where the
    /// filesystem keeps no times).
    pub modified_seconds: u64,
}

const S_IFMT: u32 = 0o170000;
const S_IFDIR: u32 = 0o040000;
const S_IFREG: u32 = 0o100000;

impl Metadata {
    fn from_stat_record(record: &[u8; 128]) -> Metadata {
        let u32_at = |offset: usize| u32::from_le_bytes([record[offset], record[offset + 1], record[offset + 2], record[offset + 3]]);
        let u64_at = |offset: usize| u32_at(offset) as u64 | (u32_at(offset + 4) as u64) << 32;
        // Layout: kernel/src/systemcalls/io.rs (sys_fstat); mtime seconds at +88.
        Metadata {
            mode: u32_at(16),
            user_id: u32_at(24),
            group_id: u32_at(28),
            size: u64_at(40),
            modified_seconds: u64_at(88),
        }
    }

    /// Whether this is a directory. Stability: stable.
    pub fn is_dir(&self) -> bool {
        self.mode & S_IFMT == S_IFDIR
    }

    /// Whether this is a regular file. Stability: stable.
    pub fn is_file(&self) -> bool {
        self.mode & S_IFMT == S_IFREG
    }

    /// Permission bits (`mode & 0o7777`). Stability: stable.
    pub fn permissions(&self) -> u32 {
        self.mode & 0o7777
    }
}
