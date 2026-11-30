// sh/builtins.rs — POSIX shell built-in utilities
//
// Spec: https://pubs.opengroup.org/onlinepubs/9799919799.2024edition/utilities/sh.html
//   §2.14 Special Built-In Utilities: break, colon, continue, eval, exec,
//          exit, export, readonly, return, set, shift, times, trap, unset
//   §2.15 Regular Built-Ins: cd, echo, false, pwd, true, …

extern crate alloc;

use alloc::string::{String, ToString};
use bazzulto_system::raw;

use crate::{PATH_MAX, ShellState, SignalDisposition, c_path, write_err, write_out};
use crate::lexer::ARITHMETIC_COMMAND;
use crate::vars::{format_i32, is_valid_name, parse_assignment};

// ---------------------------------------------------------------------------
// Dispatch
// ---------------------------------------------------------------------------

/// The names `try_builtin` handles (must list the same names).
pub const BUILTIN_NAMES: &[&str] = &[
    ":", "true", "false", "exit", "export", "readonly", "unset", "shift",
    "set", "exec", "break", "continue", "return", "eval", ".", "read",
    "trap", "times", "wait", "cd", "pwd", "echo", "jobs", "bg", "fg", "kill",
    "test", "[", "printf", "local", ARITHMETIC_COMMAND,
];

pub fn is_builtin(name: &str) -> bool {
    BUILTIN_NAMES.contains(&name)
}

/// Execute a built-in command.
///
/// Returns `Some(exit_code)` if handled, `None` if not a built-in.
pub fn try_builtin(args: &[String], state: &mut ShellState) -> Option<i32> {
    let cmd = args.first()?.as_str();
    match cmd {
        // §2.14 Special built-ins
        ":"         => Some(0),
        "true"      => Some(0),
        "false"     => Some(1),
        "exit"      => builtin_exit(args, state),
        "export"    => Some(builtin_export(args, state)),
        "readonly"  => Some(builtin_readonly(args, state)),
        "unset"     => Some(builtin_unset(args, state)),
        "shift"     => Some(builtin_shift(args, state)),
        "set"       => Some(builtin_set(args, state)),
        "exec"      => Some(builtin_exec(args, state)),
        "break"     => Some(builtin_break(args, state)),
        "continue"  => Some(builtin_continue(args, state)),
        "return"    => Some(builtin_return(args, state)),
        "eval"      => Some(builtin_eval(args, state)),
        "."         => Some(builtin_dot(args, state)),
        "read"      => Some(builtin_read(args, state)),
        "trap"      => Some(builtin_trap(args, state)),
        "times"     => Some(builtin_times()),
        "wait"      => Some(builtin_wait(args, state)),

        // §2.15 Regular built-ins
        "cd"        => Some(builtin_cd(args, state)),
        "pwd"       => Some(builtin_pwd(state)),
        "echo"      => Some(builtin_echo(args)),

        "test" | "["  => Some(builtin_test(args)),
        "printf"    => Some(builtin_printf(args)),
        "local"     => Some(builtin_local(args, state)),
        ARITHMETIC_COMMAND => Some(builtin_arithmetic(args, state)),

        "jobs"      => Some(builtin_jobs(args, state)),
        "fg"        => Some(builtin_fg(args, state)),
        "bg"        => Some(builtin_bg(args, state)),
        "kill"      => Some(builtin_kill(args, state)),

        _ => None,
    }
}

// ---------------------------------------------------------------------------
// §2.14: exit [n]
// ---------------------------------------------------------------------------

fn builtin_exit(args: &[String], state: &mut ShellState) -> Option<i32> {
    let code = args.get(1)
        .and_then(|s| parse_i32(s))
        .unwrap_or(state.last_exit_status);
    crate::exit_shell(state, code)
}

// ---------------------------------------------------------------------------
// §2.14: export [name[=value] ...]
// ---------------------------------------------------------------------------

fn builtin_export(args: &[String], state: &mut ShellState) -> i32 {
    if args.len() == 1 {
        // export with no args: list exported variables (optional in POSIX).
        state.vars.for_each_exported(|name, value| {
            write_out("export ");
            write_out(name);
            write_out("=");
            write_out(value);
            write_out("\n");
        });
        return 0;
    }

    let mut status = 0i32;
    for arg in &args[1..] {
        let s = arg.as_str();
        if let Some((name, value)) = parse_assignment(s) {
            // export NAME=value: set and mark for export.
            if let Err(e) = state.vars.set(name, value) {
                write_err("sh: export: ");
                write_err(name);
                write_err(": ");
                write_err(e);
                write_err("\n");
                status = 1;
            } else {
                state.vars.export(name);
            }
        } else if is_valid_name(s) {
            // export NAME: mark existing variable for export.
            state.vars.export(s);
        } else {
            write_err("sh: export: `");
            write_err(s);
            write_err("': not a valid identifier\n");
            status = 1;
        }
    }
    status
}

// ---------------------------------------------------------------------------
// §2.14: readonly [name[=value] ...]
// ---------------------------------------------------------------------------

