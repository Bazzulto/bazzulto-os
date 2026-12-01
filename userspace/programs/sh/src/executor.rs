// sh/executor.rs — POSIX §2.9 Shell Commands execution
//
// Spec: https://pubs.opengroup.org/onlinepubs/9799919799.2024edition/utilities/sh.html
//
// §2.9.1   Simple Commands: assignments, words, redirects
// §2.9.1.2 Variable Assignments: scoping rules
// §2.9.1.3 No Command Name
// §2.9.1.4 Command Search and Execution order
// §2.9.1.6 Non-built-in Utility Execution + ENOEXEC heuristic
// §2.9.2   Pipelines: `!` negation; pipefail exit status
// §2.9.3   Lists: &&, ||, ;, & (background)
// §2.9.4.1 Grouping: ( subshell ) and { group ; }
// §2.9.4.2 For loop: for name [in words]; do body; done
// §2.7     Redirection (all 8 operators, on any file descriptor)
// §2.8.2   Exit Status: 127 = not found, 126 = not executable

extern crate alloc;

use alloc::vec::Vec;
use alloc::string::String;
use bazzulto_system::raw;

use crate::parser::{
    CompoundList, Pipeline, SimpleCommand, Redirect, Separator,
    TAG_SUBSHELL, TAG_GROUP, TAG_FOR, TAG_IF, TAG_WHILE, TAG_UNTIL, TAG_CASE,
    TAG_BODY, TAG_THEN, TAG_ELIF, TAG_ELSE, TAG_FI, TAG_CASE_ITEM, TAG_ESAC,
    TAG_FUNCDEF,
    deserialize_list,
};
use crate::{ShellState, write_err};
use crate::builtins::try_builtin;
use crate::expand::{expand_word, expand_word_nosplit, pattern_matches};
use crate::vars::parse_assignment;

/// exec's error when argv and envp exceed ARG_MAX (negated errno).
const E2BIG: i64 = -7;

// ---------------------------------------------------------------------------
// §2.9.3 AND-OR list: && and ||
// ---------------------------------------------------------------------------
//
// AND-OR evaluation is handled at the list level. The `CompoundList` is a
// flat array of `AndOrItem`s where each item's `separator` describes the
// *operator that follows it*. We walk the list in order:
//
//   - After `&&`: execute next only if last_status == 0
//   - After `||`: execute next only if last_status != 0
//   - After `;` / end: always execute next
//   - After `&`: already async; always continue

/// Execute a `CompoundList` respecting AND/OR short-circuit evaluation.
pub fn execute_compound_list(list: &CompoundList, state: &mut ShellState) -> i32 {
    let mut last_status = 0i32;
    let mut skip_next = false;

    let n = list.len();
    for (idx, item) in list.iter().enumerate() {
        if crate::interrupted() { return 130; }
        if skip_next {
            skip_next = false;
            // Still need to check whether *this* item's separator means we
            // skip or run the one after it.
            // Actually we just need to propagate the skip correctly.
            // For `A && B || C`: if A fails, skip B (&&), run C (||).
            // We propagate by checking the current item's separator against
            // the (already updated) last_status.
            // Since we skipped running this item, last_status is unchanged;
            // so we re-evaluate the skip for the next one.
            let sep = &item.separator;
            match sep {
                Separator::And => { if last_status != 0 { skip_next = true; } }
                Separator::Or  => { if last_status == 0 { skip_next = true; } }
                _ => {}
            }
            continue;
        }

        // §2.14 -n: read commands but do not execute.
        if state.option_noexec {
            continue;
        }

        // §2.8.1 errexit: a failure is ignored in a negated pipeline and in
        // every part of an AND-OR list but the last.
        let errexit_exempt = item.pipeline.negate
            || matches!(item.separator, Separator::And | Separator::Or);
        if errexit_exempt { state.errexit_suppressed += 1; }
        let status = if item.separator == Separator::Amp {
            execute_pipeline_async(&item.pipeline, state)
        } else {
            execute_pipeline_sync(&item.pipeline, state)
        };
        if errexit_exempt { state.errexit_suppressed -= 1; }

        last_status = status;
        state.last_exit_status = last_status;
        if !state.heredoc_helpers.is_empty() { reap_heredoc_helpers(state); }
        crate::run_pending_traps(state);

        // Propagate return / break / continue signals immediately.
        if state.return_signal.is_some() {
            return last_status;
        }
        if !matches!(state.loop_signal, crate::LoopSignal::None) {
            return last_status;
        }

        if state.option_errexit && last_status != 0
            && !errexit_exempt && state.errexit_suppressed == 0
        {
            crate::exit_shell(state, last_status);
        }

        // Determine whether to skip the next item.
        if idx + 1 < n {
            match &item.separator {
                Separator::And => { if last_status != 0 { skip_next = true; } }
                Separator::Or  => { if last_status == 0 { skip_next = true; } }
                _ => {}
            }
        }
    }

    last_status
}

// ---------------------------------------------------------------------------
// §2.9.2 Pipeline execution
// ---------------------------------------------------------------------------

/// Execute a pipeline synchronously (foreground). Returns exit status.
pub fn execute_pipeline_sync(pipeline: &Pipeline, state: &mut ShellState) -> i32 {
    // With job control the stages of a pipeline are one job: a process that
    // leads their process group runs them.
    let status = if state.job_control && pipeline.commands.len() > 1 {
        match fork_pipeline(pipeline, false, state) {
            Some(pid) => foreground_job(pid, pipeline_text(pipeline), state),
            None => 1,
        }
    } else {
        run_pipeline(pipeline, state, false)
    };
    // §2.9.2: `!` negates the exit status.
    if pipeline.negate {
        if status == 0 { 1 } else { 0 }
    } else {
        status
    }
}

/// Execute a pipeline asynchronously (background `&`). Returns 0.
///
/// §2.9.3: The shell shall not wait for the pipeline to complete.
/// `$!` is set to the PID of the process that runs the pipeline (§2.5.2),
/// which is also recorded as a job for `jobs`, `wait` and `fg`.
pub fn execute_pipeline_async(pipeline: &Pipeline, state: &mut ShellState) -> i32 {
    // Its own process group, even without job control: Ctrl-C at the prompt
    // or on a foreground command must not reach the job.
    let pid = match fork_pipeline(pipeline, true, state) {
        Some(pid) => pid,
        None => return 1,
    };
    state.last_background_pid = Some(pid);
    let id = add_job(state, pid, pipeline_text(pipeline), false);
    if state.is_interactive {
        crate::builtins::write_notice(&alloc::format!("[{}] {}\n", id, pid));
    }
    0
}

