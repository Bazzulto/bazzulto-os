// POSIX — diff [-b] [-c | -C n | -e | -f | -u | -U n] [-r] file1 file2
//
// Compare two files line by line, or the files of two directories.
//   -b        ignore changes in the amount of white space
//   -c, -C n  context format with 3 or n lines of context
//   -u, -U n  unified format with 3 or n lines of context
//   -e        ed script            -f  reversed ed script (not for ed)
//   -r        descend into common subdirectories
// Exit status: 0 no differences, 1 differences, 2 an error occurred.
//
// Algorithm: E. W. Myers, "An O(ND) Difference Algorithm and Its Variations",
// Algorithmica 1(2), 1986.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::raw;
use bazzulto_system::time::DateTime;
use coreutils::{args, base_name, directory_entries, join_path, parse_options, read_input, target_status, write_bytes_stdout, write_error, write_stderr, write_stdout};

const USAGE: &str = "usage: diff [-b] [-c | -C n | -e | -f | -u | -U n] [-r] file1 file2";
const CLOCK_REALTIME: i32 = 0;

#[derive(Clone, Copy, PartialEq)]
enum Format {
    Normal,
    EdScript,
    ReverseEdScript,
    Context,
    Unified,
}

struct Options {
    format: Format,
    context_lines: usize,
    ignore_whitespace: bool,
    recursive: bool,
}

/// A run of differing lines: `old_count` lines from 0-based index `old_start`
/// are replaced by `new_count` lines from `new_start`.
struct Change {
    old_start: usize,
    old_count: usize,
    new_start: usize,
    new_count: usize,
}

// ---------------------------------------------------------------------------
// Comparison
// ---------------------------------------------------------------------------

/// -b: runs of blanks compare equal and trailing blanks are ignored.
fn normalized(line: &[u8]) -> Vec<u8> {
    let mut result: Vec<u8> = Vec::new();
    for word in line.split(|byte| matches!(byte, b' ' | b'\t' | b'\n')) {
        if !word.is_empty() {
            result.extend_from_slice(word);
            result.push(b' ');
        } else if result.last().map_or(true, |&last| last != b' ') {
            result.push(b' ');
        }
    }
    while result.last() == Some(&b' ') {
        result.pop();
    }
    result
}

/// The changes that turn `old` into `new`, in order.
fn compare_lines(old: &[&[u8]], new: &[&[u8]]) -> Vec<Change> {
    let prefix = old.iter().zip(new.iter()).take_while(|(left, right)| left == right).count();
    let suffix = old[prefix..].iter().rev().zip(new[prefix..].iter().rev()).take_while(|(left, right)| left == right).count();
    let old_middle = &old[prefix..old.len() - suffix];
    let new_middle = &new[prefix..new.len() - suffix];

    // Walk the edit script, merging adjacent deletions and insertions.
    let mut changes: Vec<Change> = Vec::new();
    let (mut old_index, mut new_index) = (prefix, prefix);
    let mut previous_was_edit = false;
    for step in shortest_edit_script(old_middle, new_middle) {
        if step != Step::Keep && !previous_was_edit {
            changes.push(Change { old_start: old_index, old_count: 0, new_start: new_index, new_count: 0 });
        }
        previous_was_edit = step != Step::Keep;
        let last = changes.len().saturating_sub(1);
        match step {
            Step::Keep => {
                old_index += 1;
                new_index += 1;
            }
            Step::Delete => {
                changes[last].old_count += 1;
                old_index += 1;
            }
            Step::Insert => {
                changes[last].new_count += 1;
                new_index += 1;
            }
        }
    }
    changes
}

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Keep,
    Delete,
    Insert,
}

