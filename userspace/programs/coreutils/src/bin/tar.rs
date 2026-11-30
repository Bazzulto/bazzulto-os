// POSIX ustar — tar
//
// tar -c [-v] [-f archive] [-C directory] file...
// tar -x [-v] [-f archive] [-C directory]
// tar -t [-v] [-f archive]
// Without -f the archive is standard output (-c) or standard input (-x, -t).
// Regular files, directories and symbolic links are archived; no compression.
// Reading also accepts pax extended headers ('x'; 'g' is ignored).

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

#[path = "../ustar.rs"]
mod ustar;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::raw;
use coreutils::{args, c_path, die, directory_entries, file_status, join_path, open_file, read_chunks, read_retrying};
use coreutils::{write_all, write_error, write_stderr, write_stdout, IdentityDatabase};
use coreutils::{FILE_TYPE_DIRECTORY, FILE_TYPE_REGULAR, FILE_TYPE_SYMLINK};
use ustar::{apply_pax_records, build_header, parse_header, verbose_line, BuildError, Header, BLOCK_SIZE};
use ustar::{TYPE_DIRECTORY, TYPE_PAX_GLOBAL, TYPE_PAX_NEXT, TYPE_REGULAR, TYPE_SYMLINK};

const USAGE: &str = "usage: tar -c|-x|-t [-v] [-f archive] [-C directory] [file...]";
// Member data moves through a buffer of this many blocks.
const BLOCKS_PER_TRANSFER: usize = 64;
// utimensat(2) flag, as in Linux.
const AT_SYMLINK_NOFOLLOW: i32 = 0x100;

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let mut operation: Option<char> = None;
    let mut verbose = false;
    let mut archive_path: Option<&str> = None;
    let mut directory: Option<&str> = None;
    let mut members: Vec<&str> = Vec::new();

    let mut index = 1;
    while index < arguments.len() {
        let argument = arguments[index].as_str();
        index += 1;
        // The first argument is an option bundle even without a dash.
        if !argument.starts_with('-') && index > 2 {
            members.push(argument);
            continue;
        }
        for flag in argument.trim_start_matches('-').chars() {
            match flag {
                'c' | 'x' | 't' => operation = Some(flag),
                'v' => verbose = true,
                'f' | 'C' => {
                    if index == arguments.len() {
                        die(USAGE);
                    }
                    if flag == 'f' {
                        archive_path = Some(arguments[index].as_str());
                    } else {
                        directory = Some(arguments[index].as_str());
                    }
                    index += 1;
                }
                _ => die(USAGE),
            }
        }
    }
    let archive_path = archive_path.filter(|path| *path != "-");

    let exit_code = match operation {
        Some('c') => create(archive_path, directory, &members, verbose),
        Some(operation) => read_archive(archive_path, directory, operation == 'x', verbose),
        None => die(USAGE),
    };
    raw::raw_exit(exit_code)
}

fn change_directory(directory: Option<&str>) {
    if let Some(directory) = directory {
        let result = raw::raw_chdir(c_path(directory).as_ptr());
        if result < 0 {
            write_error("tar", directory, result);
            raw::raw_exit(1);
        }
    }
}

// ---------------------------------------------------------------------------
// Create
// ---------------------------------------------------------------------------

fn create(archive_path: Option<&str>, directory: Option<&str>, members: &[&str], verbose: bool) -> i32 {
    if members.is_empty() {
        die("tar: refusing to create an empty archive");
    }
    // The archive path is relative to the starting directory, members to -C.
    let archive = match archive_path {
        Some(path) => {
            let fd = raw::raw_creat(c_path(path).as_ptr(), 0o644);
            if fd < 0 {
                write_error("tar", path, fd);
                return 1;
            }
            fd as i32
        }
        None => 1,
    };
    change_directory(directory);

    let identities = IdentityDatabase::load();
    let mut exit_code = 0;
    for member in members {
        let trimmed = member.trim_end_matches('/');
        if !add_member(archive, if trimmed.is_empty() { "/" } else { trimmed }, verbose, &identities) {
            exit_code = 1;
        }
    }
    // End of archive: two zero blocks.
    write_archive(archive, &[0u8; 2 * BLOCK_SIZE]);
    raw::raw_close(archive);
    exit_code
}

