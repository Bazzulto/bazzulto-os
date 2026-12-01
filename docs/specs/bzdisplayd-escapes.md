# bzdisplayd escape sequences

This spec is the byte protocol that `bzdisplayd` accepts on its two display pipes, which `bzinit` creates: the stdout pipe (its fd 0) and the stderr pipe (its fd 3). Programs draw on the screen only by writing UTF-8 text and a small set of ANSI CSI (Control Sequence Introducer, `ESC [`) sequences to them, either directly (their fd 1 and fd 2) or by writing to the terminal (`/dev/tty`), which the kernel passes into the stdout pipe. Everything outside the set is read and dropped. `bzdisplayd` also reports its text grid to the kernel TTY once at start, so `TIOCGWINSZ` returns what is on screen.

Start reading at `userspace/system/bzdisplayd/src/main.rs` `render_loop`, which reads the pipes, and `Stream::feed`, the byte state machine of one pipe. Every recognised sequence ends in `Stream::dispatch_csi` in the same file.

## Source of truth

| What | Where |
|---|---|
| Reading the two pipes in write order | `userspace/system/bzdisplayd/src/main.rs` `render_loop`, `oldest_write`; kernel `kernel/src/fs/pipe.rs` `PipeBuffer::oldest_unread_write` |
| Byte state machine (one per pipe) | `userspace/system/bzdisplayd/src/main.rs` `Stream::feed`, `AnsiState` |
| Terminal writes and key echo into the stdout pipe | kernel `kernel/src/drivers/tty.rs` `tty_write`, `tty_echo_bytes`, `tty_set_display_output`; `userspace/system/bzdisplayd/src/main.rs` `register_terminal_output` |
| Sequence table | `userspace/system/bzdisplayd/src/main.rs` `Stream::dispatch_csi`, `parse_csi_number` |
| SGR parameters, palette, stderr default, erase color | `userspace/system/bzdisplayd/src/sgr.rs` `Attributes::apply`, `Attributes::colors`, `Attributes::erase_background`, `PALETTE`, `indexed_color` |
| Control characters, wrap, erase | `userspace/system/bzdisplayd/src/text_renderer.rs` `TextRenderer::draw_str`, `draw_char`, `backspace`, `erased_cell`, `erase_below`, `erase_above` |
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
- What a program writes to the terminal (`/dev/tty`, or a descriptor that is the console terminal) and the echo of typed keys are bytes of the stdout pipe: bzdisplayd registers it at start with `BZ_TIOCSDISPLAYPIPE`, and the kernel writes them there as numbered pipe writes, in order with everything else. They are drawn with the stdout stream's state (white unless an earlier stdout write chose a color).
- Echo that does not fit because the pipe is full waits in the kernel (up to 4096 bytes, `drivers/tty.rs` "Echo when the display falls behind") and enters the pipe when bzdisplayd next reads, before any writer the read wakes. A key whose echo would not fit even there is refused and reported once on the serial console; a key that sends a signal still sends it.

### Byte states

| State | Byte | Action |
|---|---|---|
| Normal | `0x1B` (ESC) | drop any partial UTF-8 sequence, go to Escape |
| Normal | `\r` | ignored |
| Normal | `\n` | new line (scrolls at the bottom) |
| Normal | `0x08` (BS) | move left one cell and erase it; at the left margin, the last cell of the row above if the deferred wrap started this row, otherwise nothing |
| Normal | other | accumulate as UTF-8; draw each complete code point; drop 4 bytes that never form one |
| Escape | `[` | go to Csi with an empty parameter buffer |
| Escape | other | the ESC is dropped; the byte is handled as Normal |
| Csi | `0x40..=0x7E` | final byte: run `dispatch_csi(params, byte)`, go to Normal |
| Csi | other | append to the 64-byte parameter buffer; bytes past 64 are dropped until the final byte |

Other C0 control characters (tab, bell, and so on) are not special: they go to the renderer as characters.

### Recognised sequences

`<n>` is decimal. `parse_csi_number` reads only digits, and an empty or zero value counts as 1.

| Sequence | Exact match | Effect |
|---|---|---|
| `ESC[2J` | parameters exactly `2` | clear the screen (erase, see below) and move the cursor home |
| `ESC[J`, `ESC[0J` | parameters empty or exactly `0` | erase from the cursor to the end of its row, and every row below; the cursor does not move |
| `ESC[1J` | parameters exactly `1` | erase from the top-left cell to the cursor's cell included; the cursor does not move |
| `ESC[H`, `ESC[<row>;<col>H`, same with `f` | any | move to 1-based row and column, clamped to the grid; missing fields are 1 |
| `ESC[K` | any parameters | erase from the cursor to the end of the line (`ESC[1K` and `ESC[2K` do the same) |
| `ESC[<n>A` | any | cursor up `n` rows, clamped to the top row; same column; never scrolls |
| `ESC[<n>B` | any | cursor down `n` rows, clamped to the bottom row; same column; never scrolls |
| `ESC[<n>C` | any | cursor right `n` cells, clamped to the last column |
| `ESC[<n>D` | any | cursor left `n` cells |
| `ESC[<n>G` | any | cursor to column `n` (1-based) of its row, clamped to the grid |
| `ESC[...m` | each `;` field, left to right | SGR, see below |
| `ESC[?25l` | parameters exactly `?25` | hide the cursor |
| `ESC[?25h` | parameters exactly `?25` | show the cursor |
| `ESC[?1049h` | parameters exactly `?1049` | save the cells and the cursor, show a blank (erased) alternate screen; nothing if already there |
| `ESC[?1049l` | parameters exactly `?1049` | bring back the saved main screen and cursor; nothing if on the main screen |

