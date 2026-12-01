// sh — POSIX.1-2024 shell for Bazzulto OS
//
// Spec: https://pubs.opengroup.org/onlinepubs/9799919799.2024edition/utilities/sh.html
//
// Architecture:
//   lexer.rs    — §2.3 Token Recognition, §2.2 Quoting
//   parser.rs   — §2.9 Shell Commands (SimpleCommand, Pipeline, CompoundList)
//   executor.rs — §2.9.1.4 Command Search and Execution, §2.7 Redirection,
//                 §2.9.2 Pipelines, §2.9.3 Lists, §2.9.4 Compound Commands
//   builtins.rs — §2.14 Special Built-In Utilities, §2.15 Regular Built-Ins
//   vars.rs     — §2.5 Parameters and Variables (VarStore, special params)
//   printf.rs, test_expression.rs — logic of the `printf` and `test` built-ins
//   traps.rs    — §2.14 trap table rules (listing, subshell reset)
//   line_layout.rs — where the edited line sits on screen, across wraps

#![no_std]
#![no_main]

extern crate alloc;

mod builtins;
pub(crate) mod expand;
pub(crate) mod executor;
mod lexer;
mod line_layout;
mod parser;
mod printf;
mod test_expression;
mod traps;
pub(crate) mod vars;

use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use bazzulto_system::name_bytes::{decode_name_bytes, encode_name_text};
use bazzulto_system::raw;
use vars::VarStore;

// ---------------------------------------------------------------------------
// I/O helpers — used across modules via pub(crate)
// ---------------------------------------------------------------------------

pub(crate) fn write_fd(fd: i32, s: &str) {
    let bytes = encode_name_text(s);
    raw::raw_write(fd, bytes.as_ptr(), bytes.len());
}

pub(crate) fn write_out(s: &str) {
    write_fd(1, s);
}

pub(crate) fn write_err(s: &str) {
    write_fd(2, s);
}

/// An expansion error (§2.8.1: `${x:?}`, `set -u`, division by zero): a
/// non-interactive shell exits with status 1, through `exit_shell` so that
/// its EXIT trap runs; the interactive one marks the command as failed and
/// keeps running. The host tests replace this function with a panic.
pub(crate) fn expansion_error(state: &mut ShellState) {
    if !state.is_interactive {
        exit_shell(state, 1);
    }
    state.expansion_failed = true;
}

/// Exit the shell, running the `trap ... EXIT` action first. Every way a
/// shell or subshell ends goes through here (`exit`, end of input, `set -e`,
/// an expansion error, the end of a subshell), except death by a signal.
pub(crate) fn exit_shell(state: &mut ShellState, code: i32) -> ! {
    if let Some(position) = state.traps.iter().position(|(signal, _)| *signal == 0) {
        let (_, action) = state.traps.remove(position);
        state.last_exit_status = code;
        builtins::try_builtin(&[String::from("eval"), action], state);
    }
    raw::raw_exit(code)
}

/// Longest path the kernel accepts, NUL included (POSIX PATH_MAX, as Linux).
pub(crate) const PATH_MAX: usize = 4096;

/// `path` as a NUL-terminated byte string for the raw system calls.
pub(crate) fn c_path(path: &str) -> Vec<u8> {
    let mut bytes = encode_name_text(path);
    bytes.push(0);
    bytes
}

/// Names in the directory `path` without `.` and `..`, or `None` if it is
/// not a readable directory. Pathname expansion and completion read
/// directories only through this function (the host tests replace it).
pub(crate) fn list_directory(path: &str) -> Option<Vec<String>> {
    let trimmed = path.trim_end_matches('/');
    let fd = raw::raw_open(c_path(if trimmed.is_empty() { "/" } else { trimmed }).as_ptr(), 0, 0) as i32;
    if fd < 0 { return None; }

    // Record layout written by the kernel's sys_getdents64: d_reclen is a
    // u16 at offset 16 and the NUL-terminated name starts at offset 19.
    const RECORD_LENGTH_OFFSET: usize = 16;
    const NAME_OFFSET: usize = 19;
    let mut names: Vec<String> = Vec::new();
    let mut buffer = [0u8; 2048];
    let mut is_directory = false;
    loop {
        let length = raw::raw_getdents64(fd, buffer.as_mut_ptr(), buffer.len());
        if length < 0 { break; }
        is_directory = true;
        if length == 0 { break; }
        let mut offset = 0usize;
        while offset + NAME_OFFSET < length as usize {
            let record_length = u16::from_le_bytes(
                [buffer[offset + RECORD_LENGTH_OFFSET], buffer[offset + RECORD_LENGTH_OFFSET + 1]]) as usize;
            if record_length == 0 { break; }
            let record = &buffer[offset + NAME_OFFSET..offset + record_length];
            let name_length = record.iter().position(|&byte| byte == 0).unwrap_or(record.len());
            let name = decode_name_bytes(&record[..name_length]);
            if name != "." && name != ".." { names.push(name); }
            offset += record_length;
        }
    }
    raw::raw_close(fd);
    if is_directory { Some(names) } else { None }
}

// ---------------------------------------------------------------------------
// Loop control signal (§2.14 break / continue)
// ---------------------------------------------------------------------------

/// Signal emitted by `break` and `continue` to unwind the loop executor stack.
pub(crate) enum LoopSignal {
    /// No active loop control signal.
    None,
    /// `break [n]` — exit n enclosing loops.
    Break(usize),
    /// `continue [n]` — skip to next iteration of the n-th enclosing loop.
    Continue(usize),
}

// ---------------------------------------------------------------------------
// Shell state
// ---------------------------------------------------------------------------

/// Top-level shell state: variables, parameters, and runtime values.
///
/// §2.5 Parameters and Variables:
///   - Named variables live in `vars` (VarStore).
///   - Positional parameters ($1..$n) live in `positional_params`.
///   - Special parameters ($?, $$, $!, $0, $#, $@, $*, $-) are computed
///     from the fields of this struct by `vars::expand_special`.
pub(crate) struct ShellState {
    // --- §2.5.2 Special parameters ---

