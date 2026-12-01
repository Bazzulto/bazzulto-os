//! Shared helpers for Bazzulto coreutils.
//!
//! All utilities are `#![no_std]` and use the Bazzulto System Library (BSL)
//! for I/O and syscalls.  This library provides common functionality so that
//! each utility binary remains small and focused.

#![no_std]
extern crate alloc;

pub mod password_prompt;
pub mod regex;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::environment::{Environment, SpecialFile};
use bazzulto_system::name_bytes::{decode_name_bytes, encode_name_text};
use bazzulto_system::raw;

// ---------------------------------------------------------------------------
// Output
// ---------------------------------------------------------------------------

pub fn write_stdout(message: &str) {
    let _ = write_all(1, &encode_name_text(message));
}

pub fn write_stderr(message: &str) {
    let _ = write_all(2, &encode_name_text(message));
}

pub fn write_bytes_stdout(bytes: &[u8]) {
    let _ = write_all(1, bytes);
}

/// Print `message` to stderr and exit with code 1.
pub fn die(message: &str) -> ! {
    write_stderr(message);
    write_stderr("\n");
    raw::raw_exit(1)
}

/// Print "tool: subject: reason" for a negative errno.
pub fn write_error(tool: &str, subject: &str, errno: i64) {
    write_stderr(&format!("{}: {}: {}\n", tool, subject, strerror(errno)));
}