/// Fork a child that runs a job, or part of one. With job control, or with
/// `own_group` for a background job, the child leads its own process group.
fn fork_job(own_group: bool, state: &mut ShellState) -> i64 {
    let foreground_job = !own_group && state.job_control;
    let own_group = own_group || state.job_control;
    let pid = raw::raw_fork();
    if pid < 0 {
        write_err("sh: fork failed\n");
    } else if pid == 0 {
        if own_group { raw::raw_setpgid(0, 0); }
        // The child may run before the shell's tcsetpgrp in wait_foreground;
        // taking the terminal itself keeps an early read from getting SIGTTIN.
        if foreground_job { raw::raw_tcsetpgrp(0, raw::raw_getpid() as i32); }
        state.enter_job();
    } else if own_group {
        // Also from the shell: the group must exist before tcsetpgrp or `kill %n`.
        raw::raw_setpgid(pid as i32, 0);
    }
    pid
}

/// Fork the process that runs `pipeline` as a job and return its pid.
fn fork_pipeline(pipeline: &Pipeline, own_group: bool, state: &mut ShellState) -> Option<i32> {
    let pid = fork_job(own_group, state);
    if pid == 0 {
        // A lone external command replaces this process.
        state.exec_in_place = true;
        let status = run_pipeline(pipeline, state, true);
        crate::exit_shell(state, status);
    }
    if pid < 0 { None } else { Some(pid as i32) }
}

/// Add a job to the job table and return its number.
pub(crate) fn add_job(state: &mut ShellState, pid: i32, command: String, stopped: bool) -> usize {
    let id = state.jobs.iter().map(|job| job.id).max().unwrap_or(0) + 1;
    state.jobs.push(crate::Job { id, pid, command, stopped, inherited: false });
    id
}

/// The pipeline as shown by `jobs`.
fn pipeline_text(pipeline: &Pipeline) -> String {
    let commands: Vec<String> = pipeline.commands.iter().map(|command| {
        // A compound command is serialized behind a tag word (see parser.rs).
        if command.words.first().map_or(false, |word| word.starts_with('\0')) {
            return String::from("(compound command)");
        }
        let words: Vec<String> = command.words.iter()
            .map(|word| crate::lexer::strip_quote_markers(word)).collect();
        words.join(" ")
    }).collect();
    commands.join(" | ")
}

const EINTR: i64 = -4;
/// waitpid option: also report a child that stopped (Linux value, as in the kernel).
pub(crate) const WUNTRACED: i32 = 2;

/// waitpid for `pid` that goes on when a signal handler interrupts it.
/// Returns the wait status.
pub(crate) fn wait_child(pid: i32, options: i32) -> i32 {
    let mut raw_status = 0i32;
    while raw::raw_wait(pid, &mut raw_status, options) == EINTR {}
    raw_status
}

/// True for the wait status of a stopped child.
pub(crate) fn is_stopped(raw_status: i32) -> bool {
    raw_status & 0xFF == 0x7F
}

/// Wait for the foreground job `pid` to end, or with job control to stop,
/// while its process group has the terminal. Returns the wait status.
pub(crate) fn wait_foreground(pid: i32, state: &ShellState) -> i32 {
    if !state.job_control { return wait_child(pid, 0); }
    // The terminal mode the job starts with, to put back if it dies.
    let mut terminal_mode = [0u8; TERMIOS_SIZE];
    let have_terminal_mode = raw::raw_tcgetattr(0, terminal_mode.as_mut_ptr()) == 0;
    raw::raw_tcsetpgrp(0, pid);
    let raw_status = wait_child(pid, WUNTRACED);
    raw::raw_tcsetpgrp(0, state.shell_pid as i32);
    // Ctrl-C went to the job, not to the shell: stop the command line too.
    if raw_status & 0x7F == crate::SIGINT { crate::mark_interrupted(); }
    if !is_stopped(raw_status) && raw_status & 0x7F != 0 {
        if have_terminal_mode { raw::raw_tcsetattr(0, TCSANOW, terminal_mode.as_ptr()); }
        reset_terminal_screen();
    }
    raw_status
}

/// `struct termios` as the kernel lays it out (drivers/tty.rs), and
/// tcsetattr's "now" action (Linux value).
const TERMIOS_SIZE: usize = 48;
const TCSANOW: i32 = 0;

/// After a foreground job died by a signal, put the screen back in case the
/// job could not: a full-screen program (edit, less) restores the terminal
/// on catchable signals, but SIGKILL gives it no chance. Leave the
/// alternate screen, show the cursor and reset the text attributes. Each
/// is harmless when the job changed nothing: bzdisplayd ignores
/// `ESC[?1049l` on the main screen, like xterm. The termios mode (raw
/// keyboard) is put back by the caller, as ksh and bash do.
fn reset_terminal_screen() {
    write_err("\x1b[?1049l\x1b[?25h\x1b[m");
}

/// `wait_foreground`; a job that stops joins the job table.
fn foreground_job(pid: i32, command: String, state: &mut ShellState) -> i32 {
    let raw_status = wait_foreground(pid, state);
    if is_stopped(raw_status) {
        add_job(state, pid, command, true);
        if let Some(job) = state.jobs.last() { crate::builtins::report_stopped(job); }
    }
    decode_wait_status(raw_status)
}

/// Inner pipeline runner shared by sync and async paths.
///
/// `state.pipefail`: if set, the exit status of a multi-stage pipeline is
/// that of the rightmost command that failed (non-zero), or 0 if all succeeded.
///
/// `leads_job`: this process was forked by `fork_pipeline` to run the
/// pipeline as one job, and the shell watches only this process. A job is
/// stopped when any of its processes is (§2.11), so when a stage stops (say
/// `kill -STOP` on it) this process stops itself too, and the shell's
/// `jobs` shows the job Stopped. `fg`/`bg` continue the whole process
/// group, this process included, which then goes on waiting.
fn run_pipeline(pipeline: &Pipeline, state: &mut ShellState, leads_job: bool) -> i32 {
    let commands = &pipeline.commands;
    let n = commands.len();

    if n == 0 { return 0; }

    // Single command fast path.
    if n == 1 {
        return execute_command(&commands[0], state);
    }

    // Multi-stage pipeline: create n-1 pipes.
    let mut pipe_fds: Vec<[i32; 2]> = Vec::with_capacity(n - 1);
    for _ in 0..n - 1 {
        let mut fd_pair = [0i32; 2];
        if raw::raw_pipe(fd_pair.as_mut_ptr()) < 0 {
            write_err("sh: pipe: failed to create pipe\n");
            return 1;
        }
        pipe_fds.push(fd_pair);
    }

    let mut pids: Vec<i32> = Vec::with_capacity(n);
    let mut statuses: Vec<i32> = Vec::with_capacity(n);

    // §2.9.2: every stage runs in its own subshell, all stages concurrently.
    for (index, cmd) in commands.iter().enumerate() {
        let in_fd  = if index == 0     { 0 } else { pipe_fds[index - 1][0] };
        let out_fd = if index == n - 1 { 1 } else { pipe_fds[index][1] };

        let pid = raw::raw_fork();
        if pid == 0 {
            state.enter_subshell();
            state.exec_in_place = true;
            if in_fd != 0 { raw::raw_dup2(in_fd, 0); }
            if out_fd != 1 { raw::raw_dup2(out_fd, 1); }
            // Drop the inherited pipe ends so readers see EOF.
            for pipe in &pipe_fds {
                raw::raw_close(pipe[0]);
                raw::raw_close(pipe[1]);
            }
            let status = execute_command(cmd, state);
            crate::exit_shell(state, status);
        }
        if pid < 0 { write_err("sh: fork failed\n"); }
        pids.push(pid as i32);

        if index > 0 { raw::raw_close(pipe_fds[index - 1][0]); }
        if index < n - 1 { raw::raw_close(pipe_fds[index][1]); }
    }

    let mut last_status = 0i32;
    let mut any_failed  = false;
    for (i, pid) in pids.iter().enumerate() {
        if *pid >= 0 {
            let s = decode_wait_status(wait_stage(*pid, leads_job));
            statuses.push(s);
            if i == n - 1 { last_status = s; }
            if s != 0 { any_failed = true; }
        } else {
            statuses.push(0);
        }
    }

    // §2.9.2 pipefail option: if set, the exit status is that of the
    // rightmost command that failed, or 0 if all commands succeeded.
    if state.pipefail && any_failed {
        // Return the exit status of the rightmost failed command.
        for s in statuses.iter().rev() {
            if *s != 0 { return *s; }
        }
    }

    last_status
}

