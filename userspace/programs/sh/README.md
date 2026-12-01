# sh: the POSIX shell

`sh` is Bazzulto's command interpreter, written in `no_std` Rust on top of the
Bazzulto Standard Library (BSL, `Bazzulto.System`). It follows POSIX.1-2024
"Shell Command Language": quoting, parameter, command and arithmetic
expansion, field splitting, globbing, redirections, pipelines, AND-OR lists,
`if`/`for`/`while`/`until`/`case`, functions, traps and job control
(`jobs`, `fg`, `bg`, Ctrl-C, Ctrl-Z). It runs interactively (line editing,
history, Tab completion, which expands a leading `~/`), as
`sh -c 'commands'` or as `sh script [args]`. A `script` without a slash is
read from the current directory first and searched in `PATH` only when it
is not there (POSIX `sh` command_file); `$0` is the script name.
It does not implement aliases, `getopts`, `command`, `type`, `ulimit`,
`umask`, `fc`, `hash` or `set -o vi`/`emacs`; those names are not in
`builtins.rs` `BUILTIN_NAMES`.

New to the code base? Read the root [ARCHITECTURE.md](../../../ARCHITECTURE.md)
first, then [boot-to-shell](../../../docs/explanation/walkthroughs/boot-to-shell.md)
for how `bzinit` ends up starting this program. Terms are defined in the
[glossary](../../../docs/glossary.md).

## Start reading here

1. `src/main.rs` `_start`: the entry point. It calls
   `bazzulto_system::init_with_args_envp`, builds the `ShellState`, and either
   runs `-c`/a script through the `eval` and `.` built-ins or enters the
   interactive loop.
2. `src/main.rs` `shell_main`: the read-eval loop. It calls
   `parser::read_complete_list`, which reads lines (`read_command_line`:
   PS1 for the first, PS2 for the rest) until they form a complete command,
   then `executor::execute_compound_list`. Scripts (`.`, `sh script`) use
   the same reader.
3. `src/executor.rs` `execute_command`: one command. It expands the words
   (`expand::expand_word`), then picks, in POSIX order, a special built-in, a
   function, a regular built-in or an external program
   (`fork_and_exec_expanded`).
4. `src/main.rs` `ShellState`: the central data structure. Variables
   (`VarStore`), positional parameters, `set` options, functions, traps and
   the job table (`Job`) all live here.

## The pipeline: text to processes

```mermaid
flowchart LR
    A["shell_main<br/>(main.rs)"] --> R["parser::read_complete_list"]
    R --> B["lexer::tokenize_with_reader"]
    B -->|"Vec&lt;Token&gt;"| C["parser::parse_compound_list"]
    C -->|"CompoundList"| D["executor::execute_compound_list"]
    D --> E["execute_pipeline_sync /<br/>execute_pipeline_async"]
    E --> F["run_pipeline"]
    F --> G["execute_command"]
    G --> H["expand::expand_word"]
    G --> I["builtins::try_builtin"]
    G --> J["fork_and_exec_expanded"]
```

**Reading a complete command** (`parser.rs` `read_complete_list`). POSIX
§2.10.1: the shell reads a whole command before it runs any of it, and a
command may span lines. After each line the reader lexes and parses what
it has. If the lexer reports an "unterminated" error
(`lexer::is_unterminated`: an open quote, `${`, `$(`, backquote, `((` or a
backslash-newline at the end) or the parser returns `ParseError::NeedMore`
(an unfinished `if`, `while`, ..., or a trailing `|`, `&&`, `||`), it reads
another line with PS2. Here-document bodies read on the way are appended
to the pending text, so the next pass finds them in place. At the end of
the input in the middle of a command it reports a syntax error. Ctrl-C at
the PS2 prompt abandons the command (`read_command_line` returns `None`).

The reader does each line's work once, so a command of n lines costs
time in proportion to n, not n² (a 20 000-line function is read in
milliseconds, `long_compound_command_is_read_in_linear_time`):