/// A failed archive write leaves a truncated archive: stop at once.
fn write_archive(archive: i32, bytes: &[u8]) {
    if let Err(errno) = write_all(archive, bytes) {
        write_error("tar", "write", errno);
        raw::raw_exit(1);
    }
}

fn add_member(archive: i32, path: &str, verbose: bool, identities: &IdentityDatabase) -> bool {
    let status = match file_status(path) {
        Ok(status) => status,
        Err(errno) => {
            write_error("tar", path, errno);
            return false;
        }
    };
    // Member names are relative, as GNU tar stores them.
    let mut header = Header {
        name: String::from(path.trim_start_matches('/')),
        mode: status.permissions(),
        user_id: status.user_id as u64,
        group_id: status.group_id as u64,
        size: 0,
        modify_time: status.modify_time,
        type_flag: TYPE_REGULAR,
        link_target: String::new(),
        user_name: identities.user_name(status.user_id).unwrap_or_default(),
        group_name: identities.group_name(status.group_id).unwrap_or_default(),
    };
    let mut input: Option<i32> = None;
    match status.file_type() {
        FILE_TYPE_DIRECTORY => {
            header.name.push('/');
            header.type_flag = TYPE_DIRECTORY;
        }
        FILE_TYPE_SYMLINK => {
            let mut target = [0u8; 256];
            let length = raw::raw_readlink(c_path(path).as_ptr(), target.as_mut_ptr(), target.len());
            if length < 0 {
                write_error("tar", path, length);
                return false;
            }
            header.link_target = String::from_utf8_lossy(&target[..length as usize]).into_owned();
            header.type_flag = TYPE_SYMLINK;
        }
        FILE_TYPE_REGULAR => match open_file(path) {
            Ok(fd) => {
                input = Some(fd);
                header.size = status.size;
            }
            Err(errno) => {
                write_error("tar", path, errno);
                return false;
            }
        },
        _ => {
            write_stderr(&format!("tar: {}: unsupported file type, not archived\n", path));
            return false;
        }
    }

    let mut succeeded = true;
    // The root directory itself has no member name.
    if header.name != "/" {
        match build_header(&header) {
            Ok(block) => {
                write_archive(archive, &block);
                if let Some(fd) = input {
                    succeeded = copy_member_data(fd, archive, header.size, path);
                }
                if verbose {
                    // Standard output may be the archive itself.
                    let line = format!("{}\n", header.name);
                    if archive == 1 { write_stderr(&line) } else { write_stdout(&line) }
                }
            }
            Err(error) => {
                let reason = match error {
                    BuildError::NameTooLong => "name too long for ustar",
                    BuildError::ValueTooLarge => "too large for ustar",
                };
                write_stderr(&format!("tar: {}: {}\n", path, reason));
                succeeded = false;
            }
        }
    }
    if let Some(fd) = input {
        raw::raw_close(fd);
    }

    if header.type_flag == TYPE_DIRECTORY {
        match directory_entries(path) {
            Ok(entries) => {
                for entry in entries {
                    succeeded &= add_member(archive, &join_path(path, &entry), verbose, identities);
                }
            }
            Err(errno) => {
                write_error("tar", path, errno);
                succeeded = false;
            }
        }
    }
    succeeded
}