/// Write every byte of `bytes` to `fd`, retrying on short writes.
pub fn write_all(fd: i32, bytes: &[u8]) -> Result<(), i64> {
    let mut written = 0usize;
    while written < bytes.len() {
        let count = raw::raw_write(fd, bytes[written..].as_ptr(), bytes.len() - written);
        if count == EINTR {
            continue;
        }
        if count <= 0 {
            return Err(if count < 0 { count } else { -5 });
        }
        written += count as usize;
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Arguments
// ---------------------------------------------------------------------------

/// The process arguments; index 0 is the program name.
pub fn args() -> Vec<String> {
    bazzulto_system::args().map(String::from).collect()
}

/// Split a command line into options and operands, POSIX style: flags may be
/// bundled ("-ab"), a flag followed by ':' in `accepted` takes a value that
/// is attached or the next argument, "--" ends the options and "-" alone is
/// an operand. Options are recognised anywhere before "--". An invalid
/// option prints `usage` and exits with `failure_status`.
pub fn parse_options<'a>(
    tool: &str,
    arguments: &'a [String],
    accepted: &str,
    usage: &str,
    failure_status: i32,
) -> (Vec<(char, &'a str)>, Vec<&'a str>) {
    let fail = |problem: &str, flag: char| -> ! {
        write_stderr(&format!("{}: {} -- '{}'\n{}\n", tool, problem, flag, usage));
        raw::raw_exit(failure_status)
    };
    let mut options: Vec<(char, &str)> = Vec::new();
    let mut operands: Vec<&str> = Vec::new();
    let mut options_ended = false;
    let mut index = 1;
    while index < arguments.len() {
        let argument = arguments[index].as_str();
        index += 1;
        if options_ended || argument == "-" || !argument.starts_with('-') {
            operands.push(argument);
            continue;
        }
        if argument == "--" {
            options_ended = true;
            continue;
        }
        for (offset, flag) in argument.char_indices().skip(1) {
            let value_start = offset + flag.len_utf8();
            let takes_value = match accepted.find(flag) {
                Some(position) if flag != ':' => accepted[position + flag.len_utf8()..].starts_with(':'),
                _ => fail("invalid option", flag),
            };
            if !takes_value {
                options.push((flag, ""));
                continue;
            }
            if value_start < argument.len() {
                options.push((flag, &argument[value_start..]));
            } else if index < arguments.len() {
                options.push((flag, arguments[index].as_str()));
                index += 1;
            } else {
                fail("option requires an argument", flag);
            }
            break;
        }
    }
    (options, operands)
}

// ---------------------------------------------------------------------------
// Input
// ---------------------------------------------------------------------------

const EINTR: i64 = -4;
const EISDIR: i64 = -21;

// Linux open(2) flags (kernel systemcalls/mod.rs).
pub const O_WRONLY: i32 = 0x1;
pub const O_CREAT: i32 = 0x40;
pub const O_TRUNC: i32 = 0x200;
pub const O_APPEND: i32 = 0x400;

/// NUL-terminated copy of `path` for the raw syscalls.
pub fn c_path(path: &str) -> Vec<u8> {
    let mut buffer = encode_name_text(path);
    buffer.push(0);
    buffer
}

/// read(2) that starts over when a signal interrupts it.
pub fn read_retrying(fd: i32, buffer: &mut [u8]) -> i64 {
    loop {
        let count = raw::raw_read(fd, buffer.as_mut_ptr(), buffer.len());
        if count != EINTR {
            return count;
        }
    }
}

/// Read `fd` to the end, handing each chunk to `consume`, which returns
/// false to stop early.
pub fn read_chunks(fd: i32, mut consume: impl FnMut(&[u8]) -> bool) -> Result<(), i64> {
    let mut chunk: Vec<u8> = alloc::vec![0u8; 65536];
    loop {
        let count = read_retrying(fd, &mut chunk);
        if count < 0 {
            return Err(count);
        }
        if count == 0 || !consume(&chunk[..count as usize]) {
            return Ok(());
        }
    }
}

/// Open a file for reading. Returns the fd on success or the negative errno.
pub fn open_file(path: &str) -> Result<i32, i64> {
    let fd = raw::raw_open(c_path(path).as_ptr(), 0, 0);
    if fd < 0 {
        Err(fd)
    } else {
        Ok(fd as i32)
    }
}

/// Open a file operand for reading; "-" is standard input.
pub fn open_input(path: &str) -> Result<i32, i64> {
    if path == "-" {
        Ok(0)
    } else {
        open_file(path)
    }
}

/// Close a descriptor returned by `open_input`, leaving standard input open.
pub fn close_input(fd: i32) {
    if fd != 0 {
        raw::raw_close(fd);
    }
}

fn read_descriptor(fd: i32) -> Result<Vec<u8>, i64> {
    let mut data: Vec<u8> = Vec::new();
    read_chunks(fd, |chunk| {
        data.extend_from_slice(chunk);
        true
    })?;
    Ok(data)
}

/// Read a file operand ("-" is standard input) into memory.
pub fn read_input(path: &str) -> Result<Vec<u8>, i64> {
    let fd = open_input(path)?;
    let result = read_descriptor(fd);
    close_input(fd);
    result
}

/// Read the file named `path` into memory, even when the name is "-".
pub fn read_file(path: &str) -> Result<Vec<u8>, i64> {
    let fd = open_file(path)?;
    let result = read_descriptor(fd);
    raw::raw_close(fd);
    result
}

pub enum CopyError {
    Read(i64),
    Write(i64),
}

/// Copy `input` to `output` until end of input.
pub fn copy_descriptor(input: i32, output: i32) -> Result<(), CopyError> {
    let mut write_result = Ok(());
    let read_result = read_chunks(input, |chunk| {
        write_result = write_all(output, chunk);
        write_result.is_ok()
    });
    read_result.map_err(CopyError::Read)?;
    write_result.map_err(CopyError::Write)
}

/// Copy the contents of `source` to `destination`, which is created with the
/// permissions of the source or truncated. The error names the failing path.
pub fn copy_file<'a>(source: &'a str, destination: &'a str) -> Result<(), (&'a str, i64)> {
    let status = target_status(source).map_err(|errno| (source, errno))?;
    if status.is_directory() {
        return Err((source, EISDIR));
    }
    let input = open_file(source).map_err(|errno| (source, errno))?;
    let output = raw::raw_open(c_path(destination).as_ptr(), O_WRONLY | O_CREAT | O_TRUNC, status.mode & 0o777);
    if output < 0 {
        raw::raw_close(input);
        return Err((destination, output));
    }
    let result = copy_descriptor(input, output as i32);
    raw::raw_close(input);
    raw::raw_close(output as i32);
    result.map_err(|error| match error {
        CopyError::Read(errno) => (source, errno),
        CopyError::Write(errno) => (destination, errno),
    })
}

/// True when both paths lead to the same existing file.
pub fn same_file(first: &str, second: &str) -> bool {
    match (target_status(first), target_status(second)) {
        (Ok(first), Ok(second)) => first.device == second.device && first.inode == second.inode,
        _ => false,
    }
}

/// Rewrite the historical "-N" first argument of head and tail as "-nN".
pub fn expand_count_shorthand(arguments: &mut [String]) {
    if let Some(first) = arguments.get_mut(1) {
        if first.len() > 1 && first.starts_with('-') && first[1..].bytes().all(|byte| byte.is_ascii_digit()) {
            first.insert(1, 'n');
        }
    }
}

/// Split bytes into lines without their newline. A final line that lacks
/// the newline is included.
pub fn split_lines(bytes: &[u8]) -> Vec<&[u8]> {
    let mut lines: Vec<&[u8]> = bytes.split(|&byte| byte == b'\n').collect();
    if lines.last().map_or(false, |line| line.is_empty()) {
        lines.pop();
    }
    lines
}

/// Convert a negative errno to a human-readable POSIX error string.
pub fn strerror(errno: i64) -> &'static str {
    match errno {
        -1  => "Operation not permitted",
        -2  => "No such file or directory",
        -3  => "No such process",
        -4  => "Interrupted system call",
        -5  => "Input/output error",
        -9  => "Bad file descriptor",
        -11 => "Resource temporarily unavailable",
        -12 => "Cannot allocate memory",
        -13 => "Permission denied",
        -14 => "Bad address",
        -16 => "Device or resource busy",
        -17 => "File exists",
        -18 => "Invalid cross-device link",
        -19 => "No such device",
        -20 => "Not a directory",
        -21 => "Is a directory",
        -22 => "Invalid argument",
        -24 => "Too many open files",
        -25 => "Inappropriate ioctl for device",
        -27 => "File too large",
        -28 => "No space left on device",
        -29 => "Illegal seek",
        -30 => "Read-only file system",
        -31 => "Too many links",
        -32 => "Broken pipe",
        -36 => "File name too long",
        -38 => "Function not implemented",
        -39 => "Directory not empty",
        -40 => "Too many levels of symbolic links",
        _   => "Unknown error",
    }
}