    /// $? — exit status of the most recently executed pipeline.
    pub last_exit_status: i32,

    /// $0 — name of the shell or script (§2.5.2, §sh invocation).
    pub shell_name: String,

    /// $$ — PID of the shell process (§2.5.2).
    pub shell_pid: u32,

    /// $! — PID of the most recent background command (§2.5.2).
    pub last_background_pid: Option<i32>,

    // --- §2.5.1 Positional parameters ---

    /// $1, $2, …, $n — positional parameters.
    pub positional_params: Vec<String>,

    // --- §2.5.3 Shell variables ---

    /// All named shell variables including exported environment variables.
    pub vars: VarStore,

    // --- §2.8.1 Interactive shell flag ---

    /// Whether the shell is interactive (stdin is a terminal, no script file).
    pub is_interactive: bool,

    // --- §2.9.2 Shell option: pipefail ---

    /// If true, the exit status of a pipeline is that of the rightmost
    /// command that returned non-zero, or 0 if all commands succeeded.
    /// Set by `set -o pipefail` (§2.14 set builtin option).
    pub pipefail: bool,

    // --- §2.14 Loop control (break / continue) ---

    /// Number of currently active loop levels (for / while / until).
    /// Used to validate `break n` and `continue n` operands.
    pub loop_depth: usize,

    /// Pending loop control signal set by `break` or `continue`.
    /// Cleared by the loop executor when it handles the signal.
    pub loop_signal: LoopSignal,

    // --- §2.14 Function return ---

    /// Number of currently active function call levels.
    pub function_depth: usize,

    /// Pending return value set by the `return` builtin.
    /// `None` when not in a `return`.
    pub return_signal: Option<i32>,

    // --- §2.14 set option flags ---

    /// -e: exit on error — exit immediately if a pipeline exits non-zero.
    pub option_errexit: bool,

    /// -u: treat unset variables as errors.
    pub option_nounset: bool,

    /// -x: trace — write expanded command to stderr before executing.
    pub option_xtrace: bool,

    /// -n: no-exec — read commands but do not execute them.
    pub option_noexec: bool,

    /// -v: verbose — write input to stderr as it is read.
    pub option_verbose: bool,

    // --- §2.9.5 Shell function definitions ---

    /// Defined shell functions: (name, serialized_body_words).
    /// Body is the serialized words vector from the compound body command.
    pub functions: Vec<(String, Vec<String>)>,

    /// `trap` actions: (signal number, command text); signal 0 is EXIT.
    pub traps: Vec<(i32, String)>,

    /// Background and stopped jobs that have not been reported finished yet.
    pub jobs: Vec<Job>,

    /// Processes that write the rest of a large here-document given to
    /// `exec <<EOF`, not yet reaped (`executor::reap_heredoc_helpers`).
    pub heredoc_helpers: Vec<i32>,

    /// Non-zero while running a command whose failure `set -e` ignores:
    /// a condition of if/while/until, a non-final part of an AND-OR list or
    /// a negated pipeline (§2.8.1 errexit).
    pub errexit_suppressed: usize,

    /// Job control (§2.11): the interactive shell runs every job in its own
    /// process group and hands the terminal to the foreground one. Off in
    /// subshells and in non-interactive shells.
    pub job_control: bool,

    /// Set by a forked child that only runs one external command: the
    /// command replaces the child instead of being forked again, so the job
    /// is the command itself. Taken (cleared) by `execute_command`.
    pub exec_in_place: bool,

    /// An expansion error happened (§2.6.2 `${x:?}`, §2.6.4 division by
    /// zero). A non-interactive shell exits on the spot; the interactive
    /// shell must survive, so the expansion only records it here and the
    /// executor skips the command with status 1. Taken by the executor.
    pub expansion_failed: bool,

    // --- §2.6.3 Command substitution callback ---

    /// Called by the expander for `$(...)` and `` `...` `` substitutions.
    /// Implemented by executor::command_substitution; stored here to break
    /// the expand ↔ executor circular dependency.
    pub command_sub_fn: fn(cmd_text: &str, state: &mut ShellState) -> String,
}

