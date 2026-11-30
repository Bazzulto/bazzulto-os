// POSIX.1-2024 — ls
// https://pubs.opengroup.org/onlinepubs/9799919799.2024edition/utilities/ls.html
//
// List directory contents.
//
// Supported options (POSIX base):
//   -a   Include entries beginning with '.'.
//   -A   Include entries beginning with '.' except '.' and '..'.
//   -d   Treat directories as plain entries; do not descend.
//   -F   Append type indicator: '/' dir, '*' exec, '@' symlink, '|' fifo.
//   -i   Precede each entry with its file serial number (inode).
//   -l   Long format: mode links owner group size date name.
//   -n   Like -l but print numeric UID/GID.
//   -p   Append '/' after directory names.
//   -q   Replace non-printable bytes in names with '?'.
//   -R   Recursively list subdirectories.
//   -r   Reverse sort order.
//   -S   Sort by size descending (primary), then name ascending.
//   -t   Sort by modification time descending (primary), then name ascending.
//   -1   One entry per line (default when not a terminal; we always use this).
//
// Output format constraints (POSIX §ls STDOUT):
//   Default: one entry per line.
//   With -l:  "%s %u %s %s %u %s %s\n"  for regular files
//             (mode  links  owner  group  size  date  name)
//   File-type indicator chars per -F: '/' dir, '*' executable,
//   '@' symlink, '|' FIFO, '=' socket.
//
// Implementation notes:
//   - Sorting is byte by byte (POSIX locale collation).
//   - -l prints the modification time in the local time zone: month, day
//     and time, or the year instead of the time when it is not within the
//     last six months.
//   - -C/-m/-x (column modes) are accepted; output is always one per line.
//   - A symbolic link operand is followed unless -l, -F or -d is given;
//     -H and -L are accepted without effect.
//
// Exit codes (POSIX §ls EXIT STATUS):
//   0  Successful completion.
//  >0  An error occurred.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::raw;
use bazzulto_system::time::{DateTime, DateTimeLocal};
use bazzulto_system::timezone::{resolve_timezone, Timezone};
use coreutils::{args, c_path, directory_entries, file_status, join_path, mode_string, parse_options, target_status, write_error, write_stdout};
use coreutils::{FileStatus, IdentityDatabase, FILE_TYPE_DIRECTORY, FILE_TYPE_FIFO, FILE_TYPE_REGULAR, FILE_TYPE_SOCKET, FILE_TYPE_SYMLINK};

const USAGE: &str = "usage: ls [-1AaCdFilmnpqRrStx] [file...]";

struct Options {
    show_all:       bool,   // -a: include every entry beginning with '.'
    show_almost:    bool,   // -A: the same except '.' and '..'
    list_dir:       bool,   // -d: do not descend directories
    type_indicator: bool,   // -F: append type indicator
    inode:          bool,   // -i: print inode number
    long_format:    bool,   // -l or -n
    numeric_ids:    bool,   // -n: numeric UID/GID in long format
    slash_dirs:     bool,   // -p: append '/' to directories
    replace_ctrl:   bool,   // -q: replace non-printable with '?'
    recursive:      bool,   // -R: recurse into subdirectories
    reverse:        bool,   // -r: reverse sort
    sort_size:      bool,   // -S: sort by size
    sort_time:      bool,   // -t: sort by modification time
    identities:     IdentityDatabase,
    timezone:       Timezone,
    now:            u64,
}

impl Options {
    /// Whether an entry needs its metadata to be printed or ordered.
    fn needs_status(&self) -> bool {
        self.long_format || self.type_indicator || self.inode || self.slash_dirs || self.recursive || self.sort_size || self.sort_time
    }
}

struct Entry {
    /// The name as printed.
    name: String,
    path: String,
    status: Option<FileStatus>,
}

impl Entry {
    fn is_directory(&self) -> bool {
        self.status.as_ref().map_or(false, |status| status.is_directory())
    }
}

fn sort_entries(entries: &mut [Entry], options: &Options) {
    let size = |entry: &Entry| entry.status.as_ref().map_or(0, |status| status.size);
    let time = |entry: &Entry| entry.status.as_ref().map_or(0, |status| status.modify_time);
    entries.sort_unstable_by(|first, second| {
        let by_size = if options.sort_size { size(second).cmp(&size(first)) } else { core::cmp::Ordering::Equal };
        let by_time = if options.sort_time { time(second).cmp(&time(first)) } else { core::cmp::Ordering::Equal };
        by_size.then(by_time).then_with(|| first.name.as_bytes().cmp(second.name.as_bytes()))
    });
    if options.reverse {
        entries.reverse();
    }
}

/// "Nov 27 14:03", or "Nov 27  2025" outside the last six months.
fn list_time(seconds: u64, options: &Options) -> String {
    const SIX_MONTHS: u64 = 15_778_476;
    let local = DateTimeLocal::from_utc_and_tz(DateTime::from_unix(seconds as i64, 0), &options.timezone).local;
    let recent = seconds <= options.now && options.now - seconds < SIX_MONTHS;
    let month_day = format!("{} {:>2}", local.format("%b"), local.day);
    if recent {
        format!("{} {:02}:{:02}", month_day, local.hour, local.minute)
    } else {
        format!("{}  {}", month_day, local.year)
    }
}