- **Lexing from the last safe point.** When the pending text lexes without
  error it ends in a newline outside any quote, `${`, `$(` or `((`, with its
  here-documents read: the lexer is back in its initial state, so the next
  lines lexed alone give the tokens they would give after it. Those tokens
  are kept and their text is dropped; only the lines since that point are
  lexed again (the lines of one open quote, for example).
- **Skipping a parse whose answer is known.** The parser starts from the
  first token each time. When it last stopped because a list inside an open
  compound command (`{`, `do`, `then`, a `case` clause...) wanted its next
  command (`Parser::needs_more_commands`), and the new tokens are only
  complete simple commands (`only_simple_commands`: no reserved word, no
  `(`, `)` or `;;`, nothing left open), it would stop in the same place, so
  it is not run. The closing `}` or `done` brings the parse back.

`incremental_reader_matches_relexing_everything` compares the reader with
the old one (lex and parse all the text after every line) on inputs that
end in a syntax error, an open quote, a here-document and so on: same
result, same lines asked for.

```mermaid
flowchart TD
    L["read a line, append it to the pending text"] --> T["tokenize the pending text"]
    T -->|"unterminated quote, ${, $(, ((, backslash-newline"| L
    T -->|"tokens: kept, pending text dropped"| K{"parser waiting for a command, and only simple commands came?"}
    K -->|"yes"| L
    K -->|"no"| P["parse all the tokens"]
    P -->|"NeedMore"| L
    P -->|"Ok"| X["run the list"]
    T -->|"other error"| E["syntax error"]
    P -->|"Syntax"| E
```

**Lexer** (`src/lexer.rs`). `tokenize_with_reader` turns one line into
`Token`s: `Token::Word`, operators (`Pipe`, `AmpAmp`, `Semi`, ...),
redirections carrying an optional file descriptor number (`RedirOut(Some(2))`
for `2>`) and `Newline`. Here-document bodies are read here, through the
`next_line` callback, because they are the lines that follow the command.
Reserved words such as `if` stay plain words; the parser decides when they
are reserved.

**Quote markers.** Quoting must survive until expansion, because it decides
whether `$x` expands and whether the result is split into fields. The lexer
therefore does not drop quotes. It replaces them with three control
characters inside the `Token::Word` text:

| Constant (`lexer.rs`) | Char | Meaning |
|---|---|---|
| `QUOTE_LITERAL` | `U+0001` | Encloses text from `'...'` or `$'...'`: fully literal. |
| `QUOTE_DOUBLE` | `U+0002` | Toggles a `"..."` region: `$` still expands, the result is not split. |
| `QUOTE_ESCAPE` | `U+0003` | Precedes one backslash-escaped character. |

For example, `echo "$HOME"/'*'` reaches the expander as the word
`\u{2}$HOME\u{2}/\u{1}*\u{1}`. `expand.rs` `expand_to_pieces` consumes the
markers. `lexer.rs` `strip_quote_markers` removes them where the original
text is wanted (the `jobs` listing, for example).

**`${...}` is one word.** Outside quotes the lexer counts the `${` it has
opened (`parameter_depth`); until the matching `}`, blanks and operator
characters belong to the word, so `${r% *}` is not split at the space
(§2.3 rule 5). Quotes inside still become markers. `expand.rs`
`find_close_brace` skips marker regions, so `${x:-'}'}` ends at the right
brace.

**Parser** (`src/parser.rs`). A recursive-descent parser builds a
`CompoundList`: a `Vec<AndOrItem>`, each holding a `Pipeline` (a list of
`SimpleCommand`s) and the `Separator` that follows it (`;`, `&`, `&&`, `||`).
Compound commands (`if`, `for`, `while`, `case`, `( )`, `{ }`, function
definitions) are not separate AST types. They are stored as a
`SimpleCommand` whose first word is a tag that starts with a NUL byte
(`TAG_IF`, `TAG_FOR`, `TAG_FUNCDEF`, ...), followed by the body flattened by
`serialize_list`. The executor rebuilds the body with `deserialize_list`.
Why: a function body is stored in `ShellState::functions` as a word list, and
every compound command fits into a pipeline stage without a second AST type.
The cost is that compound bodies are re-parsed from words each time they run.

