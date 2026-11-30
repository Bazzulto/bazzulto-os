//! errno values (Linux generic numbering, as the kernel returns them).
//!
//! BSL errors are the negated value: `Err(-errno::ENOENT)`.
//!
//! Thread safety: constants. Stability: stable.

/// Operation not permitted.
pub const EPERM: i32 = 1;
/// No such file or directory.
pub const ENOENT: i32 = 2;
/// Interrupted system call.
pub const EINTR: i32 = 4;
/// Input/output error; BSL also uses it for an unexpected end of stream.
pub const EIO: i32 = 5;
/// Bad file descriptor.
pub const EBADF: i32 = 9;
/// Resource temporarily unavailable.
pub const EAGAIN: i32 = 11;
/// Out of memory.
pub const ENOMEM: i32 = 12;
/// Permission denied.
pub const EACCES: i32 = 13;
/// File exists.
pub const EEXIST: i32 = 17;
/// Not a directory.
pub const ENOTDIR: i32 = 20;
/// Invalid argument.
pub const EINVAL: i32 = 22;
/// Not a terminal.
pub const ENOTTY: i32 = 25;
/// Function not implemented.
pub const ENOSYS: i32 = 38;
/// Invalid or incomplete multibyte sequence (text that is not UTF-8).
pub const EILSEQ: i32 = 84;
