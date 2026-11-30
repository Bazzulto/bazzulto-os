//! Buffered line reader (`System.IO.StreamReader` in .NET terms).

use alloc::string::String;
use alloc::vec::Vec;
use crate::io_traits::Read;
use crate::name_bytes::decode_name_bytes;

/// Reads text by lines from any [`Read`] source.
///
/// Bytes that are not UTF-8 are decoded with `bazzulto_system::name_bytes`,
/// so `encode_name_text` gives back the exact input.
///
/// Thread safety: as `R`. Stability: stable.
pub struct StreamReader<R: Read> {
    inner: R,
    buffer: Vec<u8>,
    offset: usize,
    at_end: bool,
}

impl<R: Read> StreamReader<R> {
    /// Wrap `reader`. Stability: stable.
    pub fn new(reader: R) -> Self {
        StreamReader { inner: reader, buffer: Vec::new(), offset: 0, at_end: false }
    }

    /// Return the source; buffered bytes not yet consumed are lost.
    ///
    /// Stability: stable.
    pub fn into_inner(self) -> R {
        self.inner
    }

    /// Read more input into the buffer; `false` at end of input.
    fn refill(&mut self) -> Result<bool, i32> {
        if self.at_end {
            return Ok(false);
        }
        self.buffer.drain(..self.offset);
        self.offset = 0;
        let start = self.buffer.len();
        self.buffer.resize(start + 4096, 0);
        let result = self.inner.read(&mut self.buffer[start..]);
        let count = *result.as_ref().unwrap_or(&0);
        self.buffer.truncate(start + count);
        let count = result?;
        self.at_end = count == 0;
        Ok(count > 0)
    }

    /// The next line, without its `\n` (a `\r` before it is removed too).
    ///
    /// Returns `Ok(None)` at end of input; a last line without `\n` is
    /// returned. Errors: the source's read errors. Stability: stable.
    pub fn read_line(&mut self) -> Result<Option<String>, i32> {
        loop {
            if let Some(newline) = self.buffer[self.offset..].iter().position(|&byte| byte == b'\n') {
                let mut line = &self.buffer[self.offset..self.offset + newline];
                self.offset += newline + 1;
                if line.last() == Some(&b'\r') {
                    line = &line[..line.len() - 1];
                }
                return Ok(Some(decode_name_bytes(line)));
            }
            if !self.refill()? {
                if self.offset == self.buffer.len() {
                    return Ok(None);
                }
                let line = decode_name_bytes(&self.buffer[self.offset..]);
                self.offset = self.buffer.len();
                return Ok(Some(line));
            }
        }
    }

    /// Every remaining line. Errors: as for [`StreamReader::read_line`].
    ///
    /// Stability: stable.
    pub fn lines(&mut self) -> Result<Vec<String>, i32> {
        let mut lines = Vec::new();
        while let Some(line) = self.read_line()? {
            lines.push(line);
        }
        Ok(lines)
    }

    /// All remaining input as text. Errors: the source's read errors.
    ///
    /// Stability: stable.
    pub fn read_to_string(&mut self) -> Result<String, i32> {
        while self.refill()? {}
        let text = decode_name_bytes(&self.buffer[self.offset..]);
        self.offset = self.buffer.len();
        Ok(text)
    }
}