fn builtin_readonly(args: &[String], state: &mut ShellState) -> i32 {
    let mut status = 0i32;
    for arg in &args[1..] {
        let s = arg.as_str();
        if let Some((name, value)) = parse_assignment(s) {
            if let Err(e) = state.vars.set(name, value) {
                write_err("sh: readonly: ");
                write_err(name);
                write_err(": ");
                write_err(e);
                write_err("\n");
                status = 1;
            } else {
                state.vars.set_readonly(name);
            }
        } else if is_valid_name(s) {
            state.vars.set_readonly(s);
        } else {
            write_err("sh: readonly: `");
            write_err(s);
            write_err("': not a valid identifier\n");
            status = 1;
        }
    }
    status
}

// ---------------------------------------------------------------------------
// §2.14: unset [-v | -f] name ...
// ---------------------------------------------------------------------------

fn builtin_unset(args: &[String], state: &mut ShellState) -> i32 {
    // For now we only unset variables (-v is the default; -f for functions
    // is deferred until §2.9.5 Function Definition is implemented).
    let mut status = 0i32;
    let mut start = 1usize;
    if args.get(1).map(|s| s.as_str()) == Some("-v") {
        start = 2;
    } else if args.get(1).map(|s| s.as_str()) == Some("-f") {
        // Functions not yet implemented — silently succeed.
        return 0;
    }
    for arg in &args[start..] {
        if let Err(e) = state.vars.unset(arg.as_str()) {
            write_err("sh: unset: ");
            write_err(arg.as_str());
            write_err(": ");
            write_err(e);
            write_err("\n");
            status = 1;
        }
    }
    status
}

// ---------------------------------------------------------------------------
// §2.14: shift [n]
// ---------------------------------------------------------------------------

fn builtin_shift(args: &[String], state: &mut ShellState) -> i32 {
    let n = args.get(1)
        .and_then(|s| parse_i32(s))
        .unwrap_or(1) as usize;
    if n > state.positional_params.len() {
        write_err("sh: shift: shift count out of range\n");
        return 1;
    }
    state.positional_params.drain(..n);
    0
}

// ---------------------------------------------------------------------------
// §2.14: set [--] [arg ...]
// ---------------------------------------------------------------------------

/// POSIX set: with arguments, replace the positional parameters.
/// `set -- arg1 arg2` sets $1=arg1, $2=arg2, etc.
/// With no arguments (§2.14): print all variables.
/// TODO (future §2.14): handle option flags (-e, -x, -u, etc.)
fn builtin_set(args: &[String], state: &mut ShellState) -> i32 {
    if args.len() == 1 {
        // No arguments: list all shell variables.
        state.vars.for_each_exported(|name, value| {
            write_out(name);
            write_out("=");
            write_out(value);
            write_out("\n");
        });
        return 0;
    }

    let mut i = 1usize;
    let mut positional_start: Option<usize> = None;

    while i < args.len() {
        let arg = args[i].as_str();
        match arg {
            "--" => {
                // End of options; remaining args are positional params.
                positional_start = Some(i + 1);
                i = args.len(); // exit option loop
                continue;
            }
            "-o" | "+o" => {
                // Named option: `set -o name` / `set +o name`
                let enable = arg.starts_with('-');
                i += 1;
                if i >= args.len() {
                    // `set -o` with no name: print option state.
                    write_out("errexit  "); write_out(if state.option_errexit { "on" } else { "off" }); write_out("\n");
                    write_out("nounset  "); write_out(if state.option_nounset { "on" } else { "off" }); write_out("\n");
                    write_out("xtrace   "); write_out(if state.option_xtrace  { "on" } else { "off" }); write_out("\n");
                    write_out("noexec   "); write_out(if state.option_noexec  { "on" } else { "off" }); write_out("\n");
                    write_out("verbose  "); write_out(if state.option_verbose { "on" } else { "off" }); write_out("\n");
                    write_out("pipefail "); write_out(if state.pipefail       { "on" } else { "off" }); write_out("\n");
                    return 0;
                }
                match args[i].as_str() {
                    "errexit"  => state.option_errexit = enable,
                    "nounset"  => state.option_nounset = enable,
                    "xtrace"   => state.option_xtrace  = enable,
                    "noexec"   => state.option_noexec  = enable,
                    "verbose"  => state.option_verbose = enable,
                    "pipefail" => state.pipefail        = enable,
                    name => {
                        write_err("sh: set: illegal option name: ");
                        write_err(name);
                        write_err("\n");
                        return 1;
                    }
                }
                i += 1;
                continue;
            }
            s if s.starts_with('-') && s.len() > 1 && !s.starts_with("--") => {
                // Short flags: -euxnv etc.
                for ch in s[1..].chars() {
                    match ch {
                        'e' => state.option_errexit = true,
                        'u' => state.option_nounset = true,
                        'x' => state.option_xtrace  = true,
                        'n' => state.option_noexec  = true,
                        'v' => state.option_verbose = true,
                        _ => {} // ignore unknown
                    }
                }
                i += 1;
            }
            s if s.starts_with('+') && s.len() > 1 => {
                // Short flags disable: +euxnv etc.
                for ch in s[1..].chars() {
                    match ch {
                        'e' => state.option_errexit = false,
                        'u' => state.option_nounset = false,
                        'x' => state.option_xtrace  = false,
                        'n' => state.option_noexec  = false,
                        'v' => state.option_verbose = false,
                        _ => {}
                    }
                }
                i += 1;
            }
            _ => {
                // First non-option argument: remaining args are positional params.
                positional_start = Some(i);
                i = args.len();
            }
        }
    }

    if let Some(start) = positional_start {
        state.positional_params.clear();
        for arg in &args[start..] {
            state.positional_params.push(arg.clone());
        }
    }
    0
}

