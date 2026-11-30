// POSIX — sed
//
// sed [-n] [-i[suffix]] [-e script]... [-f script-file]... [script] [file...]
//
// Commands, each with an optional address or address range:
//   s/regex/replacement/flags   flags: g, i, p, N (replace the Nth match)
//   d   D   p   P   q   n   N   a\text   i\text   y/source/destination/
//   h   H   g   G   x   (hold space)   { commands }
// Addresses: N (line number), $ (last line), /regex/, and first,last ranges;
// "!" after the address selects the other lines.
// Regular expressions are POSIX basic regular expressions.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use alloc::vec::Vec;
use bazzulto_system::raw;
use coreutils::regex::{Captures, Regex};
use coreutils::{args, c_path, die, read_file, read_input, write_all, write_error, write_stderr};

const USAGE: &str = "usage: sed [-n] [-i[suffix]] [-e script] [-f script-file] [script] [file...]";

fn fail(message: &str) -> ! {
    write_stderr(&format!("sed: {}\n", message));
    raw::raw_exit(1)
}

fn compile(pattern: &[u8], ignore_case: bool) -> Regex {
    Regex::compile(pattern, ignore_case).unwrap_or_else(|message| fail(message))
}

// ---------------------------------------------------------------------------
// Script
// ---------------------------------------------------------------------------

enum Address {
    Line(usize),
    LastLine,
    Pattern(Regex),
}

impl Address {
    fn matches(&self, line_number: usize, is_last_line: bool, text: &[u8]) -> bool {
        match self {
            Address::Line(number) => line_number == *number,
            Address::LastLine => is_last_line,
            Address::Pattern(regex) => regex.find_at(text, 0).is_some(),
        }
    }
}

enum Action {
    Substitute { regex: Regex, replacement: Vec<u8>, global: bool, occurrence: usize, print: bool },
    Delete,
    /// D: delete up to the first newline and restart without reading input.
    DeleteFirstLine,
    Print,
    PrintFirstLine,
    Quit,
    Next,
    AppendNext,
    Hold,
    HoldAppend,
    Get,
    GetAppend,
    Exchange,
    /// The index just past the matching BlockEnd.
    BlockStart(usize),
    BlockEnd,
    Append(Vec<u8>),
    Insert(Vec<u8>),
    /// Byte translation table.
    Transliterate([u8; 256]),
}

struct Command {
    first: Option<Address>,
    last: Option<Address>,
    negated: bool,
    inside_range: bool,
    action: Action,
}

impl Command {
    fn selects(&mut self, line_number: usize, is_last_line: bool, text: &[u8]) -> bool {
        let (first, last) = match (&self.first, &self.last) {
            (None, _) => return true,
            (Some(first), None) => return first.matches(line_number, is_last_line, text),
            (Some(first), Some(last)) => (first, last),
        };
        if self.inside_range {
            let range_ends = match last {
                Address::Line(number) => line_number >= *number,
                other => other.matches(line_number, is_last_line, text),
            };
            self.inside_range = !range_ends;
            return true;
        }
        if !first.matches(line_number, is_last_line, text) {
            return false;
        }
        // A numeric end at or before the first line selects that line only.
        self.inside_range = !matches!(last, Address::Line(number) if *number <= line_number);
        true
    }
}

struct ScriptParser<'a> {
    script: &'a [u8],
    position: usize,
}

impl<'a> ScriptParser<'a> {
    fn peek(&self) -> Option<u8> {
        self.script.get(self.position).copied()
    }

    fn skip_blanks(&mut self) {
        while matches!(self.peek(), Some(b' ') | Some(b'\t')) {
            self.position += 1;
        }
    }