impl ShellState {
    /// Create and fully initialize a ShellState.
    ///
    /// # Safety
    /// `envp` must be a valid null-terminated array of null-terminated strings,
    /// or null.
    pub unsafe fn init(shell_name: &str, envp: *const *const u8) -> Self {
        let mut vars = VarStore::new();

        vars.init_from_envp(envp);

        let shell_pid = raw::raw_getpid().max(0) as u32;

        if !vars.is_set("IFS") {
            let _ = vars.set("IFS", " \t\n");
        }

        if !vars.is_set("PATH") {
            let _ = vars.set("PATH", "/system/bin");
            vars.export("PATH");
        }

        if !vars.is_set("HOME") {
            let _ = vars.set("HOME", "/home/user");
            vars.export("HOME");
        }

        if !vars.is_set("PS1") {
            let _ = vars.set("PS1", "$ ");
        }

        if !vars.is_set("PS2") {
            let _ = vars.set("PS2", "> ");
        }

        if !vars.is_set("PS4") {
            let _ = vars.set("PS4", "+ ");
        }

        {
            let mut buf = alloc::vec![0u8; PATH_MAX];
            let n = raw::raw_getcwd(buf.as_mut_ptr(), buf.len());
            if n > 1 {
                let len = (n as usize).saturating_sub(1);
                if let Ok(path) = core::str::from_utf8(&buf[..len]) {
                    let _ = vars.set("PWD", path);
                    vars.export("PWD");
                }
            }
        }

        {
            let ppid = raw::raw_getppid().max(0) as u32;
            let _ = vars.set("PPID", &vars::format_u32(ppid));
        }

        // §8.3 SHELL — path of the shell itself.
        if !vars.is_set("SHELL") {
            let _ = vars.set("SHELL", shell_name);
            vars.export("SHELL");
        }

        // §8.3 USER / LOGNAME — current username.  Default to "user".
        if !vars.is_set("USER") {
            let _ = vars.set("USER", "user");
            vars.export("USER");
        }
        if !vars.is_set("LOGNAME") {
            // LOGNAME mirrors USER per POSIX §8.3.
            let username = vars.get("USER").unwrap_or("user").to_string();
            let _ = vars.set("LOGNAME", &username);
            vars.export("LOGNAME");
        }

        // §8.3 TERM — terminal type.
        if !vars.is_set("TERM") {
            let _ = vars.set("TERM", "bazzulto");
            vars.export("TERM");
        }

        // §8.3 TMPDIR — temporary directory.
        if !vars.is_set("TMPDIR") {
            let _ = vars.set("TMPDIR", "/tmp");
            vars.export("TMPDIR");
        }

        // §8.2 TZ — timezone.  Default to America/Montevideo.
        if !vars.is_set("TZ") {
            let _ = vars.set("TZ", "America/Montevideo");
            vars.export("TZ");
        }

        // §8.3 OLDPWD — previous working directory.
        // Not meaningful at shell startup; set to empty so the variable exists.
        // cd will populate it on the first directory change.
        if !vars.is_set("OLDPWD") {
            let _ = vars.set("OLDPWD", "");
        }

        ShellState {
            last_exit_status: 0,
            shell_name: shell_name.to_string(),
            shell_pid,
            last_background_pid: None,
            positional_params: Vec::new(),
            vars,
            is_interactive: true,
            pipefail: false,
            loop_depth: 0,
            loop_signal: LoopSignal::None,
            function_depth: 0,
            return_signal: None,
            option_errexit: false,
            option_nounset: false,
            option_xtrace:  false,
            option_noexec:  false,
            option_verbose: false,
            functions: Vec::new(),
            traps: Vec::new(),
            jobs: Vec::new(),
            heredoc_helpers: Vec::new(),
            errexit_suppressed: 0,
            job_control: false,
            exec_in_place: false,
            expansion_failed: false,
            command_sub_fn: executor::command_substitution,
        }
    }

    /// Called in a forked child that keeps running shell code (§2.12).
    ///
    /// Traps: the caught ones go back to the default action and the ignored
    /// ones stay (`traps::reset_for_subshell`).
    ///
    /// Jobs: the parent's jobs are not this process's children, so it can
    /// neither wait for them nor collect their status. They stay in the table
    /// marked `inherited`, so that `jobs`, `jobs -p` and `kill %n` in a
    /// subshell still see them, as bash does: `kill $(jobs -p)` kills the
    /// shell's background jobs. POSIX leaves `jobs` in a subshell unspecified.
    pub fn enter_subshell(&mut self) {
        for signal in traps::reset_for_subshell(&mut self.traps) {
            if signal > 0 {
                set_signal_disposition(signal, SignalDisposition::Default, self.is_interactive);
            }
        }
        // The interactive shell ignores SIGQUIT and SIGTERM itself
        // (`set_signal_disposition`); what it runs gets the default action
        // back, unless a trap ignores them.
        if self.is_interactive {
            for signal in [SIGQUIT, SIGTERM] {
                if !self.traps.iter().any(|(trapped, action)| *trapped == signal && action.is_empty()) {
                    set_signal_disposition(signal, SignalDisposition::Default, false);
                }
            }
        }
        for job in &mut self.jobs { job.inherited = true; }
        self.job_control = false;
    }

    /// `enter_subshell` for a child that is (or runs) a job: the signals the
    /// interactive shell catches or ignores get their default actions back.
    pub fn enter_job(&mut self) {
        if self.job_control {
            for signal in [SIGINT, SIGTSTP, SIGTTIN, SIGTTOU] {
                set_signal_disposition(signal, SignalDisposition::Default, false);
            }
        }
        self.enter_subshell();
    }
}

/// A job: the process that runs it leads its process group, whose ID is `pid`.
pub(crate) struct Job {
    pub id: usize,
    pub pid: i32,
    pub command: String,
    pub stopped: bool,
    /// A job of the parent shell, seen from a subshell (`enter_subshell`):
    /// listed and signalled, never waited for.
    pub inherited: bool,
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);

    let args: Vec<String> = bazzulto_system::args().into_iter().map(|a| a.to_string()).collect();
    let shell_name = args.first().cloned().unwrap_or_else(|| "sh".to_string());

    let mut state = unsafe { ShellState::init(&shell_name, envp) };

    // `sh -c 'commands'` and `sh script [args...]` reuse the eval and dot built-ins.
    let builtin_args: Option<Vec<String>> = match args.get(1).map(|a| a.as_str()) {
        Some("-c") => {
            // POSIX: sh -c commands [name [arguments...]] sets $0 and $1...
            if let Some(name) = args.get(3) {
                state.shell_name = name.clone();
                state.positional_params = args[4..].to_vec();
            }
            args.get(2).map(|commands| alloc::vec!["eval".to_string(), commands.clone()])
        }
        Some(script) => {
            // POSIX sh, command_file operand: a name without a slash is read
            // from the current directory first; PATH is searched (by `.`)
            // only when it is not there. `$0` is the operand.
            state.positional_params = args[2..].to_vec();
            state.shell_name = script.to_string();
            let fd = raw::raw_open(c_path(script).as_ptr(), 0, 0);
            if fd >= 0 { raw::raw_close(fd as i32); }
            let path = if !script.contains('/') && fd >= 0 { alloc::format!("./{}", script) } else { script.to_string() };
            Some(alloc::vec![".".to_string(), path])
        }
        None => None,
    };
    if let Some(builtin_args) = builtin_args {
        state.is_interactive = false;
        let status = builtins::try_builtin(&builtin_args, &mut state).unwrap_or(2);
        exit_shell(&mut state, status);
    }

    shell_main(&mut state);
    let status = state.last_exit_status;
    exit_shell(&mut state, status)
}