/// Wait for one stage of a pipeline to end. With `leads_job`, a stage that
/// stops stops this process as well (see `run_pipeline`); the kernel reports
/// each stop once, and a continued stage is not reported again without
/// WCONTINUED, so after SIGCONT the wait simply goes on.
fn wait_stage(pid: i32, leads_job: bool) -> i32 {
    const SIGSTOP: i32 = 19;
    if !leads_job { return wait_child(pid, 0); }
    loop {
        let raw_status = wait_child(pid, WUNTRACED);
        if !is_stopped(raw_status) { return raw_status; }
        raw::raw_kill(raw::raw_getpid() as i32, SIGSTOP);
    }
}

// ---------------------------------------------------------------------------
// Single command execution
// ---------------------------------------------------------------------------

/// Execute one command of a pipeline in this process.
///
/// A compound command is recognized by the synthetic tag in `words[0]`; all
/// but the subshell run in the shell itself with their redirections applied
/// for their duration.
fn execute_command(cmd: &SimpleCommand, state: &mut ShellState) -> i32 {
    let exec_in_place = core::mem::take(&mut state.exec_in_place);
    if let Some(tag) = cmd.words.first().map(|w| w.as_str()).filter(|w| w.starts_with('\0')) {
        if tag == TAG_FUNCDEF { return execute_funcdef(cmd, state); }
        let redirects = expand_redirects(&cmd.redirects, state);
        if tag == TAG_SUBSHELL { return execute_subshell(cmd, &redirects, state); }
        return with_redirects(&redirects, state, false, |state| match tag {
            TAG_GROUP => execute_group(cmd, state),
            TAG_FOR   => execute_for(cmd, state),
            TAG_IF    => execute_if(cmd, state),
            TAG_WHILE => execute_while(cmd, state, false),
            TAG_UNTIL => execute_while(cmd, state, true),
            TAG_CASE  => execute_case(cmd, state),
            _ => 0,
        });
    }

    // §2.9.1.1 step 4: expand assignments.
    let mut assignments: Vec<(String, String)> = Vec::new();
    for raw_assign in &cmd.assignments {
        if let Some((name, raw_value)) = parse_assignment(raw_assign.as_str()) {
            let expanded_value = expand_word_nosplit(raw_value, state);
            assignments.push((name.into(), expanded_value));
        }
    }

    // §2.9.1.1 step 2: expand words.
    let mut expanded_words: Vec<String> = Vec::new();
    for word in &cmd.words {
        let fields = expand_word(word.as_str(), state);
        expanded_words.extend(fields);
    }

    // §2.7: expand redirect filenames.
    let expanded_redirects = expand_redirects(&cmd.redirects, state);

    // §2.8.1: an expansion error fails the command without running it.
    if core::mem::take(&mut state.expansion_failed) {
        return 1;
    }

    // §2.14 -x: trace — print PS4 + expanded command to stderr.
    if state.option_xtrace && !expanded_words.is_empty() {
        let ps4 = state.vars.get("PS4").map(String::from).unwrap_or_else(|| "+ ".into());
        write_err(ps4.as_str());
        for (i, w) in expanded_words.iter().enumerate() {
            if i > 0 { write_err(" "); }
            write_err(w.as_str());
        }
        write_err("\n");
    }

    // §2.9.1.3: No command name after expansion.
    if expanded_words.is_empty() {
        return execute_no_command(&assignments, &expanded_redirects, state);
    }

    let cmd_name: String = expanded_words[0].clone();

    // §2.9.1.2: Special built-ins — assignments affect the current env.
    if is_special_builtin(cmd_name.as_str()) {
        for (name, value) in &assignments {
            if let Err(e) = state.vars.set(name.as_str(), value.as_str()) {
                write_err("sh: ");
                write_err(name.as_str());
                write_err("=: ");
                write_err(e);
                write_err("\n");
                return 1;
            }
        }
        let expanded_cmd = SimpleCommand {
            assignments: Vec::new(),
            words:       expanded_words,
            redirects:   expanded_redirects,
        };
        return run_builtin(&expanded_cmd, &[], state);
    }

    let expanded_cmd = SimpleCommand {
        assignments: Vec::new(),
        words:       expanded_words,
        redirects:   expanded_redirects,
    };

    // §2.9.1.4 step 1c: Shell functions.
    let func_body_words = state.functions.iter()
        .find(|(n, _)| n.as_str() == cmd_name.as_str())
        .map(|(_, w)| w.clone());
    if let Some(body_words) = func_body_words {
        return with_redirects(&expanded_cmd.redirects, state, false, |state| {
            execute_function_call(&body_words, &expanded_cmd.words[1..], &assignments, state)
        });
    }

    // §2.9.1.4 step 1d: Regular built-ins. `kill -l` is left to the
    // external kill, which owns the signal name table.
    let lists_signals = cmd_name == "kill" && expanded_cmd.words.get(1).is_some_and(|arg| arg == "-l");
    if crate::builtins::is_builtin(cmd_name.as_str()) && !lists_signals {
        return run_builtin(&expanded_cmd, &assignments, state);
    }

    // §2.9.1.4 step 1e / §2.9.1.6: External command via PATH search + exec.
    fork_and_exec_expanded(&expanded_cmd, &assignments, state, exec_in_place)
}

