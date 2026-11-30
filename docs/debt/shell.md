# Debt: shell (`sh`)

The shell is `userspace/programs/sh/src/` (`main.rs` is the read loop, `executor.rs` runs the parsed tree); its host unit tests are `userspace/programs/sh-tests`.
What counts as debt, and how to add an item: [README](README.md).

### Job status of pipelines and command substitution

- Where: `userspace/programs/sh/src/executor.rs` (job table and `jobs`).
- Limitation: a background pipeline (`a | b &`) shows as Running in `jobs` while one stage is stopped, until the process that leads it stops. Commands inside `$(...)` ignore Ctrl-Z.
- Impact: `jobs` misreports; Ctrl-Z during a long substitution does nothing.
- Fix: track every process of a job and report Stopped when any stage stops; run substitutions in the foreground group.
- Issue: none yet.

### `trap` actions run at the wrong time

- Where: `userspace/programs/sh/src/builtins.rs` (`trap`), `main.rs` (where pending traps run).
- Limitation: actions run after the current command and before each prompt, not while the shell waits for a line. `EXIT` does not run when `${x:?}` makes the shell exit. Subshells lose the traps.
- Impact: scripts that clean up on signal or exit leave files behind.
- Fix: run pending traps from the read loop as well; run `EXIT` on every exit path; copy traps into subshells as POSIX.1-2017 §2.14 `trap` requires.
- Issue: bz-673.

### `((` must close on the same line

- Where: `userspace/programs/sh/src/lexer.rs`, `parser.rs`.
- Limitation: an arithmetic command cannot span lines.
- Impact: multi-line `(( ... ))` is a syntax error.
- Fix: let the lexer continue reading until `))`.
- Issue: bz-673.

### `sh script` needs a slash

- Where: `userspace/programs/sh/src/main.rs` (script argument), `.` lookup.
- Limitation: `sh script` without a slash searches only `PATH`, like `.`, and fails; `sh ./script` works.
- Impact: the common `sh install.sh` fails.
- Fix: open the operand as a path first, as POSIX.1-2017 `sh` specifies for the command file.
- Issue: bz-673.

### Quoted strings cannot span lines at the prompt

- Where: `userspace/programs/sh/src/main.rs` (interactive read loop).
- Limitation: an open quote at the end of a line is a syntax error instead of a `PS2` continuation.
- Impact: multi-line strings typed interactively fail.
- Fix: when the lexer reports an unterminated quote, read another line with `PS2`.
- Issue: bz-673.

### A permanent here-document leaves a helper unreaped

- Where: `userspace/programs/sh/src/executor.rs` (here-documents bigger than a pipe buffer are fed by a helper process).
- Limitation: on `exec <<EOF` (a permanent redirection) the helper is never waited for.
- Impact: a zombie for the shell's lifetime.
- Fix: reap the helper from the job table or the `SIGCHLD` path.
- Issue: none yet.

### Completion does not expand `~`

- Where: `userspace/programs/sh/src/main.rs` (tab completion).
- Limitation: `~/` is not expanded before matching.
- Impact: Tab does nothing after `~/`.
- Fix: run tilde expansion on the word before matching.
- Issue: bz-673.

### The `printf` builtin has no `%b`

- Where: `userspace/programs/sh/src/printf.rs` (the coreutils `printf` has it).
- Limitation: `%b` is not implemented in the builtin.
- Impact: scripts that use `printf %b` get different output from the builtin and from `/system/bin/printf`.
- Fix: share the coreutils implementation, or port `%b` and `\c`.
- Issue: bz-673.