// ---------------------------------------------------------------------------
// §2.15: cd [-L | -P] [dir]
// ---------------------------------------------------------------------------

const ENOTDIR: i64 = -20;
const ENAMETOOLONG: i64 = -36;

fn builtin_cd(args: &[String], state: &mut ShellState) -> i32 {
    // `cd` is always physical (`-P`): the operand goes to chdir as written
    // and PWD is read back with getcwd. The kernel resolves `..` against
    // the real tree, so `cd link/..` goes to the parent of the link's
    // target and `cd missing/..` fails. `-L` (fold `..` in the text of
    // $PWD first) is accepted and ignored.
    let mut start = 1usize;
    if let Some(flag) = args.get(1) {
        if flag.as_str() == "-L" || flag.as_str() == "-P" {
            start = 2;
        }
    }

    // §2.5.3 HOME: cd with no operand goes to $HOME.
    // `cd -` is `cd "$OLDPWD"`, and then prints the new directory.
    let back = args.get(start).map(|s| s.as_str()) == Some("-");
    let operand = if back {
        match state.vars.get("OLDPWD") {
            Some(old) if !old.is_empty() => Some(old.to_string()),
            _ => {
                write_err("sh: cd: OLDPWD not set\n");
                return 1;
            }
        }
    } else {
        args.get(start).cloned()
    };
    let path = operand.as_deref()
        .unwrap_or_else(|| state.vars.get("HOME").unwrap_or("/home/user"))
        .to_string();
    let path = path.as_str();

    // §2.5.3 OLDPWD: capture current PWD before changing.
    let old_pwd = state.vars.get("PWD").unwrap_or("").to_string();

    let result = raw::raw_chdir(c_path(path).as_ptr());
    if result < 0 {
        write_err("sh: cd: ");
        write_err(path);
        write_err(match result {
            ENOTDIR => ": Not a directory\n",
            ENAMETOOLONG => ": File name too long\n",
            _ => ": No such file or directory\n",
        });
        return 1;
    }

    // §2.5.3 OLDPWD: set to the directory we just left.
    let _ = state.vars.set("OLDPWD", &old_pwd);

    // §2.5.3 PWD: update PWD after a successful cd.
    let mut buf = alloc::vec![0u8; PATH_MAX];
    let n = raw::raw_getcwd(buf.as_mut_ptr(), buf.len());
    if n > 1 {
        let len = (n as usize).saturating_sub(1);
        let _ = state.vars.set("PWD", &crate::decode_name_bytes(&buf[..len]));
    }
    if back {
        write_out(state.vars.get("PWD").unwrap_or(""));
        write_out("\n");
    }
    0
}

// ---------------------------------------------------------------------------
// §2.15: pwd [-L | -P]
// ---------------------------------------------------------------------------

fn builtin_pwd(state: &ShellState) -> i32 {
    // -L (logical): use $PWD if set. -P (physical): use getcwd.
    // Default is -L per POSIX.
    if let Some(pwd) = state.vars.get("PWD") {
        if !pwd.is_empty() {
            write_out(pwd);
            write_out("\n");
            return 0;
        }
    }
    // Fallback: ask the kernel.
    let mut buf = alloc::vec![0u8; PATH_MAX];
    let n = raw::raw_getcwd(buf.as_mut_ptr(), buf.len());
    if n > 1 {
        let len = (n as usize).saturating_sub(1);
        write_out(&crate::decode_name_bytes(&buf[..len]));
        write_out("\n");
    }
    0
}

// ---------------------------------------------------------------------------
// §2.15: echo
// ---------------------------------------------------------------------------

fn builtin_echo(args: &[String]) -> i32 {
    for (i, arg) in args[1..].iter().enumerate() {
        if i > 0 { write_out(" "); }
        write_out(arg.as_str());
    }
    write_out("\n");
    0
}

// ---------------------------------------------------------------------------
// §2.14: exec [command [arg ...]]
// ---------------------------------------------------------------------------

