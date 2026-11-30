# bzdisplayd escape sequences

This spec is the byte protocol that `bzdisplayd` accepts on its standard input, the display pipe that `bzinit` creates. Programs draw on the screen only by writing UTF-8 text and a small set of ANSI CSI (Control Sequence Introducer, `ESC [`) sequences to that pipe. Everything outside the set is read and dropped. `bzdisplayd` also reports its text grid to the kernel TTY once at start, so `TIOCGWINSZ` returns what is on screen.

Start reading at `userspace/system/bzdisplayd/src/main.rs` `render_loop`, the byte state machine. Every recognised sequence ends in `dispatch_csi` in the same file.

## Source of truth

| What | Where |
|---|---|
| Byte state machine | `userspace/system/bzdisplayd/src/main.rs` `render_loop`, `AnsiState` |
| Sequence table | `userspace/system/bzdisplayd/src/main.rs` `dispatch_csi`, `parse_csi_number` |
| Control characters, wrap | `userspace/system/bzdisplayd/src/text_renderer.rs` `TextRenderer::draw_str`, `draw_char`, `backspace` |
| Window size report | `userspace/system/bzdisplayd/src/main.rs` `publish_window_size`; kernel `kernel/src/systemcalls/terminal.rs` `sys_ioctl` (`TIOCSWINSZ`) |

## Example

A program that draws a status line in inverse video on row 24 writes:

```text
ESC[24;1H   ESC[7m   " file.txt "   ESC[K   ESC[m
move to row 24, col 1; inverse on; text; erase to end of line; inverse off
```

## The contract

### Byte states

| State | Byte | Action |
|---|---|---|
| Normal | `0x1B` (ESC) | drop any partial UTF-8 sequence, go to Escape |
| Normal | `\r` | ignored |
| Normal | `\n` | new line (scrolls at the bottom) |
| Normal | `0x08` (BS) | move left one cell and erase it; nothing at the left margin |
| Normal | other | accumulate as UTF-8; draw each complete code point; drop 4 bytes that never form one |
| Escape | `[` | go to Csi with an empty parameter buffer |
| Escape | other | the ESC is dropped; the byte is handled as Normal |
| Csi | `0x40..=0x7E` | final byte: run `dispatch_csi(params, byte)`, go to Normal |
| Csi | other | append to the 16-byte parameter buffer; bytes past 16 are dropped until the final byte |

Other C0 control characters (tab, bell, and so on) are not special: they go to the renderer as characters.

### Recognised sequences

`<n>` is decimal. `parse_csi_number` reads only digits, and an empty or zero value counts as 1.

| Sequence | Exact match | Effect |
|---|---|---|
| `ESC[2J` | parameters exactly `2` | clear the screen |
| `ESC[H`, `ESC[<row>;<col>H`, same with `f` | any | move to 1-based row and column, clamped to the grid; missing fields are 1 |
| `ESC[K` | any parameters | erase from the cursor to the end of the line (`ESC[1K` and `ESC[2K` do the same) |
| `ESC[<n>C` | any | cursor right `n` cells, clamped to the last column |
| `ESC[<n>D` | any | cursor left `n` cells |
| `ESC[...m` | each `;` field | `7` turns inverse video on; empty, `0` or `27` turns it off; other fields are ignored |
| `ESC[?25l` | parameters exactly `?25` | hide the cursor |
| `ESC[?25h` | parameters exactly `?25` | show the cursor |

Every other final byte, and `J` with parameters other than `2`, is dropped without effect.

### Deferred wrap

- Wrap is deferred, as on a VT100. Drawing in the last column advances the cursor past the grid but does not move to the next line.
- The next printable character wraps first (`draw_char` calls `newline` when the cell would not fit), then draws.
- So a full last row does not scroll until more text arrives. `sh` line editing depends on this.

### Window size report

- Once, after the font loads and before `render_loop`, `publish_window_size` opens `/dev/tty` and calls `ioctl(TIOCSWINSZ = 0x5414)` with `struct winsize { u16 rows, u16 cols, 0, 0 }` from `TextRenderer::grid_size`.
- The kernel stores it with `drivers::tty::tty_set_winsize` (the fd is not a PTY master). Later `TIOCGWINSZ` calls return it.
- If `/dev/tty` cannot be opened, nothing is reported. If no font loads, `render_loop_no_font` drains the pipe and reports nothing.

## Limitations

- Limitation: the size is reported only at start; there is no `SIGWINCH`.
- Not implemented: colours (bz-7ta), scrollback (bz-8si), cursor up and down (`A`, `B`), `ESC[J` and `ESC[1J`, scroll regions, character sets, OSC strings.
- Limitation: an OSC or other non-CSI escape is not skipped as a unit: only the ESC is dropped, and the rest of it is drawn as text.
- Limitation: the doc comment of `sys_ioctl` in `kernel/src/systemcalls/terminal.rs` says `TIOCSWINSZ` is for PTY pairs only; the code also sets the console TTY, which is what `bzdisplayd` relies on.