fn shortest_edit_script(old: &[&[u8]], new: &[&[u8]]) -> Vec<Step> {
    // ponytail: the trace takes O(D^2) memory, so past this many edits the
    // result is "delete everything, insert everything": correct, not minimal.
    // Use the linear-space refinement of the paper if large diffs matter.
    const MAXIMUM_EDITS: isize = 1000;

    let (old_length, new_length) = (old.len() as isize, new.len() as isize);
    let offset = old_length + new_length + 1;
    // furthest[offset + k] is the furthest old index reached on diagonal k.
    let mut furthest: Vec<isize> = alloc::vec![0; 2 * offset as usize + 1];
    // trace[d] is the window of `furthest` that round d reads: diagonals -d-1 to d+1.
    let mut trace: Vec<Vec<isize>> = Vec::new();
    let previous_diagonal = |row: &dyn Fn(isize) -> isize, diagonal: isize, edits: isize| {
        if diagonal == -edits || (diagonal != edits && row(diagonal - 1) < row(diagonal + 1)) {
            diagonal + 1
        } else {
            diagonal - 1
        }
    };

    let mut found = false;
    'rounds: for edits in 0..=(old_length + new_length).min(MAXIMUM_EDITS) {
        trace.push(furthest[(offset - edits - 1) as usize..=(offset + edits + 1) as usize].to_vec());
        for diagonal in (-edits..=edits).step_by(2) {
            let from = previous_diagonal(&|k| furthest[(offset + k) as usize], diagonal, edits);
            let mut old_index = furthest[(offset + from) as usize] + if from < diagonal { 1 } else { 0 };
            while old_index < old_length && old_index - diagonal < new_length && old[old_index as usize] == new[(old_index - diagonal) as usize] {
                old_index += 1;
            }
            furthest[(offset + diagonal) as usize] = old_index;
            if old_index >= old_length && old_index - diagonal >= new_length {
                found = true;
                break 'rounds;
            }
        }
    }
    if !found {
        let mut steps = alloc::vec![Step::Delete; old.len()];
        steps.resize(old.len() + new.len(), Step::Insert);
        return steps;
    }

    // Walk back from the end through the saved rounds.
    let mut steps: Vec<Step> = Vec::new();
    let (mut old_index, mut new_index) = (old_length, new_length);
    for edits in (0..trace.len() as isize).rev() {
        let row = &trace[edits as usize];
        let diagonal = old_index - new_index;
        let from = previous_diagonal(&|k| row[(k + edits + 1) as usize], diagonal, edits);
        let from_old_index = row[(from + edits + 1) as usize];
        while old_index > from_old_index.max(0) && new_index > (from_old_index - from).max(0) {
            steps.push(Step::Keep);
            old_index -= 1;
            new_index -= 1;
        }
        if edits > 0 {
            if from < diagonal {
                steps.push(Step::Delete);
                old_index -= 1;
            } else {
                steps.push(Step::Insert);
                new_index -= 1;
            }
        }
    }
    steps.reverse();
    steps
}

// ---------------------------------------------------------------------------
// Output
// ---------------------------------------------------------------------------

fn push_line(output: &mut Vec<u8>, prefix: &str, line: &[u8]) {
    output.extend_from_slice(prefix.as_bytes());
    output.extend_from_slice(line);
    if !line.ends_with(b"\n") {
        output.extend_from_slice(b"\n\\ No newline at end of file\n");
    }
}

/// "first,last" for `count` lines from 0-based `start`; one number for a
/// single line, and the line before for an empty range.
fn line_range(start: usize, count: usize, separator: &str) -> String {
    match count {
        0 => format!("{}", start),
        1 => format!("{}", start + 1),
        _ => format!("{}{}{}", start + 1, separator, start + count),
    }
}

fn write_normal(changes: &[Change], old: &[&[u8]], new: &[&[u8]], output: &mut Vec<u8>) {
    for change in changes {
        let command = if change.old_count == 0 { 'a' } else if change.new_count == 0 { 'd' } else { 'c' };
        output.extend_from_slice(
            format!("{}{}{}\n", line_range(change.old_start, change.old_count, ","), command, line_range(change.new_start, change.new_count, ",")).as_bytes(),
        );
        for line in &old[change.old_start..change.old_start + change.old_count] {
            push_line(output, "< ", line);
        }
        if command == 'c' {
            output.extend_from_slice(b"---\n");
        }
        for line in &new[change.new_start..change.new_start + change.new_count] {
            push_line(output, "> ", line);
        }
    }
}

/// -e applies from the end of the file backwards so that line numbers stay
/// valid; -f lists the same commands forwards with the letter first.
fn write_ed_script(changes: &[Change], new: &[&[u8]], reversed: bool, output: &mut Vec<u8>) {
    let ordered: Vec<&Change> = if reversed { changes.iter().collect() } else { changes.iter().rev().collect() };
    for change in ordered {
        let command = if change.old_count == 0 { 'a' } else if change.new_count == 0 { 'd' } else { 'c' };
        let header = if reversed {
            format!("{}{}\n", command, line_range(change.old_start, change.old_count, " "))
        } else {
            format!("{}{}\n", line_range(change.old_start, change.old_count, ","), command)
        };
        output.extend_from_slice(header.as_bytes());
        if change.new_count == 0 {
            continue;
        }
        for line in &new[change.new_start..change.new_start + change.new_count] {
            if !reversed && (*line == b".\n" || *line == b".") {
                // A lone "." would end the text: enter "..", fix it, resume.
                output.extend_from_slice(b"..\n.\ns/.//\na\n");
            } else {
                output.extend_from_slice(line);
                if !line.ends_with(b"\n") {
                    output.push(b'\n');
                }
            }
        }
        output.extend_from_slice(b".\n");
    }
}