/// Run a built-in in the shell itself, so that `cd dir > log` or
/// `read x < file` change the shell. Its redirections and the assignments in
/// front of it last only for the command. (A pipeline stage is already in its
/// own process when it gets here.)
fn run_builtin(cmd: &SimpleCommand, assignments: &[(String, String)], state: &mut ShellState) -> i32 {
    // §2.14 exec: without a command, its redirections stay in the shell.
    let keep_redirections = cmd.words[0] == "exec";
    with_redirects(&cmd.redirects, state, keep_redirections, |state| {
        let saved_variables: Vec<(&str, Option<String>)> = assignments.iter().map(|(name, value)| {
            let previous = state.vars.get(name).map(String::from);
            let _ = state.vars.set(name, value);
            (name.as_str(), previous)
        }).collect();

        let status = try_builtin(&cmd.words, state).unwrap_or(0);

        for (name, previous) in saved_variables {
            let _ = match previous {
                Some(value) => state.vars.set(name, &value),
                None => state.vars.unset(name),
            };
        }
        status
    })
}

/// §2.9.1.3: Execute a simple command that has no command name.
fn execute_no_command(
    assignments: &[(String, String)],
    redirects: &[Redirect],
    state: &mut ShellState,
) -> i32 {
    for (name, value) in assignments {
        if let Err(e) = state.vars.set(name.as_str(), value.as_str()) {
            write_err("sh: ");
            write_err(name.as_str());
            write_err("=: ");
            write_err(e);
            write_err("\n");
            return 1;
        }
    }
    // The redirections are still performed (`> file` creates the file).
    with_redirects(redirects, state, false, |_| 0)
}

// ---------------------------------------------------------------------------
// §2.9.4.1 Subshell and Group
// ---------------------------------------------------------------------------

/// Execute a `( compound-list )` subshell.
///
/// §2.9.4.1: The compound-list is executed in a subshell environment — all
/// variable assignments and shell option changes are local to the subshell.
fn execute_subshell(cmd: &SimpleCommand, redirects: &[Redirect], state: &mut ShellState) -> i32 {
    let (list, _) = deserialize_list(&cmd.words, 1); // skip TAG_SUBSHELL

    let pid = fork_job(false, state);
    if pid < 0 { return 1; }
    if pid == 0 {
        if apply_redirects(redirects, false).is_err() { crate::exit_shell(state, 1); }
        let status = execute_compound_list(&list, state);
        crate::exit_shell(state, status);
    }
    foreground_job(pid as i32, String::from("(compound command)"), state)
}

/// Execute a `{ compound-list ; }` group in the current shell environment.
///
/// §2.9.4.1: Unlike a subshell, a group command executes in the current
/// environment. Variable assignments and cd affect the current shell.
fn execute_group(cmd: &SimpleCommand, state: &mut ShellState) -> i32 {
    let (list, _) = deserialize_list(&cmd.words, 1); // skip TAG_GROUP
    execute_compound_list(&list, state)
}

// ---------------------------------------------------------------------------
// §2.9.4.2 For loop
// ---------------------------------------------------------------------------

/// Execute a `for name [in words]; do body; done` loop.
///
/// §2.9.4.2: For each word in the word list (or in `"$@"` if omitted),
/// assign it to the loop variable and execute the body.
fn execute_for(cmd: &SimpleCommand, state: &mut ShellState) -> i32 {
    // Deserialize: words[0] = TAG_FOR, words[1] = variable, words[2] = "none" | "some:N",
    // words[3..3+N] = word list, then TAG_BODY, then body list.
    let words = &cmd.words;
    let mut i = 1usize;

    let variable = words.get(i).cloned().unwrap_or_default();
    i += 1;

    let word_spec = words.get(i).map(|s| s.as_str()).unwrap_or("none");
    i += 1;

    let iteration_words: Vec<String> = if word_spec == "none" {
        // §2.9.4.2: If no `in` clause, iterate over positional parameters.
        state.positional_params.clone()
    } else if let Some(count_str) = word_spec.strip_prefix("some:") {
        let count = count_str.parse::<usize>().unwrap_or(0);
        let mut raw_words: Vec<String> = Vec::new();
        for _ in 0..count {
            raw_words.push(words.get(i).cloned().unwrap_or_default());
            i += 1;
        }
        // §2.9.4.2: Each word in the list is expanded before use.
        let mut expanded: Vec<String> = Vec::new();
        for w in &raw_words {
            expanded.extend(expand_word(w.as_str(), state));
        }
        expanded
    } else {
        Vec::new()
    };

    // Expect TAG_BODY sentinel.
    if words.get(i).map(|s| s.as_str()) == Some(TAG_BODY) {
        i += 1;
    }

    let (body, _) = deserialize_list(words, i);

    state.loop_depth += 1;
    let mut last_status = 0i32;
    for word in &iteration_words {
        if crate::interrupted() { break; }
        // §2.9.4.2: Set the loop variable in the current environment.
        let _ = state.vars.set(variable.as_str(), word.as_str());

        last_status = execute_compound_list(&body, state);

        // Check for break/continue signals.
        match &state.loop_signal {
            crate::LoopSignal::Break(1) => {
                state.loop_signal = crate::LoopSignal::None;
                break;
            }
            crate::LoopSignal::Break(n) if *n > 1 => {
                let n = n - 1;
                state.loop_signal = crate::LoopSignal::Break(n);
                break;
            }
            crate::LoopSignal::Continue(1) => {
                state.loop_signal = crate::LoopSignal::None;
                // continue to next iteration
            }
            crate::LoopSignal::Continue(n) if *n > 1 => {
                let n = n - 1;
                state.loop_signal = crate::LoopSignal::Continue(n);
                break;
            }
            _ => {}
        }
    }
    state.loop_depth -= 1;

    last_status
}

// ---------------------------------------------------------------------------
// §2.9.4.4 If conditional
// ---------------------------------------------------------------------------