// ---------------------------------------------------------------------------
// Paths and descriptors
// ---------------------------------------------------------------------------

/// The signals that end a full-screen program by default and that a handler
/// can catch: hangup, interrupt, quit and terminate. SIGKILL cannot be
/// caught; the shell resets the screen after a job dies of it
/// (sh `wait_foreground`).
pub const TERMINATING_SIGNALS: [bazzulto_system::signal::Signal; 4] = [
    bazzulto_system::signal::Signal::Hup,
    bazzulto_system::signal::Signal::Int,
    bazzulto_system::signal::Signal::Quit,
    bazzulto_system::signal::Signal::Term,
];

/// From a signal handler that has cleaned up: die of `signal_number` with its
/// default action, so the parent's wait status still names the signal
/// (128 + n in the shell) as if there had been no handler. The handler's
/// signal is blocked while it runs, so the kill lands when it returns.
pub fn die_of_signal(signal_number: i32) {
    const SIGACTION_SIZE: usize = 152; // struct sigaction; all zero is SIG_DFL
    let default_action = [0u8; SIGACTION_SIZE];
    raw::raw_sigaction(signal_number, default_action.as_ptr(), core::ptr::null_mut());
    raw::raw_kill(raw::raw_getpid() as i32, signal_number);
}

/// True when `fd` is a terminal: a character device with terminal attributes.
pub fn is_terminal(fd: i32) -> bool {
    let mut stat = [0u8; 128];
    let mut termios = [0u8; 64];
    raw::raw_fstat(fd, stat.as_mut_ptr()) == 0
        && read_u32(&stat, 16) & FILE_TYPE_MASK == FILE_TYPE_CHARACTER
        && raw::raw_tcgetattr(fd, termios.as_mut_ptr()) == 0
}