**Expander** (`src/expand.rs`). `expand_word` runs the POSIX §2.6 steps in
order: tilde, parameter (`${x:-y}`, `${x#pat}`, ...), command substitution,
arithmetic, field splitting on `IFS`, pathname expansion (globbing), quote
removal. Internally it produces `Piece`s tagged `quoted` or not, so splitting
and globbing skip quoted text. A parameter's value is an unquoted piece
(so `${x}` is split like `$x`), and the word of `${x:-word}` is expanded
only when it is used, keeping its own quoting (`expand_param_op`); a
pattern word (`%`, `#`) matches its quoted characters literally.
`expand_word_nosplit` is the variant for
assignment values and redirection targets. Command substitution calls back
into the executor through `ShellState::command_sub_fn`
(`executor::command_substitution`), which avoids a module cycle.

**Executor** (`src/executor.rs`). `execute_compound_list` walks the list and
applies `&&`/`||` short-circuiting, `set -e`, pending traps, and
`break`/`continue`/`return` (`LoopSignal`, `return_signal`). `run_pipeline`
creates the pipes and forks one child per stage. `execute_command` expands the
command, and `fork_and_exec_expanded` forks, applies the redirections, closes
descriptors 3 to 63 that were not redirected, and calls `raw_exec`. If exec
fails and the file starts with `#!`, it re-executes it with `/system/bin/sh`.
Built-ins run inside the shell (`run_builtin`) with their redirections
applied and undone around them (`with_redirects`), so `cd dir` and
`read x < file` change the shell itself.

## Job control

A job is a command or a pipeline that the interactive shell runs in its own
process group. Only the foreground group may read the terminal and receives
Ctrl-C (SIGINT) and Ctrl-Z (SIGTSTP).

```mermaid
sequenceDiagram
    participant Shell as sh (shell_main)
    participant Child as job (fork_job child)
    participant Kernel
    Shell->>Kernel: setpgid(0,0), tcsetpgrp(0, shell pid)
    Shell->>Child: raw_fork (fork_job)
    Child->>Kernel: setpgid(0,0), tcsetpgrp(0, own pid)
    Shell->>Kernel: tcsetpgrp(0, job pid) (wait_foreground)
    Shell->>Kernel: raw_wait(pid, WUNTRACED)
    Kernel-->>Shell: exited, or stopped by Ctrl-Z
    Shell->>Kernel: tcsetpgrp(0, shell pid)
```

- `shell_main` makes the interactive shell lead its own process group, take
  the terminal with `raw_tcsetpgrp`, and ignore SIGTSTP, SIGTTIN and SIGTTOU.
  `state.job_control` is true only when `tcsetpgrp` succeeded.
- `executor.rs` `fork_job` forks a job. Both the child and the shell call
  `setpgid`, so the group exists whichever runs first. A foreground child also
  takes the terminal itself, so an early read does not get SIGTTIN.
- `ShellState::enter_job` restores the default action of SIGINT, SIGTSTP,
  SIGTTIN and SIGTTOU in the child.
- `wait_foreground` hands the terminal to the job, waits with `WUNTRACED`, and
  takes the terminal back. A stopped job is added to `ShellState::jobs` by
  `foreground_job`. When the job died of a signal, it also puts back the
  terminal mode saved before the job ran and writes `ESC[?1049l ESC[?25h
  ESC[m` (`reset_terminal_screen`): a full-screen program killed with
  SIGKILL cannot leave the alternate screen or raw mode itself.
- A multi-stage pipeline in the foreground is one job: `fork_pipeline` forks
  one process that leads the group and runs `run_pipeline` inside it. A job
  is stopped when any of its processes is (§2.11), and the shell only
  watches the leader, so the leader waits for its stages with `WUNTRACED`
  and stops itself when one stops (`wait_stage`). `fg` and `bg` continue
  the whole group, leader included.
- A command substitution is not a job: its processes stay in the shell's
  group and inherit the shell's ignored SIGTSTP, so Ctrl-Z during
  `echo $(sleep 5)` does nothing, as in dash. Stopping it could not help:
  the shell is blocked reading its output and could not show a prompt.