/// Execute an `if cond; then body; [elif cond; then body;] [else body;] fi` command.
///
/// Serialization consumed (words[0] = TAG_IF already checked):
///   TAG_IF <cond-list> TAG_THEN <then-list>
///   [TAG_ELIF <cond-list> TAG_THEN <then-list>] ...
///   [TAG_ELSE <else-list>]
///   TAG_FI
fn execute_if(cmd: &SimpleCommand, state: &mut ShellState) -> i32 {
    let words = &cmd.words;
    let mut i = 1usize; // skip TAG_IF

    // Parse and evaluate condition.
    let (cond_list, consumed) = deserialize_list(words, i);
    i += consumed;

    // Expect TAG_THEN.
    if words.get(i).map(|s| s.as_str()) == Some(TAG_THEN) { i += 1; }

    let cond_status = execute_condition(&cond_list, state);

    if cond_status == 0 {
        // Condition succeeded — execute the then-body.
        let (then_list, _) = deserialize_list(words, i);
        return execute_compound_list(&then_list, state);
    }

    // Skip the then-body: find TAG_ELIF / TAG_ELSE / TAG_FI.
    let (_, consumed) = deserialize_list(words, i);
    i += consumed;

    // Walk elif clauses.
    loop {
        match words.get(i).map(|s| s.as_str()) {
            Some(TAG_FI) | None => return 0,
            Some(TAG_ELSE) => {
                i += 1; // skip TAG_ELSE
                let (else_list, _) = deserialize_list(words, i);
                return execute_compound_list(&else_list, state);
            }
            Some(TAG_ELIF) => {
                i += 1; // skip TAG_ELIF
                let (elif_cond, consumed) = deserialize_list(words, i);
                i += consumed;
                if words.get(i).map(|s| s.as_str()) == Some(TAG_THEN) { i += 1; }
                let elif_status = execute_condition(&elif_cond, state);
                if elif_status == 0 {
                    let (elif_body, _) = deserialize_list(words, i);
                    return execute_compound_list(&elif_body, state);
                }
                // Skip elif body.
                let (_, consumed) = deserialize_list(words, i);
                i += consumed;
            }
            _ => { i += 1; } // skip unknown tag
        }
    }
}

/// Run the condition of `if`, `elif`, `while` or `until`: `set -e` does not
/// apply to a failure there (§2.8.1).
fn execute_condition(list: &CompoundList, state: &mut ShellState) -> i32 {
    state.errexit_suppressed += 1;
    let status = execute_compound_list(list, state);
    state.errexit_suppressed -= 1;
    status
}

// ---------------------------------------------------------------------------
// §2.9.4.5/.6 While/Until loop
// ---------------------------------------------------------------------------

/// Execute a `while cond; do body; done` or `until cond; do body; done` loop.
///
/// Serialization: TAG_WHILE|TAG_UNTIL <cond-list> TAG_BODY <body-list>
fn execute_while(cmd: &SimpleCommand, state: &mut ShellState, is_until: bool) -> i32 {
    let words = &cmd.words;
    let mut i = 1usize; // skip tag

    // Deserialize condition and body once (static structure).
    let (cond_list, consumed) = deserialize_list(words, i);
    i += consumed;
    if words.get(i).map(|s| s.as_str()) == Some(TAG_BODY) { i += 1; }
    let (body_list, _) = deserialize_list(words, i);

    state.loop_depth += 1;
    let mut last_status = 0i32;

    loop {
        if crate::interrupted() { break; }
        let cond_status = execute_condition(&cond_list, state);
        // while: continue if cond_status == 0; until: continue if cond_status != 0
        let should_run = if is_until { cond_status != 0 } else { cond_status == 0 };
        if !should_run { break; }

        last_status = execute_compound_list(&body_list, state);

        // Check loop control signal.
        match &state.loop_signal {
            crate::LoopSignal::Break(1) => {
                state.loop_signal = crate::LoopSignal::None;
                break;
            }
            crate::LoopSignal::Break(n) if *n > 1 => {
                let n = n - 1;
                state.loop_signal = crate::LoopSignal::Break(n);
                break;
            }
            crate::LoopSignal::Continue(1) => {
                state.loop_signal = crate::LoopSignal::None;
                // Continue to next iteration.
            }
            crate::LoopSignal::Continue(n) if *n > 1 => {
                let n = n - 1;
                state.loop_signal = crate::LoopSignal::Continue(n);
                break;
            }
            _ => {}
        }
    }

    state.loop_depth -= 1;
    last_status
}

// ---------------------------------------------------------------------------
// §2.9.4.3 Case conditional
// ---------------------------------------------------------------------------

/// Execute a `case word in pattern) body;; ... esac` command.
///
/// Serialization: TAG_CASE <subject> [TAG_CASE_ITEM <N> p1..pN TAG_BODY <body> sep] ... TAG_ESAC
fn execute_case(cmd: &SimpleCommand, state: &mut ShellState) -> i32 {
    let words = &cmd.words;
    let mut i = 1usize; // skip TAG_CASE

    // Expand subject.
    let raw_subject = words.get(i).cloned().unwrap_or_default();
    i += 1;
    let subject = expand_word_nosplit(&raw_subject, state);

    let mut last_status = 0i32;
    let mut matched = false;

    loop {
        match words.get(i).map(|s| s.as_str()) {
            Some(TAG_ESAC) | None => break,
            Some(TAG_CASE_ITEM) => {
                i += 1;
                let pattern_count: usize = words.get(i)
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                i += 1;

                let mut patterns: Vec<String> = Vec::new();
                for _ in 0..pattern_count {
                    patterns.push(words.get(i).cloned().unwrap_or_default());
                    i += 1;
                }

                if words.get(i).map(|s| s.as_str()) == Some(TAG_BODY) { i += 1; }

                let (body_list, consumed) = deserialize_list(words, i);
                i += consumed;

                // Separator: ";;" | ";&" | ";;&"
                let sep = words.get(i).cloned().unwrap_or(";;".into());
                if !sep.starts_with('\x00') { i += 1; } // skip non-tag separator string

                if !matched {
                    // Check if any pattern matches the subject.
                    let any_match = patterns.iter().any(|p| {
                        let expanded = expand_word_nosplit(p, state);
                        pattern_matches(&expanded, &subject)
                    });

                    if any_match {
                        matched = true;
                        last_status = execute_compound_list(&body_list, state);

                        match sep.as_str() {
                            ";;" => break, // stop matching
                            ";&" => { /* fall through — run next clause body without testing */ }
                            ";;&" => { matched = false; } // try next pattern
                            _ => break,
                        }
                    }
                } else if sep == ";&" {
                    // Fall-through: execute this clause's body unconditionally.
                    last_status = execute_compound_list(&body_list, state);
                    matched = false; // stop falling through unless next sep is also `;&`
                    match sep.as_str() {
                        ";&" => { matched = true; } // continue fall-through
                        _ => {}
                    }
                }
            }
            _ => { i += 1; } // skip unknown
        }
    }

    last_status
}

// ---------------------------------------------------------------------------
// §2.9.5 Function definition and call
// ---------------------------------------------------------------------------

/// Record a function definition in `state.functions`.
///
/// Serialization: words[0]=TAG_FUNCDEF, words[1]=name, words[2..]=body_words
fn execute_funcdef(cmd: &SimpleCommand, state: &mut ShellState) -> i32 {
    if cmd.words.len() < 3 {
        write_err("sh: invalid function definition\n");
        return 1;
    }
    let name = cmd.words[1].clone();
    let body_words: Vec<String> = cmd.words[2..].to_vec();

    // Replace existing definition if the function was already defined.
    if let Some(entry) = state.functions.iter_mut().find(|(n, _)| n.as_str() == name.as_str()) {
        entry.1 = body_words;
    } else {
        state.functions.push((name, body_words));
    }
    0
}