fn timestamp() -> String {
    let mut clock = [0u64; 2];
    raw::raw_clock_gettime(CLOCK_REALTIME, clock.as_mut_ptr());
    let now = DateTime::from_unix(clock[0] as i64, 0);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.000000000 +0000",
        now.year, now.month, now.day, now.hour, now.minute, now.second
    )
}

/// -c and -u: changes closer than twice the context share a hunk.
fn write_with_context(changes: &[Change], old: &[&[u8]], new: &[&[u8]], names: (&str, &str), options: &Options, output: &mut Vec<u8>) {
    let unified = options.format == Format::Unified;
    let context = options.context_lines;
    let (old_mark, new_mark) = if unified { ("---", "+++") } else { ("***", "---") };
    // The filesystems keep no modification times, so the headers carry the current time.
    let time = timestamp();
    output.extend_from_slice(format!("{} {}\t{}\n{} {}\t{}\n", old_mark, names.0, time, new_mark, names.1, time).as_bytes());

    let mut first = 0;
    while first < changes.len() {
        let mut last = first;
        while last + 1 < changes.len() && changes[last + 1].old_start - (changes[last].old_start + changes[last].old_count) <= 2 * context {
            last += 1;
        }
        let hunk = &changes[first..=last];
        let old_start = hunk[0].old_start.saturating_sub(context);
        let new_start = hunk[0].new_start.saturating_sub(context);
        let old_end = (changes[last].old_start + changes[last].old_count + context).min(old.len());
        let new_end = (changes[last].new_start + changes[last].new_count + context).min(new.len());

        if unified {
            let range = |start: usize, count: usize| match count {
                0 => format!("{},0", start),
                1 => format!("{}", start + 1),
                _ => format!("{},{}", start + 1, count),
            };
            output.extend_from_slice(format!("@@ -{} +{} @@\n", range(old_start, old_end - old_start), range(new_start, new_end - new_start)).as_bytes());
            let mut position = old_start;
            for change in hunk {
                for line in &old[position..change.old_start] {
                    push_line(output, " ", line);
                }
                for line in &old[change.old_start..change.old_start + change.old_count] {
                    push_line(output, "-", line);
                }
                for line in &new[change.new_start..change.new_start + change.new_count] {
                    push_line(output, "+", line);
                }
                position = change.old_start + change.old_count;
            }
            for line in &old[position..old_end] {
                push_line(output, " ", line);
            }
        } else {
            output.extend_from_slice(format!("***************\n*** {} ****\n", line_range(old_start, old_end - old_start, ",")).as_bytes());
            // Each side is listed only when the hunk changes it.
            if hunk.iter().any(|change| change.old_count > 0) {
                let mut position = old_start;
                for change in hunk {
                    for line in &old[position..change.old_start] {
                        push_line(output, "  ", line);
                    }
                    for line in &old[change.old_start..change.old_start + change.old_count] {
                        push_line(output, if change.new_count > 0 { "! " } else { "- " }, line);
                    }
                    position = change.old_start + change.old_count;
                }
                for line in &old[position..old_end] {
                    push_line(output, "  ", line);
                }
            }
            output.extend_from_slice(format!("--- {} ----\n", line_range(new_start, new_end - new_start, ",")).as_bytes());
            if hunk.iter().any(|change| change.new_count > 0) {
                let mut position = new_start;
                for change in hunk {
                    for line in &new[position..change.new_start] {
                        push_line(output, "  ", line);
                    }
                    for line in &new[change.new_start..change.new_start + change.new_count] {
                        push_line(output, if change.old_count > 0 { "! " } else { "+ " }, line);
                    }
                    position = change.new_start + change.new_count;
                }
                for line in &new[position..new_end] {
                    push_line(output, "  ", line);
                }
            }
        }
        first = last + 1;
    }
}

// ---------------------------------------------------------------------------
// Files and directories
// ---------------------------------------------------------------------------

/// Exit status so far: errors outrank differences.
struct Outcome(i32);

impl Outcome {
    fn raise(&mut self, status: i32) {
        self.0 = self.0.max(status);
    }
}

