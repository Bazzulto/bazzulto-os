# bzdisplayd

`bzdisplayd` is the display server: the only process that draws on the screen.
It maps the boot framebuffer, loads a TrueType font, and renders as terminal text every byte that the programs on screen write to their stdout and stderr.
Those arrive on two display pipes that `bzinit` creates: the stdout pipe on fd 0 and the stderr pipe on fd 3.
It understands a small subset of ANSI escape sequences: cursor movement, erase, the alternate screen, and 16 colors with bold.
Text on the stderr pipe is red unless its program chose a color.
It keeps a scrollback of the lines that left the top of the screen, shown with Shift-PgUp and Shift-PgDn.
It is not a window system: there is no compositing and no client protocol.
It does not read the keyboard: keys go to the kernel TTY, which echoes them into the stdout pipe through the shell's output, and passes bzdisplayd only the scrollback keys.

See [ARCHITECTURE.md](../../../ARCHITECTURE.md), [the boot walkthrough](../../../docs/explanation/walkthroughs/boot-to-shell.md), [the escape-sequence spec](../../../docs/specs/bzdisplayd-escapes.md) and [the glossary](../../../docs/glossary.md) (framebuffer, TTY, CSI, SGR, display pipe).

## Start reading here

1. `src/main.rs` `main`: map the framebuffer, load the font, read the configuration, publish the window size, enter the render loop.
2. `src/main.rs` `render_loop`: each 50 ms round takes the display keys, then reads both pipes oldest write first and draws, then blinks the cursor while idle.
3. `src/main.rs` `Stream::feed` and `Stream::dispatch_csi`: the per-pipe escape-sequence state machine (`AnsiState`), UTF-8 assembly and the table of supported sequences.
4. `src/sgr.rs` `Attributes::apply`: colors and bold (SGR, Select Graphic Rendition).
5. `src/text_renderer.rs` `TextRenderer`: the cell grid, the cursor, wrapping, scrolling, the alternate screen and the scrollback view.
6. `src/framebuffer.rs` `FramebufferSurface` and `src/pixel_format.rs` `PixelFormat`: pixels in whatever layout the framebuffer has.

## How text reaches the screen

```mermaid
sequenceDiagram
    participant Prog as program (fd 1, fd 2)
    participant Out as stdout display pipe
    participant Err as stderr display pipe
    participant K as kernel pipe (WriteRecord numbers)
    participant D as bzdisplayd render_loop
    participant S as Stream::feed (one per pipe)
    participant R as TextRenderer
    participant FB as FramebufferSurface
    Prog->>Out: write(1, "ok\n")
    Prog->>Err: write(2, "error\n")
    D->>K: ioctl BZ_PIPE_OLDEST_WRITE on fd 0 and fd 3
    K-->>D: stdout write is older
    D->>Out: read(0) that write
    D->>S: stdout Stream (white by default)
    D->>Err: read(3) the next write
    D->>S: stderr Stream (red by default)
    S->>R: set_pen, draw_str, move_to, ...
    R->>FB: fill_rect, draw_bitmap, scroll_up
```

Each glyph comes from `bazzulto_display::font_manager::FontManager` (BSL, `userspace/libraries/bsl/Bazzulto.Display`), which rasterizes `JetBrainsMono` from `/system/fonts/JetBrainsMono/` into a coverage bitmap. `FramebufferSurface::draw_bitmap` blends it onto the pixels. Bold text uses `JetBrainsMono-Bold.ttf`, loaded the first time bold text is drawn (`TextRenderer::bold_font`); without that file, bold looks like regular text.

### Two pipes, one order

stdout and stderr are separate pipes so bzdisplayd knows which bytes are error output. But two pipes lose the order between them: a program that writes `a` to stdout and then `b` to stderr leaves one byte in each pipe, and a reader cannot tell which came first. The kernel solves this: it numbers every pipe write from one counter shared by all pipes, and each pipe remembers the number and size of the writes it still holds (`kernel/src/fs/pipe.rs` `WriteRecord`). `render_loop` asks both pipes for their oldest unread write (`oldest_write`, the Bazzulto ioctl `BZ_PIPE_OLDEST_WRITE`), and reads at most that write from the pipe with the lower number. So stdout and stderr appear on screen in exactly the order the programs wrote them.

Each pipe has its own `Stream`: its own escape-sequence parser state, partial UTF-8 character and SGR attributes. A color set on stdout does not leak into stderr, and an escape sequence split across two writes is still understood if the other pipe's text is drawn in between.