/// Execute a previously defined shell function.
///
/// §2.9.5: The function body runs in the current environment. Positional
/// parameters are set to the call arguments for the duration of the call.
fn execute_function_call(
    body_words: &[String],
    call_args: &[String],
    assignments: &[(String, String)],
    state: &mut ShellState,
) -> i32 {
    // Apply pre-command variable assignments to the current environment.
    for (name, value) in assignments {
        let _ = state.vars.set(name.as_str(), value.as_str());
    }

    let saved_positional = core::mem::replace(
        &mut state.positional_params,
        call_args.to_vec(),
    );

    let body_cmd = SimpleCommand {
        assignments: Vec::new(),
        words: body_words.to_vec(),
        redirects: Vec::new(),
    };

    state.function_depth += 1;
    let status = execute_command(&body_cmd, state);

    // Consume any pending `return` signal.
    let final_status = if let Some(ret) = state.return_signal.take() {
        ret
    } else {
        status
    };
    state.vars.leave_scope(state.function_depth);
    state.function_depth -= 1;

    state.positional_params = saved_positional;

    final_status
}

// ---------------------------------------------------------------------------
// §2.6.3 Command substitution
// ---------------------------------------------------------------------------

/// Execute `cmd_text` in a subshell and capture its stdout.
///
/// §2.6.3: The output is subjected to field splitting; trailing newlines are
/// stripped. The substitution runs in a fork with stdout redirected to a pipe.
///
/// This function has the signature required by `ShellState::command_sub_fn`.
pub fn command_substitution(cmd_text: &str, state: &mut ShellState) -> String {
    // Parse the command text.
    let tokens = match crate::lexer::tokenize(cmd_text) {
        Ok(t) => t,
        Err(_) => return String::new(),
    };
    let list = match crate::parser::parse_compound_list(&tokens) {
        Ok(l) => l,
        Err(_) => return String::new(),
    };

    // Create a pipe: child writes to write-end, parent reads from read-end.
    let mut pipe_fds = [0i32; 2];
    if raw::raw_pipe(pipe_fds.as_mut_ptr()) < 0 {
        return String::new();
    }
    let read_fd  = pipe_fds[0];
    let write_fd = pipe_fds[1];

    let pid = raw::raw_fork();
    if pid < 0 {
        raw::raw_close(read_fd);
        raw::raw_close(write_fd);
        return String::new();
    }

    if pid == 0 {
        // Child: dup write-end to stdout, close read-end.
        // §2.14 trap: `$(trap)` keeps the parent's traps so it can list them,
        // and must not run the parent's EXIT action when it ends.
        let lone_trap = crate::traps::is_lone_trap_command(cmd_text);
        if !lone_trap { state.enter_subshell(); }
        raw::raw_close(read_fd);
        raw::raw_dup2(write_fd, 1);
        raw::raw_close(write_fd);
        let status = execute_compound_list(&list, state);
        if lone_trap { raw::raw_exit(status); }
        crate::exit_shell(state, status);
    }

    // Parent: close write-end, read from read-end until EOF.
    raw::raw_close(write_fd);

    let mut output_bytes = alloc::vec::Vec::new();
    let mut buf = [0u8; 256];
    loop {
        let n = raw::raw_read(read_fd, buf.as_mut_ptr(), buf.len());
        if n == EINTR { continue; }
        if n <= 0 { break; }
        output_bytes.extend_from_slice(&buf[..n as usize]);
    }
    let mut output = bazzulto_system::name_bytes::decode_name_bytes(&output_bytes);
    raw::raw_close(read_fd);

    let exit_status = decode_wait_status(wait_child(pid as i32, 0));
    state.last_exit_status = exit_status;

    // §2.6.3: strip trailing newlines.
    let trimmed = output.trim_end_matches('\n').trim_end_matches('\r');
    String::from(trimmed)
}

// ---------------------------------------------------------------------------
// §2.9.1.2: Special built-in classification
// ---------------------------------------------------------------------------

fn is_special_builtin(name: &str) -> bool {
    matches!(name,
        ":" | "." | "break" | "continue" | "eval" | "exec" | "exit" |
        "export" | "readonly" | "return" | "set" | "shift" | "times" |
        "trap" | "unset"
    )
}

// ---------------------------------------------------------------------------
// §2.9.1.6: fork + exec for external commands
// ---------------------------------------------------------------------------

/// Fork and exec a non-built-in utility.
///
/// Parent emits 127 before forking if PATH search fails.
/// ENOEXEC heuristic: re-exec via `sh` if the file starts with `#!`.
fn fork_and_exec_expanded(
    cmd: &SimpleCommand,
    assignments: &[(String, String)],
    state: &mut ShellState,
    in_place: bool,
) -> i32 {
    if cmd.words.is_empty() { return 0; }

    let path = match resolve_command_with_path(&cmd.words[0], state) {
        Some(p) => p,
        None => {
            write_err("sh: ");
            write_err(cmd.words[0].as_str());
            write_err(": command not found\n");
            return 127;
        }
    };

    let pid = if in_place { 0 } else { fork_job(false, state) };
    if pid < 0 { return 1; }

    if pid == 0 {
        for (name, value) in assignments {
            let _ = state.vars.set(name.as_str(), value.as_str());
            state.vars.export(name.as_str());
        }

        if apply_redirects(&cmd.redirects, false).is_err() { raw::raw_exit(1); }

        // The program only inherits the descriptors it was given explicitly,
        // not the shell's own (saved descriptors, pipe ends).
        for fd in 3..64 {
            if !cmd.redirects.iter().any(|redirect| redirect_target(redirect) == fd) {
                raw::raw_close(fd);
            }
        }

        // Build NUL-terminated argv strings and a pointer array.
        let mut argv_strings: alloc::vec::Vec<alloc::vec::Vec<u8>> = cmd.words.iter().map(|w| {
            let mut s = bazzulto_system::name_bytes::encode_name_text(w);
            s.push(0u8);
            s
        }).collect();
        let mut argv_ptrs: alloc::vec::Vec<*const u8> =
            argv_strings.iter().map(|s| s.as_ptr()).collect();
        argv_ptrs.push(core::ptr::null()); // NULL terminator

        // §2.5.3: Build envp from exported variables.
        let (envp_flat, envp_offsets) = state.vars.build_envp();
        let mut envp_ptrs: alloc::vec::Vec<*const u8> =
            envp_offsets.iter().map(|&off| envp_flat[off..].as_ptr()).collect();
        envp_ptrs.push(core::ptr::null());

        let path_buf = crate::c_path(&path);

        if raw::raw_exec(path_buf.as_ptr(), argv_ptrs.as_ptr(), envp_ptrs.as_ptr()) == E2BIG {
            write_err(cmd.words[0].as_str());
            write_err(": Argument list too long\n");
            raw::raw_exit(126);
        }

        // ENOEXEC: check for shebang.
        let mut hdr = [0u8; 2];
        let hdr_fd = raw::raw_open(path_buf.as_ptr(), 0 /* O_RDONLY */, 0);
        let is_script = if hdr_fd >= 0 {
            let n = raw::raw_read(hdr_fd as i32, hdr.as_mut_ptr(), 2);
            raw::raw_close(hdr_fd as i32);
            n == 2 && hdr[0] == b'#' && hdr[1] == b'!'
        } else {
            false
        };

        if is_script {
            let sh_path = b"/system/bin/sh\0";
            // argv: ["sh", path, ...original args from index 1...]
            let mut new_argv_strings: alloc::vec::Vec<alloc::vec::Vec<u8>> = alloc::vec![
                alloc::vec::Vec::from(b"sh\0".as_ref()),
                { let mut s = bazzulto_system::name_bytes::encode_name_text(&path); s.push(0u8); s },
            ];
            for word in cmd.words.iter().skip(1) {
                let mut s = bazzulto_system::name_bytes::encode_name_text(word);
                s.push(0u8);
                new_argv_strings.push(s);
            }
            let mut new_argv_ptrs: alloc::vec::Vec<*const u8> =
                new_argv_strings.iter().map(|s| s.as_ptr()).collect();
            new_argv_ptrs.push(core::ptr::null());
            raw::raw_exec(sh_path.as_ptr(), new_argv_ptrs.as_ptr(), envp_ptrs.as_ptr());
        }
        // suppress unused warnings
        let _ = &argv_strings;

        write_err(cmd.words[0].as_str());
        write_err(": cannot execute\n");
        raw::raw_exit(126);
    }

    foreground_job(pid as i32, cmd.words.join(" "), state)
}

