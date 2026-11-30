// crypto/binary_hash.rs — identity of an executable for the permission model.
//
// Self-contained (needs only the sibling `sha256` module) because the
// userspace tool `bzpermctl` compiles this same file to compute the key of a
// policy record.

use super::sha256::Sha256;

const PT_LOAD: u32 = 1;

/// Size of the ELF64 header (ELF-64 Object File Format, "ELF Header").
const ELF64_HEADER_BYTES: usize = 64;
/// Size of one ELF64 program header; `e_phentsize` may not be smaller.
const ELF64_PROGRAM_HEADER_BYTES: usize = 56;

/// Domain separation and version of the identity, hashed first. Changing
/// what is hashed changes every key, so the tag changes with it and a key of
/// one version is never taken for a key of another.
///   v1 (no tag): PT_LOAD contents only.
///   v2: also the ELF header and the program header table (bz-2i4).
const BINARY_IDENTITY_TAG: &[u8] = b"BZID2\0";

/// Byte ranges of the ELF64 header fields that describe section headers:
/// e_shoff (40..48), e_shentsize (58..60), e_shnum (60..62), e_shstrndx
/// (62..64). Zeroed before hashing (ELF-64 Object File Format, "ELF Header").
const SECTION_HEADER_FIELDS: [core::ops::Range<usize>; 4] = [40..48, 58..60, 60..62, 62..64];

/// Compute the **binary identity**, the key of the BPM policy store
/// (identity v2, docs/rfcs/0001-developer-experience.md §4.3): SHA-256 over
///   1. the 6 bytes `"BZID2\0"`,
///   2. the ELF header (64 bytes) with the section header fields zeroed,
///   3. the program header table (`e_phnum * e_phentsize` bytes at
///      `e_phoff`),
///   4. the file bytes of every non-empty `PT_LOAD` segment, in
///      program-header order.
///
/// Why the headers: the loader obeys them. With `bsl.ld` they lie outside
/// every segment, so a hash of the segments alone would let the entry point,
/// the segment flags (W, X) or the load addresses change while a stored
/// `allow` still matched. Section headers are left out (and their fields in
/// the ELF header zeroed) because the loader never maps anything from them
/// and `strip` or a future embedded signature rewrites them; nothing the
/// kernel trusts may therefore come from section headers.
///
/// For static binaries this is the complete identity; for dynamic binaries
/// a future Merkle root would chain it with the library hashes.
///
/// Returns the 32-byte SHA-256 digest, or `None` if the ELF is malformed:
/// shorter than its header, a program header table that is missing or runs
/// past the end of the file, or no non-empty `PT_LOAD`.
///
/// Reference: docs/specs/bpm-policy-record.md, "Binary identity".
pub fn binary_hash(elf_data: &[u8]) -> Option<[u8; 32]> {
    if elf_data.len() < ELF64_HEADER_BYTES { return None; }

    let e_phoff = u64::from_le_bytes(
        elf_data[32..40].try_into().unwrap_or([0; 8])
    ) as usize;
    let e_phentsize = u16::from_le_bytes(
        elf_data[54..56].try_into().unwrap_or([0; 2])
    ) as usize;
    let e_phnum = u16::from_le_bytes(
        elf_data[56..58].try_into().unwrap_or([0; 2])
    ) as usize;

    if e_phoff == 0 || e_phentsize < ELF64_PROGRAM_HEADER_BYTES || e_phnum == 0 {
        return None;
    }
    let program_headers_end = e_phoff.checked_add(e_phnum * e_phentsize)?;
    if program_headers_end > elf_data.len() {
        return None;
    }

    let mut elf_header = [0u8; ELF64_HEADER_BYTES];
    elf_header.copy_from_slice(&elf_data[..ELF64_HEADER_BYTES]);
    for field in SECTION_HEADER_FIELDS {
        elf_header[field].fill(0);
    }

    let mut hasher = Sha256::new();
    hasher.update(BINARY_IDENTITY_TAG);
    hasher.update(&elf_header);
    hasher.update(&elf_data[e_phoff..program_headers_end]);
    let mut found_load = false;

    for i in 0..e_phnum {
        let ph_offset = e_phoff + i * e_phentsize;

        let p_type = u32::from_le_bytes(
            elf_data[ph_offset..ph_offset + 4].try_into().unwrap_or([0; 4])
        );
        if p_type != PT_LOAD { continue; }

        let p_offset = u64::from_le_bytes(
            elf_data[ph_offset + 8..ph_offset + 16].try_into().unwrap_or([0; 8])
        ) as usize;
        let p_filesz = u64::from_le_bytes(
            elf_data[ph_offset + 32..ph_offset + 40].try_into().unwrap_or([0; 8])
        ) as usize;

        if p_filesz == 0 { continue; }
        let end = p_offset.saturating_add(p_filesz).min(elf_data.len());
        if p_offset >= end { continue; }

        hasher.update(&elf_data[p_offset..end]);
        found_load = true;
    }

    if found_load { Some(hasher.finalize()) } else { None }
}