// ---------------------------------------------------------------------------
// Main REPL loop
// ---------------------------------------------------------------------------

/// read(2)'s error when a signal handler interrupted it (negated errno).
const EINTR: i64 = -4;

/// Read one full line from fd, without the trailing '\n'; None at the end
/// of the input. For scripts and non-interactive input. One byte at a time,
/// so that the rest of the input stays in the file for the commands the
/// shell runs. A trapped signal that interrupts the read has its action run
/// at once (§2.14: as soon as the shell is between commands), then the read
/// goes on.
pub(crate) fn read_line(fd: i32, state: &mut ShellState) -> Option<String> {
    let mut bytes: Vec<u8> = Vec::new();
    let mut buf = [0u8; 1];
    loop {
        let n = raw::raw_read(fd, buf.as_mut_ptr(), 1);
        if n == EINTR {
            run_pending_traps(state);
            continue;
        }
        if n <= 0 {
            if bytes.is_empty() { return None; }
            break;
        }
        if buf[0] == b'\n' { break; }
        bytes.push(buf[0]);
    }
    Some(decode_name_bytes(&bytes))
}

// ---------------------------------------------------------------------------
// Interactive line editor
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// TTY raw mode control
// ---------------------------------------------------------------------------

/// Termios struct layout — matches the kernel's `Termios` (48 bytes, repr(C)).
#[repr(C)]
#[derive(Clone, Copy)]
struct Termios {
    c_iflag: u32,
    c_oflag: u32,
    c_cflag: u32,
    c_lflag: u32,
    c_cc: [u8; 32],
}

const TERMIOS_ICANON: u32 = 0x0002;
const TERMIOS_ECHO:   u32 = 0x0008;

fn tcgetattr(fd: i32, termios: &mut Termios) -> i64 {
    bazzulto_system::raw::raw_tcgetattr(fd, termios as *mut Termios as *mut u8)
}

fn tcsetattr(fd: i32, termios: &Termios) -> i64 {
    bazzulto_system::raw::raw_tcsetattr(fd, 0, termios as *const Termios as *const u8) // TCSANOW
}

/// Switch fd 0 to raw mode (no echo, no line buffering).
/// Returns the original termios for restoration.
fn tty_enter_raw_mode() -> Termios {
    let mut original = Termios {
        c_iflag: 0, c_oflag: 0, c_cflag: 0, c_lflag: 0, c_cc: [0; 32],
    };
    tcgetattr(0, &mut original);
    let mut raw = original;
    raw.c_lflag &= !(TERMIOS_ICANON | TERMIOS_ECHO);
    tcsetattr(0, &raw);
    original
}

/// Restore the original termios.
fn tty_restore_mode(termios: &Termios) {
    tcsetattr(0, termios);
}

/// Read a byte from stdin (the rest of an escape sequence). Returns None on
/// EOF/error; a signal does not end the sequence.
fn read_byte() -> Option<u8> {
    let mut buf = [0u8; 1];
    loop {
        let n = raw::raw_read(0, buf.as_mut_ptr(), 1);
        if n == EINTR { continue; }
        return if n <= 0 { None } else { Some(buf[0]) };
    }
}

/// Write raw bytes to stderr (the terminal output fd).
fn term_write(bytes: &[u8]) {
    raw::raw_write(2, bytes.as_ptr(), bytes.len());
}

/// Linux include/uapi/asm-generic/ioctls.h; `struct winsize` is u16 rows,
/// columns, x pixels, y pixels.
const TIOCGWINSZ: u64 = 0x5413;

/// The terminal's size as (rows, columns): the grid bzdisplayd published,
/// or 25 by 80, the kernel's default, when the terminal does not say.
fn terminal_size() -> (usize, usize) {
    let mut size = [0u16; 4];
    if raw::raw_ioctl(0, TIOCGWINSZ, size.as_mut_ptr() as u64) == 0 && size[0] > 0 && size[1] > 0 {
        (size[0] as usize, size[1] as usize)
    } else {
        (25, 80)
    }
}

/// The edited line on screen: where the terminal's cursor is, so that the
/// editor can move it anywhere on a line that wraps over several rows
/// (`line_layout.rs`). Positions are cell offsets from the first cell of
/// the prompt; byte `i` of the line is at `prompt_width + i`, and an
/// offset's row of the line is `offset / columns`.
///
/// Invariant: the terminal's cursor is at offset `cursor`, never in a
/// deferred wrap (`show` writes a newline when the text ends at the right
/// margin). Every write of the line goes through `show` or `paint_window`,
/// every move through `move_to`.
struct LineView {
    /// The prompt's cells, to paint it again (`paint_window`).
    prompt: Vec<char>,
    prompt_width: usize,
    rows: usize,
    columns: usize,
    cursor: usize,
    /// The row of the line on the screen's top row, known once the line
    /// has been taller than the screen (`line_layout.rs`, "A line taller
    /// than the screen"); `None` while all of it fits.
    top: Option<usize>,
}

impl LineView {
    /// The view of a line about to be typed after `prompt`, which was just
    /// written at the left margin of a row.
    fn after_prompt(prompt: &str) -> LineView {
        let (rows, columns) = terminal_size();
        let mut view = LineView { prompt: Vec::new(), prompt_width: 0, rows, columns, cursor: 0, top: None };
        view.prompt_written(prompt);
        view
    }

    /// The prompt is on screen and the cursor right after it.
    fn prompt_written(&mut self, prompt: &str) {
        self.prompt = line_layout::prompt_cells(prompt);
        self.prompt_width = self.prompt.len();
        self.cursor = self.prompt_width;
        self.top = None;
        if line_layout::ends_in_deferred_wrap(self.cursor, self.columns) {
            term_write(b"\r\n");
        }
    }