## Supported escape sequences

A CSI (Control Sequence Introducer) sequence is `ESC [`, parameter bytes, then one final byte in `0x40..0x7E`. The exact contract is [docs/specs/bzdisplayd-escapes.md](../../../docs/specs/bzdisplayd-escapes.md).

| Sequence | Effect | Handled by |
|---|---|---|
| `ESC[2J` | Clear the screen | `TextRenderer::clear_screen` |
| `ESC[H` | Cursor to row 1, column 1 | `TextRenderer::move_to` |
| `ESC[<row>;<col>H` (also `f`) | Cursor to a 1-based position, clamped to the grid | `TextRenderer::move_to` |
| `ESC[K` | Erase from the cursor to the end of the line | `TextRenderer::erase_to_end_of_line` |
| `ESC[<n>C` / `ESC[<n>D` | Cursor right / left by n (default 1) | `cursor_forward` / `cursor_backward` |
| `ESC[<n>;...m` | Colors and attributes (see "Colors") | `sgr::Attributes::apply` |
| `ESC[?25l` / `ESC[?25h` | Hide / show the cursor | `Terminal::cursor_enabled` |
| `ESC[?1049h` / `ESC[?1049l` | Switch to the alternate screen / back to the main screen | `enter_alternate_screen` / `leave_alternate_screen` |

Every other CSI sequence is read to its final byte and dropped. An `ESC` not followed by `[` is dropped. Outside sequences: `\n` is a new line, `\r` is ignored, and `\x08` (backspace) moves left and erases the cell, which is how the TTY's `BS SPACE BS` echo erases a character.

### Colors

`ESC[` + numbers separated by `;` + `m` is SGR (Select Graphic Rendition, ECMA-48 §8.3.117). Each number is one instruction, applied left to right, so `ESC[1;31m` is bold red:

| Number | Effect |
|---|---|
| none, `0` | everything back to the stream's defaults |
| `1` / `22` | bold on / off (the bold font face) |
| `7` / `27` | inverse video on / off |
| `30`-`37`, `90`-`97` | foreground: palette color 0-7, 8-15 |
| `39` | foreground: the terminal's default, white |
| `40`-`47`, `100`-`107` | background: palette color 0-7, 8-15 |
| `49` | background: the terminal's default, black |

The palette is xterm's 16 default colors (`src/sgr.rs` `PALETTE`):

| # | Name | RGB | # | Name | RGB |
|---|---|---|---|---|---|
| 0 | black | 0, 0, 0 | 8 | bright black (gray) | 127, 127, 127 |
| 1 | red | 205, 0, 0 | 9 | bright red | 255, 0, 0 |
| 2 | green | 0, 205, 0 | 10 | bright green | 0, 255, 0 |
| 3 | yellow | 205, 205, 0 | 11 | bright yellow | 255, 255, 0 |
| 4 | blue | 0, 0, 238 | 12 | bright blue | 92, 92, 255 |
| 5 | magenta | 205, 0, 205 | 13 | bright magenta | 255, 0, 255 |
| 6 | cyan | 0, 205, 205 | 14 | bright cyan | 0, 255, 255 |
| 7 | white | 229, 229, 229 | 15 | bright white | 255, 255, 255 |

**stderr is red.** Text on the stderr pipe whose program chose no foreground is palette red (205, 0, 0). Precisely: each stream starts, and returns after `ESC[0m`, with the foreground `Ink::StreamDefault`, which is white on stdout and red on stderr. Any explicit foreground (`30`-`37`, `90`-`97`, or `39`) replaces it until the next `0`. A background, bold or inverse alone keeps the red. `sh` relies on this: its prompt and the line being edited go to stderr (POSIX), so it writes `ESC[39m` before the prompt to keep them white, and `ESC[m` once the line is read so the commands' error output is red again (`userspace/programs/sh/src/main.rs`).

Why the display server and not the shell: the shell sees only its own children's descriptors, and a program's stderr may reach the screen without the shell (a service, a background job). Every byte on the stderr pipe passes through bzdisplayd.

### The alternate screen

A full-screen program such as `edit` or `less` repaints the whole screen. Without help, when it exits the shell's earlier commands and their output are gone. xterm solved this with two screens: `ESC[?1049h` saves the cursor, puts the main screen away and shows a blank alternate screen; `ESC[?1049l` throws the alternate screen away and brings back the main one and the cursor. The program sends the first at start and the second on every way out.