/// Last component of `path`, ignoring trailing slashes.
pub fn base_name(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    trimmed.rsplit('/').next().unwrap_or(trimmed)
}

/// Join a directory and an entry name without doubling the separator.
pub fn join_path(directory: &str, name: &str) -> String {
    if directory.ends_with('/') {
        format!("{}{}", directory, name)
    } else {
        format!("{}/{}", directory, name)
    }
}

// ---------------------------------------------------------------------------
// File metadata
// ---------------------------------------------------------------------------

pub const FILE_TYPE_MASK:      u32 = 0o170000;
pub const FILE_TYPE_FIFO:      u32 = 0o010000;
pub const FILE_TYPE_CHARACTER: u32 = 0o020000;
pub const FILE_TYPE_DIRECTORY: u32 = 0o040000;
pub const FILE_TYPE_BLOCK:     u32 = 0o060000;
pub const FILE_TYPE_REGULAR:   u32 = 0o100000;
pub const FILE_TYPE_SYMLINK:   u32 = 0o120000;
pub const FILE_TYPE_SOCKET:    u32 = 0o140000;

pub struct FileStatus {
    pub device:      u64,
    pub inode:       u64,
    pub mode:        u32,
    pub link_count:  u32,
    pub user_id:     u32,
    pub group_id:    u32,
    pub size:        u64,
    pub block_size:  u64,
    pub blocks:      u64,
    pub access_time: u64,
    pub modify_time: u64,
    pub change_time: u64,
}

impl FileStatus {
    pub fn file_type(&self) -> u32 {
        self.mode & FILE_TYPE_MASK
    }

    pub fn is_directory(&self) -> bool {
        self.file_type() == FILE_TYPE_DIRECTORY
    }

    pub fn permissions(&self) -> u32 {
        self.mode & 0o7777
    }
}

/// Metadata of `path`. A symbolic link reports itself (lstat semantics).
pub fn file_status(path: &str) -> Result<FileStatus, i64> {
    const AT_SYMLINK_NOFOLLOW: i32 = 0x100;
    status_at(path, AT_SYMLINK_NOFOLLOW)
}

/// Metadata of the file `path` leads to, through symbolic links (stat).
pub fn target_status(path: &str) -> Result<FileStatus, i64> {
    status_at(path, 0)
}

fn status_at(path: &str, flags: i32) -> Result<FileStatus, i64> {
    let mut stat = [0u8; 128];
    let result = raw::raw_fstatat(raw::AT_FDCWD, c_path(path).as_ptr(), stat.as_mut_ptr(), flags);
    if result < 0 {
        return Err(result);
    }
    let mode = read_u32(&stat, 16);
    // Offsets follow the stat layout written by the kernel (sys_fstat);
    // the three timestamps sit where Linux AArch64 puts them and are zero
    // until the filesystems store times.
    Ok(FileStatus {
        device:      read_u64(&stat, 0),
        inode:       read_u64(&stat, 8),
        mode,
        link_count:  read_u32(&stat, 20),
        user_id:     read_u32(&stat, 24),
        group_id:    read_u32(&stat, 28),
        size:        read_u64(&stat, 40),
        block_size:  read_u64(&stat, 48),
        blocks:      read_u64(&stat, 56),
        access_time: read_u64(&stat, 72),
        modify_time: read_u64(&stat, 88),
        change_time: read_u64(&stat, 104),
    })
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap_or([0; 4]))
}

fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap_or([0; 8]))
}

/// "drwxr-xr-x" form of a mode, including setuid, setgid and sticky.
pub fn mode_string(mode: u32) -> String {
    let type_character = match mode & FILE_TYPE_MASK {
        FILE_TYPE_DIRECTORY => 'd',
        FILE_TYPE_SYMLINK   => 'l',
        FILE_TYPE_CHARACTER => 'c',
        FILE_TYPE_BLOCK     => 'b',
        FILE_TYPE_FIFO      => 'p',
        FILE_TYPE_SOCKET    => 's',
        _                   => '-',
    };
    let mut text = String::new();
    text.push(type_character);
    // (execute bit, special bit, special letter) for user, group, other.
    let special = [(0o4000, 's'), (0o2000, 's'), (0o1000, 't')];
    for (index, shift) in [6u32, 3, 0].iter().enumerate() {
        let bits = (mode >> shift) & 0o7;
        text.push(if bits & 4 != 0 { 'r' } else { '-' });
        text.push(if bits & 2 != 0 { 'w' } else { '-' });
        let executable = bits & 1 != 0;
        let (special_bit, letter) = special[index];
        text.push(match (mode & special_bit != 0, executable) {
            (true, true)   => letter,
            (true, false)  => letter.to_ascii_uppercase(),
            (false, true)  => 'x',
            (false, false) => '-',
        });
    }
    text
}

/// Names in a directory, without "." and "..", in byte order.
pub fn directory_entries(path: &str) -> Result<Vec<String>, i64> {
    let fd = open_file(path)?;
    let mut names: Vec<String> = Vec::new();
    let mut buffer: Vec<u8> = alloc::vec![0u8; 4096];
    loop {
        let count = raw::raw_getdents64(fd, buffer.as_mut_ptr(), buffer.len());
        if count < 0 {
            raw::raw_close(fd);
            return Err(count);
        }
        if count == 0 {
            break;
        }
        let count = count as usize;
        let mut offset = 0usize;
        // linux_dirent64: d_ino(8) d_off(8) d_reclen(2) d_type(1) d_name.
        while offset + 19 <= count {
            let record_length = u16::from_le_bytes([buffer[offset + 16], buffer[offset + 17]]) as usize;
            if record_length == 0 || offset + record_length > count {
                break;
            }
            let name_bytes = &buffer[offset + 19..offset + record_length];
            let name_length = name_bytes.iter().position(|&byte| byte == 0).unwrap_or(name_bytes.len());
            let name = decode_name_bytes(&name_bytes[..name_length]);
            if !name.is_empty() && name != "." && name != ".." {
                names.push(name);
            }
            offset += record_length;
        }
    }
    raw::raw_close(fd);
    names.sort_unstable();
    Ok(names)
}

// ---------------------------------------------------------------------------
// Users and groups
// ---------------------------------------------------------------------------

/// The passwd and group files, read once.
pub struct IdentityDatabase {
    passwd: String,
    group:  String,
}

impl IdentityDatabase {
    pub fn load() -> Self {
        IdentityDatabase {
            passwd: read_special_file(SpecialFile::Passwd),
            group:  read_special_file(SpecialFile::Group),
        }
    }

    pub fn user_name(&self, user_id: u32) -> Option<String> {
        name_for_id(&self.passwd, user_id)
    }

    pub fn group_name(&self, group_id: u32) -> Option<String> {
        name_for_id(&self.group, group_id)
    }

    /// Accepts a name from the passwd file or a decimal id.
    pub fn user_id(&self, name: &str) -> Option<u32> {
        id_for_name(&self.passwd, name)
    }

    /// Accepts a name from the group file or a decimal id.
    pub fn group_id(&self, name: &str) -> Option<u32> {
        id_for_name(&self.group, name)
    }
}