    /// Move the cursor before byte `index` of the line. A row of a tall
    /// line that is off the screen is brought in first (`paint_window`).
    fn move_to(&mut self, line: &[u8], index: usize) {
        let offset = self.prompt_width + index;
        let row = offset / self.columns;
        if let Some(top) = self.top {
            if row < top || row >= top + self.rows {
                self.paint_window(line, line_layout::window_top(top, row, self.rows));
            }
        }
        term_write(&line_layout::motion(self.cursor, offset, self.columns));
        self.cursor = offset;
    }

    /// Clear the screen and paint the rows `top..top + rows` of the prompt
    /// and the line on it; the cursor goes to the first of them. Only the
    /// prompt's characters are painted, not its colors.
    fn paint_window(&mut self, line: &[u8], top: usize) {
        let first = top * self.columns;
        let end = (self.prompt_width + line.len()).min(first + self.rows * self.columns);
        let mut text = String::from("\x1b[2J");
        for offset in first..end {
            text.push(match offset.checked_sub(self.prompt_width) {
                Some(index) => line[index] as char,
                None => self.prompt[offset],
            });
        }
        // The last cell drawn may leave the cursor in the deferred wrap:
        // ESC[H ends it, on the screen's first cell.
        text.push_str("\x1b[H");
        term_write(text.as_bytes());
        self.top = Some(top);
        self.cursor = first;
    }

    /// Draw the line from byte `from` to its end, erase what an older,
    /// longer line left after it (`ESC[J`, every row below too), and put
    /// the cursor before byte `position`.
    fn show(&mut self, line: &[u8], from: usize, position: usize) {
        self.move_to(line, from);
        term_write(&line[from..]);
        self.cursor = self.prompt_width + line.len();
        if from < line.len() && line_layout::ends_in_deferred_wrap(self.cursor, self.columns) {
            term_write(b"\r\n");
        }
        self.top = line_layout::top_after_drawing(self.top, self.cursor / self.columns, self.rows);
        term_write(b"\x1b[J");
        self.move_to(line, position);
    }

    /// Draw the prompt and the whole line on a fresh row.
    fn redraw(&mut self, prompt: &str, line: &[u8], position: usize) {
        term_write(prompt.as_bytes());
        self.prompt_written(prompt);
        self.show(line, 0, position);
    }

    /// Leave the line: the cursor goes to a fresh row below its end, so
    /// that what comes next does not draw over it.
    fn leave(&mut self, line: &[u8]) {
        self.move_to(line, line.len());
        // At the right margin `show` already went to the next row.
        if !line_layout::ends_in_deferred_wrap(self.cursor, self.columns) {
            term_write(b"\n");
        }
    }
}

/// Before PS1: start the prompt at the left margin even when the output
/// before it did not end with a newline (`line_layout::prompt_sp`), in the
/// terminal's default color (`read_command_line`).
fn start_prompt_row() {
    let mut bytes = b"\x1b[39m".to_vec();
    bytes.extend_from_slice(&line_layout::prompt_sp(terminal_size().1));
    term_write(&bytes);
}

/// Interactive line editor with cursor movement support.
///
/// Supports:
///   - Printable characters (insert at cursor)
///   - Backspace / Ctrl+H (delete before cursor)
///   - Delete key ESC[3~ (delete at cursor)
///   - Left arrow ESC[D / Ctrl+B (move left)
///   - Right arrow ESC[C / Ctrl+F (move right)
///   - Home ESC[H / Ctrl+A (move to start)
///   - End ESC[F / Ctrl+E (move to end)
///   - Ctrl+U (kill line — erase entire input)
///   - Ctrl+K (kill to end of line)
///   - Ctrl+W (kill word backward)
///   - Up / Down arrows (previous / next history entry)
///   - Tab (complete the word before the cursor)
///   - Ctrl+L (clear the screen and redraw the line)
///   - Ctrl+C (cancel line, return empty)
///   - Ctrl+D on empty line (EOF)
///   - Enter (submit line)
///
/// Returns None on EOF, Some(line) on Enter.
fn read_line_interactive(prompt: &str, history: &[String], state: &mut ShellState) -> Option<String> {
    let mut line: Vec<u8> = Vec::new();
    let mut cursor: usize = 0; // byte offset into `line`

    // Enter raw mode so we get bytes one at a time without echo.
    let saved_termios = tty_enter_raw_mode();
    let mut view = LineView::after_prompt(prompt);

    let result = read_line_inner(&mut line, &mut cursor, prompt, history, state, &saved_termios, &mut view);

    // Restore cooked mode before returning.
    tty_restore_mode(&saved_termios);

    result
}

/// The next key byte while the shell waits for a line. A trapped signal
/// interrupts the read (EINTR); its action runs right away, not after the
/// line is entered: the shell is between commands (§2.14). The action runs
/// in the terminal mode commands expect, on a fresh row, and the prompt and
/// the line typed so far are drawn again after it.
fn read_key(state: &mut ShellState, prompt: &str, line: &[u8], cursor: usize, saved_termios: &Termios, view: &mut LineView) -> Option<u8> {
    let mut buf = [0u8; 1];
    loop {
        let n = raw::raw_read(0, buf.as_mut_ptr(), 1);
        if n == EINTR {
            if PENDING_TRAPS.load(Ordering::Relaxed) != 0 {
                tty_restore_mode(saved_termios);
                // SGR 0 first: the action's error output is red again, as
                // any command's (`read_command_line`, ESC[39m).
                term_write(b"\x1b[m");
                view.leave(line);
                run_pending_traps(state);
                tty_enter_raw_mode();
                start_prompt_row();
                view.redraw(prompt, line, cursor);
            }
            continue;
        }
        return if n <= 0 { None } else { Some(buf[0]) };
    }
}