`TextRenderer` keeps the main screen as a copy of its cells (`SavedScreen`: each cell's character, colors and weight, and the cursor), taken by `enter_alternate_screen`. `leave_alternate_screen` copies the cells back and repaints every cell, left to right, through the same `paint_cell` that drew it the first time, so the pixels are the same. A second `h` while on the alternate screen, or an `l` while on the main one, does nothing, as in xterm. The SGR state belongs to the streams, not to the screen, so it is not saved. The hide/show state of the cursor (`ESC[?25l`/`h`) is not part of the save either; programs that hide it show it again before they leave.

## Scrollback

When the cursor is on the last row and a new line comes, the text area moves up one row and the top row leaves the screen. On the main screen, `TextRenderer::newline` first hands that row to the scrollback (`src/scrollback.rs` `Scrollback`), a ring of lines that overwrites its oldest line once full.

```mermaid
flowchart LR
    KB["keyboard_virtio handle_key_event"] -->|"Shift-PgUp / Shift-PgDn"| DK["tty_receive_display_key"]
    KB -->|"any other key"| TTY["tty_receive_char (notes DISPLAY_KEY_OTHER)"]
    TTY --> PROG["foreground program"]
    DK --> Q["TtyState display_keys"]
    TTY --> Q
    Q -->|"ioctl BZ_TIOCGDISPLAYKEYS"| RL["render_loop"]
    RL --> V["page_up / page_down / return_to_live"]
```

- **Keys.** bzdisplayd does not read the keyboard, so the kernel picks the scrollback keys out: the virtio keyboard driver hands Shift-PgUp and Shift-PgDn to `tty_receive_display_key` instead of the line discipline, so they never reach the foreground program, and `tty_receive_char` notes every other key (keyboard or serial) as `DISPLAY_KEY_OTHER`. `render_loop` collects them every 50 ms with the ioctl `BZ_TIOCGDISPLAYKEYS` on `/dev/tty`, which only a process with `CAP_DISPLAY` may make.
- **View.** `TextRenderer::view_offset` is how many lines the view is moved back. Shift-PgUp adds one screen (the number of rows), up to the oldest stored line; Shift-PgDn takes one away. `repaint` draws the top `view_offset` rows from the scrollback and the live screen below them. Any other key, and any new output, sets it back to 0 (`return_to_live`) before anything else is drawn. The cursor is not drawn while the view is moved back.
- **Alternate screen.** It has no scrollback, as in xterm: lines scrolled off it are not stored, and the scrollback keys do nothing while it is shown. Leaving it brings back the main screen with its history.
- **Size.** The ring holds `scrollback_screens` screens of history, each as many lines as the screen has rows (`Scrollback::for_screens`). So the history is that many pages of Shift-PgUp whatever the resolution and font. `ESC[2J` does not push the cleared screen into it (as in xterm).

### Configuration

`/system/config/bzdisplayd.conf` (source: `userspace/config/bzdisplayd.conf`), read once at start by `read_scrollback_screens`. Lines are `key = value`; `#` starts a comment.

| Key | Default | Meaning |
|---|---|---|
| `scrollback_screens` | `10` | Screens of history. `0` turns scrollback off; values above 100 (`MAX_SCREENS`) are cut to 100. A missing file or an invalid value gives the default. |

Why a file of its own and not a key in `bzdisplayd.service`: the service file is bzinit's, and bzinit passes nothing to a service started with `spawn` (the only way it can give `CAP_DISPLAY`). A key there would need bzdisplayd to parse bzinit's file format.

## Who calls it, and what it calls

- Started by [bzinit](../bzinit/README.md) from `userspace/config/services/bzdisplayd.service`, with `is_display_server = "true"` (fd 0 is the read end of the stdout display pipe, fd 3 that of the stderr one), `capabilities = ["display"]` and `restart = "always"`. Its own messages (errors at start) go to `/data/logs/bzdisplayd.log`.
- `FramebufferSurface::open` calls `raw_framebuffer_map` (kernel `sys_framebuffer_map` in `kernel/src/systemcalls/threads.rs`). The kernel refuses unless the caller holds `CAP_DISPLAY`. The call returns the mapped address, width, height, stride, bits per pixel, and the size and position of each color channel.
- `publish_window_size` opens `/dev/tty` and calls `ioctl(TIOCSWINSZ)` with the text grid from `TextRenderer::grid_size`. The kernel (`kernel/src/systemcalls/terminal.rs` `sys_ioctl`) stores it with `tty_set_winsize`, so later `TIOCGWINSZ` calls from the shell, `edit` or `tput` return the size that is really on screen, not the kernel console's own grid.
- `render_loop` calls the Bazzulto ioctls `BZ_PIPE_OLDEST_WRITE` on both pipes and `BZ_TIOCGDISPLAYKEYS` on `/dev/tty` ([syscall ABI spec](../../../docs/specs/syscall-abi.md), "Bazzulto ioctl requests").

## Contracts

- **One writer.** Only a process with `CAP_DISPLAY` can map the framebuffer, and only `bzinit` can grant it. Other programs draw by writing text and escape sequences to stdout or stderr.
- **Wrap is deferred, like a VT100.** A character written in the last column leaves the cursor past it; the next character wraps first (`TextRenderer::draw_char`). A full last row therefore does not scroll until something more is printed. `sh` line editing depends on this.
- **Pixel format.** Nothing about the pixel is assumed. `PixelFormat::new` accepts 16, 24 and 32 bits per pixel with each channel 1 to 16 bits wide, inside the pixel and not overlapping; `pack` scales each 8-bit channel to the channel's size. Any other layout makes bzdisplayd exit with `unsupported framebuffer pixel format: <reason>` in its log, rather than draw garbage. Rows are `stride` bytes apart, which may be more than `width × bytes per pixel`.
- **Every cell remembers how it was drawn** (`Cell`: character, colors, bold), so the cursor, the alternate screen and the scrollback view can repaint any cell exactly.
- **The grid size is reported once,** at start. A program that wants the size asks the TTY with `TIOCGWINSZ`.
- **Reads are non-blocking.** `render_loop` sets `O_NONBLOCK` on fd 0 and fd 3 and sleeps 50 ms when there is no data and no key, so the cursor can blink every 500 ms.
- If no font loads, `render_loop_no_font` keeps draining both pipes so writers never block on a full pipe.

## Files

| File | Role |
|---|---|
| `src/main.rs` | Entry point, `read_scrollback_screens`, `publish_window_size`, `render_loop`, `Stream` (`feed`, `dispatch_csi`), `parse_csi_number`. |
| `src/sgr.rs` | `Color`, the 16-color `PALETTE`, `Ink`, `Attributes` (SGR parsing and the stream default). Pure: host tests. |
| `src/scrollback.rs` | `Scrollback` ring buffer and `screens_from_config`. Pure: host tests. |
| `src/pixel_format.rs` | `PixelFormat`, `Channel`: checking a framebuffer layout and packing colors. Pure: host tests. |
| `src/text_renderer.rs` | `TextRenderer`: cell grid (up to 128 x 256), cursor, pen, wrap, scroll, cursor drawing, the saved main screen (`SavedScreen`), the scrollback view. |
| `src/framebuffer.rs` | `FramebufferSurface`: the mapped framebuffer and its pixel primitives (`fill_rect`, `draw_bitmap`, `scroll_up`). |
| `../bzdisplayd-tests/` | Host unit tests of the three pure files, included with `#[path]` (`make test`). |

## Tests

- Host (`cargo test --manifest-path userspace/Cargo.toml -p bzdisplayd-tests`): SGR parsing and colors (`tests/sgr.rs`), scrollback ring and sizing and the configuration value (`tests/scrollback.rs`), pixel packing for XRGB8888, XBGR8888, RGB565, RGB555, 24 bpp and 10-bit channels and the refusals (`tests/pixel_format.rs`).
- QEMU (`tests/run_qemu.py`, cases `display: *` and `tput: *`): palette pixels on a screendump, stderr red, an explicit color on stderr wins, stdout and stderr in write order, Shift-PgUp shows earlier lines and a key brings the live screen back (screendumps compared), no scrollback on the alternate screen, Shift-PgUp never reaches the program. QEMU's ramfb is 32 bpp, so 16 and 24 bpp are covered by the host tests only.

## Limitations

- Limitation: the window size is never updated after start, and there is no `SIGWINCH`.
- Limitation: only the 16-color SGR forms; `38;5;n` and `38;2;r;g;b` (256 colors, true color) are read as separate numbers. Erase (`ESC[K`, `ESC[2J`) uses black, not the current background color.
- Limitation: other programs that write prompts to stderr (`su`, `passwd`, a nested `sh`) show them in red; only the interactive `sh` picks its own color.
- Limitation: a full repaint (scrollback page, leaving the alternate screen) draws every cell, which takes a visible moment on a large grid.
- Limitation: Shift-PgUp and Shift-PgDn come only from the virtio keyboard; the serial console has no Shift key events (its host terminal keeps its own scrollback).
