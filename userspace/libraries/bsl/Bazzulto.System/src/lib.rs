//! Bazzulto.System — the syscall and runtime layer of the Bazzulto Standard
//! Library (BSL).
//!
//! This is the only BSL crate that branches into the vDSO; every other BSL
//! crate and every native program reaches the kernel through it.
//!
//! # Conventions
//!
//! - Fallible calls return `Result<T, i32>` whose error is a **negative**
//!   errno (`-errno::ENOENT`, ...), the value the kernel returned.
//! - Names, arguments and environment entries that are not UTF-8 are kept in
//!   `String` through the lossless mapping of [`name_bytes`]; paths passed
//!   back to the kernel go through [`c_string`], which undoes it.
//! - Every public item is documented with a `Stability:` note, or inherits
//!   its module's. `stable` items are frozen for BSL 1.x; `provisional` ones
//!   (the `raw` and `vdso` modules) may still change in a 1.x release.
//!
//! # Initialization
//!
//! A program's `_start(argc, argv, envp)` calls [`init_with_args_envp`]
//! before using [`args`] or [`environment`]. The global allocator needs no
//! initialization.

#![no_std]
#![feature(alloc_error_handler)]
#![feature(never_type)]
#![warn(missing_docs)]

extern crate alloc;

mod alloc_impl;
pub mod raw;
pub mod vdso;

pub mod capabilities;
pub mod console;
pub mod diagnostics;
pub mod environment;
pub mod errno;
pub mod futex;
pub mod info;
pub mod memory;
pub mod process;
pub mod signal;
pub mod thread;
pub mod time;
pub mod timezone;

use alloc::string::String;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

#[path = "../../../../../kernel/src/fs/name_bytes.rs"]
mod name_bytes_shared;

/// Lossless text form of byte strings that are not UTF-8, shared with the
/// kernel (`kernel/src/fs/name_bytes.rs`).
///
/// Each byte outside a valid UTF-8 sequence becomes the private-use code
/// point U+10FF00 + byte; encoding turns it back into that byte. Text that
/// really contains U+10FF80..U+10FFFF comes back as raw bytes.
///
/// Thread safety: pure functions. Stability: stable.
pub mod name_bytes {
    use alloc::string::String;
    use alloc::vec::Vec;

    /// Text form of `bytes`: UTF-8 sequences as they are, any other byte as
    /// U+10FF00 + byte. Stability: stable.
    pub fn decode_name_bytes(bytes: &[u8]) -> String {
        crate::name_bytes_shared::decode_name_bytes(bytes)
    }

    /// The bytes behind `text`: the inverse of [`decode_name_bytes`].
    ///
    /// Stability: stable.
    pub fn encode_name_text(text: &str) -> Vec<u8> {
        crate::name_bytes_shared::encode_name_text(text)
    }
}

/// Version of the Bazzulto Standard Library API.
///
/// Stability: stable.
pub const BSL_VERSION: &str = "1.0.0";

static PROCESS_ARGC: AtomicUsize = AtomicUsize::new(0);
static PROCESS_ARGV: AtomicPtr<*const u8> = AtomicPtr::new(core::ptr::null_mut());
// envp is x2 at process entry (AArch64 SysV ABI §3.4.1).
pub(crate) static PROCESS_ENVP: AtomicPtr<*const u8> = AtomicPtr::new(core::ptr::null_mut());
static ARGS_TEXT: AtomicPtr<Vec<&'static str>> = AtomicPtr::new(core::ptr::null_mut());

/// Record the process arguments and environment handed over by the kernel.
///
/// `argc`/`argv` are the argument count and vector, `envp` the
/// NULL-terminated `KEY=VALUE` vector (x0, x1, x2 at `_start`). Call it once,
/// from `_start`, before [`args`] or [`environment::Environment`] are used.
///
/// Thread safety: call before starting threads. Stability: stable.
pub fn init_with_args_envp(argc: usize, argv: *const *const u8, envp: *const *const u8) {
    PROCESS_ARGC.store(argc, Ordering::Relaxed);
    PROCESS_ARGV.store(argv as *mut *const u8, Ordering::Relaxed);
    PROCESS_ENVP.store(envp as *mut *const u8, Ordering::Relaxed);
}