fn read_special_file(file: SpecialFile) -> String {
    let data = read_file(Environment::get_special_file(file)).unwrap_or_default();
    String::from_utf8(data).unwrap_or_default()
}

// Both files are "name:x:id:..." records.
fn name_for_id(database: &str, id: u32) -> Option<String> {
    database.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        (fields.nth(1)?.parse::<u32>().ok()? == id).then(|| String::from(name))
    })
}

fn id_for_name(database: &str, name: &str) -> Option<u32> {
    database
        .lines()
        .find_map(|line| {
            let mut fields = line.split(':');
            if fields.next()? != name {
                return None;
            }
            fields.nth(1)?.parse::<u32>().ok()
        })
        .or_else(|| name.parse::<u32>().ok())
}

// ---------------------------------------------------------------------------
// Running other programs
// ---------------------------------------------------------------------------

/// Locate an executable: a name with a slash is used as is, otherwise each
/// PATH directory is searched for a regular file with an execute bit.
pub fn find_in_path(name: &str) -> Option<String> {
    all_in_path(name).into_iter().next()
}

/// Every match of `name` in PATH order.
pub fn all_in_path(name: &str) -> Vec<String> {
    let is_executable = |path: &str| {
        target_status(path)
            .map(|status| status.file_type() == FILE_TYPE_REGULAR && status.mode & 0o111 != 0)
            .unwrap_or(false)
    };
    if name.contains('/') {
        return if is_executable(name) { alloc::vec![String::from(name)] } else { Vec::new() };
    }
    let search_path = Environment::get("PATH").unwrap_or_else(|| String::from("/system/bin"));
    search_path
        .split(':')
        .filter(|directory| !directory.is_empty())
        .map(|directory| join_path(directory, name))
        .filter(|candidate| is_executable(candidate))
        .collect()
}

/// sys_exec copies at most this many argv entries (program name included)
/// and silently drops the rest.
pub const MAXIMUM_EXEC_ARGUMENTS: usize = 64;

/// Run `arguments[0]` with the given arguments and the current environment,
/// wait for it and return its exit code (127 when it is not found, 126 when
/// it cannot be executed, 128 + N when it died from signal N).
pub fn run_command(arguments: &[String]) -> i32 {
    let program = match find_in_path(&arguments[0]) {
        Some(program) => program,
        None => return 127,
    };
    let child = raw::raw_fork();
    if child < 0 {
        return 126;
    }
    if child == 0 {
        let terminated: Vec<Vec<u8>> = arguments
            .iter()
            .map(|argument| {
                let mut bytes = encode_name_text(argument);
                bytes.push(0);
                bytes
            })
            .collect();
        let mut pointers: Vec<*const u8> = terminated.iter().map(|bytes| bytes.as_ptr()).collect();
        pointers.push(core::ptr::null());
        raw::raw_exec(c_path(&program).as_ptr(), pointers.as_ptr(), bazzulto_system::envp_raw());
        raw::raw_exit(126);
    }
    let mut status: i32 = 0;
    raw::raw_wait(child as i32, &mut status as *mut i32, 0);
    if status & 0x7F != 0 {
        128 + (status & 0x7F)
    } else {
        (status >> 8) & 0xFF
    }
}

// --- find, tar, chmod helpers ---