/// Replace the current shell process image with `command` (§2.9.1.6).
///
/// With no arguments: no-op (opens/redirects are handled by the executor before
/// calling this; the executor already applied any redirects).
///
/// With arguments: resolve `command` via $PATH and call exec(). On success this
/// never returns. On failure: write an error message and return 127 (not found)
/// or 126 (found but not executable). The shell shall then exit (§2.8.1,
/// non-interactive) or continue (interactive) — callers handle that.
fn builtin_exec(args: &[String], state: &mut ShellState) -> i32 {
    if args.len() == 1 {
        // exec with no arguments: no-op per POSIX (any redirects already applied).
        return 0;
    }

    let cmd_name = args[1].as_str();

    // Resolve path using $PATH (same logic as executor).
    let path = match crate::executor::resolve_command_with_path(cmd_name, state) {
        Some(path) => path,
        None => {
            write_err("sh: exec: ");
            write_err(cmd_name);
            write_err(": command not found\n");
            return 127;
        }
    };

    // Build NUL-terminated argv strings and pointer array.
    let mut argv_strings: alloc::vec::Vec<alloc::vec::Vec<u8>> = args[1..].iter().map(|w| {
        let mut s = alloc::vec::Vec::from(w.as_bytes());
        s.push(0u8);
        s
    }).collect();
    let mut argv_ptrs: alloc::vec::Vec<*const u8> =
        argv_strings.iter().map(|s| s.as_ptr()).collect();
    argv_ptrs.push(core::ptr::null());

    // §2.9.1.6: replace process image with full environment.
    let (envp_flat, envp_offsets) = state.vars.build_envp();
    let mut envp_ptrs: alloc::vec::Vec<*const u8> =
        envp_offsets.iter().map(|&off| envp_flat[off..].as_ptr()).collect();
    envp_ptrs.push(core::ptr::null());

    raw::raw_exec(c_path(&path).as_ptr(), argv_ptrs.as_ptr(), envp_ptrs.as_ptr());
    // suppress unused warnings
    let _ = &argv_strings;

    // exec failed.
    write_err("sh: exec: ");
    write_err(cmd_name);
    write_err(": cannot execute\n");
    126
}

// ---------------------------------------------------------------------------
// §2.14: break [n]
// ---------------------------------------------------------------------------

fn builtin_break(args: &[String], state: &mut ShellState) -> i32 {
    let n = args.get(1).and_then(|s| parse_i32(s)).unwrap_or(1) as usize;
    if n == 0 {
        write_err("sh: break: n must be >= 1\n");
        return 1;
    }
    if state.loop_depth == 0 {
        write_err("sh: break: not in a loop\n");
        return 1;
    }
    state.loop_signal = crate::LoopSignal::Break(n);
    0
}

// ---------------------------------------------------------------------------
// §2.14: continue [n]
// ---------------------------------------------------------------------------

fn builtin_continue(args: &[String], state: &mut ShellState) -> i32 {
    let n = args.get(1).and_then(|s| parse_i32(s)).unwrap_or(1) as usize;
    if n == 0 {
        write_err("sh: continue: n must be >= 1\n");
        return 1;
    }
    if state.loop_depth == 0 {
        write_err("sh: continue: not in a loop\n");
        return 1;
    }
    state.loop_signal = crate::LoopSignal::Continue(n);
    0
}

// ---------------------------------------------------------------------------
// §2.14: return [n]
// ---------------------------------------------------------------------------

fn builtin_return(args: &[String], state: &mut ShellState) -> i32 {
    if state.function_depth == 0 {
        write_err("sh: return: not in a function\n");
        return 1;
    }
    let n = args.get(1)
        .and_then(|s| parse_i32(s))
        .unwrap_or(state.last_exit_status);
    state.return_signal = Some(n);
    n
}

// ---------------------------------------------------------------------------
// §2.14: eval [arg ...]
// ---------------------------------------------------------------------------

fn builtin_eval(args: &[String], state: &mut ShellState) -> i32 {
    use alloc::string::ToString;
    // Join args[1..] with spaces into a single string.
    let mut input = alloc::string::String::new();
    for (i, arg) in args[1..].iter().enumerate() {
        if i > 0 { input.push(' '); }
        input.push_str(arg.as_str());
    }
    if input.is_empty() { return 0; }

    let tokens = match crate::lexer::tokenize(&input) {
        Ok(t)  => t,
        Err(e) => {
            write_err("sh: eval: ");
            write_err(e);
            write_err("\n");
            return 1;
        }
    };
    match crate::parser::parse_compound_list(&tokens) {
        Ok(list) => crate::executor::execute_compound_list(&list, state),
        Err(e)   => {
            write_err("sh: eval: syntax error: ");
            write_err(e.message());
            write_err("\n");
            1
        }
    }
}

// ---------------------------------------------------------------------------
// §2.14: . file [arg ...]
// ---------------------------------------------------------------------------