// ---------------------------------------------------------------------------
// Redirect helpers
// ---------------------------------------------------------------------------

fn expand_redirects(redirects: &[Redirect], state: &mut ShellState) -> Vec<Redirect> {
    redirects.iter().map(|redirect| match redirect {
        Redirect::StdinFrom(fd, f)          => Redirect::StdinFrom(*fd,  expand_word_nosplit(f, state)),
        Redirect::StdoutTo(fd, f)           => Redirect::StdoutTo(*fd,   expand_word_nosplit(f, state)),
        Redirect::StdoutAppend(fd, f)       => Redirect::StdoutAppend(*fd, expand_word_nosplit(f, state)),
        Redirect::StdoutNoclobber(fd, f)    => Redirect::StdoutNoclobber(*fd, expand_word_nosplit(f, state)),
        Redirect::DupOut(fd, f)             => Redirect::DupOut(*fd,     expand_word_nosplit(f, state)),
        Redirect::DupIn(fd, f)              => Redirect::DupIn(*fd,      expand_word_nosplit(f, state)),
        Redirect::ReadWrite(fd, f)          => Redirect::ReadWrite(*fd,  expand_word_nosplit(f, state)),
        // The body is a word whose quoting says whether it expands (§2.7.4).
        Redirect::HereDoc(fd, strip, body)  => Redirect::HereDoc(*fd, *strip, expand_word_nosplit(body, state)),
    }).collect()
}

/// The file descriptor a redirection changes: the explicit `n`, else 0 for
/// input operators and 1 for output operators.
fn redirect_target(redirect: &Redirect) -> i32 {
    match redirect {
        Redirect::StdinFrom(fd, _) | Redirect::DupIn(fd, _) | Redirect::ReadWrite(fd, _)
        | Redirect::HereDoc(fd, _, _) => fd.unwrap_or(0) as i32,
        Redirect::StdoutTo(fd, _) | Redirect::StdoutAppend(fd, _) | Redirect::StdoutNoclobber(fd, _)
        | Redirect::DupOut(fd, _) => fd.unwrap_or(1) as i32,
    }
}

/// What a redirection puts on its target descriptor.
enum RedirectSource {
    /// A descriptor opened for this redirection, moved onto the target.
    Opened(i32),
    /// `n>&m` / `n<&m`: a duplicate of descriptor `m` as it is at this point.
    Descriptor(i32),
    /// `n>&-` / `n<&-`.
    Close,
}

fn open_path(path: &str, flags: i32, mode: u32, problem: &str) -> Option<RedirectSource> {
    let fd = raw::raw_open(crate::c_path(path).as_ptr(), flags, mode);
    if fd < 0 {
        write_err("sh: ");
        write_err(path);
        write_err(problem);
        return None;
    }
    Some(RedirectSource::Opened(fd as i32))
}

fn redirect_source(redirect: &Redirect, helpers: &mut Vec<i32>) -> Option<RedirectSource> {
    // Linux open(2) flag values, as the kernel uses them.
    const O_RDONLY: i32 = 0;
    const O_WRONLY: i32 = 1;
    const O_RDWR: i32 = 2;
    const O_CREAT: i32 = 0x40;
    const O_TRUNC: i32 = 0x200;
    const O_APPEND: i32 = 0x400;
    match redirect {
        Redirect::StdinFrom(_, path) =>
            open_path(path, O_RDONLY, 0, ": no such file or directory\n"),
        Redirect::StdoutTo(_, path) | Redirect::StdoutNoclobber(_, path) =>
            open_path(path, O_WRONLY | O_CREAT | O_TRUNC, 0o644, ": cannot create file\n"),
        Redirect::StdoutAppend(_, path) =>
            open_path(path, O_WRONLY | O_CREAT | O_APPEND, 0o644, ": cannot open file\n"),
        Redirect::ReadWrite(_, path) =>
            open_path(path, O_RDWR | O_CREAT, 0o644, ": cannot open file for read/write\n"),
        Redirect::DupIn(_, word) | Redirect::DupOut(_, word) => {
            if word == "-" { return Some(RedirectSource::Close); }
            match parse_fd_word(word) {
                Some(fd) => Some(RedirectSource::Descriptor(fd)),
                None => {
                    write_err("sh: ");
                    write_err(word);
                    write_err(": not a valid file descriptor\n");
                    None
                }
            }
        }
        Redirect::HereDoc(_, _, body) => {
            let fd = heredoc_descriptor(body, helpers);
            if fd < 0 {
                write_err("sh: cannot create here-document\n");
                return None;
            }
            Some(RedirectSource::Opened(fd))
        }
    }
}