Every other final byte, and `J` with parameters other than empty, `0`, `1` and `2`, is dropped without effect.

### SGR (`m`)

The parameters are split at `;`. An empty field is 0; a field that is not all digits is skipped (so the `:` form `38:2::r:g:b` is skipped whole); any number not in this table is ignored.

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
| `38;5;n` | foreground color `n` of 256 (below); takes the next two fields |
| `48;5;n` | background color `n` of 256; takes the next two fields |
| `38;2;r;g;b` | foreground RGB color; takes the next four fields |
| `48;2;r;g;b` | background RGB color; takes the next four fields |

- `38` and `48` take as many fields after them as their kind needs (`5`: one more, `2`: three more). If a value is missing or above 255 the whole color does nothing, and the fields it took are not read as instructions. Any other kind after `38`/`48` is dropped together with the `38`/`48`, and the fields after it are read as instructions.
- The 256 colors: 0-15 are the 16-color palette; 16-231 are `16 + 36 r + 6 g + b`, `r`, `g`, `b` in 0-5, each standing for the level 0, 95, 135, 175, 215, 255; 232-255 are grays `8 + 10 (n - 232)` (xterm `256colres.h`).

- Palette: xterm's 16 defaults, RGB values in `sgr.rs` `PALETTE` and the bzdisplayd README.
- Stream default: the foreground after `0` is white on the stdout pipe and palette red (205, 0, 0) on the stderr pipe. Only an explicit foreground field (`30`-`37`, `90`-`97`, `38;...`, `39`) changes it. The background default is black on both.
- Inverse swaps the resolved foreground and background.
- Bold draws with the `JetBrainsMono-Bold.ttf` face when it exists, otherwise with the regular face; it does not brighten the color.

### Erase: background color erase (BCE)

- Every erased cell becomes a space whose background is the stream's SGR background, resolved without inverse video (`Attributes::erase_background`), and whose foreground is the terminal default (white), so the cursor on it is a white block. This is xterm's BCE.
- Erased cells: all of them for `ESC[2J` and when entering the alternate screen; from the cursor to the end of the row for `ESC[K`; that and every row below for `ESC[J`; from the top-left cell to the cursor for `ESC[1J`; the whole new bottom row when a newline scrolls the screen; the cell a backspace (`0x08`) moves onto.
- The stream that sends the sequence decides the color: `ESC[44m` on stdout and then `ESC[2J` on stdout gives a blue screen; an `ESC[2J` on stderr uses stderr's background.
- The margins around the grid are not cells and stay black.

### Deferred wrap

- Wrap is deferred, as on a VT100. Drawing in the last column advances the cursor past the grid but does not move to the next line.
- The next printable character wraps first (`draw_char` calls `newline` when the cell would not fit), then draws.
- So a full last row does not scroll until more text arrives. `sh` line editing depends on this.
- A cursor movement (`A`, `B`, `C`, `G`, `H`) ends the deferred wrap: the cursor is then on the last column, as in xterm, so `ESC[A` right after a full row lands on the last column of the row above. `ESC[K` and `ESC[J` in the deferred wrap leave the full row as it is. (`D` and BS count from one past the last column: `ESC[1D` lands on the last column.)
- A row the deferred wrap started is marked as a continuation of the row above. Only backspace reads the mark (table above). A newline, `ESC[2J`, `ESC[J` (for the rows below) and the alternate screen clear it; the alternate screen saves and restores it with the cells.

### Window size report

- Once, after the font loads and before `render_loop`, `publish_window_size` opens `/dev/tty` and calls `ioctl(TIOCSWINSZ = 0x5414)` with `struct winsize { u16 rows, u16 cols, 0, 0 }` from `TextRenderer::grid_size`.
- The kernel stores it with `drivers::tty::tty_set_winsize` (the fd is not a PTY master). Later `TIOCGWINSZ` calls return it.
- If `/dev/tty` cannot be opened, nothing is reported. If no font loads, `render_loop_no_font` drains the pipe and reports nothing.

## Limitations

- Limitation: the size is reported only at start; there is no `SIGWINCH`.
- Not implemented: `ESC[3J`, `ESC[1K` and `ESC[2K` as distinct from `ESC[K`, scroll regions, character sets, OSC strings, the `:` form of SGR colors.
- Scrollback is not part of the byte protocol: it is driven by the Shift-PgUp / Shift-PgDn keys (bzdisplayd README, "Scrollback").
- Limitation: an OSC or other non-CSI escape is not skipped as a unit: only the ESC is dropped, and the rest of it is drawn as text.
- Limitation: the doc comment of `sys_ioctl` in `kernel/src/systemcalls/terminal.rs` says `TIOCSWINSZ` is for PTY pairs only; the code also sets the console TTY, which is what `bzdisplayd` relies on.
