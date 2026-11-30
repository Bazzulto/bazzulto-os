//! Standard streams: fd 0 (stdin), 1 (stdout), 2 (stderr).

use bazzulto_system::name_bytes::encode_name_text;
use bazzulto_system::{check, raw};

/// One of the standard descriptors. Not closed on drop.
///
/// Thread safety: `Send` and `Sync`; concurrent writes may interleave.
/// Stability: stable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stream {
    fd: i32,
}

impl Stream {
    /// Write up to `buf.len()` bytes; returns how many were written.
    ///
    /// Errors: `-EBADF`, `-EPIPE`, `-EIO`. Stability: stable.
    pub fn write(&self, buf: &[u8]) -> Result<usize, i32> {
        check(raw::raw_write(self.fd, buf.as_ptr(), buf.len())).map(|count| count as usize)
    }

    /// Write all of `buf`, retrying short writes.
    ///
    /// Errors: as for [`Stream::write`]; `-EIO` if a write makes no
    /// progress. Stability: stable.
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

    /// Write `line` and a newline. Text decoded from non-UTF-8 bytes (see
    /// `bazzulto_system::name_bytes`) is written as those bytes.
    ///
    /// Errors: as for [`Stream::write_all`]. Stability: stable.
    pub fn write_line(&self, line: &str) -> Result<(), i32> {
        let mut bytes = encode_name_text(line);
        bytes.push(b'\n');
        self.write_all(&bytes)
    }

    /// Read up to `buf.len()` bytes; 0 means end of input.
    ///
    /// Errors: `-EBADF`, `-EINTR`, `-EIO`. Stability: stable.
    pub fn read(&self, buf: &mut [u8]) -> Result<usize, i32> {
        check(raw::raw_read(self.fd, buf.as_mut_ptr(), buf.len())).map(|count| count as usize)
    }

    /// The descriptor number. Stability: stable.
    pub fn as_raw_fd(&self) -> i32 {
        self.fd
    }
}

impl crate::io_traits::Read for Stream {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, i32> {
        Stream::read(self, buf)
    }
}

impl crate::io_traits::Write for Stream {
    fn write(&mut self, buf: &[u8]) -> Result<usize, i32> {
        Stream::write(self, buf)
    }
}

/// Standard input (fd 0). Stability: stable.
pub fn stdin() -> Stream {
    Stream { fd: 0 }
}

/// Standard output (fd 1). Stability: stable.
pub fn stdout() -> Stream {
    Stream { fd: 1 }
}

/// Standard error (fd 2). Stability: stable.
pub fn stderr() -> Stream {
    Stream { fd: 2 }
}