/// The read end of a pipe that delivers `body`; negative on failure.
/// A body that may not fit in the pipe is written by a forked process,
/// whose pid is pushed to `helpers`, so that this process never blocks.
fn heredoc_descriptor(body: &str, helpers: &mut Vec<i32>) -> i32 {
    // Well under the kernel's 64 KiB pipe buffer (fs/pipe.rs
    // PIPE_BUFFER_CAPACITY), so a direct write cannot block.
    const DIRECT_WRITE_LIMIT: usize = 16 * 1024;
    let mut pipe_fds = [0i32; 2];
    if raw::raw_pipe(pipe_fds.as_mut_ptr()) < 0 { return -1; }
    let [read_fd, write_fd] = pipe_fds;

    if body.len() <= DIRECT_WRITE_LIMIT {
        raw::raw_write(write_fd, body.as_ptr(), body.len());
    } else {
        let pid = raw::raw_fork();
        if pid == 0 {
            raw::raw_close(read_fd);
            let mut written = 0usize;
            while written < body.len() {
                let count = raw::raw_write(write_fd, body[written..].as_ptr(), body.len() - written);
                if count <= 0 { break; }
                written += count as usize;
            }
            raw::raw_exit(0);
        }
        if pid < 0 {
            raw::raw_close(read_fd);
            raw::raw_close(write_fd);
            return -1;
        }
        helpers.push(pid as i32);
    }
    raw::raw_close(write_fd);
    read_fd
}

/// What `apply_redirects` did, for `with_redirects` to undo.
#[derive(Default)]
struct AppliedRedirects {
    /// `(target, copy of its previous state or -1 if it was closed)`.
    saved: Vec<(i32, i32)>,
    /// Processes that feed large here-documents.
    helpers: Vec<i32>,
}

/// Lowest descriptor the shell uses for its own copies, above the ones a
/// script names in redirections (`exec 3< file`, `2>&1`, ...).
const FIRST_SAVED_DESCRIPTOR: i32 = 10;

/// A copy of `fd` at `FIRST_SAVED_DESCRIPTOR` or above, or -1 if `fd` is
/// not open. The kernel has no F_DUPFD, so lower duplicates are discarded.
fn save_descriptor(fd: i32) -> i32 {
    let mut discarded: Vec<i32> = Vec::new();
    let saved = loop {
        let copy = raw::raw_dup(fd) as i32;
        if copy < 0 || copy >= FIRST_SAVED_DESCRIPTOR { break copy; }
        discarded.push(copy);
    };
    for copy in discarded { raw::raw_close(copy); }
    saved
}

/// Apply `redirects` to this process, left to right (§2.7): each one acts on
/// the descriptors as the previous ones left them, so `> out 2>&1` sends
/// both to `out`. With `record_previous`, the previous state of each target
/// is saved in the result. Returns `Err` with what was done so far, after a
/// message, when a redirection fails.
fn apply_redirects(redirects: &[Redirect], record_previous: bool) -> Result<AppliedRedirects, AppliedRedirects> {
    let mut applied = AppliedRedirects::default();
    for redirect in redirects {
        let target = redirect_target(redirect);
        if record_previous {
            applied.saved.push((target, save_descriptor(target)));
        }
        match redirect_source(redirect, &mut applied.helpers) {
            None => return Err(applied),
            Some(RedirectSource::Close) => { raw::raw_close(target); }
            Some(RedirectSource::Opened(fd)) | Some(RedirectSource::Descriptor(fd)) if fd == target => {}
            Some(RedirectSource::Opened(fd)) => {
                raw::raw_dup2(fd, target);
                raw::raw_close(fd);
            }
            Some(RedirectSource::Descriptor(fd)) => {
                if raw::raw_dup2(fd, target) < 0 {
                    write_err(&alloc::format!("sh: {}: bad file descriptor\n", fd));
                    return Err(applied);
                }
            }
        }
    }
    Ok(applied)
}

/// Run `body` in the shell itself with `redirects` in effect, then put the
/// changed descriptors back (unless `keep_redirections`, for `exec`).
fn with_redirects(
    redirects: &[Redirect],
    state: &mut ShellState,
    keep_redirections: bool,
    body: impl FnOnce(&mut ShellState) -> i32,
) -> i32 {
    if redirects.is_empty() { return body(state); }
    let (applied, succeeded) = match apply_redirects(redirects, true) {
        Ok(applied) => (applied, true),
        Err(applied) => (applied, false),
    };
    let status = if succeeded { body(state) } else { 1 };
    let keep = keep_redirections && succeeded;
    // In reverse, so that a descriptor redirected twice gets its first state.
    for (target, copy) in applied.saved.iter().rev() {
        if !keep {
            if *copy >= 0 { raw::raw_dup2(*copy, *target); } else { raw::raw_close(*target); }
        }
        if *copy >= 0 { raw::raw_close(*copy); }
    }
    // Nobody reads the here-documents any more: a helper still writing would
    // stay blocked on its pipe. After `exec <<EOF` the shell itself reads
    // the document from now on, so the helper must finish writing it; it is
    // reaped later by `reap_heredoc_helpers`.
    const SIGKILL: i32 = 9;
    for pid in applied.helpers {
        if keep {
            state.heredoc_helpers.push(pid);
        } else {
            raw::raw_kill(pid, SIGKILL);
            wait_child(pid, 0);
        }
    }
    status
}

/// Collect the here-document helpers of `exec <<EOF` that have finished, so
/// that none stays a zombie. Called after every command and before every
/// prompt; WNOHANG, so a helper still writing is left for a later call.
pub(crate) fn reap_heredoc_helpers(state: &mut ShellState) {
    const WNOHANG: i32 = 1;
    state.heredoc_helpers.retain(|pid| {
        let mut raw_status = 0i32;
        raw::raw_wait(*pid, &mut raw_status, WNOHANG) == 0
    });
}

fn parse_fd_word(word: &str) -> Option<i32> {
    let mut result: i32 = 0;
    for c in word.chars() {
        let d = c.to_digit(10)? as i32;
        result = result.checked_mul(10)?.checked_add(d)?;
    }
    Some(result)
}

/// §2.8.2: exit status from a POSIX wait status — WEXITSTATUS for a normal
/// exit, 128 + signal number when the child was killed or stopped by a signal.
#[inline]
pub(crate) fn decode_wait_status(raw_status: i32) -> i32 {
    let signal = if is_stopped(raw_status) { (raw_status >> 8) & 0xFF } else { raw_status & 0x7F };
    if signal != 0 { 128 + signal } else { (raw_status >> 8) & 0xFF }
}

// ---------------------------------------------------------------------------
// PATH resolution
// ---------------------------------------------------------------------------

pub(crate) fn resolve_command_with_path(name: &str, state: &ShellState) -> Option<String> {
    if name.contains('/') { return Some(name.into()); }

    let path_var = state.vars.get("PATH").unwrap_or("/system/bin");
    for dir in path_var.split(':') {
        if dir.is_empty() { continue; }
        let mut candidate = String::from(dir);
        if !candidate.ends_with('/') { candidate.push('/'); }
        candidate.push_str(name);
        let fd = raw::raw_open(crate::c_path(&candidate).as_ptr(), 0, 0);
        if fd >= 0 {
            raw::raw_close(fd as i32);
            return Some(candidate);
        }
    }

    None
}
