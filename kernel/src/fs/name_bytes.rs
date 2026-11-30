//! Lossless text form of byte strings that are not UTF-8.
//!
//! POSIX names and arguments are arbitrary bytes, but the kernel and the BSL
//! keep them in `str`. Each byte outside a valid UTF-8 sequence (always
//! 0x80..=0xFF) becomes the private-use code point U+10FF00 + byte, and
//! `encode_name_text` turns it back into that byte, so any byte string
//! survives the round trip. The BSL includes this file with `#[path]`.
//!
//! ponytail: text that really contains U+10FF80..U+10FFFF comes back as raw
//! bytes; a byte-clean VFS and BSL would remove the mapping.

use alloc::string::String;
use alloc::vec::Vec;

const ESCAPED_BYTE_BASE: u32 = 0x10FF00;

pub fn decode_name_bytes(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len());
    let mut rest = bytes;
    loop {
        match core::str::from_utf8(rest) {
            Ok(valid) => {
                text.push_str(valid);
                return text;
            }
            Err(error) => {
                let (valid, after) = rest.split_at(error.valid_up_to());
                // Safety: from_utf8 validated this prefix.
                text.push_str(unsafe { core::str::from_utf8_unchecked(valid) });
                let invalid_length = error.error_len().unwrap_or(after.len());
                for &byte in &after[..invalid_length] {
                    text.push(char::from_u32(ESCAPED_BYTE_BASE + byte as u32).unwrap_or('\u{FFFD}'));
                }
                rest = &after[invalid_length..];
            }
        }
    }
}

pub fn encode_name_text(text: &str) -> Vec<u8> {
    // Every escaped byte starts with 0xF4 in UTF-8.
    if !text.as_bytes().contains(&0xF4) {
        return Vec::from(text.as_bytes());
    }
    let mut bytes = Vec::with_capacity(text.len());
    for character in text.chars() {
        let code_point = character as u32;
        if code_point >= ESCAPED_BYTE_BASE + 0x80 {
            bytes.push((code_point - ESCAPED_BYTE_BASE) as u8);
        } else {
            let mut utf8 = [0u8; 4];
            bytes.extend_from_slice(character.encode_utf8(&mut utf8).as_bytes());
        }
    }
    bytes
}