fn compare_files(old_path: &str, new_path: &str, options: &Options, nested: bool, outcome: &mut Outcome) {
    let mut read = |path: &str| {
        read_input(path).map_err(|errno| {
            write_error("diff", path, errno);
            outcome.raise(2);
        })
    };
    let (old_data, new_data) = match (read(old_path), read(new_path)) {
        (Ok(old_data), Ok(new_data)) => (old_data, new_data),
        _ => return,
    };
    let old: Vec<&[u8]> = old_data.split_inclusive(|&byte| byte == b'\n').collect();
    let new: Vec<&[u8]> = new_data.split_inclusive(|&byte| byte == b'\n').collect();
    let changes = if options.ignore_whitespace {
        let old_keys: Vec<Vec<u8>> = old.iter().map(|line| normalized(line)).collect();
        let new_keys: Vec<Vec<u8>> = new.iter().map(|line| normalized(line)).collect();
        let old_keys: Vec<&[u8]> = old_keys.iter().map(|key| key.as_slice()).collect();
        let new_keys: Vec<&[u8]> = new_keys.iter().map(|key| key.as_slice()).collect();
        compare_lines(&old_keys, &new_keys)
    } else {
        compare_lines(&old, &new)
    };
    if changes.is_empty() {
        return;
    }
    outcome.raise(1);

    let mut output: Vec<u8> = Vec::new();
    if nested {
        let option = match options.format {
            Format::Normal => "",
            Format::EdScript => "-e ",
            Format::ReverseEdScript => "-f ",
            Format::Context => "-c ",
            Format::Unified => "-u ",
        };
        let recursive = if options.recursive { "-r " } else { "" };
        output.extend_from_slice(format!("diff {}{}{} {}\n", option, recursive, old_path, new_path).as_bytes());
    }
    match options.format {
        Format::Normal => write_normal(&changes, &old, &new, &mut output),
        Format::EdScript => write_ed_script(&changes, &new, false, &mut output),
        Format::ReverseEdScript => write_ed_script(&changes, &new, true, &mut output),
        Format::Context | Format::Unified => write_with_context(&changes, &old, &new, (old_path, new_path), options, &mut output),
    }
    write_bytes_stdout(&output);
}

fn is_directory(path: &str) -> bool {
    path != "-" && target_status(path).map_or(false, |status| status.is_directory())
}

fn compare_directories(old_directory: &str, new_directory: &str, options: &Options, outcome: &mut Outcome) {
    let mut entries = |directory: &str| {
        directory_entries(directory).unwrap_or_else(|errno| {
            write_error("diff", directory, errno);
            outcome.raise(2);
            Vec::new()
        })
    };
    let (old_names, new_names) = (entries(old_directory), entries(new_directory));
    let mut names: Vec<&String> = old_names.iter().chain(new_names.iter()).collect();
    names.sort_unstable();
    names.dedup();
    for name in names {
        let (in_old, in_new) = (old_names.binary_search(name).is_ok(), new_names.binary_search(name).is_ok());
        if !in_old || !in_new {
            let directory = if in_old { old_directory } else { new_directory };
            write_stdout(&format!("Only in {}: {}\n", directory, name));
            outcome.raise(1);
            continue;
        }
        let (old_path, new_path) = (join_path(old_directory, name), join_path(new_directory, name));
        match (is_directory(&old_path), is_directory(&new_path)) {
            (true, true) if options.recursive => compare_directories(&old_path, &new_path, options, outcome),
            (true, true) => write_stdout(&format!("Common subdirectories: {} and {}\n", old_path, new_path)),
            (false, false) => compare_files(&old_path, &new_path, options, true, outcome),
            (old_is_directory, _) => {
                let kinds = if old_is_directory { ("a directory", "a regular file") } else { ("a regular file", "a directory") };
                write_stdout(&format!("File {} is {} while file {} is {}\n", old_path, kinds.0, new_path, kinds.1));
                outcome.raise(1);
            }
        }
    }
}

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (flags, operands) = parse_options("diff", &arguments, "bcefruC:U:", USAGE, 2);
    let mut options = Options { format: Format::Normal, context_lines: 3, ignore_whitespace: false, recursive: false };
    for (flag, value) in flags {
        match flag {
            'b' => options.ignore_whitespace = true,
            'r' => options.recursive = true,
            'e' => options.format = Format::EdScript,
            'f' => options.format = Format::ReverseEdScript,
            _ => {
                options.format = if flag == 'c' || flag == 'C' { Format::Context } else { Format::Unified };
                options.context_lines = if flag.is_ascii_uppercase() {
                    value.parse::<usize>().unwrap_or_else(|_| {
                        write_stderr(&format!("diff: invalid context length '{}'\n", value));
                        raw::raw_exit(2)
                    })
                } else {
                    3
                };
            }
        }
    }
    if operands.len() != 2 {
        write_stderr(&format!("{}\n", USAGE));
        raw::raw_exit(2);
    }

    let (old_path, new_path) = (operands[0], operands[1]);
    let mut outcome = Outcome(0);
    match (is_directory(old_path), is_directory(new_path)) {
        (true, true) => compare_directories(old_path, new_path, &options, &mut outcome),
        // POSIX: a directory operand stands for the file of the same name in it.
        (true, false) => compare_files(&join_path(old_path, base_name(new_path)), new_path, &options, false, &mut outcome),
        (false, true) => compare_files(old_path, &join_path(new_path, base_name(old_path)), &options, false, &mut outcome),
        (false, false) => compare_files(old_path, new_path, &options, false, &mut outcome),
    }
    raw::raw_exit(outcome.0)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(2)
}
