// coreutils-tests/tests/tar.rs — ustar headers against the host tar (bsdtar
// on macOS): archives built with our encoder must list and extract there,
// and ustar archives the host tar writes must decode with our parser.

extern crate alloc;

#[path = "../../coreutils/src/ustar.rs"]
mod ustar;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use ustar::{apply_pax_records, build_header, parse_header, verbose_line, Header, BLOCK_SIZE, TYPE_DIRECTORY, TYPE_PAX_GLOBAL, TYPE_PAX_NEXT, TYPE_REGULAR, TYPE_SYMLINK};

const HOST_TAR: &str = "/usr/bin/tar";
const MODIFY_TIME: u64 = 1_700_000_000; // 2023-11-14 22:13 UTC
const LONG_NAME: &str = "d/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb.txt";

fn header(name: &str, type_flag: u8, mode: u32, size: u64, link_target: &str) -> Header {
    Header {
        name: name.into(),
        mode,
        user_id: 1000,
        group_id: 1000,
        size,
        modify_time: MODIFY_TIME,
        type_flag,
        link_target: link_target.into(),
        user_name: "user".into(),
        group_name: "user".into(),
    }
}

fn scratch_directory(label: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!("coreutils-tests-{}-{}", label, std::process::id()));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).unwrap();
    directory
}

fn encode(members: &[(Header, &[u8])]) -> Vec<u8> {
    let mut archive = Vec::new();
    for (header, data) in members {
        archive.extend_from_slice(&build_header(header).ok().expect("header encodes"));
        archive.extend_from_slice(data);
        archive.resize(archive.len().div_ceil(BLOCK_SIZE) * BLOCK_SIZE, 0);
    }
    archive.resize(archive.len() + 2 * BLOCK_SIZE, 0);
    archive
}

/// Every member of an archive, decoded with our parser.
fn decode(archive: &[u8]) -> Vec<(Header, Vec<u8>)> {
    let mut members = Vec::new();
    let mut offset = 0;
    while offset + BLOCK_SIZE <= archive.len() {
        let block: &[u8; BLOCK_SIZE] = archive[offset..offset + BLOCK_SIZE].try_into().unwrap();
        let header = match parse_header(block).expect("checksum matches") {
            Some(header) => header,
            None => break,
        };
        offset += BLOCK_SIZE;
        let size = if header.is_regular() || matches!(header.type_flag, TYPE_PAX_NEXT | TYPE_PAX_GLOBAL) { header.size as usize } else { 0 };
        let data = archive[offset..offset + size].to_vec();
        offset += header.data_blocks_size() as usize;
        members.push((header, data));
    }
    members
}