    /// Read up to the next unescaped `delimiter`. "\delimiter" becomes the
    /// delimiter itself; other escapes are kept for the regex or replacement.
    fn delimited(&mut self, delimiter: u8) -> Vec<u8> {
        let mut text: Vec<u8> = Vec::new();
        loop {
            let byte = self.peek().unwrap_or_else(|| fail("unterminated command in script"));
            self.position += 1;
            if byte == delimiter {
                return text;
            }
            if byte == b'\\' {
                let escaped = self.peek().unwrap_or_else(|| fail("unterminated command in script"));
                self.position += 1;
                if escaped != delimiter {
                    text.push(b'\\');
                }
                text.push(escaped);
            } else {
                text.push(byte);
            }
        }
    }

    fn address(&mut self) -> Option<Address> {
        match self.peek()? {
            b'$' => {
                self.position += 1;
                Some(Address::LastLine)
            }
            b'/' => {
                self.position += 1;
                Some(Address::Pattern(compile(&self.delimited(b'/'), false)))
            }
            byte if byte.is_ascii_digit() => {
                let mut number = 0usize;
                while let Some(digit) = self.peek().filter(|byte| byte.is_ascii_digit()) {
                    number = number.saturating_mul(10).saturating_add((digit - b'0') as usize);
                    self.position += 1;
                }
                Some(Address::Line(number))
            }
            _ => None,
        }
    }

    /// Text argument of a, i: "a\" newline "text", or the one-line "a text".
    fn text_argument(&mut self) -> Vec<u8> {
        self.skip_blanks();
        if self.peek() == Some(b'\\') {
            self.position += 1;
            if self.peek() == Some(b'\n') {
                self.position += 1;
            }
        }
        let mut text: Vec<u8> = Vec::new();
        while let Some(byte) = self.peek() {
            self.position += 1;
            match byte {
                b'\n' => break,
                // A backslash keeps the next character, including a newline.
                b'\\' if self.peek().is_some() => {
                    text.push(self.script[self.position]);
                    self.position += 1;
                }
                _ => text.push(byte),
            }
        }
        text.push(b'\n');
        text
    }

    fn parse(&mut self) -> Vec<Command> {
        let mut commands: Vec<Command> = Vec::new();
        let mut open_blocks: Vec<usize> = Vec::new();
        loop {
            while matches!(self.peek(), Some(b' ') | Some(b'\t') | Some(b'\n') | Some(b';')) {
                self.position += 1;
            }
            if self.peek() == Some(b'#') {
                while !matches!(self.peek(), Some(b'\n') | None) {
                    self.position += 1;
                }
                continue;
            }
            if self.peek().is_none() {
                if !open_blocks.is_empty() {
                    fail("unmatched '{'");
                }
                return commands;
            }
            let first = self.address();
            let last = if first.is_some() && self.peek() == Some(b',') {
                self.position += 1;
                Some(self.address().unwrap_or_else(|| fail("missing address after ','")))
            } else {
                None
            };
            self.skip_blanks();
            let negated = self.peek() == Some(b'!');
            if negated {
                self.position += 1;
                self.skip_blanks();
            }
            let name = self.peek().unwrap_or_else(|| fail("missing command"));
            self.position += 1;
            let action = match name {
                b's' => self.substitute(),
                b'y' => self.transliterate(),
                b'd' => Action::Delete,
                b'D' => Action::DeleteFirstLine,
                b'p' => Action::Print,
                b'P' => Action::PrintFirstLine,
                b'q' => Action::Quit,
                b'n' => Action::Next,
                b'N' => Action::AppendNext,
                b'h' => Action::Hold,
                b'H' => Action::HoldAppend,
                b'g' => Action::Get,
                b'G' => Action::GetAppend,
                b'x' => Action::Exchange,
                b'{' => {
                    open_blocks.push(commands.len());
                    Action::BlockStart(0)
                }
                b'}' => {
                    if first.is_some() || negated {
                        fail("'}' does not take an address");
                    }
                    let start = open_blocks.pop().unwrap_or_else(|| fail("unexpected '}'"));
                    commands[start].action = Action::BlockStart(commands.len() + 1);
                    Action::BlockEnd
                }
                b'a' => Action::Append(self.text_argument()),
                b'i' => Action::Insert(self.text_argument()),
                other => fail(&format!("unknown command: '{}'", other as char)),
            };
            commands.push(Command { first, last, negated, inside_range: false, action });
        }
    }

