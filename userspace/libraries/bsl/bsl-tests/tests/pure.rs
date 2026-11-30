// Host tests of BSL code that does no syscalls: the name_bytes mapping, the
// getdents64 / getmounts record parsers, and path splitting.

// The included modules carry API this test does not call.
#![allow(dead_code)]

extern crate alloc;

#[path = "../../../../../kernel/src/fs/name_bytes.rs"]
mod name_bytes;

#[path = "../../Bazzulto.IO/src/records.rs"]
mod records;

#[path = "../../Bazzulto.IO/src/path.rs"]
mod path;

use name_bytes::{decode_name_bytes, encode_name_text};
use path::Path;
use records::{parse_dirents, parse_mounts, DirectoryEntry, EntryKind, MountInfo};

fn dirent(name: &[u8], kind: u8) -> Vec<u8> {
    let length = (19 + name.len() + 1 + 7) & !7;
    let mut bytes = vec![0u8; length];
    bytes[16..18].copy_from_slice(&(length as u16).to_le_bytes());
    bytes[18] = kind;
    bytes[19..19 + name.len()].copy_from_slice(name);
    bytes
}

#[test]
fn name_bytes_round_trip_any_bytes() {
    for bytes in [&b"plain"[..], b"caf\xe9", b"\xff\xfe", b"ok\xc3\xa9\x80tail", b""] {
        let text = decode_name_bytes(bytes);
        assert_eq!(encode_name_text(&text), bytes);
    }
    assert_eq!(decode_name_bytes("é".as_bytes()), "é");
}

#[test]
fn dirents_skip_dot_entries_and_keep_non_utf8_names() {
    let mut buffer = dirent(b".", 4);
    buffer.extend(dirent(b"..", 4));
    buffer.extend(dirent(b"a.txt", 8));
    buffer.extend(dirent(b"caf\xe9", 4));
    buffer.extend(dirent(b"link", 10));
    let mut entries = Vec::new();
    parse_dirents(&buffer, &mut entries);
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0], DirectoryEntry { name: "a.txt".into(), kind: EntryKind::File });
    assert_eq!(encode_name_text(&entries[1].name), b"caf\xe9");
    assert_eq!(entries[1].kind, EntryKind::Directory);
    assert_eq!(entries[2].kind, EntryKind::Symlink);
}

#[test]
fn dirents_stop_at_a_truncated_record() {
    let buffer = dirent(b"name", 8);
    let mut entries = Vec::new();
    parse_dirents(&buffer[..buffer.len() - 1], &mut entries);
    assert!(entries.is_empty());
}

fn mount_record(mountpoint: &str, source: &str, fstype: &str, total: u64, free: u64) -> Vec<u8> {
    let mut bytes = Vec::new();
    for text in [mountpoint, source, fstype] {
        bytes.push(text.len() as u8);
        bytes.extend_from_slice(text.as_bytes());
    }
    bytes.extend_from_slice(&total.to_le_bytes());
    bytes.extend_from_slice(&free.to_le_bytes());
    bytes
}

#[test]
fn mounts_parse_and_drop_a_truncated_tail() {
    let mut buffer = mount_record("/", "//dev:diska:1/", "btrfs", 100, 40);
    buffer.extend(mount_record("/tmp", "", "tmpfs", 0, 0));
    let complete = buffer.len();
    buffer.extend(mount_record("/x", "s", "fat32", 1, 1));
    let mounts = parse_mounts(&buffer[..buffer.len() - 3]);
    assert_eq!(mounts.len(), 2);
    assert_eq!(mounts[0], MountInfo {
        mountpoint: "/".into(), source: "//dev:diska:1/".into(), fstype: "btrfs".into(),
        total_blocks: 100, free_blocks: 40,
    });
    assert_eq!(mounts[1].fstype, "tmpfs");
    assert_eq!(parse_mounts(&buffer[..complete]).len(), 2);
}

#[test]
fn path_components() {
    let path = Path::new("/home/user/notes.txt");
    assert_eq!(path.file_name(), "notes.txt");
    assert_eq!(path.extension(), Some("txt"));
    assert_eq!(path.parent().unwrap().as_str(), "/home/user");
    assert_eq!(Path::new("/top").parent().unwrap().as_str(), "/");
    assert!(Path::new("/").parent().is_none());
    assert!(Path::new("relative").parent().is_none());
    assert_eq!(Path::extension_of(".profile"), None);
    assert_eq!(Path::new("/a/").join("/b").as_str(), "/a/b");
    assert_eq!(Path::new("/a").join("b").as_str(), "/a/b");
}

// The C header and the Rust crate must announce the same BSL version: a C
// program and a Rust program built from the same tree would otherwise
// disagree about which BSL they run on. Read as text, so the test needs no C
// compiler; the crate versions in Cargo.toml follow the same number.
#[test]
fn version_strings_agree() {
    fn quoted_after(text: &str, key: &str) -> String {
        let rest = &text[text.find(key).expect(key) + key.len()..];
        let start = rest.find('"').unwrap() + 1;
        let end = start + rest[start..].find('"').unwrap();
        rest[start..end].to_string()
    }
    let rust = quoted_after(include_str!("../../Bazzulto.System/src/lib.rs"), "pub const BSL_VERSION: &str =");
    let c = quoted_after(include_str!("../../../../../include/bazzulto/diagnostics.h"), "#define BZL_VERSION");
    assert_eq!(rust, c);
    for manifest in [
        include_str!("../../Bazzulto.System/Cargo.toml"),
        include_str!("../../Bazzulto.IO/Cargo.toml"),
        include_str!("../../Bazzulto.Display/Cargo.toml"),
        include_str!("../../Bazzulto.Concurrency/Cargo.toml"),
    ] {
        assert_eq!(quoted_after(manifest, "version"), rust);
    }
}
