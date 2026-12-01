# Debt: shell (`sh`)

The shell is `userspace/programs/sh/src/` (`main.rs` is the read loop, `executor.rs` runs the parsed tree); its host unit tests are `userspace/programs/sh-tests`.
What counts as debt, and how to add an item: [README](README.md).

### A shell reading a pipe counts as interactive

- Where: `userspace/programs/sh/src/main.rs` `ShellState::init` (`is_interactive: true`) and `_start`.
- Limitation: every `sh` started without operands is interactive, also when its standard input is a pipe or a file (`printf 'cmd\n' | su`). POSIX makes a shell interactive only with `-i` or when standard input and standard error are terminals.
- Impact: such a shell prints prompts and job notices into the output, keeps running after an expansion error, and ignores SIGQUIT and SIGTERM like a login shell.
- Fix: set `is_interactive` from `isatty(0) && isatty(2)` (or `-i`), once `TIOCGWINSZ` stops succeeding on pipes (see the drivers debt "Programs cannot tell the terminal from a pipe").
- Issue: none yet.