/// Copy exactly `size` bytes of `input` and the block padding. The header
/// already promised `size`: a file that grew is cut, one that shrank is
/// padded with zeros and reported.
fn copy_member_data(input: i32, archive: i32, size: u64, path: &str) -> bool {
    let mut remaining = size;
    let read_result = read_chunks(input, |chunk| {
        let length = (chunk.len() as u64).min(remaining) as usize;
        write_archive(archive, &chunk[..length]);
        remaining -= length as u64;
        remaining > 0 && length == chunk.len()
    });
    let mut succeeded = true;
    if let Err(errno) = read_result {
        write_error("tar", path, errno);
        succeeded = false;
    } else if remaining > 0 {
        write_stderr(&format!("tar: {}: file shrank while being archived\n", path));
        succeeded = false;
    }
    let zeros = [0u8; BLOCK_SIZE];
    while remaining > 0 {
        let length = remaining.min(BLOCK_SIZE as u64) as usize;
        write_archive(archive, &zeros[..length]);
        remaining -= length as u64;
    }
    write_archive(archive, &zeros[..(BLOCK_SIZE - (size % BLOCK_SIZE as u64) as usize) % BLOCK_SIZE]);
    succeeded
}

// ---------------------------------------------------------------------------
// Extract and list
// ---------------------------------------------------------------------------

fn read_archive(archive_path: Option<&str>, directory: Option<&str>, extract: bool, verbose: bool) -> i32 {
    let archive = match archive_path {
        Some(path) => match open_file(path) {
            Ok(fd) => fd,
            Err(errno) => {
                write_error("tar", path, errno);
                return 1;
            }
        },
        None => 0,
    };
    if extract {
        change_directory(directory);
    }

    let mut exit_code = 0;
    let mut block = [0u8; BLOCK_SIZE];
    let mut data: Vec<u8> = alloc::vec![0u8; BLOCKS_PER_TRANSFER * BLOCK_SIZE];
    let mut member_count = 0;
    // pax records waiting for the member they describe.
    let mut pax_records: Vec<u8> = Vec::new();
    // Directory modes and times are set last, so that a read-only directory
    // can still be filled and its time is not changed by its contents.
    let mut directories: Vec<(String, u32, u64)> = Vec::new();
    loop {
        // Input that ends before any member or end marker is not an archive.
        if !read_full(archive, &mut block) {
            if member_count == 0 {
                die("tar: this does not look like a tar archive");
            }
            break;
        }
        let mut header = match parse_header(&block) {
            Ok(Some(header)) => header,
            Ok(None) => break,
            Err(()) => die("tar: this does not look like a tar archive"),
        };
        member_count += 1;

        match header.type_flag {
            TYPE_PAX_NEXT => {
                pax_records = read_extension(archive, &header);
                continue;
            }
            TYPE_PAX_GLOBAL => {
                read_extension(archive, &header);
                continue;
            }
            _ => {}
        }
        apply_pax_records(&mut header, &pax_records);
        pax_records.clear();

        if !extract && verbose {
            write_stdout(&format!("{}\n", verbose_line(&header)));
        } else if !extract || verbose {
            write_stdout(&format!("{}\n", header.name));
        }

        let mut output: Option<i32> = None;
        // Never write outside the extraction directory.
        let target = header.name.trim_start_matches('/').trim_end_matches('/');
        let is_safe = !target.is_empty() && !target.split('/').any(|component| component == "..");
        let target_buffer = c_path(target);
        if extract && !is_safe {
            write_stderr(&format!("tar: {}: unsafe member name, skipped\n", header.name));
            exit_code = 1;
        } else if extract && crosses_symlink(target) {
            write_stderr(&format!("tar: {}: path goes through a symbolic link, skipped\n", header.name));
            exit_code = 1;
        } else if extract {
            create_parent_directories(target);
            // Replace what is there, and never write through an existing symlink.
            if header.type_flag != TYPE_DIRECTORY {
                raw::raw_unlink(target_buffer.as_ptr());
            }
            let result = match header.type_flag {
                TYPE_DIRECTORY => {
                    let result = raw::raw_mkdir(target_buffer.as_ptr(), header.mode);
                    // An existing directory is fine.
                    if result == -17 || result == 0 {
                        directories.push((String::from(target), header.mode, header.modify_time));
                        0
                    } else {
                        result
                    }
                }
                TYPE_SYMLINK => {
                    let result = raw::raw_symlink(c_path(&header.link_target).as_ptr(), target_buffer.as_ptr());
                    if result == 0 {
                        set_modify_time(target, header.modify_time, AT_SYMLINK_NOFOLLOW);
                    }
                    result
                }
                _ if header.is_regular() => {
                    let fd = raw::raw_creat(target_buffer.as_ptr(), header.mode);
                    if fd >= 0 {
                        output = Some(fd as i32);
                    }
                    fd
                }
                _ => {
                    write_stderr(&format!("tar: {}: unsupported member type, skipped\n", header.name));
                    exit_code = 1;
                    0
                }
            };
            if result < 0 {
                write_error("tar", target, result);
                exit_code = 1;
            }
        }

        // Consume the member data, copying it when a file is open.
        let mut remaining_blocks = header.data_blocks_size();
        let mut remaining_data = if header.is_regular() { header.size } else { 0 };
        while remaining_blocks > 0 {
            let length = remaining_blocks.min(data.len() as u64) as usize;
            if !read_full(archive, &mut data[..length]) {
                die("tar: unexpected end of archive");
            }
            let useful = remaining_data.min(length as u64) as usize;
            if let Some(fd) = output {
                if let Err(errno) = write_all(fd, &data[..useful]) {
                    write_error("tar", target, errno);
                    exit_code = 1;
                    raw::raw_close(fd);
                    output = None;
                }
            }
            remaining_blocks -= length as u64;
            remaining_data -= useful as u64;
        }
        if let Some(fd) = output {
            raw::raw_close(fd);
            // creat() applied the umask; the archive's mode wins.
            let result = raw::raw_chmod(target_buffer.as_ptr(), header.mode);
            if result < 0 {
                write_error("tar", target, result);
                exit_code = 1;
            }
            set_modify_time(target, header.modify_time, 0);
        }
    }
    for (path, mode, modify_time) in directories.iter().rev() {
        let result = raw::raw_chmod(c_path(path).as_ptr(), *mode);
        if result < 0 {
            write_error("tar", path, result);
            exit_code = 1;
        }
        set_modify_time(path, *modify_time, 0);
    }
    exit_code
}

