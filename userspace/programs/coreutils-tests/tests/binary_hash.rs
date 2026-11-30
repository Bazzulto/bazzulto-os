// coreutils-tests/tests/binary_hash.rs — the Binary Permission Model identity
// (kernel/src/crypto/binary_hash.rs, which bzpermctl compiles too) against a
// vector computed outside it (Python hashlib over the RFC 0001 §4.3 layout),
// and the fields that must and must not change it.

#[path = "../../../../kernel/src/crypto/sha256.rs"]
#[allow(dead_code)]
mod sha256;
#[path = "../../../../kernel/src/crypto/binary_hash.rs"]
mod binary_hash;

use binary_hash::binary_hash;

/// A 128-byte ELF64: header, one PT_LOAD program header at offset 64 and its
/// 8 bytes of content at offset 120.
fn elf() -> Vec<u8> {
    let mut data = Vec::new();
    data.extend_from_slice(b"\x7fELF\x02\x01\x01");
    data.extend_from_slice(&[0; 9]);
    data.extend_from_slice(&2u16.to_le_bytes()); // e_type: EXEC
    data.extend_from_slice(&0xb7u16.to_le_bytes()); // e_machine: AArch64
    data.extend_from_slice(&1u32.to_le_bytes()); // e_version
    data.extend_from_slice(&0x201000u64.to_le_bytes()); // e_entry (offset 24)
    data.extend_from_slice(&64u64.to_le_bytes()); // e_phoff
    data.extend_from_slice(&0x1234u64.to_le_bytes()); // e_shoff (offset 40)
    data.extend_from_slice(&0u32.to_le_bytes()); // e_flags
    for half in [64u16, 56, 1, 64, 3, 2] {
        // e_ehsize, e_phentsize, e_phnum, e_shentsize, e_shnum, e_shstrndx
        data.extend_from_slice(&half.to_le_bytes());
    }
    data.extend_from_slice(&1u32.to_le_bytes()); // p_type: PT_LOAD
    data.extend_from_slice(&5u32.to_le_bytes()); // p_flags: R+X (offset 68)
    for word in [120u64, 0x200078, 0x200078, 8, 8, 4096] {
        // p_offset, p_vaddr, p_paddr, p_filesz, p_memsz, p_align
        data.extend_from_slice(&word.to_le_bytes());
    }
    data.extend_from_slice(b"segment!");
    assert_eq!(data.len(), 128);
    data
}

fn hex(digest: [u8; 32]) -> String {
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

#[test]
fn identity_v2_vector() {
    assert_eq!(
        hex(binary_hash(&elf()).unwrap()),
        "26c20b6ea295015af5bfe1979757b0a59bd1344bad05cf1b8d2b1f984910971f"
    );
}

#[test]
fn loader_fields_change_the_identity() {
    let original = binary_hash(&elf()).unwrap();
    for (offset, what) in [(24, "entry point"), (68, "segment flags"), (124, "segment content")] {
        let mut changed = elf();
        changed[offset] ^= 1;
        assert_ne!(binary_hash(&changed).unwrap(), original, "{what}");
    }
}

#[test]
fn section_header_fields_do_not_change_the_identity() {
    let original = binary_hash(&elf()).unwrap();
    for offset in [40, 58, 60, 62] {
        let mut changed = elf();
        changed[offset] ^= 1;
        assert_eq!(binary_hash(&changed).unwrap(), original, "offset {offset}");
    }
}

#[test]
fn truncated_program_header_table_is_malformed() {
    let mut data = elf();
    data[56] = 3; // e_phnum = 3: the table would run past the end of the file
    assert_eq!(binary_hash(&data), None);
}