    fn substitute(&mut self) -> Action {
        let delimiter = self.peek().unwrap_or_else(|| fail("unterminated 's' command"));
        self.position += 1;
        let pattern = self.delimited(delimiter);
        let replacement = self.delimited(delimiter);
        let (mut global, mut ignore_case, mut print, mut occurrence) = (false, false, false, 1usize);
        loop {
            match self.peek() {
                Some(b'g') => global = true,
                Some(b'i') | Some(b'I') => ignore_case = true,
                Some(b'p') => print = true,
                Some(digit) if digit.is_ascii_digit() && digit != b'0' => occurrence = (digit - b'0') as usize,
                None | Some(b';') | Some(b'\n') | Some(b' ') | Some(b'}') => break,
                Some(other) => fail(&format!("unknown option to 's': '{}'", other as char)),
            }
            self.position += 1;
        }
        Action::Substitute { regex: compile(&pattern, ignore_case), replacement, global, occurrence, print }
    }

    fn transliterate(&mut self) -> Action {
        let delimiter = self.peek().unwrap_or_else(|| fail("unterminated 'y' command"));
        self.position += 1;
        let source = unescape(&self.delimited(delimiter));
        let destination = unescape(&self.delimited(delimiter));
        if source.len() != destination.len() {
            fail("strings for 'y' command are different lengths");
        }
        let mut table = [0u8; 256];
        for (index, entry) in table.iter_mut().enumerate() {
            *entry = index as u8;
        }
        for (from, to) in source.iter().zip(destination.iter()) {
            table[*from as usize] = *to;
        }
        Action::Transliterate(table)
    }
}

/// Resolve "\n" and "\x" (any other character stands for itself).
fn unescape(text: &[u8]) -> Vec<u8> {
    let mut result: Vec<u8> = Vec::new();
    let mut bytes = text.iter();
    while let Some(&byte) = bytes.next() {
        if byte == b'\\' {
            match bytes.next() {
                Some(b'n') => result.push(b'\n'),
                Some(&escaped) => result.push(escaped),
                None => result.push(b'\\'),
            }
        } else {
            result.push(byte);
        }
    }
    result
}

// ---------------------------------------------------------------------------
// Execution
// ---------------------------------------------------------------------------

/// Apply an `s` command. None when nothing was replaced.
fn substitute(regex: &Regex, replacement: &[u8], global: bool, occurrence: usize, text: &[u8]) -> Option<Vec<u8>> {
    let mut result: Vec<u8> = Vec::new();
    let mut position = 0;
    let mut match_count = 0;
    let mut changed = false;
    let mut previous_match_end: Option<usize> = None;
    while position <= text.len() {
        let captures = match regex.find_at(text, position) {
            Some(captures) => captures,
            None => break,
        };
        let (start, end) = captures[0].unwrap_or((position, position));
        result.extend_from_slice(&text[position..start]);
        if start == end && previous_match_end == Some(start) {
            // An empty match right after the previous match does not count.
            if start < text.len() {
                result.push(text[start]);
            }
            position = start + 1;
            continue;
        }
        previous_match_end = Some(end);
        match_count += 1;
        let replace_this = match_count >= occurrence;
        if replace_this {
            expand_replacement(replacement, text, &captures, &mut result);
            changed = true;
        } else {
            result.extend_from_slice(&text[start..end]);
        }
        position = end;
        if end == start {
            // An empty match must not be found again at the same place.
            if start < text.len() {
                result.push(text[start]);
            }
            position += 1;
        }
        if replace_this && !global {
            break;
        }
    }
    if position < text.len() {
        result.extend_from_slice(&text[position..]);
    }
    changed.then_some(result)
}

