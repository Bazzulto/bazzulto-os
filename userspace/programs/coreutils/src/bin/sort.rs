// POSIX — sort [-fnru] [-t char] [-k key]... [-o output] [file...]
//
// Write the lines of all files in order.
//   -f  fold lower case to upper    -n  numeric        -r  reverse
//   -u  one line per equal key      -t  field separator (default: blank runs)
//   -k  N[.C][flags][,M[.C][flags]]  key from field N (character C) to field M;
//       flags among b f n r replace the global ones for that key
//   -o  write to this file (it may be an input)

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::vec::Vec;
use core::cmp::Ordering;
use bazzulto_system::raw;
use coreutils::{args, c_path, die, parse_options, read_input, split_lines, write_all, write_error, O_CREAT, O_TRUNC, O_WRONLY};

const USAGE: &str = "usage: sort [-fnru] [-t char] [-k key]... [-o output] [file...]";

#[derive(Clone, Copy, Default)]
struct Flags {
    fold_case: bool,
    numeric: bool,
    reverse: bool,
    skip_blanks: bool,
}

/// Field and character, both counted from 1; character 0 means the end of the field.
struct Key {
    start: (usize, usize),
    end: Option<(usize, usize)>,
    flags: Flags,
}

fn is_blank(byte: u8) -> bool {
    byte == b' ' || byte == b'\t'
}

/// "N[.C][flags]"; returns the position and whether any flag was given.
fn parse_key_position(text: &str, flags: &mut Flags) -> ((usize, usize), bool) {
    let digits_end = |text: &str| text.find(|character: char| !character.is_ascii_digit()).unwrap_or(text.len());
    let field_length = digits_end(text);
    let field = text[..field_length].parse::<usize>().unwrap_or(0);
    let mut rest = &text[field_length..];
    let mut character = 0;
    if let Some(after_dot) = rest.strip_prefix('.') {
        let length = digits_end(after_dot);
        character = after_dot[..length].parse::<usize>().unwrap_or(0);
        rest = &after_dot[length..];
    }
    if field == 0 {
        die(USAGE);
    }
    for flag in rest.chars() {
        match flag {
            'b' => flags.skip_blanks = true,
            'f' => flags.fold_case = true,
            'n' => flags.numeric = true,
            'r' => flags.reverse = true,
            _ => die(USAGE),
        }
    }
    ((field, character), !rest.is_empty())
}

/// The bytes the key covers in `line`.
fn key_slice<'a>(line: &'a [u8], key: &Key, separator: Option<u8>) -> &'a [u8] {
    // Start offsets of each field; without a separator a field includes its leading blanks.
    let mut field_starts: Vec<usize> = Vec::from([0]);
    match separator {
        Some(separator) => field_starts.extend(line.iter().enumerate().filter(|(_, &byte)| byte == separator).map(|(index, _)| index + 1)),
        None => field_starts.extend((1..line.len()).filter(|&index| is_blank(line[index]) && !is_blank(line[index - 1]))),
    }
    let field_end = |field: usize| match field_starts.get(field) {
        Some(&next) if separator.is_some() => next - 1,
        Some(&next) => next,
        None => line.len(),
    };
    let skip = |offset: usize| if key.flags.skip_blanks { offset + line[offset..].iter().take_while(|&&byte| is_blank(byte)).count() } else { offset };
    let (start_field, start_character) = key.start;
    let start = match field_starts.get(start_field - 1) {
        Some(&offset) => (skip(offset) + start_character.saturating_sub(1)).min(field_end(start_field)),
        None => line.len(),
    };
    let end = match key.end {
        None => line.len(),
        Some((field, 0)) => field_end(field),
        Some((field, character)) => match field_starts.get(field - 1) {
            Some(&offset) => (skip(offset) + character).min(field_end(field)),
            None => line.len(),
        },
    };
    &line[start..end.max(start)]
}

/// The leading number of `text`, ignoring blanks; 0 when there is none.
fn numeric_value(text: &[u8]) -> f64 {
    let text = &text[text.iter().take_while(|&&byte| is_blank(byte)).count()..];
    let mut length = usize::from(text.first() == Some(&b'-'));
    length += text[length..].iter().take_while(|byte| byte.is_ascii_digit()).count();
    if text.get(length) == Some(&b'.') {
        length += 1 + text[length + 1..].iter().take_while(|byte| byte.is_ascii_digit()).count();
    }
    core::str::from_utf8(&text[..length]).ok().and_then(|number| number.parse::<f64>().ok()).unwrap_or(0.0)
}