fn read_line_inner(
    line: &mut Vec<u8>,
    pos: &mut usize,
    prompt: &str,
    history: &[String],
    state: &mut ShellState,
    saved_termios: &Termios,
    view: &mut LineView,
) -> Option<String> {
    // `history.len()` stands for the line being typed, kept in `unsent_line`
    // while an older entry is shown.
    let mut history_index = history.len();
    let mut unsent_line: Vec<u8> = Vec::new();

    loop {
        let byte = match read_key(state, prompt, line, *pos, saved_termios, view) {
            Some(b) => b,
            None => {
                if line.is_empty() { return None; }
                return Some(String::from(core::str::from_utf8(line).unwrap_or("")));
            }
        };

        match byte {
            // Enter — submit.
            b'\n' | b'\r' => {
                view.leave(line);
                return Some(String::from(core::str::from_utf8(line).unwrap_or("")));
            }

            // Ctrl+D — EOF on empty line, delete-at-cursor otherwise.
            0x04 => {
                if line.is_empty() { return None; }
                if *pos < line.len() {
                    line.remove(*pos);
                    view.show(line, *pos, *pos);
                }
            }

            // Ctrl+C — cancel line, and a command that spans lines (the
            // INTERRUPTED flag tells `read_command_line`).
            // The line stays on screen as typed; the cursor goes below it.
            0x03 => {
                view.leave(line);
                mark_interrupted();
                return Some(String::new());
            }

            // Backspace (0x7F) or Ctrl+H (0x08) — delete before cursor.
            0x7F | 0x08 => {
                if *pos > 0 {
                    *pos -= 1;
                    line.remove(*pos);
                    view.show(line, *pos, *pos);
                }
            }

            // Tab — complete the word before the cursor.
            0x09 => complete_word(line, pos, prompt, state, view),

            // Ctrl+L — clear the screen and redraw the line.
            0x0C => {
                term_write(b"\x1b[2J\x1b[H");
                view.redraw(prompt, line, *pos);
            }

            // Ctrl+A — home.
            0x01 => {
                *pos = 0;
                view.move_to(line, *pos);
            }

            // Ctrl+E — end.
            0x05 => {
                *pos = line.len();
                view.move_to(line, *pos);
            }

            // Ctrl+B — left.
            0x02 => {
                if *pos > 0 { *pos -= 1; view.move_to(line, *pos); }
            }

            // Ctrl+F — right.
            0x06 => {
                if *pos < line.len() { *pos += 1; view.move_to(line, *pos); }
            }

            // Ctrl+U — kill entire line.
            0x15 => {
                line.clear();
                *pos = 0;
                view.show(line, 0, 0);
            }

            // Ctrl+K — kill to end of line.
            0x0B => {
                line.truncate(*pos);
                view.show(line, *pos, *pos);
            }

            // Ctrl+W — kill word backward.
            0x17 => {
                if *pos > 0 {
                    let original = *pos;
                    while *pos > 0 && line[*pos - 1] == b' ' { *pos -= 1; }
                    while *pos > 0 && line[*pos - 1] != b' ' { *pos -= 1; }
                    line.drain(*pos..original);
                    view.show(line, *pos, *pos);
                }
            }

            // ESC — start of escape sequence.
            0x1B => {
                if let Some(b'[') = read_byte() {
                    match read_byte() {
                        Some(b'C') => { if *pos < line.len() { *pos += 1; view.move_to(line, *pos); } }
                        Some(b'D') => { if *pos > 0 { *pos -= 1; view.move_to(line, *pos); } }
                        Some(b'A') => {
                            if history_index > 0 {
                                if history_index == history.len() { unsent_line = line.clone(); }
                                history_index -= 1;
                                replace_line(line, pos, history[history_index].as_bytes(), view);
                            }
                        }
                        Some(b'B') => {
                            if history_index < history.len() {
                                history_index += 1;
                                match history.get(history_index) {
                                    Some(entry) => replace_line(line, pos, entry.as_bytes(), view),
                                    None => replace_line(line, pos, &unsent_line, view),
                                }
                            }
                        }
                        Some(b'H') => { *pos = 0; view.move_to(line, *pos); }
                        Some(b'F') => { *pos = line.len(); view.move_to(line, *pos); }
                        Some(b'3') => {
                            if read_byte() == Some(b'~') && *pos < line.len() {
                                line.remove(*pos);
                                view.show(line, *pos, *pos);
                            }
                        }
                        Some(b'1') => { if read_byte() == Some(b'~') { *pos = 0; view.move_to(line, *pos); } }
                        Some(b'4') => { if read_byte() == Some(b'~') { *pos = line.len(); view.move_to(line, *pos); } }
                        // Page Up / Page Down: consume the final '~'.
                        Some(b'5') | Some(b'6') => { read_byte(); }
                        _ => {}
                    }
                }
            }

            // Printable ASCII — insert at cursor.
            0x20..=0x7E => {
                line.insert(*pos, byte);
                *pos += 1;
                view.show(line, *pos - 1, *pos);
            }

            _ => {}
        }
    }
}

/// Replace the whole edited line, on screen and in the buffer.
fn replace_line(line: &mut Vec<u8>, cursor: &mut usize, text: &[u8], view: &mut LineView) {
    line.clear();
    line.extend_from_slice(text);
    *cursor = line.len();
    view.show(line, 0, *cursor);
}