fn builtin_dot(args: &[String], state: &mut ShellState) -> i32 {
    let filename = match args.get(1) {
        Some(f) => f.as_str(),
        None => {
            write_err("sh: .: missing operand\n");
            return 2;
        }
    };

    // Resolve via PATH if not an absolute or relative path.
    let path = match crate::executor::resolve_command_with_path(filename, state) {
        Some(path) => path,
        None => {
            write_err("sh: .: ");
            write_err(filename);
            write_err(": not found\n");
            return 127;
        }
    };

    let fd = raw::raw_open(c_path(&path).as_ptr(), 0, 0);
    if fd < 0 {
        write_err("sh: .: ");
        write_err(filename);
        write_err(": cannot open\n");
        return 1;
    }
    let fd = fd as i32;

    // Optional positional parameters from the remaining args.
    if args.len() > 2 {
        state.positional_params.clear();
        for arg in &args[2..] {
            state.positional_params.push(arg.clone());
        }
    }

    // Read and execute lines from the file.
    // `read_line_from_fd` returns `(line, eof)`.
    fn read_line_from_fd(fd: i32) -> (alloc::string::String, bool) {
        let mut line = alloc::string::String::new();
        let mut buf = [0u8; 1];
        loop {
            let n = raw::raw_read(fd, buf.as_mut_ptr(), 1);
            if n <= 0 { return (line, true); } // EOF or error
            let byte = buf[0];
            if byte == b'\n' { return (line, false); }
            if let Ok(s) = core::str::from_utf8(&[byte]) {
                line.push_str(s);
            }
        }
    }

    let mut last_status = 0i32;
    let mut pending_tokens: alloc::vec::Vec<crate::lexer::Token> = alloc::vec::Vec::new();

    loop {
        let (line, eof) = read_line_from_fd(fd);

        if eof && line.is_empty() && pending_tokens.is_empty() {
            break;
        }

        let mut next_line = || {
            let (line, eof) = read_line_from_fd(fd);
            if eof && line.is_empty() { None } else { Some(line) }
        };
        let new_tokens = match crate::lexer::tokenize_with_reader(&line, &mut next_line) {
            Ok(t)  => t,
            Err(_) => {
                if eof { break; }
                continue;
            }
        };
        pending_tokens.extend(new_tokens);
        pending_tokens.push(crate::lexer::Token::Newline);

        match crate::parser::parse_compound_list(&pending_tokens) {
            Ok(list) => {
                pending_tokens.clear();
                if !list.is_empty() {
                    last_status = crate::executor::execute_compound_list(&list, state);
                }
            }
            Err(crate::parser::ParseError::NeedMore) => {
                if eof {
                    // EOF inside a compound command: discard.
                    pending_tokens.clear();
                    break;
                }
                // Otherwise, read more lines.
            }
            Err(_) => {
                pending_tokens.clear();
            }
        }

        if eof { break; }
    }

    raw::raw_close(fd);
    last_status
}

// ---------------------------------------------------------------------------
// §2.15: read [-r] [name ...]
// ---------------------------------------------------------------------------

fn builtin_read(args: &[String], state: &mut ShellState) -> i32 {
    // Parse -r flag.
    let mut raw_mode = false;
    let mut var_start = 1usize;
    if args.get(1).map(|s| s.as_str()) == Some("-r") {
        raw_mode = true;
        var_start = 2;
    }

    // Read one line from stdin.
    let mut line = alloc::string::String::new();
    let mut buf = [0u8; 1];
    loop {
        let n = raw::raw_read(0, buf.as_mut_ptr(), 1);
        if n <= 0 {
            // EOF: return 1 to signal end of input.
            if line.is_empty() { return 1; }
            break;
        }
        let byte = buf[0];
        if byte == b'\n' { break; }

        // §2.15 read: backslash-newline continuation unless -r.
        if byte == b'\\' && !raw_mode {
            let n2 = raw::raw_read(0, buf.as_mut_ptr(), 1);
            if n2 > 0 && buf[0] == b'\n' {
                // Line continuation: read next line.
                continue;
            } else {
                // Not a continuation: push backslash then the next char.
                line.push('\\');
                if n2 > 0 {
                    if let Ok(s) = core::str::from_utf8(&[buf[0]]) {
                        line.push_str(s);
                    }
                }
                continue;
            }
        }

        if let Ok(s) = core::str::from_utf8(&[byte]) {
            line.push_str(s);
        }
    }

    let var_names: alloc::vec::Vec<&str> = args[var_start..].iter()
        .map(|s| s.as_str())
        .collect();

    if var_names.is_empty() {
        // No variable names: set REPLY.
        let _ = state.vars.set("REPLY", &line);
        return 0;
    }

    // Split by IFS and assign to variables (clone to avoid borrow conflict with set).
    let ifs: alloc::string::String = state.vars.get("IFS").unwrap_or(" \t\n").to_string();
    let mut fields: alloc::vec::Vec<alloc::string::String> = alloc::vec::Vec::new();

    if ifs.is_empty() {
        fields.push(line.clone());
    } else {
        let mut current = alloc::string::String::new();
        for ch in line.chars() {
            if ifs.contains(ch) {
                if !current.is_empty() {
                    fields.push(current.clone());
                    current.clear();
                }
            } else {
                current.push(ch);
            }
        }
        if !current.is_empty() {
            fields.push(current);
        }
    }

    // Assign fields to variables. Last variable gets the remainder.
    for (idx, name) in var_names.iter().enumerate() {
        let value = if idx + 1 < var_names.len() {
            fields.get(idx).cloned().unwrap_or_default()
        } else {
            // Last variable: join remaining fields.
            fields[idx..].join(ifs.chars().next().map(|c| c.to_string()).unwrap_or(" ".into()).as_str())
        };
        let _ = state.vars.set(name, &value);
    }

    0
}

// ---------------------------------------------------------------------------
// §2.14: trap [action condition ...]
// ---------------------------------------------------------------------------

/// Signal names `trap` accepts, with the Linux numbers the kernel uses.
const SIGNAL_NAMES: &[(&str, i32)] = &[
    ("EXIT", 0), ("HUP", 1), ("INT", 2), ("QUIT", 3), ("ABRT", 6), ("KILL", 9),
    ("USR1", 10), ("USR2", 12), ("PIPE", 13), ("ALRM", 14), ("TERM", 15),
    ("CHLD", 17), ("CONT", 18), ("STOP", 19), ("TSTP", 20), ("TTIN", 21), ("TTOU", 22),
];

