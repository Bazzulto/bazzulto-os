# coreutils: the standard command-line tools

This crate builds Bazzulto's command-line utilities: `ls`, `cat`, `cp`,
`grep`, `sed`, `tar`, `ps` and about seventy others. Each tool is its own
`no_std` executable in `src/bin/`, installed as `/system/bin/<name>`. They
share one small library, `src/lib.rs`, for argument parsing, file access,
error messages and file metadata. The tools talk to the kernel only through
the Bazzulto Standard Library (BSL) crate `Bazzulto.System`; they do not use
musl. Shell built-ins (`cd`, `export`, `jobs`, ...) are not here; they live in
[`../sh`](../sh/README.md). Which POSIX options each tool supports is tracked
in [COREUTILS.md](COREUTILS.md).

New to the code base? Read the root [ARCHITECTURE.md](../../../ARCHITECTURE.md)
first, and [boot-to-shell](../../../docs/explanation/walkthroughs/boot-to-shell.md)
for how the shell that runs these tools is started. Terms are defined in the
[glossary](../../../docs/glossary.md).

## Start reading here

1. `src/bin/cat.rs` `_start`: the shape every tool follows. It calls
   `bazzulto_system::init_with_args_envp`, splits options with
   `parse_options`, loops over operands, reports errors with `write_error`,
   and ends with `raw::raw_exit`. Each binary also defines its own
   `#[panic_handler]`.
2. `src/lib.rs` `parse_options`: POSIX-style option parsing used by almost
   every tool (bundled flags, `-o value`, `--`, `-` as an operand).
3. `src/lib.rs` `open_input`, `read_chunks`, `copy_descriptor`: how tools read
   files and standard input, retrying after a signal (`read_retrying`).
4. `src/lib.rs` `FileStatus`, `file_status`, `target_status`: file metadata
   (lstat and stat semantics), used by `ls`, `stat`, `find`, `cp`, `tar`.

## The tools

| Area | Tools |
|---|---|
| Files and directories | `ls`, `cp`, `mv`, `rm`, `rmdir`, `mkdir`, `ln`, `touch`, `chmod`, `chown`, `stat`, `find`, `du`, `df`, `mktemp`, `readlink`, `realpath`, `basename`, `dirname`, `sync` |
| Text | `cat`, `head`, `tail`, `wc`, `sort`, `uniq`, `cut`, `paste`, `tr`, `nl`, `comm`, `diff`, `grep`, `sed`, `strings`, `od`, `cksum`, `tee` |
| Paging and terminal | `more`, `less`, `clear`, `stty`, `tput`, `tty` |
| Archives and raw data | `tar` (ustar format), `dd` |
| Scripting | `echo`, `printf`, `test` (also installed as `[`), `expr`, `seq`, `xargs`, `true`, `false`, `yes`, `sleep`, `env`, `time`, `which` |
| Processes and system | `ps`, `kill`, `uptime`, `uname`, `hostname`, `date`, `reboot`, `shutdown` |
| Users | `id`, `whoami`, `su` (its password hash is `../accounts/src/password.rs`, compiled in with `#[path]`; it reads the password from `/dev/tty` with `password_prompt::read_passwords`, like `passwd`; `passwd`, `useradd` and `groups` are in [`../accounts`](../accounts/README.md)) |
| Test programs | `hello`, `readhome` (installed in `/data/test`, not `/system/bin`; they exercise the Binary Permission Model) |

`echo`, `printf`, `test`, `pwd` and `kill` also exist as shell built-ins. The
shell runs its built-in unless the command is given by path
(`/system/bin/printf`). The shell leaves `kill -l` to this `kill`.

### `tput` without terminfo

Elsewhere `tput` looks a capability up in the terminfo entry of `$TERM`. Bazzulto has one terminal, `bzdisplayd`, so `src/bin/tput.rs` writes the strings itself, and only sequences bzdisplayd understands ([escape spec](../../../docs/specs/bzdisplayd-escapes.md)):

| Capability | Output |
|---|---|
| `clear` | `ESC[H ESC[2J` |
| `cup ROW COL` | `ESC[<ROW+1>;<COL+1>H` (terminfo is zero-based, CSI one-based) |
| `cols`, `lines` | the window size from `TIOCGWINSZ` (stdout, then stdin, then stderr), as `stty size` |
| `bold`, `sgr0` | `ESC[1m`, `ESC[m` |
| `setaf N`, `setab N` | `ESC[3Nm` / `ESC[4Nm` for 0-7, `ESC[9(N-8)m` / `ESC[10(N-8)m` for 8-15, `ESC[38;5;Nm` / `ESC[48;5;Nm` for 16-255 (as xterm-256color) |
| `el` | `ESC[K` |
| `civis`, `cnorm` | `ESC[?25l`, `ESC[?25h` |
| `smcup`, `rmcup` | `ESC[?1049h`, `ESC[?1049l` |

Exit status as ncurses `tput`: 2 for a missing or bad operand (a color outside 0-255), 4 for an unknown capability. Tested by the `tput: *` cases in `tests/run_qemu.py`.

## Shared helpers in `src/lib.rs`