/// The data of a pax extended header.
fn read_extension(archive: i32, header: &Header) -> Vec<u8> {
    // Extension records are small; a huge size means a corrupt archive.
    if header.size > 1 << 20 {
        die("tar: extended header too large");
    }
    let mut data = alloc::vec![0u8; header.data_blocks_size() as usize];
    if !read_full(archive, &mut data) {
        die("tar: unexpected end of archive");
    }
    data.truncate(header.size as usize);
    data
}

/// Set access and modification times of `path` to `modify_time`. Best effort:
/// not every file system stores times.
fn set_modify_time(path: &str, modify_time: u64, flags: i32) {
    let times = [modify_time, 0, modify_time, 0];
    raw::raw_utimensat(raw::AT_FDCWD, c_path(path).as_ptr(), times.as_ptr(), flags);
}

/// Fill `buffer` from the archive. False at end of input.
fn read_full(archive: i32, buffer: &mut [u8]) -> bool {
    let mut filled = 0usize;
    while filled < buffer.len() {
        let count = read_retrying(archive, &mut buffer[filled..]);
        if count <= 0 {
            return false;
        }
        filled += count as usize;
    }
    true
}

/// Whether a directory on the way to `path` is a symbolic link. Writing
/// through one could land anywhere: an archive can carry `l -> /system`
/// followed by `l/bin/sh`, and without this check the second member would
/// replace a file outside the extraction directory. So a member is only
/// written when every directory above it is a real directory (or missing,
/// to be created), whoever made the link.
fn crosses_symlink(path: &str) -> bool {
    path.match_indices('/').any(|(index, _)| {
        file_status(&path[..index]).is_ok_and(|status| status.file_type() == FILE_TYPE_SYMLINK)
    })
}

fn create_parent_directories(path: &str) {
    for (index, character) in path.char_indices() {
        if character == '/' && index > 0 {
            raw::raw_mkdir(c_path(&path[..index]).as_ptr(), 0o755);
        }
    }
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
