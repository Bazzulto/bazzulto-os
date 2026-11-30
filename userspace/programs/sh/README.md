# sh: the POSIX shell

`sh` is Bazzulto's command interpreter, written in `no_std` Rust on top of the
Bazzulto Standard Library (BSL, `Bazzulto.System`). It follows POSIX.1-2024
"Shell Command Language": quoting, parameter, command and arithmetic
expansion, field splitting, globbing, redirections, pipelines, AND-OR lists,
`if`/`for`/`while`/`until`/`case`, functions, traps and job control
(`jobs`, `fg`, `bg`, Ctrl-C, Ctrl-Z). It runs interactively (line editing,
history, Tab completion), as `sh -c 'commands'` or as `sh script [args]`.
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
2. `src/main.rs` `shell_main`: the read-eval loop. It reads a line, calls
   `lexer::tokenize_with_reader`, then `parser::parse_compound_list`, then
   `executor::execute_compound_list`. A `ParseError::NeedMore` makes it print
   `PS2` and read another line.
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
    A["shell_main<br/>(main.rs)"] --> B["lexer::tokenize_with_reader"]
    B -->|"Vec&lt;Token&gt;"| C["parser::parse_compound_list"]
    C -->|"CompoundList"| D["executor::execute_compound_list"]
    D --> E["execute_pipeline_sync /<br/>execute_pipeline_async"]
    E --> F["run_pipeline"]
    F --> G["execute_command"]
    G --> H["expand::expand_word"]
    G --> I["builtins::try_builtin"]
    G --> J["fork_and_exec_expanded"]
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
and globbing skip quoted text. `expand_word_nosplit` is the variant for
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
  one process that leads the group and runs `run_pipeline` inside it.
- Background jobs (`&`) always get their own group, even without job control,
  so Ctrl-C at the prompt does not reach them.
- `builtins.rs` `builtin_fg`, `builtin_bg`, `builtin_jobs`, `builtin_wait` and
  `builtin_kill` operate on the job table. `report_finished_jobs` prints
  finished jobs before each prompt.
- The shell itself survives Ctrl-C: `set_signal_disposition` installs
  `on_interrupt` for SIGINT, which sets the `INTERRUPTED` flag that
  `execute_compound_list` checks.

The kernel side of this contract (terminal ownership, SIGTTIN, stops acted on
the way back to user mode) is described in the root `CLAUDE.md` under
"Contracts that are easy to break".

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
| `src/printf.rs` | Formatting for the `printf` built-in. |
| `src/test_expression.rs` | Expression evaluator for `test` / `[`. |
| `build.rs` | Links with `userspace/bsl.ld` so `PT_LOAD` segments are 4 KiB aligned, as the kernel ELF loader requires. |

## Limitations

- Interactive gaps: quoted strings cannot span lines at the prompt, a script
  in the current directory needs `./`, completion does not expand `~`, the
  `printf` built-in lacks `%b`, trap actions run at the wrong time, `EXIT` is
  not run on `${x:?}`, subshells lose traps, and `((` must close on the same
  line (bz-673).
- `>|` behaves like `>`: there is no `noclobber` option.
- The kernel's `exec` drops arguments beyond 64 entries of 255 bytes, so
  very long command lines are cut (bz-6v8).