fn signal_number(name: &str) -> Option<i32> {
    if let Some(number) = parse_i32(name) {
        return if (0..64).contains(&number) { Some(number) } else { None };
    }
    let name = name.strip_prefix("SIG").unwrap_or(name);
    SIGNAL_NAMES.iter().find(|(known, _)| *known == name).map(|(_, number)| *number)
}

/// `trap` lists the actions; `trap action condition...` sets one: `-` resets
/// to the default, an empty action ignores the signal, any other text is run
/// by `run_pending_traps` after the signal arrives (or at exit for `EXIT`).
fn builtin_trap(args: &[String], state: &mut ShellState) -> i32 {
    if args.len() == 1 {
        for (signal, action) in &state.traps {
            write_out("trap -- '");
            write_out(action);
            write_out("' ");
            match SIGNAL_NAMES.iter().find(|(_, number)| number == signal) {
                Some((name, _)) => write_out(name),
                None => write_out(&format_i32(*signal)),
            }
            write_out("\n");
        }
        return 0;
    }

    // §2.14 trap: a first operand that is a number means "reset these".
    let (action, conditions) = if parse_i32(&args[1]).is_some() {
        ("-", &args[1..])
    } else {
        (args[1].as_str(), &args[2..])
    };

    let mut status = 0;
    for condition in conditions {
        let signal = match signal_number(condition) {
            Some(signal) => signal,
            None => {
                write_err("sh: trap: ");
                write_err(condition);
                write_err(": bad signal\n");
                status = 1;
                continue;
            }
        };
        state.traps.retain(|(trapped, _)| *trapped != signal);
        let disposition = if action == "-" {
            SignalDisposition::Default
        } else {
            state.traps.push((signal, String::from(action)));
            if action.is_empty() { SignalDisposition::Ignore } else { SignalDisposition::Trap }
        };
        if signal > 0 {
            crate::set_signal_disposition(signal, disposition, state.is_interactive);
        }
    }
    status
}

// ---------------------------------------------------------------------------
// §2.14: times
// ---------------------------------------------------------------------------

fn builtin_times() -> i32 {
    // No getrusage syscall coverage yet — output zeroes.
    // POSIX format: "<user-shell> <sys-shell>\n<user-children> <sys-children>"
    write_out("0m0.000s 0m0.000s\n0m0.000s 0m0.000s\n");
    0
}

// ---------------------------------------------------------------------------
// Background jobs: jobs, wait [%n | pid ...], fg [%n]
// ---------------------------------------------------------------------------

// waitpid options (Linux values, as in the kernel).
const WNOHANG: i32 = 1;
const WCONTINUED: i32 = 8;
const EINTR: i64 = -4;
const SIGTERM: i32 = 15;
const SIGHUP: i32 = 1;
const SIGCONT: i32 = 18;

/// Collect the stops and continues of the jobs; remove and return the ones
/// that finished, with their exit status.
fn take_finished_jobs(state: &mut ShellState) -> alloc::vec::Vec<(crate::Job, i32)> {
    let mut finished = alloc::vec::Vec::new();
    let mut index = 0;
    while index < state.jobs.len() {
        let mut raw_status = 0i32;
        let options = WNOHANG | crate::executor::WUNTRACED | WCONTINUED;
        let result = raw::raw_wait(state.jobs[index].pid, &mut raw_status, options);
        let job = &mut state.jobs[index];
        if result == 0 {
            index += 1;
        } else if result > 0 && crate::executor::is_stopped(raw_status) {
            if !job.stopped && state.is_interactive { report_stopped(job); }
            job.stopped = true;
            index += 1;
        } else if result > 0 && raw_status == 0xFFFF {
            job.stopped = false;
            index += 1;
        } else {
            // A negative result means the child is already gone.
            let job = state.jobs.remove(index);
            finished.push((job, crate::executor::decode_wait_status(raw_status)));
        }
    }
    finished
}

fn write_job(write: fn(&str), job: &crate::Job, job_state: &str) {
    write("[");
    write(&format_i32(job.id as i32));
    write("] ");
    write(job_state);
    write("  ");
    write(&job.command);
    write("\n");
}

fn finished_state(status: i32) -> String {
    if status == 0 { String::from("Done") } else { alloc::format!("Exit {}", status) }
}

pub(crate) fn report_stopped(job: &crate::Job) {
    write_job(write_err, job, "Stopped");
}

/// Tell the user about the jobs that finished since the last prompt.
pub fn report_finished_jobs(state: &mut ShellState) {
    if state.jobs.is_empty() { return; }
    for (job, status) in take_finished_jobs(state) {
        if state.is_interactive {
            write_job(write_err, &job, &finished_state(status));
        }
    }
}

fn builtin_jobs(args: &[String], state: &mut ShellState) -> i32 {
    // `jobs -p`: only the process ID of each job, one per line.
    if args.get(1).map(|s| s.as_str()) == Some("-p") {
        for job in &state.jobs {
            write_out(&format_i32(job.pid));
            write_out("\n");
        }
        return 0;
    }
    for (job, status) in take_finished_jobs(state) {
        write_job(write_out, &job, &finished_state(status));
    }
    for job in &state.jobs {
        write_job(write_out, job, if job.stopped { "Stopped" } else { "Running" });
    }
    0
}

