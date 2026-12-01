# edit: the text editor

`edit` is a small full-screen text editor in the style of kilo. Run
`edit [file]`: Ctrl-S saves, Ctrl-Q quits (twice when there are unsaved
changes), Ctrl-F searches. Ctrl-C does not quit: it shows "Ctrl-Q quits,
Ctrl-S saves, Ctrl-F finds" on the message line. Arrows, Home, End, Page Up, Page Down, Backspace
and Delete do what you expect. It shows line numbers, a status bar and a
message line. It edits bytes, one line per row; it has no undo, no
selection, no clipboard, no syntax highlighting and no line wrapping (long
lines scroll horizontally). It is one `no_std` Rust file built on the
Bazzulto Standard Library (BSL) and the `coreutils` helper library.

New to the code base? Read the root [ARCHITECTURE.md](../../../ARCHITECTURE.md)
first, and [boot-to-shell](../../../docs/explanation/walkthroughs/boot-to-shell.md)
for how the shell and the display server that `edit` runs under are started.
Terms are defined in the [glossary](../../../docs/glossary.md).

## Start reading here

1. `src/main.rs` `_start`: reads the file (a missing file starts empty),
   switches the terminal to raw mode, then loops: `Editor::refresh`, read a
   key, `Editor::process_key`.
2. `src/main.rs` `enable_raw_mode`: opens `/dev/tty`, saves its termios
   (terminal settings), clears `ICANON`, `ECHO`, `ISIG`, `IEXTEN`, `ICRNL`
   and `IXON`, and asks the window size with `TIOCGWINSZ`. Raw mode means each
   key press arrives at once, unechoed, and Ctrl-C/Ctrl-S are ordinary bytes.
3. `src/main.rs` `Editor`: the central struct. The file is a
   `Vec<Vec<u8>>` of rows; `cx`/`cy` is the cursor in the file;
   `row_offset`/`column_offset` is the scroll position.
4. `src/main.rs` `Editor::refresh`: builds one frame of escape sequences in
   memory and writes it with a single `write_all`, so the screen does not
   flicker.
5. `src/main.rs` `write_atomically`: how a save works (below).

## Who calls it, and what it calls

- Called by: the user, through the shell (`/system/bin/edit`).
- Calls: `bazzulto_system::raw` (`raw_tcgetattr`, `raw_tcsetattr`,
  `raw_ioctl`, `raw_open`, `raw_fsync`, `raw_chmod`, `raw_rename`,
  `raw_unlink`) and `coreutils` helpers (`read_file`, `open_file`,
  `write_all`, `read_retrying`, `target_status`, `strerror`).
- Output goes to standard output, which is the terminal that `bzdisplayd`
  draws (`userspace/system/bzdisplayd`).

## Contracts

- **Only the escape sequences `bzdisplayd` understands.** `refresh` and
  `restore_terminal` use `ESC[<row>;<col>H`, `ESC[K`, `ESC[2J`, `ESC[H`,
  `ESC[m`, `ESC[?25l`/`ESC[?25h` and `ESC[?1049h`/`ESC[?1049l`. `bzdisplayd` drops anything else, so a
  new sequence must be added there first (see the root `CLAUDE.md`,
  "Display escape sequences").
- **Termios layout.** The editor edits the kernel's `struct termios` as raw
  bytes: four `u32` flag words, then `c_cc` (`TERMIOS_SIZE`,
  `INPUT_FLAGS_OFFSET`, `LOCAL_FLAGS_OFFSET`). The bit values are Linux's
  (`include/uapi/asm-generic/termbits.h`). If the kernel layout in
  `kernel/src/drivers/tty.rs` changes, these constants must change too.
- **The terminal is always restored.** `enable_raw_mode` switches to the
  alternate screen (`ESC[?1049h`), so the editor draws over a blank screen
  while the shell's screen is kept aside. `restore_terminal` puts back the
  saved termios and leaves the alternate screen (`ESC[?1049l`), which brings
  back the shell's screen and cursor as they were. It runs on normal exit
  (Ctrl-Q, end of input), from the `#[panic_handler]` and from the handler
  of SIGHUP, SIGINT, SIGQUIT and SIGTERM (`restore_terminal_and_die`, which
  then dies of the same signal so the shell still sees it); otherwise the
  shell would be left in raw mode on an editor screen. `ISIG` is off, so
  those signals come from another process or a hangup. SIGKILL cannot be
  caught: `sh` resets the screen and the terminal mode after a foreground
  job dies of a signal (`wait_foreground`).
- **Escape sequences arrive whole.** `Keyboard::read_key` reads the bytes
  after `ESC` without a timeout, because the kernel queues a whole sequence
  at once. A lone Esc is recognized when the next byte does not continue a
  sequence; that byte is kept in `Keyboard::pending`.
- **Saving.** `write_atomically` writes `.<name>.edit-tmp` next to the file,
  calls `fsync`, copies the old permissions (`0644` for a new file), and
  renames the temporary file over the original. Every row is written with a
  trailing newline.
- **No window resize.** The size is read once at start; `bzdisplayd` reports
  its text grid with `TIOCSWINSZ` when it starts. The fallback is 24x80.

## Testing

`tests/run_qemu.py` has four `edit:` cases. They type keys through the QEMU
monitor with the `keys:` option (for example
`keys:helo<left>l<end><ret>...<ctrl-s><ctrl-q>`) and check the saved file
with `cksum` and `stat`.

## Files

| File | Role |
|---|---|
| `src/main.rs` | The whole editor: terminal setup, key decoding (`Keyboard`, `Key`), editing (`Editor`), drawing, search, atomic save. |
| `Cargo.toml` | Depends on `bazzulto-system` and `coreutils`. |

## Limitations

- A save is only as atomic as the file system's `rename` (one transaction
  on Btrfs, `BtrfsVolume::rename`).
- The editor draws on the alternate screen, which has no scrollback:
  Shift-PgUp does nothing while it runs (`bzdisplayd` README).
- Control bytes (below `0x20`, and `0x7f`) are shown as `?` (`render`); non-ASCII text is treated as bytes,
  so the cursor moves one byte at a time inside UTF-8 characters.