/// The raw envp vector stored by [`init_with_args_envp`], or null.
///
/// It is the environment the process started with: changes made through
/// [`environment::Environment`] are not in it. Useful to pass the inherited
/// environment to `raw::raw_exec`.
///
/// Thread safety: safe. Stability: stable.
pub fn envp_raw() -> *const *const u8 {
    PROCESS_ENVP.load(Ordering::Relaxed) as *const *const u8
}

/// Length of the NUL-terminated byte string at `pointer`.
///
/// # Safety
/// `pointer` must point to a NUL-terminated string.
pub(crate) unsafe fn c_string_length(pointer: *const u8) -> usize {
    let mut length = 0;
    while unsafe { *pointer.add(length) } != 0 {
        length += 1;
    }
    length
}

/// The process arguments as raw bytes, exactly as the kernel passed them.
///
/// Returns one slice per argument, `argv[0]` first; the slices live as long
/// as the process.
///
/// Thread safety: safe. Stability: stable.
pub fn args_bytes() -> impl Iterator<Item = &'static [u8]> {
    let argc = PROCESS_ARGC.load(Ordering::Relaxed);
    let argv = PROCESS_ARGV.load(Ordering::Relaxed) as *const *const u8;
    let count = if argv.is_null() { 0 } else { argc };
    (0..count).filter_map(move |index| {
        // Safety: the kernel wrote argc pointers to NUL-terminated strings
        // onto the initial stack, which lives as long as the process.
        let pointer = unsafe { *argv.add(index) };
        if pointer.is_null() {
            return None;
        }
        Some(unsafe { core::slice::from_raw_parts(pointer, c_string_length(pointer)) })
    })
}

/// The process arguments as text, `argv[0]` first.
///
/// Arguments that are not UTF-8 are decoded with
/// [`name_bytes::decode_name_bytes`], so no byte is lost; use [`args_bytes`]
/// for the raw bytes. The text is decoded once and kept for the life of the
/// process.
///
/// Thread safety: safe. Stability: stable.
pub fn args() -> impl Iterator<Item = &'static str> {
    let mut decoded = ARGS_TEXT.load(Ordering::Acquire);
    if decoded.is_null() {
        let fresh: Vec<&'static str> = args_bytes()
            .map(|bytes| match core::str::from_utf8(bytes) {
                Ok(text) => text,
                // Arguments live as long as the process, so their text form may too.
                Err(_) => &*alloc::boxed::Box::leak(
                    name_bytes::decode_name_bytes(bytes).into_boxed_str(),
                ),
            })
            .collect();
        let fresh = alloc::boxed::Box::into_raw(alloc::boxed::Box::new(fresh));
        decoded = match ARGS_TEXT.compare_exchange(
            core::ptr::null_mut(), fresh, Ordering::AcqRel, Ordering::Acquire,
        ) {
            Ok(_) => fresh,
            Err(winner) => {
                // Safety: `fresh` was never published.
                drop(unsafe { alloc::boxed::Box::from_raw(fresh) });
                winner
            }
        };
    }
    // Safety: once published the vector is never freed or changed.
    let list: &'static Vec<&'static str> = unsafe { &*decoded };
    list.iter().copied()
}

/// Turn a text path or name into the NUL-terminated bytes the kernel takes.
///
/// Undoes the [`name_bytes`] mapping, so a name read from the kernel goes
/// back as the same bytes. Never truncates.
///
/// Errors: `-EINVAL` if `text` contains a NUL byte.
/// Thread safety: safe. Stability: stable.
pub fn c_string(text: &str) -> Result<Vec<u8>, i32> {
    let mut bytes = name_bytes::encode_name_text(text);
    if bytes.contains(&0) {
        return Err(-errno::EINVAL);
    }
    bytes.push(0);
    Ok(bytes)
}

/// Decode the text of a NUL-terminated byte buffer the kernel filled.
///
/// Stops at the first NUL (or the end of `bytes`) and decodes with
/// [`name_bytes::decode_name_bytes`].
///
/// Thread safety: safe. Stability: stable.
pub fn text_from_c_bytes(bytes: &[u8]) -> String {
    let length = bytes.iter().position(|&byte| byte == 0).unwrap_or(bytes.len());
    name_bytes::decode_name_bytes(&bytes[..length])
}

/// Map a raw syscall return value to `Result`: negative values are errors.
///
/// Thread safety: safe. Stability: stable.
pub fn check(result: i64) -> Result<i64, i32> {
    if result < 0 { Err(result as i32) } else { Ok(result) }
}