fn expand_replacement(replacement: &[u8], text: &[u8], captures: &Captures, result: &mut Vec<u8>) {
    let push_capture = |index: usize, result: &mut Vec<u8>| {
        if let Some((start, end)) = captures[index] {
            result.extend_from_slice(&text[start..end]);
        }
    };
    let mut bytes = replacement.iter();
    while let Some(&byte) = bytes.next() {
        match byte {
            b'&' => push_capture(0, result),
            b'\\' => match bytes.next() {
                Some(&digit) if digit.is_ascii_digit() => push_capture((digit - b'0') as usize, result),
                Some(b'n') => result.push(b'\n'),
                Some(&escaped) => result.push(escaped),
                None => result.push(b'\\'),
            },
            _ => result.push(byte),
        }
    }
}

struct Editor {
    commands: Vec<Command>,
    quiet: bool,
    line_number: usize,
    quit: bool,
    hold_space: Vec<u8>,
}

fn push_line(output: &mut Vec<u8>, line: &[u8]) {
    output.extend_from_slice(line);
    output.push(b'\n');
}

impl Editor {
    /// Run the script over `input`, appending the result to `output`.
    fn run(&mut self, input: &[u8], output: &mut Vec<u8>) {
        let mut lines: Vec<&[u8]> = input.split(|&byte| byte == b'\n').collect();
        if lines.last().map_or(false, |line| line.is_empty()) {
            lines.pop();
        }
        let mut next_line = 0;
        let mut pattern_space: Vec<u8> = Vec::new();
        // D restarts the cycle with what is left of the pattern space.
        let mut keep_pattern_space = false;
        while !self.quit {
            if !keep_pattern_space {
                let Some(line) = lines.get(next_line) else { return };
                pattern_space = line.to_vec();
                next_line += 1;
                self.line_number += 1;
            }
            keep_pattern_space = false;
            let mut appended: Vec<u8> = Vec::new();
            let mut autoprint = !self.quiet;
            let mut pc = 0;
            while pc < self.commands.len() {
                let is_last_line = next_line == lines.len();
                let command = &mut self.commands[pc];
                pc += 1;
                if command.selects(self.line_number, is_last_line, &pattern_space) == command.negated {
                    if let Action::BlockStart(end) = command.action {
                        pc = end;
                    }
                    continue;
                }
                match &command.action {
                    Action::Substitute { regex, replacement, global, occurrence, print } => {
                        if let Some(replaced) = substitute(regex, replacement, *global, *occurrence, &pattern_space) {
                            pattern_space = replaced;
                            if *print {
                                push_line(output, &pattern_space);
                            }
                        }
                    }
                    Action::Delete => {
                        autoprint = false;
                        break;
                    }
                    Action::DeleteFirstLine => {
                        autoprint = false;
                        if let Some(newline) = pattern_space.iter().position(|&byte| byte == b'\n') {
                            pattern_space.drain(..=newline);
                            keep_pattern_space = true;
                        }
                        break;
                    }
                    Action::Print => push_line(output, &pattern_space),
                    Action::PrintFirstLine => {
                        let end = pattern_space.iter().position(|&byte| byte == b'\n').unwrap_or(pattern_space.len());
                        push_line(output, &pattern_space[..end]);
                    }
                    Action::Quit => {
                        self.quit = true;
                        break;
                    }
                    // Without a next line, n and N end the script like GNU sed: the pattern space is printed.
                    Action::Next | Action::AppendNext => {
                        let Some(line) = lines.get(next_line) else {
                            self.quit = true;
                            break;
                        };
                        if matches!(command.action, Action::Next) {
                            if !self.quiet {
                                push_line(output, &pattern_space);
                            }
                            pattern_space.clear();
                        } else {
                            pattern_space.push(b'\n');
                        }
                        output.append(&mut appended);
                        pattern_space.extend_from_slice(line);
                        next_line += 1;
                        self.line_number += 1;
                    }
                    Action::Hold => self.hold_space.clone_from(&pattern_space),
                    Action::HoldAppend => {
                        self.hold_space.push(b'\n');
                        self.hold_space.extend_from_slice(&pattern_space);
                    }
                    Action::Get => pattern_space.clone_from(&self.hold_space),
                    Action::GetAppend => {
                        pattern_space.push(b'\n');
                        pattern_space.extend_from_slice(&self.hold_space);
                    }
                    Action::Exchange => core::mem::swap(&mut pattern_space, &mut self.hold_space),
                    Action::Append(text) => appended.extend_from_slice(text),
                    Action::Insert(text) => output.extend_from_slice(text),
                    Action::Transliterate(table) => {
                        for byte in pattern_space.iter_mut() {
                            *byte = table[*byte as usize];
                        }
                    }
                    Action::BlockStart(_) | Action::BlockEnd => {}
                }
            }
            if autoprint {
                push_line(output, &pattern_space);
            }
            output.extend_from_slice(&appended);
        }
    }
}

