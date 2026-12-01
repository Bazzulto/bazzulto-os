# bzdisplayd escape sequences

This spec is the byte protocol that `bzdisplayd` accepts on its two display pipes, which `bzinit` creates: the stdout pipe (its fd 0) and the stderr pipe (its fd 3). Programs draw on the screen only by writing UTF-8 text and a small set of ANSI CSI (Control Sequence Introducer, `ESC [`) sequences to them. Everything outside the set is read and dropped. `bzdisplayd` also reports its text grid to the kernel TTY once at start, so `TIOCGWINSZ` returns what is on screen.

Start reading at `userspace/system/bzdisplayd/src/main.rs` `render_loop`, which reads the pipes, and `Stream::feed`, the byte state machine of one pipe. Every recognised sequence ends in `Stream::dispatch_csi` in the same file.

## Source of truth

| What | Where |
|---|---|
| Reading the two pipes in write order | `userspace/system/bzdisplayd/src/main.rs` `render_loop`, `oldest_write`; kernel `kernel/src/fs/pipe.rs` `PipeBuffer::oldest_unread_write` |
| Byte state machine (one per pipe) | `userspace/system/bzdisplayd/src/main.rs` `Stream::feed`, `AnsiState` |
| Sequence table | `userspace/system/bzdisplayd/src/main.rs` `Stream::dispatch_csi`, `parse_csi_number` |
| SGR parameters, palette, stderr default | `userspace/system/bzdisplayd/src/sgr.rs` `Attributes::apply`, `Attributes::colors`, `PALETTE` |
| Control characters, wrap | `userspace/system/bzdisplayd/src/text_renderer.rs` `TextRenderer::draw_str`, `draw_char`, `backspace` |
| Window size report | `userspace/system/bzdisplayd/src/main.rs` `publish_window_size`; kernel `kernel/src/systemcalls/terminal.rs` `sys_ioctl` (`TIOCSWINSZ`) |

## Example

A program that draws a status line in inverse video on row 24 writes:

```text
ESC[24;1H   ESC[7m   " file.txt "   ESC[K   ESC[m
move to row 24, col 1; inverse on; text; erase to end of line; inverse off
```

## The contract

### Two streams

- The stdout and stderr pipes are two independent byte streams. Each has its own state machine below, its own partial UTF-8 character and its own SGR attributes. The cursor, the grid and the alternate screen are shared.
- Their bytes are drawn in the order they were written, across both pipes: each round, bzdisplayd reads at most the oldest unread write of the pipe whose oldest write is older (ioctl `BZ_PIPE_OLDEST_WRITE`, [syscall-abi.md](syscall-abi.md)).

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
| `ESC[...m` | each `;` field, left to right | SGR, see below |
| `ESC[?25l` | parameters exactly `?25` | hide the cursor |
| `ESC[?25h` | parameters exactly `?25` | show the cursor |
| `ESC[?1049h` | parameters exactly `?1049` | save the cells and the cursor, show a blank alternate screen; nothing if already there |
| `ESC[?1049l` | parameters exactly `?1049` | bring back the saved main screen and cursor; nothing if on the main screen |

Every other final byte, and `J` with parameters other than `2`, is dropped without effect.

### SGR (`m`)

The parameters are split at `;`. An empty field is 0; a field that is not all digits is skipped; any number not in this table is ignored, including `38`, `48` and the fields after them.

| Field | Effect |
|---|---|
| `0` | reset: foreground and background to the stream default, bold and inverse off |
| `1` / `22` | bold on / off |
| `7` / `27` | inverse video on / off |
| `30`-`37` | foreground palette color 0-7 |
| `90`-`97` | foreground palette color 8-15 |
| `39` | foreground white (the terminal default) |
| `40`-`47` | background palette color 0-7 |
| `100`-`107` | background palette color 8-15 |
| `49` | background black (the terminal default) |

- Palette: xterm's 16 defaults, RGB values in `sgr.rs` `PALETTE` and the bzdisplayd README.
- Stream default: the foreground after `0` is white on the stdout pipe and palette red (205, 0, 0) on the stderr pipe. Only an explicit foreground field (`30`-`37`, `90`-`97`, `39`) changes it. The background default is black on both.
- Inverse swaps the resolved foreground and background.
- Bold draws with the `JetBrainsMono-Bold.ttf` face when it exists, otherwise with the regular face; it does not brighten the color.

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
- Not implemented: 256-color and true-color SGR (`38;5;n`, `38;2;r;g;b`), cursor up and down (`A`, `B`), `ESC[J` and `ESC[1J`, scroll regions, character sets, OSC strings.
- Limitation: erasing (`K`, `2J`) fills with black, not with the current background color.
- Scrollback is not part of the byte protocol: it is driven by the Shift-PgUp / Shift-PgDn keys (bzdisplayd README, "Scrollback").
- Limitation: an OSC or other non-CSI escape is not skipped as a unit: only the ESC is dropped, and the rest of it is drawn as text.
- Limitation: the doc comment of `sys_ioctl` in `kernel/src/systemcalls/terminal.rs` says `TIOCSWINSZ` is for PTY pairs only; the code also sets the console TTY, which is what `bzdisplayd` relies on.