fn host_tar(arguments: &[&str], directory: &Path) -> String {
    let output = Command::new(HOST_TAR).args(arguments).current_dir(directory).output().unwrap();
    assert!(output.status.success(), "tar {:?}: {}", arguments, String::from_utf8_lossy(&output.stderr));
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn host_tar_reads_our_archive() {
    if !Path::new(HOST_TAR).exists() {
        return;
    }
    let directory = scratch_directory("ours");
    let content = b"hello, tar\n";
    let large: Vec<u8> = (0..5000u32).map(|index| (index % 251) as u8).collect();
    let archive = encode(&[
        (header("d/", TYPE_DIRECTORY, 0o755, 0, ""), b""),
        (header("d/hello.txt", TYPE_REGULAR, 0o640, content.len() as u64, ""), content),
        (header("d/large.bin", TYPE_REGULAR, 0o600, large.len() as u64, ""), &large),
        (header("d/link", TYPE_SYMLINK, 0o777, 0, "hello.txt"), b""),
        (header(LONG_NAME, TYPE_REGULAR, 0o644, 4, ""), b"long"),
    ]);
    fs::write(directory.join("a.tar"), &archive).unwrap();

    let listing = host_tar(&["-tvf", "a.tar"], &directory);
    for expected in ["d/hello.txt", "d/large.bin", "d/link -> hello.txt", LONG_NAME, "-rw-r-----", "5000"] {
        assert!(listing.contains(expected), "{:?} not in listing:\n{}", expected, listing);
    }

    fs::create_dir(directory.join("out")).unwrap();
    host_tar(&["-xf", "../a.tar"], &directory.join("out"));
    let out = directory.join("out");
    assert_eq!(fs::read(out.join("d/hello.txt")).unwrap(), content);
    assert_eq!(fs::read(out.join("d/large.bin")).unwrap(), large);
    assert_eq!(fs::read(out.join(LONG_NAME)).unwrap(), b"long");
    assert_eq!(fs::read_link(out.join("d/link")).unwrap(), Path::new("hello.txt"));
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn our_parser_reads_host_ustar_archive() {
    if !Path::new(HOST_TAR).exists() {
        return;
    }
    let directory = scratch_directory("host");
    let source = directory.join("src");
    fs::create_dir_all(source.join(LONG_NAME).parent().unwrap()).unwrap();
    fs::write(source.join("d/file.txt"), b"from the host\n").unwrap();
    fs::write(source.join(LONG_NAME), b"long name\n").unwrap();
    std::os::unix::fs::symlink("file.txt", source.join("d/sym")).unwrap();
    host_tar(&["--format", "ustar", "-cf", "../h.tar", "d"], &source);

    let members = decode(&fs::read(directory.join("h.tar")).unwrap());
    let find = |name: &str| members.iter().find(|(header, _)| header.name == name).unwrap_or_else(|| panic!("{} missing", name));
    assert_eq!(find("d/").0.type_flag, TYPE_DIRECTORY);
    assert_eq!(find("d/file.txt").1, b"from the host\n");
    assert_eq!(find(LONG_NAME).1, b"long name\n");
    let (link, _) = find("d/sym");
    assert_eq!((link.type_flag, link.link_target.as_str()), (TYPE_SYMLINK, "file.txt"));
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn pax_records_override_the_header() {
    if !Path::new(HOST_TAR).exists() {
        return;
    }
    let directory = scratch_directory("pax");
    let long_path = format!("{}/{}", "a".repeat(120), "b".repeat(140));
    fs::create_dir_all(directory.join("src").join(&long_path).parent().unwrap()).unwrap();
    fs::write(directory.join("src").join(&long_path), b"pax\n").unwrap();
    host_tar(&["--format", "pax", "-cf", "../p.tar", &long_path], &directory.join("src"));

    let members = decode(&fs::read(directory.join("p.tar")).unwrap());
    // The host may also store extended attributes as "._" AppleDouble members.
    let pair = members.windows(2).filter(|pair| pair[0].0.type_flag == TYPE_PAX_NEXT && pair[1].0.is_regular()).last();
    let [records, (file, data)] = pair.expect("pax header before the file") else { unreachable!() };
    let mut file = Header { name: file.name.clone(), link_target: file.link_target.clone(), user_name: String::new(), group_name: String::new(), ..*file };
    apply_pax_records(&mut file, &records.1);
    assert_eq!((file.name.as_str(), data.as_slice()), (long_path.as_str(), b"pax\n".as_slice()));

    let mut header = header("short", TYPE_REGULAR, 0o644, 1, "");
    apply_pax_records(&mut header, b"30 mtime=1000000000.123456789\n13 size=4096\n19 linkpath=target\n9 bad\n");
    assert_eq!((header.modify_time, header.size, header.link_target.as_str()), (1_000_000_000, 4096, "target"));
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn round_trip_and_verbose_line() {
    let members = decode(&encode(&[
        (header("d/", TYPE_DIRECTORY, 0o755, 0, ""), b""),
        (header("d/f", TYPE_REGULAR, 0o4755, 3, ""), b"abc"),
        (header("d/l", TYPE_SYMLINK, 0o777, 0, "f"), b""),
    ]));
    assert_eq!(members.len(), 3);
    assert_eq!(members[1].1, b"abc");
    assert_eq!(verbose_line(&members[0].0), "drwxr-xr-x user/user          0 2023-11-14 22:13 d/");
    assert_eq!(verbose_line(&members[1].0), "-rwsr-xr-x user/user          3 2023-11-14 22:13 d/f");
    assert_eq!(verbose_line(&members[2].0), "lrwxrwxrwx user/user          0 2023-11-14 22:13 d/l -> f");
}

#[test]
fn names_that_do_not_fit() {
    let long_component = "x".repeat(101);
    assert!(build_header(&header(&long_component, TYPE_REGULAR, 0o644, 0, "")).is_err());
    assert!(build_header(&header("f", TYPE_SYMLINK, 0o777, 0, &"t".repeat(101))).is_err());
    assert!(build_header(&header("f", TYPE_REGULAR, 0o644, 1 << 33, "")).is_err());
}