/// Tab completion: a command name (built-ins and `PATH`) for the first word
/// without a slash, a path otherwise. One match is completed; several are
/// listed and the line is completed up to their common prefix.
fn complete_word(line: &mut Vec<u8>, cursor: &mut usize, prompt: &str, state: &ShellState, view: &mut LineView) {
    let word_start = line[..*cursor].iter().rposition(|&byte| byte == b' ').map_or(0, |index| index + 1);
    let word = String::from_utf8_lossy(&line[word_start..*cursor]).into_owned();
    let is_command = !word.contains('/') && line[..word_start].iter().all(|&byte| byte == b' ');
    if is_command && word.is_empty() { return; }
    let (directory, prefix) = match word.rfind('/') {
        Some(slash) => (&word[..=slash], &word[slash + 1..]),
        None => ("", word.as_str()),
    };
    // `~/dir/` is listed as `$HOME/dir/` (§2.6.1 tilde expansion); the line
    // keeps the `~` as typed.
    let listed_directory = if directory.starts_with('~') {
        expand::expand_tilde(directory, state)
    } else {
        String::from(directory)
    };

    let mut candidates: Vec<String> = Vec::new();
    if is_command {
        candidates.extend(builtins::BUILTIN_NAMES.iter()
            .filter(|name| name.starts_with(prefix)).map(|name| name.to_string()));
        for path_directory in state.vars.get("PATH").unwrap_or("/system/bin").split(':') {
            candidates.extend(list_directory(path_directory).unwrap_or_default()
                .into_iter().filter(|name| name.starts_with(prefix)));
        }
    } else {
        for name in list_directory(if listed_directory.is_empty() { "." } else { &listed_directory }).unwrap_or_default() {
            if !name.starts_with(prefix) || (name.starts_with('.') && !prefix.starts_with('.')) { continue; }
            let is_directory = list_directory(&alloc::format!("{}{}", listed_directory, name)).is_some();
            candidates.push(if is_directory { name + "/" } else { name });
        }
    }
    candidates.sort();
    candidates.dedup();
    let first = match candidates.first() {
        Some(first) => first.clone(),
        None => return,
    };

    let mut common_length = first.len();
    for candidate in &candidates {
        let shared = first.bytes().zip(candidate.bytes()).take_while(|(left, right)| left == right).count();
        common_length = common_length.min(shared);
    }
    while !first.is_char_boundary(common_length) { common_length -= 1; }
    let mut insertion = String::from(&first[prefix.len()..common_length]);
    if candidates.len() == 1 && !first.ends_with('/') { insertion.push(' '); }

    // Several matches are listed below the line as it was typed.
    if candidates.len() > 1 {
        view.leave(line);
        for candidate in &candidates {
            term_write(candidate.as_bytes());
            term_write(b"  ");
        }
        term_write(b"\n");
    }
    let insertion_start = *cursor;
    for byte in insertion.bytes() {
        line.insert(*cursor, byte);
        *cursor += 1;
    }
    if candidates.len() > 1 {
        view.redraw(prompt, line, *cursor);
    } else {
        view.show(line, insertion_start, *cursor);
    }
}

// ---------------------------------------------------------------------------
// Command history
// ---------------------------------------------------------------------------

const HISTORY_LIMIT: usize = 1000;

fn history_path(state: &ShellState) -> Vec<u8> {
    c_path(&alloc::format!("{}/.bzsh_history", state.vars.get("HOME").unwrap_or("/home/user")))
}

/// The last `HISTORY_LIMIT` lines of the history file.
fn load_history(state: &ShellState) -> Vec<String> {
    let fd = raw::raw_open(history_path(state).as_ptr(), 0, 0) as i32;
    if fd < 0 { return Vec::new(); }
    let mut content: Vec<u8> = Vec::new();
    let mut buffer = [0u8; 512];
    loop {
        let length = raw::raw_read(fd, buffer.as_mut_ptr(), buffer.len());
        if length <= 0 { break; }
        content.extend_from_slice(&buffer[..length as usize]);
    }
    raw::raw_close(fd);

    // The line editor only handles printable ASCII.
    let mut history: Vec<String> = String::from_utf8_lossy(&content).lines()
        .filter(|line| !line.is_empty() && line.bytes().all(|byte| (0x20..=0x7E).contains(&byte)))
        .map(String::from)
        .collect();
    let excess = history.len().saturating_sub(HISTORY_LIMIT);
    history.drain(..excess);
    history
}

/// Add a submitted line to the history, in memory and in the history file.
fn remember_line(line: &str, history: &mut Vec<String>, state: &ShellState) {
    if line.trim().is_empty() || history.last().map(String::as_str) == Some(line) { return; }
    if history.len() == HISTORY_LIMIT { history.remove(0); }
    history.push(String::from(line));

    const O_WRONLY_CREAT_APPEND: i32 = 1 | 0x40 | 0x400;
    let fd = raw::raw_open(history_path(state).as_ptr(), O_WRONLY_CREAT_APPEND, 0o600) as i32;
    if fd >= 0 {
        raw::raw_write(fd, line.as_ptr(), line.len());
        raw::raw_write(fd, b"\n".as_ptr(), 1);
        raw::raw_close(fd);
    }
}

pub(crate) const SIGINT: i32 = 2;
const SIGQUIT: i32 = 3;
const SIGTERM: i32 = 15;
const SIGTSTP: i32 = 20;
const SIGTTIN: i32 = 21;
const SIGTTOU: i32 = 22;

/// Set by SIGINT; makes the executor abandon the command line it is running.
static INTERRUPTED: AtomicBool = AtomicBool::new(false);

/// The last signal the shell caught, for the status of an interrupted `wait`.
static LAST_SIGNAL: AtomicI32 = AtomicI32::new(0);

pub fn interrupted() -> bool {
    INTERRUPTED.load(Ordering::Relaxed)
}

/// Abandon the command line, as if the shell had caught SIGINT itself (a
/// foreground job that Ctrl-C killed).
pub(crate) fn mark_interrupted() {
    INTERRUPTED.store(true, Ordering::Relaxed);
}

pub(crate) fn last_signal() -> i32 {
    LAST_SIGNAL.load(Ordering::Relaxed)
}

extern "C" fn on_interrupt(signal_number: i32) {
    LAST_SIGNAL.store(signal_number, Ordering::Relaxed);
    INTERRUPTED.store(true, Ordering::Relaxed);
}

/// Bit `n` is set when signal `n` arrived and its `trap` action has not run.
static PENDING_TRAPS: AtomicU64 = AtomicU64::new(0);

extern "C" fn on_trapped_signal(signal_number: i32) {
    LAST_SIGNAL.store(signal_number, Ordering::Relaxed);
    PENDING_TRAPS.fetch_or(1u64 << (signal_number as u32 & 63), Ordering::Relaxed);
}

pub(crate) enum SignalDisposition {
    Default,
    Ignore,
    /// Record the signal for `run_pending_traps`.
    Trap,
}