| Helper | Purpose |
|---|---|
| `args`, `parse_options`, `expand_count_shorthand` | Command line: argument list, POSIX option splitting, `-5` as `-n 5` for `head`/`tail`. |
| `write_stdout`, `write_stderr`, `write_all`, `write_error`, `die`, `strerror` | Output and error messages in the form `tool: subject: message`. |
| `c_path`, `open_file`, `open_input`, `close_input`, `read_retrying`, `read_chunks`, `read_input`, `read_file` | Reading files and standard input. |
| `copy_descriptor`, `copy_file`, `same_file`, `split_lines` | Copying data and splitting text. |
| `FileStatus`, `file_status`, `target_status`, `mode_string`, `FILE_TYPE_*` | File metadata and `drwxr-xr-x` formatting. |
| `directory_entries`, `base_name`, `join_path`, `current_directory`, `canonical_path` | Directories and path names. |
| `apply_mode` | Octal and symbolic (`u+x,go-w`) mode operands for `chmod` and `find`. |
| `IdentityDatabase` | User and group names from the passwd and group files, for `ls -l`, `id`, `chown`, `stat`, `find`, `tar`, `whoami`. |
| `password_prompt::read_passwords` (`src/password_prompt.rs`) | Ask for passwords on `/dev/tty` with echo off, restoring the terminal mode on every exit path and terminating signal. Used by `su` and by `passwd` (accounts crate). |
| `find_in_path`, `all_in_path`, `run_command`, `MAXIMUM_EXEC_ARGUMENTS` | Finding and running programs, for `xargs`, `find -exec`, `time`, `env`, `which`. |
| `is_terminal` | Whether a descriptor is a terminal. |

Two modules are shared by a subset of tools:

- `src/regex.rs` `Regex`: POSIX basic and extended regular expressions for
  `grep` and `sed`. A backtracking matcher on an explicit heap stack, so a
  long line cannot overflow the call stack.
- `src/ustar.rs`: ustar header encoding for `tar`, and `src/find_glob.rs`
  `glob_match` for `find -name`. Both are pulled into their binary with
  `#[path]` and make no system calls, so host tests can include them.

## Who calls it, and what it calls

- Called by: the shell (`sh`), which finds them through `PATH`
  (`/system/bin`); `xargs`, `find` and `time` run other tools through
  `run_command`. The editor [`../edit`](../edit/README.md) depends on this
  crate as a library.
- Calls: `bazzulto_system::raw` (system call wrappers),
  `bazzulto_system::environment` (`Environment`, `SpecialFile` for the passwd
  and group files), `bazzulto_system::name_bytes` (non-UTF-8 file names), and
  the `Bazzulto.IO` crate (`bazzulto_io::getmounts` for `df` and `sync`).

## Contracts

- **Errors are negative errno values.** Helpers return `Result<_, i64>` with
  the raw negative value from the kernel; `strerror` maps it to text.
- **`open_input` and `close_input` pair up.** `"-"` means standard input, and
  `close_input` never closes descriptor 0.
- **Exit statuses follow POSIX**: 0 success, 1 (or the tool's documented
  value) on failure, 127 command not found and 126 not executable from
  `run_command`, `128 + N` for death by signal N.
- **`open` flags are Linux values** (`O_WRONLY`, `O_CREAT`, `O_TRUNC`,
  `O_APPEND` in `lib.rs`), as the kernel expects.
- **Installation is automatic.** The `Makefile` installs every extension-less
  file in the userspace build directory to `/system/bin` (`_BSL_ALL_BINS`),
  except the names in `BSL_BIN_EXCLUDE`. A new tool needs only a file in
  `src/bin/` (Cargo discovers it even without a `[[bin]]` entry).

## Testing

Host unit tests for `regex.rs`, `find_glob.rs` and `ustar.rs` are in
`userspace/programs/coreutils-tests`:

```bash
cargo test --manifest-path userspace/Cargo.toml -p coreutils-tests
```

Each tool also has end-to-end cases (`"coreutils: ..."`, `"newtools: ..."`)
in `tests/run_qemu.py` `CASES`, run by `make test`.

## Files

| File | Role |
|---|---|
| `src/lib.rs` | Shared helpers (table above). |
| `src/regex.rs` | POSIX regular expressions for `grep` and `sed`. |
| `src/find_glob.rs` | Shell-pattern matching for `find -name`. |
| `src/ustar.rs` | ustar archive headers for `tar`. |
| `src/bin/<tool>.rs` | One executable per tool, entry point `_start`. |
| `Cargo.toml` | Crate and (most of) the `[[bin]]` targets. |
| `COREUTILS.md` | POSIX utility checklist and option coverage. |
| `build.rs` | Links with `userspace/bsl.ld` so `PT_LOAD` segments are 4 KiB aligned, as the kernel ELF loader requires. |

## Limitations

- `exec` copies at most 64 arguments (`MAXIMUM_EXEC_ARGUMENTS`), so `xargs`
  batches its input to fit (bz-6v8).
- `tput` knows only bzdisplayd's sequences and has no terminfo database: `TERM` is not read.
- `*at` system calls with directory descriptors, the `access()` mode and `..`
  in relative symlink targets are incomplete in the kernel (bz-65y).
- `regex.rs` matches leftmost with greedy choices, not POSIX
  leftmost-longest.