- A subshell keeps the parent's job table with every job marked
  `inherited` (`ShellState::enter_subshell`): `jobs`, `jobs -p` and
  `kill %n` see them, so `kill $(jobs -p)` works as in bash, but `wait`,
  `fg` and `bg` ignore them, because they are not the subshell's children.
- Background jobs (`&`) always get their own group, even without job control,
  so Ctrl-C at the prompt does not reach them.
- `builtins.rs` `builtin_fg`, `builtin_bg`, `builtin_jobs`, `builtin_wait` and
  `builtin_kill` operate on the job table. `report_finished_jobs` prints
  finished jobs before each prompt.
- The shell itself survives Ctrl-C: `set_signal_disposition` installs
  `on_interrupt` for SIGINT, which sets the `INTERRUPTED` flag that
  `execute_compound_list` checks. A Ctrl-C typed just as a job exits, before
  the shell takes the terminal back, is held by the kernel and reaches the
  shell with its `tcsetpgrp` (`kernel/src/drivers/README.md`, "Job control
  hooks"), so `while true; do id; done` always stops.
- The interactive shell ignores SIGQUIT and SIGTERM (POSIX sh, "Asynchronous
  Events"): Ctrl-\ and a stray `kill` do not end the session. Every process
  it forks gets the default action back (`ShellState::enter_subshell`),
  unless a trap ignores them.

The kernel side of this contract (terminal ownership, SIGTTIN, stops acted on
the way back to user mode) is described in the root `CLAUDE.md` under
"Contracts that are easy to break".

## The prompt on screen

The prompt, the line being edited and the job notices (`[1] 42`,
`[1] Stopped ...`, `[1] Done ...`) go to stderr, as in other shells.
`bzdisplayd` draws stderr in red unless the writer picks a color, and
these are the shell talking, not errors: every interactive shell, a nested
`sh` or the one `su` starts as well as the first, writes `ESC[39m` (the
terminal's default foreground) before them and `ESC[m` after
(`read_command_line`, `builtins.rs` `write_notice`), so the commands'
error output stays red. Password prompts are not the shell's: `su` and
`passwd` write theirs to `/dev/tty`.

### A line longer than the screen

The terminal wraps a line that does not fit on its row, so the line being
edited may cover several rows. The editor keeps track of where the
terminal's cursor is (`LineView` in `main.rs`) as a *cell offset* from the
first cell of the prompt, and turns offsets into rows and columns with the
screen width from `TIOCGWINSZ` (`line_layout.rs`):

```text
  columns = 10, prompt "$ ", line "echo hello world"
  row 0   $ _ e c h o _ h e l        byte i of the line is at offset 2 + i:
  row 1   l o _ w o r l d            row = offset / 10, column = offset % 10
```

- Every move goes through `LineView::move_to`, which writes cursor up or
  down (`ESC[<n>A`, `ESC[<n>B`) and then right or left (`ESC[<n>C`,
  `ESC[<n>D`): Left, Right, Home, End and Ctrl-A/E/B/F cross the wrap.
- Every change of the line goes through `LineView::show`: it redraws from
  the first changed byte to the end, then erases the rest of the screen
  (`ESC[J`), which also clears the row a shorter line no longer reaches
  (Backspace, Delete, Ctrl-K/U/W, a shorter history entry).
- When the text drawn ends exactly at the right margin, the terminal's
  cursor waits there (deferred wrap) instead of being on the next row as
  the arithmetic says; `show` writes a newline to put it there.
- Enter, Ctrl-C, a trap's output and a Tab listing first move the cursor
  below the end of the line (`LineView::leave`), so nothing is drawn over
  its last rows.

### Output that did not end with a newline

The arithmetic above needs the prompt to start at the left margin. After
`printf abc` the cursor is at column 3, so before PS1 the shell writes the
marker zsh calls `PROMPT_SP` (`line_layout::prompt_sp`, written by
`start_prompt_row`): a bold reverse-video `%`, then spaces up to exactly
one row of cells, then `ESC[G` (column 1) and `ESC[K`. From column 0 the
row fills exactly and the cursor waits in the deferred wrap, so `ESC[G`
returns to the start of the same row and `ESC[K` erases the marker; from
any other column the spaces wrap onto a new row, and `abc%` stays above
the prompt, showing where the output was cut. fish does the same. The
alternative, asking the terminal where the cursor is (`ESC[6n`), is not
taken: bzdisplayd answers no queries, and the reply would arrive mixed
with keys typed ahead. The trap redraw (below) writes the marker too.

### A line taller than the screen

When the prompt and the line need more rows than the screen has, the first
rows have scrolled off the top, and `ESC[<n>A` stops at the top row. From
the moment the line is that tall, `LineView::top` records which row of the
line is on the screen's top row: right after the line is drawn to its end,
that end is on the bottom row, because the screen had to scroll to show it
(`line_layout::top_after_drawing`). A move to a row off the screen
(`LineView::move_to`) repaints the whole screen with the screenful of rows
that brings it in with the least scrolling (`line_layout::window_top`,
`LineView::paint_window`: `ESC[2J`, the cells, `ESC[H`), as readline
redraws its display; moves within the screen stay relative. Home on such a
line shows its first rows with the prompt, End its last ones. The prompt is
repainted without its colors.

## Traps

`trap action condition...` (`builtins.rs` `builtin_trap`) stores the action
in `ShellState::traps` and installs `on_trapped_signal`, which only sets a
bit in `PENDING_TRAPS`. `run_pending_traps` runs the actions later, when the
shell is between commands, as POSIX §2.14 asks:

- after each command of a list (`execute_compound_list`), never in the
  middle of a foreground command: the shell keeps waiting for it;
- before each PS1 prompt;
- while the shell waits for a line: the signal interrupts the read with
  EINTR, and `read_key` (interactive) or `read_line` (scripts) runs the
  action at once, on a new row and with the colors any command gets (its
  stderr red), then draws the prompt and the line typed so far again,
  with the cursor where it was (QEMU case `sh: a trap that prints while
  typing redraws the prompt and line` compares the pixels). Output of the
  action that does not end in a newline is followed by the `PROMPT_SP`
  marker and the prompt on a new row, as after any command;
- `wait` returns `128 + N` when a trapped signal arrives (§2.11), and the
  action runs after it.

The EXIT action runs in `exit_shell`, which every exit path takes: `exit`,
the end of the input, `set -e`, an expansion error (`${x:?}`, `set -u`,
division by zero) in a non-interactive shell, and the end of a subshell.

A subshell (§2.12) resets the caught traps to the default action, EXIT
included, and keeps the ignored ones (`traps::reset_for_subshell`). One
exception, from §2.14: a command substitution that is lexically a single
`trap` command keeps the parent's table, so `saved=$(trap)` lists the
parent's traps and `eval "$saved"` restores them
(`traps::is_lone_trap_command`). The listing quotes each action for reinput
(`traps::listing`).

## Who calls it, and what it calls

- Called by: `bzinit`, which starts it from the service file
  `userspace/config/services/shell.service`; by itself for subshells, `$(...)` and scripts;
  by `libc` `system()`/`popen()`, which run `/system/bin/sh -c`
  (`userspace/libraries/libc/patches/musl/src/process/system.c`).
- Calls: only `bazzulto_system::raw` system call wrappers (`raw_fork`,
  `raw_exec`, `raw_wait`, `raw_pipe`, `raw_dup2`, `raw_setpgid`,
  `raw_tcsetpgrp`, `raw_sigaction`, `raw_getdents64`, ...) and
  `bazzulto_system::name_bytes` to carry non-UTF-8 file names as text.
- Programs it starts are found through `PATH` (default `/system/bin`) by
  `resolve_command_with_path`.

## Contracts

- **Quote markers** are the bytes `0x01`, `0x02`, `0x03` inside words. Any
  code that compares or prints a word before expansion must strip them
  (`strip_quote_markers`). A word that really contains these bytes is
  misread.
- **Compound command tags** start with `\0`. `execute_command` and
  `pipeline_text` test `words[0].starts_with('\0')`. `serialize_list` and
  `deserialize_list` must stay in step.
- **`BUILTIN_NAMES` and `try_builtin`** must list the same names. Completion
  and command lookup use the list, dispatch uses the `match`.
- **Wait status** is POSIX-encoded by the kernel: `is_stopped` checks
  `0x7F` in the low byte and `decode_wait_status` turns a signal death into
  `128 + N`.
- **Signal action layout**: `set_signal_disposition` builds the
  `rt_sigaction` structure by hand (handler at offset 0, 152 bytes).
- **Directory reading** goes only through `main.rs` `list_directory`, which
  parses `getdents64` records at fixed offsets. The host tests replace this
  function.
- **`cd` is physical** (`cd -P`; `-L` is accepted and ignored): the operand
  goes to `chdir` unchanged and `PWD` is read back with `getcwd`. The kernel
  resolves `..` against the real tree, so `cd link/..` goes to the parent of
  the link's target and `cd missing/..` fails.
- **Exit statuses** follow POSIX §2.8.2: 127 not found, 126 not executable,
  `128 + N` for signal N, 2 for a syntax error.

## Testing

Host unit tests live in `userspace/programs/sh-tests`. They include the
`sh` source files through `#[path]` and run on the development machine:

```bash
cargo test --manifest-path userspace/Cargo.toml -p sh-tests
```

End-to-end cases are in `tests/run_qemu.py` `CASES`, run by `make test`.
`sh: editing a line that wraps past the screen width` types a line longer
than the screen, moves left over the wrap, deletes and inserts there, goes
Home and End, and compares the rows on a screendump with the same text
printed by `printf`, then again after recalling the line from the history.
`sh: the prompt after output without a newline starts a row` does the same
after `printf abc`, and `sh: a line taller than the screen` recalls a line
of more than rows x columns cells in a nested `sh` and checks the bottom
row, then the top rows after Home, then the bottom row after End.

## Files

| File | Role |
|---|---|
| `src/main.rs` | `_start`, `ShellState`, `Job`, the read-eval loop `shell_main`, line editing (`read_line_interactive`, `complete_word`), history (`~/.bzsh_history`), signal handling and traps. |
| `src/lexer.rs` | Tokens, quote markers, here-documents, `$'...'` escapes. |
| `src/parser.rs` | AST (`SimpleCommand`, `Pipeline`, `AndOrItem`, `Redirect`), recursive-descent parser, compound command tags and their serialization. |
| `src/expand.rs` | Word expansion: tilde, parameters, command substitution, arithmetic (`Arithmetic`), field splitting, globbing. |
| `src/executor.rs` | Lists, pipelines, compound commands, functions, redirections, fork and exec, job control helpers. |
| `src/builtins.rs` | Special and regular built-ins (`cd`, `set`, `trap`, `read`, `jobs`, `fg`, ...). |
| `src/vars.rs` | `VarStore` (exported/readonly flags, `local` scopes), special parameters (`expand_special`), `build_envp`. |
| `src/printf.rs` | Formatting for the `printf` built-in, including `%b` and the `\xHH` / octal escapes (the same rules as `/system/bin/printf`). |
| `src/traps.rs` | The trap table rules: signal names, the `trap` listing, the subshell reset, the `$(trap)` exception. |
| `src/test_expression.rs` | Expression evaluator for `test` / `[`. |
| `src/line_layout.rs` | Where the edited line sits on screen across wraps: the prompt's cells, the moves between two cell offsets, the deferred wrap, the `PROMPT_SP` marker, the screenful shown of a line taller than the screen. Pure: host tests. |
| `build.rs` | Links with `userspace/bsl.ld` so `PT_LOAD` segments are 4 KiB aligned, as the kernel ELF loader requires. |

## Limitations

- `>|` behaves like `>`: there is no `noclobber` option.
- The kernel's `exec` drops arguments beyond 64 entries of 255 bytes, so
  very long command lines are cut (bz-6v8).
