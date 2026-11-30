// bsl_io — Bazzulto.IO: files, metadata, directories, non-UTF-8 names,
// mounts, in-memory streams and binary codecs.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::vec::Vec;
use bazzulto_io::directory::{self, EntryKind};
use bazzulto_io::file::{self, File, SEEK_SET};
use bazzulto_io::{BinaryReader, BinaryWriter, DirectoryInfo, DriveInfo, FileInfo, MemoryStream, Read, Seek, SeekFrom, StreamReader, Write};
use bazzulto_system::errno::{EILSEQ, EIO, ENOENT};
use bazzulto_system::name_bytes::{decode_name_bytes, encode_name_text};
use bsl_test_support::{check, finish};

const ROOT: &str = "/home/user/bsl-io";

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);

    check(bazzulto_io::create_dir_all("/home/user/bsl-io/nested/deeper").is_ok(), "create_dir_all");
    check(bazzulto_io::create_dir_all(ROOT).is_ok(), "create_dir_all on existing");
    check(DirectoryInfo::new("/home/user/bsl-io/nested/deeper").exists(), "DirectoryInfo::exists");

    let path = "/home/user/bsl-io/data.txt";
    match File::create(path) {
        Ok(file) => check(file.write_all(b"hello, file").is_ok(), "File::write_all"),
        Err(_) => check(false, "File::create"),
    }
    match File::open(path) {
        Ok(file) => {
            check(file.read_to_string().as_deref() == Ok("hello, file"), "File::read_to_string");
            check(file.seek(7, SEEK_SET) == Ok(7), "File::seek");
            let mut buffer = [0u8; 4];
            check(file.read(&mut buffer) == Ok(4) && &buffer == b"file", "File::read after seek");
        }
        Err(_) => check(false, "File::open"),
    }
    check(file::metadata(path).is_ok_and(|metadata| metadata.size == 11 && metadata.is_file()), "file::metadata");
    check(File::open("/home/user/bsl-io/missing").err() == Some(-ENOENT), "File::open ENOENT");

    let info = FileInfo::new(path);
    check(info.exists() && info.name() == "data.txt" && info.extension() == Some("txt"), "FileInfo names");
    check(info.open_append().and_then(|file| file.write_all(b"!")).is_ok(), "FileInfo::open_append");
    check(info.length_in_bytes() == Ok(12), "FileInfo::length_in_bytes");
    let binary = FileInfo::new("/home/user/bsl-io/binary");
    check(binary.write_all_bytes(b"\xff\xfe").is_ok(), "write_all_bytes");
    check(binary.read_all_text() == Err(-EILSEQ), "read_all_text EILSEQ");

    // A name that is not UTF-8 survives the round trip through the kernel.
    let odd_path = alloc::format!("{}/{}", ROOT, decode_name_bytes(b"caf\xe9"));
    check(File::create(&odd_path).is_ok(), "create non-UTF-8 name");
    match directory::entries(ROOT) {
        Ok(entries) => {
            check(entries.iter().any(|entry| entry.name == "data.txt" && entry.kind == EntryKind::File), "entries: file");
            check(entries.iter().any(|entry| entry.name == "nested" && entry.kind == EntryKind::Directory), "entries: directory");
            check(entries.iter().any(|entry| encode_name_text(&entry.name) == b"caf\xe9"), "entries: non-UTF-8 name");
        }
        Err(_) => check(false, "directory::entries"),
    }
    check(directory::read_dir("/home/user/bsl-io/missing").err() == Some(-ENOENT), "read_dir ENOENT");
    let directory_info = DirectoryInfo::new(ROOT);
    check(directory_info.get_files().is_ok_and(|files| files.len() == 3), "DirectoryInfo::get_files");
    check(directory_info.enumerate_files(".txt").is_ok_and(|files| files.len() == 1), "DirectoryInfo::enumerate_files");
    check(file::unlink(&odd_path).is_ok(), "unlink non-UTF-8 name");

    match bazzulto_io::getmounts() {
        Ok(mounts) => check(mounts.iter().any(|mount| mount.mountpoint == "/"), "getmounts has /"),
        Err(_) => check(false, "getmounts"),
    }
    check(DriveInfo::get_drives().is_ok_and(|drives| drives.iter().any(|drive| drive.name() == "/home/user")), "DriveInfo");

    let mut stream = MemoryStream::new();
    let mut writer = BinaryWriter::new(&mut stream);
    check(writer.write_u32_le(0xdead_beef).is_ok() && writer.write_i16_le(-2).is_ok() && writer.write_bool(true).is_ok(), "BinaryWriter");
    check(stream.seek(SeekFrom::Start(0)) == Ok(0), "MemoryStream::seek");
    let mut reader = BinaryReader::new(&mut stream);
    check(reader.read_u32_le() == Ok(0xdead_beef) && reader.read_i16_le() == Ok(-2) && reader.read_bool() == Ok(true), "BinaryReader");
    check(reader.read_u8() == Err(-EIO), "BinaryReader at end");

    let mut text = MemoryStream::from_bytes(Vec::from(&b"one\r\ntwo\nthree"[..]));
    let mut buffer = [0u8; 3];
    check(text.read(&mut buffer) == Ok(3) && text.seek(SeekFrom::Start(0)) == Ok(0), "MemoryStream::read");
    let lines = StreamReader::new(&mut text).lines();
    check(lines.as_deref().is_ok_and(|lines| lines == ["one", "two", "three"]), "StreamReader::lines");
    check(text.write(b"!").is_ok() && text.len() == 15, "MemoryStream::write at the end");

    finish("bsl_io")
}