/// Index in `state.jobs` of `%n` (job number) or `pid`.
fn find_job(specification: &str, state: &ShellState) -> Option<usize> {
    match specification.strip_prefix('%') {
        Some(number) => {
            let id = parse_i32(number)? as usize;
            state.jobs.iter().position(|job| job.id == id)
        }
        None => {
            let pid = parse_i32(specification)?;
            state.jobs.iter().position(|job| job.pid == pid)
        }
    }
}

/// The job `fg` or `bg` acts on: the one named, or the most recent one.
fn job_operand(args: &[String], name: &str, state: &ShellState) -> Option<usize> {
    let index = match args.get(1) {
        Some(specification) => find_job(specification, state),
        None => state.jobs.len().checked_sub(1),
    };
    if index.is_none() {
        write_err("sh: ");
        write_err(name);
        write_err(": no such job\n");
    }
    index
}

/// Wait for a job to end and remove it. A signal the shell catches ends the
/// wait early with `Err(128 + its number)` (§2.11), and the job stays.
fn wait_for_job(index: usize, state: &mut ShellState) -> Result<i32, i32> {
    let mut raw_status = 0i32;
    if raw::raw_wait(state.jobs[index].pid, &mut raw_status, 0) == EINTR {
        return Err(128 + crate::last_signal());
    }
    state.jobs.remove(index);
    Ok(crate::executor::decode_wait_status(raw_status))
}

fn builtin_wait(args: &[String], state: &mut ShellState) -> i32 {
    if args.len() == 1 {
        while !state.jobs.is_empty() {
            if let Err(status) = wait_for_job(0, state) { return status; }
        }
        return 0;
    }
    let mut last_status = 0i32;
    for specification in &args[1..] {
        last_status = match find_job(specification, state) {
            Some(index) => match wait_for_job(index, state) {
                Ok(status) => status,
                Err(status) => return status,
            },
            // §2.15 wait: an unknown process counts as exited with 127.
            None => 127,
        };
    }
    last_status
}

/// `fg [%n]`: continue the job in the foreground, with the terminal.
fn builtin_fg(args: &[String], state: &mut ShellState) -> i32 {
    let index = match job_operand(args, "fg", state) {
        Some(index) => index,
        None => return 1,
    };
    let pid = state.jobs[index].pid;
    write_out(&state.jobs[index].command);
    write_out("\n");
    if state.job_control { raw::raw_tcsetpgrp(0, pid); }
    raw::raw_kill(-pid, SIGCONT);
    let raw_status = crate::executor::wait_foreground(pid, state);
    if crate::executor::is_stopped(raw_status) {
        state.jobs[index].stopped = true;
        report_stopped(&state.jobs[index]);
    } else {
        state.jobs.remove(index);
    }
    crate::executor::decode_wait_status(raw_status)
}

/// `bg [%n]`: continue a stopped job in the background.
fn builtin_bg(args: &[String], state: &mut ShellState) -> i32 {
    let index = match job_operand(args, "bg", state) {
        Some(index) => index,
        None => return 1,
    };
    let job = &mut state.jobs[index];
    job.stopped = false;
    raw::raw_kill(-job.pid, SIGCONT);
    write_out(&alloc::format!("[{}] {} &\n", job.id, job.command));
    0
}

/// `kill [-s signal | -signal] pid | %job ...`: a job is signalled as a
/// process group. A stopped job also gets SIGCONT after SIGTERM or SIGHUP,
/// so that it can act on them.
fn builtin_kill(args: &[String], state: &mut ShellState) -> i32 {
    let (signal_name, operands) = match args.get(1).map(|arg| arg.as_str()) {
        Some("-s") => (args.get(2).map_or("", |name| name.as_str()), args.get(3..).unwrap_or(&[])),
        Some(arg) if arg.starts_with('-') => (&arg[1..], &args[2..]),
        _ => ("TERM", args.get(1..).unwrap_or(&[])),
    };
    let signal = match signal_number(signal_name) {
        Some(signal) => signal,
        None => {
            write_err("sh: kill: invalid signal: ");
            write_err(signal_name);
            write_err("\n");
            return 1;
        }
    };
    if operands.is_empty() {
        write_err("usage: kill [-s signal | -signal] pid | %job ...\n");
        return 1;
    }
    let mut status = 0;
    for operand in operands {
        let target = if operand.starts_with('%') {
            find_job(operand, state).map(|index| (-state.jobs[index].pid, state.jobs[index].stopped))
        } else {
            parse_i32(operand).map(|pid| (pid, false))
        };
        let result = match target {
            Some((pid, stopped)) => {
                let result = raw::raw_kill(pid, signal);
                if result == 0 && stopped && (signal == SIGTERM || signal == SIGHUP) {
                    raw::raw_kill(pid, SIGCONT);
                }
                result
            }
            None => -3, // ESRCH
        };
        if result < 0 {
            write_err("sh: kill: ");
            write_err(operand);
            write_err(match result {
                -1 => ": Operation not permitted\n",
                -3 => ": No such process\n",
                _ => ": cannot send the signal\n",
            });
            status = 1;
        }
    }
    status
}

// ---------------------------------------------------------------------------
// test expression / [ expression ]
// ---------------------------------------------------------------------------