pub(crate) fn set_signal_disposition(signal: i32, disposition: SignalDisposition, interactive: bool) {
    let interrupt_handler: extern "C" fn(i32) = on_interrupt;
    let trap_handler: extern "C" fn(i32) = on_trapped_signal;
    let handler: u64 = match disposition {
        // An interactive shell survives Ctrl-C: the signal reaches the shell
        // when it is in the foreground (running a built-in or a loop) and
        // only stops the running command line.
        SignalDisposition::Default if signal == SIGINT && interactive => interrupt_handler as usize as u64,
        // POSIX sh, "Asynchronous Events": an interactive shell ignores
        // SIGQUIT and SIGTERM, so Ctrl-\ or a stray `kill` does not end
        // the session; `trap - QUIT` keeps it that way.
        SignalDisposition::Default if (signal == SIGQUIT || signal == SIGTERM) && interactive => 1,
        SignalDisposition::Default => 0, // SIG_DFL
        SignalDisposition::Ignore => 1,  // SIG_IGN
        SignalDisposition::Trap => trap_handler as usize as u64,
    };
    // rt_sigaction layout: sa_handler, sa_flags, sa_restorer, sa_mask.
    let mut action = [0u8; 152];
    action[..8].copy_from_slice(&handler.to_le_bytes());
    raw::raw_sigaction(signal, action.as_ptr(), core::ptr::null_mut());
}

/// Run the `trap` actions of the signals that arrived since the last call.
/// Called after each command and before each prompt; `$?` is preserved.
pub(crate) fn run_pending_traps(state: &mut ShellState) {
    let pending = PENDING_TRAPS.swap(0, Ordering::Relaxed);
    if pending == 0 { return; }
    for signal in 1..64i32 {
        if pending & (1u64 << signal) == 0 { continue; }
        let action = state.traps.iter().find(|(trapped, _)| *trapped == signal).map(|(_, action)| action.clone());
        if let Some(action) = action {
            let saved_status = state.last_exit_status;
            builtins::try_builtin(&[String::from("eval"), action], state);
            state.last_exit_status = saved_status;
        }
    }
}

fn shell_main(state: &mut ShellState) {
    write_out("Bazzulto sh\r\n");
    let mut history: Vec<String> = Vec::new();
    if state.is_interactive {
        for signal in [SIGINT, SIGQUIT, SIGTERM] {
            set_signal_disposition(signal, SignalDisposition::Default, true);
        }
        history = load_history(state);
        // §2.11 job control: lead a process group that owns the terminal, and
        // let Ctrl-Z and terminal access stop only the jobs.
        for signal in [SIGTSTP, SIGTTIN, SIGTTOU] {
            set_signal_disposition(signal, SignalDisposition::Ignore, true);
        }
        raw::raw_setpgid(0, 0);
        state.job_control = raw::raw_tcsetpgrp(0, state.shell_pid as i32) == 0;
    }

    loop {
        let result = {
            let mut read = |continuation: bool| read_command_line(state, &mut history, continuation);
            parser::read_complete_list(&mut read)
        };
        let list = match result {
            // Ctrl-C while the command was being typed (a here-document
            // body can end on it): run nothing.
            Ok(Some(_)) if interrupted() => {
                state.last_exit_status = 128 + SIGINT;
                continue;
            }
            Ok(Some(list)) => list,
            Ok(None) => break, // EOF
            Err(message) => {
                // Ctrl-C at the PS2 prompt abandons the command silently.
                if !interrupted() {
                    write_err("sh: syntax error: ");
                    write_err(message);
                    write_err("\n");
                }
                state.last_exit_status = if interrupted() { 128 + SIGINT } else { 2 };
                if state.is_interactive { continue; } else { break; }
            }
        };
        if list.is_empty() {
            continue;
        }

        // Execute and update $?.
        INTERRUPTED.store(false, Ordering::Relaxed);
        state.last_exit_status = executor::execute_compound_list(&list, state);
        if interrupted() {
            state.last_exit_status = 128 + SIGINT;
        }
    }
}

/// One line for `parser::read_complete_list`: the first line of a command
/// after PS1, the lines that continue it (open quotes, unfinished compound
/// commands, here-document bodies) after PS2. Pending traps run and finished
/// jobs are reported before PS1 only. None at the end of the input, and for
/// a continuation line after Ctrl-C, which abandons the command.
fn read_command_line(state: &mut ShellState, history: &mut Vec<String>, continuation: bool) -> Option<String> {
    if continuation && interrupted() { return None; }
    if !continuation {
        INTERRUPTED.store(false, Ordering::Relaxed);
        run_pending_traps(state);
    }
    let prompt = String::from(if continuation {
        state.vars.get("PS2").unwrap_or("> ")
    } else {
        state.vars.get("PS1").unwrap_or("$ ")
    });
    if !continuation {
        builtins::report_finished_jobs(state);
    }
    // The prompt and the line being edited go to stderr, which
    // bzdisplayd draws in red unless the writer picks a color. They are
    // the shell's own interface, not error output: SGR 39 (the
    // terminal's default foreground) keeps them white, and SGR 0 once
    // the line is read gives the commands' stderr its red back. Every
    // interactive shell does this, a nested one (`sh`, the shell `su`
    // starts) as well as the first. A separate write, so the prompt still
    // starts a `[stderr]` line on the serial console.
    if state.is_interactive {
        if continuation { write_err("\x1b[39m"); } else { start_prompt_row(); }
    }
    write_err(&prompt);

    if !state.is_interactive {
        return read_line(0, state);
    }
    let line = read_line_interactive(&prompt, history, state);
    write_err("\x1b[m");
    if let Some(line) = &line {
        remember_line(line, history, state);
    }
    line
}

// ---------------------------------------------------------------------------
// Panic handler
// ---------------------------------------------------------------------------

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    write_err("sh: panic\r\n");
    raw::raw_exit(1)
}
