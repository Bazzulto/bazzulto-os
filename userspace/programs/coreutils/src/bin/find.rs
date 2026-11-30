// POSIX — find
//
// find [path...] [expression]
//   Tests:   -name pattern  -type f|d|l|p|s  -size [+|-]n[ckMG]  -newer file
//            -mtime [+|-]n  -mmin [+|-]n  -user name  -group name
//            -perm [-|/]mode (octal or symbolic; exact, all bits, any bit)
//   Options: -maxdepth n  -mindepth n  -depth
//   Actions: -print (default)  -print0  -prune  -exec command {} ;
//            -exec command {} +  -delete
//   Operators, by decreasing precedence: ( expression )  ! expression (or -not)
//            expression [-a] expression  expression -o expression
// Symbolic links are never followed.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::raw;
use coreutils::{apply_mode, args, base_name, c_path, directory_entries, file_status, join_path, run_command, write_bytes_stdout, write_error, write_stderr, write_stdout};
use coreutils::{FileStatus, IdentityDatabase, MAXIMUM_EXEC_ARGUMENTS};
use coreutils::{FILE_TYPE_DIRECTORY, FILE_TYPE_FIFO, FILE_TYPE_REGULAR, FILE_TYPE_SOCKET, FILE_TYPE_SYMLINK};

#[path = "../find_glob.rs"]
mod find_glob;

const CLOCK_REALTIME: i32 = 0;
const SECONDS_PER_DAY: u64 = 86400;
const SECONDS_PER_MINUTE: u64 = 60;

#[derive(Clone, Copy)]
enum Comparison {
    Less,
    Equal,
    Greater,
}

impl Comparison {
    /// Split "[+|-]n" into the comparison and the number text.
    fn parse(text: &str) -> (Comparison, &str) {
        match text.as_bytes().first() {
            Some(b'+') => (Comparison::Greater, &text[1..]),
            Some(b'-') => (Comparison::Less, &text[1..]),
            _ => (Comparison::Equal, text),
        }
    }

    fn holds(self, value: u64, reference: u64) -> bool {
        match self {
            Comparison::Less => value < reference,
            Comparison::Equal => value == reference,
            Comparison::Greater => value > reference,
        }
    }
}

enum Expression {
    True,
    And(Box<Expression>, Box<Expression>),
    Or(Box<Expression>, Box<Expression>),
    Not(Box<Expression>),
    Name(String),
    Type(u32),
    /// Comparison, count, unit size in bytes.
    Size(Comparison, u64, u64),
    NewerThan(u64),
    /// Comparison, count, seconds per unit.
    ModifiedAgo(Comparison, u64, u64),
    User(u32),
    Group(u32),
    Permissions(PermissionMatch, u32),
    Print,
    PrintNull,
    Prune,
    Delete,
    Execute(Vec<String>),
    /// Index into `State::batches`.
    ExecuteBatch(usize),
}

#[derive(Clone, Copy)]
enum PermissionMatch {
    Exact,
    AllOf,
    AnyOf,
}

struct Batch {
    command: Vec<String>,
    paths: Vec<String>,
}

struct State {
    minimum_depth: usize,
    maximum_depth: Option<usize>,
    depth_first: bool,
    has_action: bool,
    batches: Vec<Batch>,
    now: u64,
    /// Set by -prune for the file being evaluated.
    pruned: bool,
    exit_code: i32,
}

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();

    let expression_start = arguments[1..]
        .iter()
        .position(|argument| argument.starts_with('-') || argument == "!" || argument == "(")
        .map_or(arguments.len(), |position| position + 1);
    let mut paths: Vec<&str> = arguments[1..expression_start].iter().map(|path| path.as_str()).collect();
    if paths.is_empty() {
        paths.push(".");
    }

    let mut clock = [0u64; 2];
    raw::raw_clock_gettime(CLOCK_REALTIME, clock.as_mut_ptr());
    let mut state = State {
        minimum_depth: 0,
        maximum_depth: None,
        depth_first: false,
        has_action: false,
        batches: Vec::new(),
        now: clock[0],
        pruned: false,
        exit_code: 0,
    };

    let mut parser = Parser { tokens: &arguments[expression_start..], position: 0, identities: IdentityDatabase::load() };
    let mut expression = if parser.tokens.is_empty() { Expression::True } else { parser.parse_or(&mut state) };
    if parser.position < parser.tokens.len() {
        fail(&format!("unexpected '{}'", parser.tokens[parser.position]));
    }
    if !state.has_action {
        expression = Expression::And(Box::new(expression), Box::new(Expression::Print));
    }

    for path in paths {
        visit(&mut state, &expression, path, 0);
    }
    for index in 0..state.batches.len() {
        flush_batch(&mut state, index);
    }
    raw::raw_exit(state.exit_code)
}

fn fail(message: &str) -> ! {
    write_stderr(&format!("find: {}\n", message));
    raw::raw_exit(1)
}

// ---------------------------------------------------------------------------
// Expression parser:  or := and { -o and }   and := not { [-a] not }
//                     not := (! | -not) not | primary   primary := ( or ) | test
// ---------------------------------------------------------------------------