/// `(mode, size, owner uid, owner gid)` of `path`; of the link itself when
/// `follow_links` is false.
fn file_status(path: &str, follow_links: bool) -> Option<(u32, u64, u32, u32)> {
    const AT_FDCWD: i32 = -100;
    const AT_SYMLINK_NOFOLLOW: i32 = 0x100;
    // Layout written by the kernel's sys_fstatat: st_mode u32 at offset 16,
    // st_uid at 24, st_gid at 28, st_size u64 at 40.
    let mut buffer = [0u8; 128];
    let flags = if follow_links { 0 } else { AT_SYMLINK_NOFOLLOW };
    if raw::raw_fstatat(AT_FDCWD, c_path(path).as_ptr(), buffer.as_mut_ptr(), flags) < 0 {
        return None;
    }
    let field = |offset: usize| u32::from_le_bytes([buffer[offset], buffer[offset + 1], buffer[offset + 2], buffer[offset + 3]]);
    let mut size = [0u8; 8];
    size.copy_from_slice(&buffer[40..48]);
    Some((field(16), u64::from_le_bytes(size), field(24), field(28)))
}

fn file_test(operator: u8, path: &str) -> bool {
    const S_IFMT: u32 = 0o170000;
    let (mode, size, owner, group) = match file_status(path, operator != b'L') {
        Some(status) => status,
        None => return false,
    };
    let permitted = |bit: u32| {
        let user = raw::raw_geteuid();
        if user == 0 {
            // The superuser passes every check but executing a file nobody may execute.
            bit != 0o1 || mode & 0o111 != 0 || mode & S_IFMT == 0o040000
        } else if user == owner {
            mode & (bit << 6) != 0
        } else if raw::raw_getegid() == group {
            mode & (bit << 3) != 0
        } else {
            mode & bit != 0
        }
    };
    match operator {
        b'e' => true,
        b'f' => mode & S_IFMT == 0o100000,
        b'd' => mode & S_IFMT == 0o040000,
        b'p' => mode & S_IFMT == 0o010000,
        b'L' => mode & S_IFMT == 0o120000,
        b's' => size > 0,
        b'r' => permitted(0o4),
        b'w' => permitted(0o2),
        b'x' => permitted(0o1),
        _ => false,
    }
}

fn builtin_test(args: &[String]) -> i32 {
    let operands = if args[0] == "[" {
        if args.last().map(String::as_str) != Some("]") {
            write_err("sh: [: missing ']'\n");
            return 2;
        }
        &args[1..args.len() - 1]
    } else {
        &args[1..]
    };
    match crate::test_expression::evaluate(operands, &file_test) {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(message) => {
            write_err("sh: ");
            write_err(&args[0]);
            write_err(": ");
            write_err(message);
            write_err("\n");
            2
        }
    }
}

// ---------------------------------------------------------------------------
// printf format [argument ...]
// ---------------------------------------------------------------------------

fn builtin_printf(args: &[String]) -> i32 {
    let format_text = match args.get(1) {
        Some(format_text) => format_text,
        None => {
            write_err("sh: printf: usage: printf format [arguments]\n");
            return 2;
        }
    };
    let (output, failed) = crate::printf::format_output(format_text, &args[2..]);
    // Arguments hold non-UTF-8 bytes in their text form; turn them back into bytes.
    let output = crate::encode_name_text(&crate::decode_name_bytes(&output));
    raw::raw_write(1, output.as_ptr(), output.len());
    if failed {
        write_err("sh: printf: invalid argument\n");
        return 1;
    }
    0
}

// ---------------------------------------------------------------------------
// local name[=value] ...
// ---------------------------------------------------------------------------

fn builtin_local(args: &[String], state: &mut ShellState) -> i32 {
    if state.function_depth == 0 {
        write_err("sh: local: not in a function\n");
        return 1;
    }
    let mut status = 0;
    for arg in &args[1..] {
        let (name, value) = match parse_assignment(arg) {
            Some((name, value)) => (name, Some(value)),
            None => (arg.as_str(), None),
        };
        let result = if is_valid_name(name) {
            state.vars.declare_local(name, value, state.function_depth)
        } else {
            Err("not a valid identifier")
        };
        if let Err(message) = result {
            write_err("sh: local: ");
            write_err(name);
            write_err(": ");
            write_err(message);
            write_err("\n");
            status = 1;
        }
    }
    status
}

// ---------------------------------------------------------------------------
// (( expression ))
// ---------------------------------------------------------------------------

/// Status 0 if the expression is non-zero, 1 if it is zero or invalid.
fn builtin_arithmetic(args: &[String], state: &mut ShellState) -> i32 {
    let expression = args.get(1).map(String::as_str).unwrap_or("");
    match crate::expand::arithmetic_evaluate(expression, state) {
        Ok(value) => (value == 0) as i32,
        Err(message) => {
            write_err("sh: ((: ");
            write_err(message);
            write_err("\n");
            1
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

pub(crate) fn parse_i32(s: &str) -> Option<i32> {
    let mut result: i32 = 0;
    let mut negative = false;
    let mut chars = s.chars();
    let first = chars.next()?;
    if first == '-' {
        negative = true;
    } else if let Some(d) = first.to_digit(10) {
        result = d as i32;
    } else {
        return None;
    }
    for character in chars {
        let digit = character.to_digit(10)? as i32;
        result = result.checked_mul(10)?.checked_add(digit)?;
    }
    Some(if negative { -result } else { result })
}