/// Apply a chmod mode operand (octal, or symbolic clauses such as "u+x,go-w")
/// to `current` permission bits. None when malformed.
pub fn apply_mode(specification: &str, current: u32, is_directory: bool, umask: u32) -> Option<u32> {
    if !specification.is_empty() && specification.bytes().all(|byte| (b'0'..=b'7').contains(&byte)) {
        return u32::from_str_radix(specification, 8).ok().filter(|mode| *mode <= 0o7777);
    }
    let mut mode = current;
    for clause in specification.split(',') {
        let bytes = clause.as_bytes();
        let mut index = 0;
        // Bits each class owns, including its special bit.
        let mut who = 0u32;
        while index < bytes.len() {
            who |= match bytes[index] {
                b'u' => 0o4700,
                b'g' => 0o2070,
                b'o' => 0o1007,
                b'a' => 0o7777,
                _ => break,
            };
            index += 1;
        }
        // Without a class every class is affected, minus the umask bits.
        let (affected, cleared_by_assign) = if who == 0 { (0o7777 & !umask, 0o7777) } else { (who, who) };
        if index == bytes.len() {
            return None;
        }
        while index < bytes.len() {
            let operator = bytes[index];
            if !matches!(operator, b'+' | b'-' | b'=') {
                return None;
            }
            index += 1;
            let mut permissions = 0u32;
            while index < bytes.len() {
                permissions |= match bytes[index] {
                    b'r' => 0o444,
                    b'w' => 0o222,
                    b'x' => 0o111,
                    b'X' if is_directory || mode & 0o111 != 0 => 0o111,
                    b'X' => 0,
                    b's' => 0o6000,
                    b't' => 0o1000,
                    _ => break,
                };
                index += 1;
            }
            let value = permissions & affected;
            match operator {
                b'+' => mode |= value,
                b'-' => mode &= !value,
                _ => mode = (mode & !cleared_by_assign) | value,
            }
        }
    }
    Some(mode)
}

// --- newtools helpers ---

/// The current directory, or "/" when it cannot be read.
pub fn current_directory() -> String {
    let mut buffer = [0u8; 4096];
    let result = raw::raw_getcwd(buffer.as_mut_ptr(), buffer.len());
    let length = buffer.iter().position(|&byte| byte == 0).unwrap_or(0);
    match core::str::from_utf8(&buffer[..length]) {
        Ok(path) if result > 0 && path.starts_with('/') => String::from(path),
        _ => String::from("/"),
    }
}

/// Absolute path of `path` with ".", ".." and every symbolic link resolved.
/// All components but the last must exist (readlink -f, realpath).
pub fn canonical_path(path: &str) -> Result<String, i64> {
    const ENOENT: i64 = -2;
    const ENOTDIR: i64 = -20;
    const ELOOP: i64 = -40;
    if path.is_empty() {
        return Err(ENOENT);
    }
    let start = if path.starts_with('/') { String::from(path) } else { join_path(&current_directory(), path) };
    // Components still to walk, last one first.
    let mut pending: Vec<String> = start.split('/').rev().filter(|part| !part.is_empty()).map(String::from).collect();
    let mut resolved: Vec<String> = Vec::new();
    let mut links_followed = 0;
    while let Some(component) = pending.pop() {
        match component.as_str() {
            "." => continue,
            ".." => {
                resolved.pop();
                continue;
            }
            _ => {}
        }
        let candidate = format!("/{}", resolved.iter().chain(core::iter::once(&component)).map(String::as_str).collect::<Vec<_>>().join("/"));
        let status = match file_status(&candidate) {
            Ok(status) => status,
            Err(ENOENT) if pending.is_empty() => {
                resolved.push(component);
                break;
            }
            Err(errno) => return Err(errno),
        };
        if status.file_type() == FILE_TYPE_SYMLINK {
            links_followed += 1;
            if links_followed > 40 {
                return Err(ELOOP);
            }
            let mut target = [0u8; 4096];
            let length = raw::raw_readlink(c_path(&candidate).as_ptr(), target.as_mut_ptr(), target.len());
            if length < 0 {
                return Err(length);
            }
            let target = core::str::from_utf8(&target[..length as usize]).map_err(|_| ENOENT)?;
            if target.starts_with('/') {
                resolved.clear();
            }
            pending.extend(target.split('/').rev().filter(|part| !part.is_empty()).map(String::from));
            continue;
        }
        if !pending.is_empty() && !status.is_directory() {
            return Err(ENOTDIR);
        }
        resolved.push(component);
    }
    Ok(format!("/{}", resolved.join("/")))
}