struct Parser<'a> {
    tokens: &'a [String],
    position: usize,
    identities: IdentityDatabase,
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&'a str> {
        self.tokens.get(self.position).map(|token| token.as_str())
    }

    fn argument(&mut self, primary: &str) -> &'a str {
        let value = self.peek().unwrap_or_else(|| fail(&format!("missing argument to '{}'", primary)));
        self.position += 1;
        value
    }

    fn number(&mut self, primary: &str, text: &str) -> u64 {
        text.parse::<u64>().unwrap_or_else(|_| fail(&format!("invalid argument '{}' to '{}'", text, primary)))
    }

    fn parse_or(&mut self, state: &mut State) -> Expression {
        let mut left = self.parse_and(state);
        while self.peek() == Some("-o") {
            self.position += 1;
            left = Expression::Or(Box::new(left), Box::new(self.parse_and(state)));
        }
        left
    }

    fn parse_and(&mut self, state: &mut State) -> Expression {
        let mut left = self.parse_not(state);
        while let Some(token) = self.peek() {
            if token == "-o" || token == ")" {
                break;
            }
            if token == "-a" {
                self.position += 1;
            }
            left = Expression::And(Box::new(left), Box::new(self.parse_not(state)));
        }
        left
    }

    fn parse_not(&mut self, state: &mut State) -> Expression {
        if matches!(self.peek(), Some("!") | Some("-not")) {
            self.position += 1;
            return Expression::Not(Box::new(self.parse_not(state)));
        }
        self.parse_primary(state)
    }

    fn parse_primary(&mut self, state: &mut State) -> Expression {
        let primary = self.peek().unwrap_or_else(|| fail("expression expected"));
        self.position += 1;
        match primary {
            "(" => {
                let inner = self.parse_or(state);
                if self.peek() != Some(")") {
                    fail("missing ')'");
                }
                self.position += 1;
                inner
            }
            "-depth" => {
                state.depth_first = true;
                Expression::True
            }
            "-name" => Expression::Name(String::from(self.argument(primary))),
            "-type" => Expression::Type(match self.argument(primary) {
                "f" => FILE_TYPE_REGULAR,
                "d" => FILE_TYPE_DIRECTORY,
                "l" => FILE_TYPE_SYMLINK,
                "p" => FILE_TYPE_FIFO,
                "s" => FILE_TYPE_SOCKET,
                other => fail(&format!("unknown argument to -type: {}", other)),
            }),
            "-maxdepth" => {
                let value = self.argument(primary);
                state.maximum_depth = Some(self.number(primary, value) as usize);
                Expression::True
            }
            "-mindepth" => {
                let value = self.argument(primary);
                state.minimum_depth = self.number(primary, value) as usize;
                Expression::True
            }
            "-size" => {
                let (comparison, text) = Comparison::parse(self.argument(primary));
                // Without a suffix the unit is the 512-byte block.
                let (digits, unit) = match text.as_bytes().last() {
                    Some(b'c') => (&text[..text.len() - 1], 1),
                    Some(b'k') => (&text[..text.len() - 1], 1 << 10),
                    Some(b'M') => (&text[..text.len() - 1], 1 << 20),
                    Some(b'G') => (&text[..text.len() - 1], 1 << 30),
                    _ => (text, 512),
                };
                Expression::Size(comparison, self.number(primary, digits), unit)
            }
            "-newer" => {
                let reference = self.argument(primary);
                match file_status(reference) {
                    Ok(status) => Expression::NewerThan(status.modify_time),
                    Err(errno) => {
                        write_error("find", reference, errno);
                        raw::raw_exit(1)
                    }
                }
            }
            "-mtime" | "-mmin" => {
                let (comparison, text) = Comparison::parse(self.argument(primary));
                let unit = if primary == "-mtime" { SECONDS_PER_DAY } else { SECONDS_PER_MINUTE };
                Expression::ModifiedAgo(comparison, self.number(primary, text), unit)
            }
            "-user" => {
                let name = self.argument(primary);
                Expression::User(self.identities.user_id(name).unwrap_or_else(|| fail(&format!("'{}' is not the name of a known user", name))))
            }
            "-group" => {
                let name = self.argument(primary);
                Expression::Group(self.identities.group_id(name).unwrap_or_else(|| fail(&format!("'{}' is not the name of a known group", name))))
            }
            "-perm" => {
                let text = self.argument(primary);
                let (kind, mode) = match text.as_bytes().first() {
                    Some(b'-') => (PermissionMatch::AllOf, &text[1..]),
                    Some(b'/') => (PermissionMatch::AnyOf, &text[1..]),
                    _ => (PermissionMatch::Exact, text),
                };
                // A symbolic mode is applied to no bits, ignoring the umask.
                let mode = apply_mode(mode, 0, false, 0).unwrap_or_else(|| fail(&format!("invalid mode '{}'", text)));
                Expression::Permissions(kind, mode)
            }
            "-print" | "-print0" => {
                state.has_action = true;
                if primary == "-print" { Expression::Print } else { Expression::PrintNull }
            }
            "-prune" => Expression::Prune,
            "-delete" => {
                state.has_action = true;
                // Children must go before their directory.
                state.depth_first = true;
                Expression::Delete
            }
            "-exec" => {
                state.has_action = true;
                let mut command: Vec<String> = Vec::new();
                loop {
                    let token = self.argument(primary);
                    if token == ";" {
                        break;
                    }
                    if token == "+" && command.last().map_or(false, |last| last == "{}") {
                        command.pop();
                        state.batches.push(Batch { command, paths: Vec::new() });
                        return Expression::ExecuteBatch(state.batches.len() - 1);
                    }
                    command.push(String::from(token));
                }
                if command.is_empty() {
                    fail("missing command for -exec");
                }
                Expression::Execute(command)
            }
            other => fail(&format!("unknown predicate '{}'", other)),
        }
    }
}

