// sh/traps.rs — the trap table, without the signal plumbing
//
// Spec: POSIX.1-2017 XCU §2.14 `trap`, §2.12 Shell Execution Environment.
//
// The table is `ShellState::traps`: `(signal number, action)` pairs, where
// signal 0 is the EXIT condition and an empty action means "ignore". This
// file holds the rules that only read or rewrite that table, so that the
// host tests (sh-tests/tests/traps.rs) can check them. Installing handlers
// and running actions stays in main.rs (`set_signal_disposition`,
// `run_pending_traps`) and builtins.rs (`builtin_trap`).

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;

/// Signal names `trap` and `kill` accept, with the Linux numbers the kernel uses.
pub const SIGNAL_NAMES: &[(&str, i32)] = &[
    ("EXIT", 0), ("HUP", 1), ("INT", 2), ("QUIT", 3), ("ABRT", 6), ("KILL", 9),
    ("USR1", 10), ("USR2", 12), ("PIPE", 13), ("ALRM", 14), ("TERM", 15),
    ("CHLD", 17), ("CONT", 18), ("STOP", 19), ("TSTP", 20), ("TTIN", 21), ("TTOU", 22),
];

/// The number of a condition written as a number (0 to 63) or a name, with
/// or without the `SIG` prefix.
pub fn signal_number(name: &str) -> Option<i32> {
    if !name.is_empty() && name.bytes().all(|byte| byte.is_ascii_digit()) {
        let number: i32 = name.parse().ok()?;
        return if (0..64).contains(&number) { Some(number) } else { None };
    }
    let name = name.strip_prefix("SIG").unwrap_or(name);
    SIGNAL_NAMES.iter().find(|(known, _)| *known == name).map(|(_, number)| *number)
}

/// What `trap` with no operands writes: one `trap -- action condition` line
/// per trap. §2.14 requires the output to be "suitable for reinput to the
/// shell", so `eval "$(trap)"` restores the traps: the action is single-quoted
/// and each `'` inside it is written as `'\''` (close, escaped quote, reopen).
pub fn listing(traps: &[(i32, String)]) -> String {
    let mut output = String::new();
    for (signal, action) in traps {
        output.push_str("trap -- '");
        output.push_str(&action.replace('\'', "'\\''"));
        output.push_str("' ");
        match SIGNAL_NAMES.iter().find(|(_, number)| number == signal) {
            Some((name, _)) => output.push_str(name),
            None => output.push_str(&alloc::format!("{}", signal)),
        }
        output.push('\n');
    }
    output
}

/// §2.12: "A subshell environment shall be created as a duplicate of the
/// shell environment, except that signal traps that are not being ignored
/// shall be set to the default action." Removes the caught traps (EXIT
/// included: a subshell does not run its parent's EXIT action) and keeps
/// the ignored ones, which `trap` in the subshell still lists. Returns the
/// signals whose disposition the caller must set back to the default.
pub fn reset_for_subshell(traps: &mut Vec<(i32, String)>) -> Vec<i32> {
    let reset: Vec<i32> = traps.iter()
        .filter(|(_, action)| !action.is_empty())
        .map(|(signal, _)| *signal)
        .collect();
    traps.retain(|(_, action)| action.is_empty());
    reset
}

/// §2.14 trap: traps are reset when a subshell starts, "except in the case
/// of a command substitution containing only a single trap command, when the
/// traps need not be altered. Implementations may check for this case using
/// only lexical analysis". This is that check, so that `saved=$(trap)` sees
/// the parent's traps: the text is one simple command named `trap`, with no
/// operator (`;`, `|`, `&&`, a redirection, ...) and no other command.
pub fn is_lone_trap_command(text: &str) -> bool {
    use crate::lexer::{strip_quote_markers, tokenize, Token};
    let tokens = match tokenize(text) {
        Ok(tokens) => tokens,
        Err(_) => return false,
    };
    let mut words = tokens.iter().filter(|token| **token != Token::Newline);
    let is_trap = matches!(words.next(), Some(Token::Word(word)) if strip_quote_markers(word) == "trap");
    is_trap && words.all(|token| matches!(token, Token::Word(_)))
        && !text.trim().contains('\n') // a second line would be a second command
}