fn compare_with(first: &[u8], second: &[u8], flags: Flags) -> Ordering {
    let ordering = if flags.numeric {
        numeric_value(first).partial_cmp(&numeric_value(second)).unwrap_or(Ordering::Equal)
    } else if flags.fold_case {
        first.iter().map(u8::to_ascii_uppercase).cmp(second.iter().map(u8::to_ascii_uppercase))
    } else {
        first.cmp(second)
    };
    if flags.reverse { ordering.reverse() } else { ordering }
}

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let (options, mut operands) = parse_options("sort", &arguments, "fnrubt:k:o:", USAGE, 2);
    let mut global = Flags::default();
    let mut unique = false;
    let mut separator: Option<u8> = None;
    let mut output_path: Option<&str> = None;
    for (flag, value) in &options {
        match flag {
            'f' => global.fold_case = true,
            'n' => global.numeric = true,
            'r' => global.reverse = true,
            'b' => global.skip_blanks = true,
            'u' => unique = true,
            't' if value.len() == 1 => separator = Some(value.as_bytes()[0]),
            't' => die("sort: the separator must be one character"),
            'o' => output_path = Some(value),
            _ => {}
        }
    }
    // Keys parse after the loop so that global flags given later still apply.
    let keys: Vec<Key> = options
        .iter()
        .filter(|(flag, _)| *flag == 'k')
        .map(|(_, value)| {
            let mut flags = Flags::default();
            let (start_text, end_text) = match value.split_once(',') {
                Some((start, end)) => (start, Some(end)),
                None => (*value, None),
            };
            let (start, start_flagged) = parse_key_position(start_text, &mut flags);
            let mut end_flagged = false;
            let end = end_text.map(|text| {
                let (end, flagged) = parse_key_position(text, &mut flags);
                end_flagged = flagged;
                end
            });
            Key { start, end, flags: if start_flagged || end_flagged { flags } else { global } }
        })
        .collect();

    if operands.is_empty() {
        operands.push("-");
    }
    let mut inputs: Vec<Vec<u8>> = Vec::new();
    for path in operands {
        match read_input(path) {
            Ok(data) => inputs.push(data),
            Err(errno) => {
                write_error("sort", path, errno);
                raw::raw_exit(2);
            }
        }
    }
    let compare_keys = |first: &[u8], second: &[u8]| {
        if keys.is_empty() {
            return compare_with(first, second, global);
        }
        keys.iter()
            .map(|key| compare_with(key_slice(first, key, separator), key_slice(second, key, separator), key.flags))
            .find(|ordering| *ordering != Ordering::Equal)
            .unwrap_or(Ordering::Equal)
    };
    let mut lines: Vec<&[u8]> = inputs.iter().flat_map(|data| split_lines(data)).collect();
    // Equal keys fall back to the whole line in byte order, reversed by -r; -u keeps the first line of each run.
    lines.sort_by(|first, second| {
        compare_keys(first, second).then_with(|| {
            if unique {
                Ordering::Equal
            } else if global.reverse {
                second.cmp(first)
            } else {
                first.cmp(second)
            }
        })
    });
    if unique {
        lines.dedup_by(|later, earlier| compare_keys(earlier, later) == Ordering::Equal);
    }
    let mut output: Vec<u8> = Vec::new();
    for line in lines {
        output.extend_from_slice(line);
        output.push(b'\n');
    }

    let (fd, name) = match output_path {
        Some(path) => {
            let fd = raw::raw_open(c_path(path).as_ptr(), O_WRONLY | O_CREAT | O_TRUNC, 0o666);
            if fd < 0 {
                write_error("sort", path, fd);
                raw::raw_exit(2);
            }
            (fd as i32, path)
        }
        None => (1, "standard output"),
    };
    if let Err(errno) = write_all(fd, &output) {
        write_error("sort", name, errno);
        raw::raw_exit(2);
    }
    raw::raw_exit(0)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(2)
}