// ---------------------------------------------------------------------------
// Tree walk and evaluation
// ---------------------------------------------------------------------------

fn visit(state: &mut State, expression: &Expression, path: &str, depth: usize) {
    let status = match file_status(path) {
        Ok(status) => status,
        Err(errno) => {
            write_error("find", path, errno);
            state.exit_code = 1;
            return;
        }
    };
    let in_range = depth >= state.minimum_depth;
    state.pruned = false;
    if in_range && !state.depth_first {
        evaluate(state, expression, path, &status);
    }
    // -prune has no effect in depth-first order, as in GNU find.
    let pruned = state.pruned && !state.depth_first;
    if status.is_directory() && !pruned && state.maximum_depth.map_or(true, |maximum| depth < maximum) {
        match directory_entries(path) {
            Ok(names) => {
                for name in names {
                    visit(state, expression, &join_path(path, &name), depth + 1);
                }
            }
            Err(errno) => {
                write_error("find", path, errno);
                state.exit_code = 1;
            }
        }
    }
    if in_range && state.depth_first {
        evaluate(state, expression, path, &status);
    }
}

fn evaluate(state: &mut State, expression: &Expression, path: &str, status: &FileStatus) -> bool {
    match expression {
        Expression::True => true,
        Expression::And(left, right) => evaluate(state, left, path, status) && evaluate(state, right, path, status),
        Expression::Or(left, right) => evaluate(state, left, path, status) || evaluate(state, right, path, status),
        Expression::Not(inner) => !evaluate(state, inner, path, status),
        Expression::Name(pattern) => {
            find_glob::glob_match(pattern.as_bytes(), base_name(path).as_bytes())
        }
        Expression::Type(file_type) => status.file_type() == *file_type,
        Expression::Size(comparison, count, unit) => comparison.holds((status.size + unit - 1) / unit, *count),
        Expression::NewerThan(reference) => status.modify_time > *reference,
        Expression::ModifiedAgo(comparison, count, unit) => {
            comparison.holds(state.now.saturating_sub(status.modify_time) / unit, *count)
        }
        Expression::User(user_id) => status.user_id == *user_id,
        Expression::Group(group_id) => status.group_id == *group_id,
        Expression::Permissions(kind, mode) => match kind {
            PermissionMatch::Exact => status.permissions() == *mode,
            PermissionMatch::AllOf => status.permissions() & mode == *mode,
            // GNU find: "/000" matches every file.
            PermissionMatch::AnyOf => *mode == 0 || status.permissions() & mode != 0,
        },
        Expression::Print => {
            write_stdout(&format!("{}\n", path));
            true
        }
        Expression::PrintNull => {
            write_stdout(path);
            write_bytes_stdout(b"\0");
            true
        }
        Expression::Prune => {
            state.pruned = true;
            true
        }
        Expression::Delete => {
            let result = if status.is_directory() {
                raw::raw_rmdir(c_path(path).as_ptr())
            } else {
                raw::raw_unlink(c_path(path).as_ptr())
            };
            if result < 0 {
                write_error("find", path, result);
                state.exit_code = 1;
            }
            result >= 0
        }
        Expression::Execute(command) => {
            let command_line: Vec<String> = command.iter().map(|argument| argument.replace("{}", path)).collect();
            run(state, &command_line) == 0
        }
        Expression::ExecuteBatch(index) => {
            state.batches[*index].paths.push(String::from(path));
            if state.batches[*index].command.len() + state.batches[*index].paths.len() >= MAXIMUM_EXEC_ARGUMENTS {
                flush_batch(state, *index);
            }
            true
        }
    }
}

fn run(state: &mut State, command_line: &[String]) -> i32 {
    let exit_code = run_command(command_line);
    if exit_code == 126 || exit_code == 127 {
        write_stderr(&format!("find: '{}': cannot run command\n", command_line[0]));
        state.exit_code = 1;
    }
    exit_code
}

fn flush_batch(state: &mut State, index: usize) {
    if state.batches[index].paths.is_empty() {
        return;
    }
    let mut command_line = state.batches[index].command.clone();
    command_line.append(&mut state.batches[index].paths);
    // POSIX: a failing "-exec ... +" command makes find exit non-zero.
    if run(state, &command_line) != 0 {
        state.exit_code = 1;
    }
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