fn write_file(path: &str, data: &[u8]) -> Result<(), i64> {
    let fd = raw::raw_creat(c_path(path).as_ptr(), 0o644);
    if fd < 0 {
        return Err(fd);
    }
    let result = write_all(fd as i32, data);
    raw::raw_close(fd as i32);
    result
}

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let mut quiet = false;
    let mut in_place_suffix: Option<&str> = None;
    let mut script: Vec<u8> = Vec::new();
    let mut has_script = false;
    let mut operands: Vec<&str> = Vec::new();

    let mut index = 1;
    while index < arguments.len() {
        let argument = arguments[index].as_str();
        index += 1;
        match argument {
            "-n" => quiet = true,
            "-e" | "-f" => {
                if index == arguments.len() {
                    die(USAGE);
                }
                let value = arguments[index].as_str();
                index += 1;
                if argument == "-e" {
                    script.extend_from_slice(value.as_bytes());
                } else {
                    match read_file(value) {
                        Ok(text) => script.extend_from_slice(&text),
                        Err(errno) => {
                            write_error("sed", value, errno);
                            raw::raw_exit(1);
                        }
                    }
                }
                script.push(b'\n');
                has_script = true;
            }
            _ if argument.starts_with("-i") => in_place_suffix = Some(&argument[2..]),
            _ if argument.len() > 1 && argument.starts_with('-') => die(USAGE),
            _ => operands.push(argument),
        }
    }
    if !has_script {
        if operands.is_empty() {
            die(USAGE);
        }
        script.extend_from_slice(operands.remove(0).as_bytes());
    }
    if in_place_suffix.is_some() && operands.is_empty() {
        fail("-i needs at least one file");
    }

    let commands = ScriptParser { script: &script, position: 0 }.parse();
    let mut editor = Editor { commands, quiet, line_number: 0, quit: false, hold_space: Vec::new() };
    let mut exit_code = 0;
    let mut output: Vec<u8> = Vec::new();

    if operands.is_empty() {
        operands.push("-");
    }
    // Without -i the files are one stream, so n, N and "$" cross file boundaries.
    let mut stream: Vec<u8> = Vec::new();
    for path in &operands {
        let input = match read_input(path) {
            Ok(input) => input,
            Err(errno) => {
                write_error("sed", path, errno);
                exit_code = 1;
                continue;
            }
        };
        match in_place_suffix {
            Some(suffix) => {
                // Each file is edited on its own: line numbers restart.
                editor.line_number = 0;
                editor.quit = false;
                let mut edited: Vec<u8> = Vec::new();
                editor.run(&input, &mut edited);
                let backup = if suffix.is_empty() { Ok(()) } else { write_file(&format!("{}{}", path, suffix), &input) };
                if let Err(errno) = backup.and_then(|_| write_file(path, &edited)) {
                    write_error("sed", path, errno);
                    exit_code = 1;
                }
            }
            None => {
                stream.extend_from_slice(&input);
                if stream.last().map_or(false, |&byte| byte != b'\n') {
                    stream.push(b'\n');
                }
            }
        }
    }
    if in_place_suffix.is_none() {
        editor.run(&stream, &mut output);
    }
    if write_all(1, &output).is_err() {
        exit_code = 1;
    }
    raw::raw_exit(exit_code)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