fn print_entry(entry: &Entry, options: &Options) {
    let mut line = String::new();
    let file_type = entry.status.as_ref().map_or(0, |status| status.file_type());
    if let Some(status) = &entry.status {
        if options.inode {
            line.push_str(&format!("{} ", status.inode));
        }
        if options.long_format {
            let owner = if options.numeric_ids { None } else { options.identities.user_name(status.user_id) };
            let group = if options.numeric_ids { None } else { options.identities.group_name(status.group_id) };
            line.push_str(&format!(
                "{} {} {} {} {:>8} {} ",
                mode_string(status.mode),
                status.link_count,
                owner.unwrap_or_else(|| format!("{}", status.user_id)),
                group.unwrap_or_else(|| format!("{}", status.group_id)),
                status.size,
                list_time(status.modify_time, options),
            ));
        }
    }
    if options.replace_ctrl {
        line.extend(entry.name.chars().map(|character| if character.is_control() { '?' } else { character }));
    } else {
        line.push_str(&entry.name);
    }
    if options.long_format && file_type == FILE_TYPE_SYMLINK {
        let mut target = [0u8; 4096];
        let length = raw::raw_readlink(c_path(&entry.path).as_ptr(), target.as_mut_ptr(), target.len());
        if length > 0 {
            line.push_str(" -> ");
            line.push_str(&bazzulto_system::name_bytes::decode_name_bytes(&target[..length as usize]));
        }
    } else if options.type_indicator {
        match file_type {
            FILE_TYPE_DIRECTORY => line.push('/'),
            FILE_TYPE_SYMLINK => line.push('@'),
            FILE_TYPE_FIFO => line.push('|'),
            FILE_TYPE_SOCKET => line.push('='),
            FILE_TYPE_REGULAR if entry.status.as_ref().map_or(false, |status| status.mode & 0o111 != 0) => line.push('*'),
            _ => {}
        }
    } else if options.slash_dirs && file_type == FILE_TYPE_DIRECTORY {
        line.push('/');
    }
    line.push('\n');
    write_stdout(&line);
}

/// List the entries of `directory`, then its subdirectories with -R.
/// Returns false when something could not be read.
fn list_directory(directory: &str, options: &Options) -> bool {
    let mut names = match directory_entries(directory) {
        Ok(names) => names,
        Err(errno) => {
            write_error("ls", directory, errno);
            return false;
        }
    };
    if options.show_all {
        names.insert(0, String::from(".."));
        names.insert(0, String::from("."));
    } else if !options.show_almost {
        names.retain(|name| !name.starts_with('.'));
    }

    let mut succeeded = true;
    let mut entries: Vec<Entry> = Vec::new();
    for name in names {
        let path = join_path(directory, &name);
        let status = if options.needs_status() {
            file_status(&path)
                .map_err(|errno| {
                    write_error("ls", &path, errno);
                    succeeded = false;
                })
                .ok()
        } else {
            None
        };
        entries.push(Entry { name, path, status });
    }
    sort_entries(&mut entries, options);
    for entry in &entries {
        print_entry(entry, options);
    }
    if options.recursive {
        for entry in entries.iter().filter(|entry| entry.is_directory() && entry.name != "." && entry.name != "..") {
            write_stdout(&format!("\n{}:\n", entry.path));
            succeeded &= list_directory(&entry.path, options);
        }
    }
    succeeded
}

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (flags, mut operands) = parse_options("ls", &arguments, "1AaCcdFgHiklLmnopqRrSstux", USAGE, 1);
    let has = |flag: char| flags.contains(&(flag, ""));
    let options = Options {
        show_all:       has('a'),
        show_almost:    has('A'),
        list_dir:       has('d'),
        type_indicator: has('F'),
        inode:          has('i'),
        // -g and -o are the XSI long formats without owner or group.
        long_format:    has('l') || has('n') || has('g') || has('o'),
        numeric_ids:    has('n'),
        slash_dirs:     has('p'),
        replace_ctrl:   has('q'),
        recursive:      has('R'),
        reverse:        has('r'),
        sort_size:      has('S'),
        sort_time:      has('t'),
        identities:     IdentityDatabase::load(),
        timezone:       resolve_timezone(),
        now:            DateTime::now().to_unix_time_seconds().max(0) as u64,
    };
    if operands.is_empty() {
        operands.push(".");
    }

    // POSIX: file operands are listed first, then each directory.
    let mut exit_code = 0;
    let mut files: Vec<Entry> = Vec::new();
    let mut directories: Vec<&str> = Vec::new();
    let keep_link = options.long_format || options.type_indicator || options.list_dir;
    for operand in &operands {
        let status = if keep_link { file_status(operand) } else { target_status(operand).or_else(|_| file_status(operand)) };
        match status {
            Ok(status) if status.is_directory() && !options.list_dir => directories.push(operand),
            Ok(status) => files.push(Entry { name: String::from(*operand), path: String::from(*operand), status: Some(status) }),
            Err(errno) => {
                write_error("ls", operand, errno);
                exit_code = 1;
            }
        }
    }
    sort_entries(&mut files, &options);
    for entry in &files {
        print_entry(entry, &options);
    }
    directories.sort_unstable();
    if options.reverse {
        directories.reverse();
    }
    let print_header = operands.len() > 1 || options.recursive;
    for (index, directory) in directories.iter().enumerate() {
        if print_header {
            write_stdout(&format!("{}{}:\n", if index > 0 || !files.is_empty() { "\n" } else { "" }, directory));
        }
        if !list_directory(directory, &options) {
            exit_code = 1;
        }
    }
    raw::raw_exit(exit_code)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
