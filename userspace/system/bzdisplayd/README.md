# bzdisplayd

`bzdisplayd` is the display server: the only process that draws on the screen.
It maps the boot framebuffer, loads a TrueType font, and renders as terminal text every byte that the programs on screen write to their stdout and stderr.
Those arrive on two display pipes that `bzinit` creates: the stdout pipe on fd 0 and the stderr pipe on fd 3.
It understands a small subset of ANSI escape sequences: cursor movement, erase (in the current background color), the alternate screen, and colors (16, xterm's 256 and true color) with bold.
Text on the stderr pipe is red unless its program chose a color.
It keeps a scrollback of the lines that left the top of the screen, shown with Shift-PgUp and Shift-PgDn.
It is not a window system: there is no compositing and no client protocol.
On a machine without a framebuffer, or with one in a format it cannot draw, it prints why and exits with status 69 (`EX_UNAVAILABLE`), which bzinit takes as final and does not restart (bzinit README, "Unavailable on this machine"); the console is then the UART alone.
It does not read the keyboard: keys go to the kernel TTY, which echoes them into the stdout pipe, and passes bzdisplayd only the scrollback keys. What programs write to the terminal itself (`/dev/tty`: the password prompts of `su` and `passwd`) comes into the stdout pipe the same way, because bzdisplayd registers that pipe with the kernel at start.

See [ARCHITECTURE.md](../../../ARCHITECTURE.md), [the boot walkthrough](../../../docs/explanation/walkthroughs/boot-to-shell.md), [the escape-sequence spec](../../../docs/specs/bzdisplayd-escapes.md) and [the glossary](../../../docs/glossary.md) (framebuffer, TTY, CSI, SGR, display pipe).

## Start reading here

1. `src/main.rs` `main`: map the framebuffer, load the font, read the configuration, publish the window size, register the stdout pipe as the terminal's output (`register_terminal_output`), enter the render loop.
2. `src/main.rs` `render_loop`: each 50 ms round takes the display keys, then reads both pipes oldest write first into the cells, then brings the pixels up to date once (`TextRenderer::flush`), and blinks the cursor while idle.
3. `src/main.rs` `Stream::feed` and `Stream::dispatch_csi`: the per-pipe escape-sequence state machine (`AnsiState`), UTF-8 assembly and the table of supported sequences.
4. `src/sgr.rs` `Attributes::apply`: colors and bold (SGR, Select Graphic Rendition).
5. `src/text_renderer.rs` `TextRenderer`: the cell grid, the cursor, wrapping, scrolling, the alternate screen, the scrollback view, and `flush`, which paints only the cells that changed.
6. `src/framebuffer.rs` `FramebufferSurface` and `src/pixel_format.rs` `PixelFormat`: pixels in whatever layout the framebuffer has.

## How text reaches the screen

```mermaid
sequenceDiagram
    participant Prog as program (fd 1, fd 2)
    participant Tty as kernel TTY (/dev/tty, key echo)
    participant Out as stdout display pipe
    participant Err as stderr display pipe
    participant K as kernel pipe (WriteRecord numbers)
    participant D as bzdisplayd render_loop
    participant S as Stream::feed (one per pipe)
    participant R as TextRenderer
    participant FB as FramebufferSurface
    Prog->>Out: write(1, "ok\n")
    Prog->>Err: write(2, "error\n")
    Tty->>Out: "Password: " written to /dev/tty, typed keys
    D->>K: ioctl BZ_PIPE_OLDEST_WRITE on fd 0 and fd 3
    K-->>D: stdout write is older
    D->>Out: read(0) that write
    D->>S: stdout Stream (white by default)
    D->>Err: read(3) the next write
    D->>S: stderr Stream (red by default)
    S->>R: set_pen, draw_str, move_to, ... (cells only)
    D->>R: flush, once the pipes are drained
    R->>FB: scroll_up, blit (only the cells that changed)
```

Each glyph comes from `bazzulto_display::font_manager::FontManager` (BSL, `userspace/libraries/bsl/Bazzulto.Display`), which rasterizes `JetBrainsMono` from `/system/fonts/JetBrainsMono/` into a coverage bitmap. `TextRenderer::render_cell` blends it between the cell's two colors into a cell image ("Drawing" below). Bold text uses `JetBrainsMono-Bold.ttf`, loaded the first time bold text is drawn (`TextRenderer::bold_font`); without that file, bold looks like regular text.

### Two pipes, one order

stdout and stderr are separate pipes so bzdisplayd knows which bytes are error output. But two pipes lose the order between them: a program that writes `a` to stdout and then `b` to stderr leaves one byte in each pipe, and a reader cannot tell which came first. The kernel solves this: it numbers every pipe write from one counter shared by all pipes, and each pipe remembers the number and size of the writes it still holds (`kernel/src/fs/pipe.rs` `WriteRecord`). `render_loop` asks both pipes for their oldest unread write (`oldest_write`, the Bazzulto ioctl `BZ_PIPE_OLDEST_WRITE`), and reads at most that write from the pipe with the lower number. So stdout and stderr appear on screen in exactly the order the programs wrote them.

Each pipe has its own `Stream`: its own escape-sequence parser state, partial UTF-8 character and SGR attributes. A color set on stdout does not leak into stderr, and an escape sequence split across two writes is still understood if the other pipe's text is drawn in between.

### Drawing: cells first, pixels once per round

`Stream::feed` never touches a pixel. Every operation (`draw_str`, `newline`, `clear_screen`, `erase_to_end_of_line`, the alternate screen, `page_up`) changes only `TextRenderer`'s cells. When `render_loop` has drained the pipes (or read 64 KiB, `FLUSH_EVERY`), `TextRenderer::flush` brings the framebuffer up to date:

```mermaid
flowchart TD
    A["pending_scroll lines?"] -->|yes| B["FramebufferSurface::scroll_up the rows still on screen, shift shown[] with them"]
    A -->|no| C
    B --> C["for each cell on view: the cell (scrollback or live), colors swapped under the cursor"]
    C --> D{"shown[i] == cell?"}
    D -->|yes| E["skip"]
    D -->|no| F["cell image from cell_images (render_cell on a miss), FramebufferSurface::blit"]
    F --> G["shown[i] = cell"]
```

- `shown` is what each cell position shows on the framebuffer now. Only cells that differ are painted, so the blinking cursor costs two cells, and leaving the alternate screen or paging the scrollback costs the cells that differ.
- `pending_scroll` counts the lines the live screen scrolled since the last flush. A burst of output that scrolls a hundred lines moves the pixels once, by the whole amount, instead of a hundred times.
- A cell image is the cell's pixels, rendered once per (character, bold, foreground, background) and packed in the framebuffer's format: the background, and the glyph's coverage blended between the two colors (`blend`, with a sharpening curve) and cut to the cell. Painting a cell is `line_height` row copies (`FramebufferSurface::blit`); no color is blended or packed per pixel after that. The cache (`src/cell_image_cache.rs`) holds two screens of images (`capacity_for_screen`: `2 × rows × columns`, at most 8 MiB, never less than one screen), so a screen where every cell differs still fits with the one before it. When it is full, a new image replaces one not used recently, chosen by CLOCK (second chance): every hit marks its slot, and the eviction hand clears marks until it finds an unmarked slot. The cells on screen are looked up on every repaint and stay; images nothing painted lately go first.
- Because a glyph is cut to its cell, a cell never draws on its neighbours, and painting cells in any order gives the same pixels: the screen-kept and scrollback tests compare pixels drawn at different times.

Measured in QEMU (TCG on an Apple M-series host, 800 x 600, 99 x 37 cells), by the guest's monotonic clock:

| Work | Before (every operation drew at once, each glyph blended pixel by pixel) | After |
|---|---|---|
| `cat` of 420 KB of `od -c` output (6000 lines, all scrolling) | 2.89 s | 0.25-0.30 s |
| Shift-PgUp / Shift-PgDn (a full repaint of `od` text) | 3.2-3.8 ms (10 ms once) | 1.1-1.3 ms |

The QEMU case `display: a big cat is drawn fast` fails above 2 s for the `cat`, which catches a return to the old way.

## Supported escape sequences

A CSI (Control Sequence Introducer) sequence is `ESC [`, parameter bytes, then one final byte in `0x40..0x7E`. The exact contract is [docs/specs/bzdisplayd-escapes.md](../../../docs/specs/bzdisplayd-escapes.md).

| Sequence | Effect | Handled by |
|---|---|---|
| `ESC[2J` | Clear the screen, in the current background color | `TextRenderer::clear_screen` |
| `ESC[J` / `ESC[1J` | Erase from the cursor to the end of the screen / from the top to the cursor | `erase_below` / `erase_above` |
| `ESC[H` | Cursor to row 1, column 1 | `TextRenderer::move_to` |
| `ESC[<row>;<col>H` (also `f`) | Cursor to a 1-based position, clamped to the grid | `TextRenderer::move_to` |
| `ESC[K` | Erase from the cursor to the end of the line, in the current background color | `TextRenderer::erase_to_end_of_line` |
| `ESC[<n>A` / `ESC[<n>B` | Cursor up / down by n (default 1), stopping at the edge, never scrolling | `cursor_up` / `cursor_down` |
| `ESC[<n>C` / `ESC[<n>D` | Cursor right / left by n (default 1) | `cursor_forward` / `cursor_backward` |
| `ESC[<n>G` | Cursor to column n (1-based) of its row | `cursor_to_column` |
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
| `38;5;n`, `48;5;n` | foreground, background: color `n` of xterm's 256 |
| `38;2;r;g;b`, `48;2;r;g;b` | foreground, background: that RGB color (true color) |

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

The 256 colors (`sgr::indexed_color`, xterm's `256colres.h`): 0-15 are the palette above; 16-231 a 6 x 6 x 6 color cube, `16 + 36 r + 6 g + b` with each of `r`, `g`, `b` from 0 to 5 standing for the level 0, 95, 135, 175, 215 or 255; 232-255 a gray ramp from 8 to 238 in steps of 10. `38` and `48` take the fields after them as their arguments (`5;n`, or `2;r;g;b`); bad or missing arguments drop the whole color, and its arguments are never read as instructions of their own. The colon form of ITU T.416 (`38:2::r:g:b`) is not understood. `tput setaf`/`setab` take 0-255 and write `38;5;n`/`48;5;n` past 15.

**Erase uses the background color (BCE).** `ESC[2J`, `ESC[K`, the row a scroll brings in at the bottom, the blank alternate screen, and the cell a backspace erases all take the background the stream's SGR has chosen (`Attributes::erase_background`), as xterm's background color erase does: `ESC[44m ESC[2J` gives a blue screen, and a status line drawn with `ESC[7m` ... `ESC[K` keeps its color to the right edge. Inverse video does not swap that color. The margins around the grid stay black.

**stderr is red.** Text on the stderr pipe whose program chose no foreground is palette red (205, 0, 0). Precisely: each stream starts, and returns after `ESC[0m`, with the foreground `Ink::StreamDefault`, which is white on stdout and red on stderr. Any explicit foreground (`30`-`37`, `90`-`97`, `38;...`, or `39`) replaces it until the next `0`. A background, bold or inverse alone keeps the red. `sh` relies on this: its prompt, the line being edited and its job notices go to stderr (POSIX), so every interactive `sh`, nested ones included, writes `ESC[39m` before them to keep them white, and `ESC[m` after so the commands' error output is red again (`userspace/programs/sh/src/main.rs` `read_command_line`, `builtins.rs` `write_notice`). Other programs do not write their prompts to stderr: `su` and `passwd` write theirs to `/dev/tty`, which reaches this server on the stdout pipe.

Why the display server and not the shell: the shell sees only its own children's descriptors, and a program's stderr may reach the screen without the shell (a service, a background job). Every byte on the stderr pipe passes through bzdisplayd.

### The alternate screen

A full-screen program such as `edit` or `less` repaints the whole screen. Without help, when it exits the shell's earlier commands and their output are gone. xterm solved this with two screens: `ESC[?1049h` saves the cursor, puts the main screen away and shows a blank alternate screen; `ESC[?1049l` throws the alternate screen away and brings back the main one and the cursor. The program sends the first at start and the second on every way out.

`TextRenderer` keeps the main screen as a copy of its cells (`SavedScreen`: each cell's character, colors and weight, and the cursor), taken by `enter_alternate_screen`, which then clears the screen in the current background color. `leave_alternate_screen` copies the cells back; the next `flush` paints the cells that differ from the alternate screen from the same cell images that drew them the first time, so the pixels are the same. A second `h` while on the alternate screen, or an `l` while on the main one, does nothing, as in xterm. The SGR state belongs to the streams, not to the screen, so it is not saved. The hide/show state of the cursor (`ESC[?25l`/`h`) is not part of the save either; programs that hide it show it again before they leave.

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
- **View.** `TextRenderer::view_offset` is how many lines the view is moved back. Shift-PgUp adds one screen (the number of rows), up to the oldest stored line; Shift-PgDn takes one away. `flush` shows the top `view_offset` rows from the scrollback and the live screen below them. Any other key, and any new output, sets it back to 0 (`return_to_live`) before anything else is drawn. The cursor is not drawn while the view is moved back.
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
- `register_terminal_output` opens `/dev/tty` and calls the Bazzulto ioctl `BZ_TIOCSDISPLAYPIPE` with fd 0: from then on the kernel puts what programs write to the terminal and the echo of typed keys into the stdout pipe, besides the serial line (`kernel/src/drivers/README.md`, "Output"). Only a `CAP_DISPLAY` process may, since the echo is what is typed.
- `render_loop` calls the Bazzulto ioctls `BZ_PIPE_OLDEST_WRITE` on both pipes and `BZ_TIOCGDISPLAYKEYS` on `/dev/tty` ([syscall ABI spec](../../../docs/specs/syscall-abi.md), "Bazzulto ioctl requests").

## Contracts

- **One writer.** Only a process with `CAP_DISPLAY` can map the framebuffer, and only `bzinit` can grant it. Other programs draw by writing text and escape sequences to stdout or stderr.
- **Wrap is deferred, like a VT100.** A character written in the last column leaves the cursor past it; the next character wraps first (`TextRenderer::draw_char`). A full last row therefore does not scroll until something more is printed. A cursor movement ends the wait on the last column (`ESC[A` there goes to the last column of the row above, as in xterm). `sh` line editing depends on this: after text that ends at the margin it writes a newline, so its arithmetic of rows and columns holds (`userspace/programs/sh/src/line_layout.rs`).
- **Backspace goes back over a wrap.** `TextRenderer` marks each row the deferred wrap started (`wrapped`). A backspace at the left margin of such a row moves to the last column of the row above, so the kernel's cooked-mode echo of an erase (`BS SPACE BS`) undoes a typed character that had wrapped. At the margin of a row a newline started, backspace does nothing, as on a VT100.
- **Pixel format.** Nothing about the pixel is assumed. `PixelFormat::new` accepts 16, 24 and 32 bits per pixel with each channel 1 to 16 bits wide, inside the pixel and not overlapping; `pack` scales each 8-bit channel to the channel's size. Any other layout makes bzdisplayd exit with `unsupported framebuffer pixel format: <reason>` in its log, rather than draw garbage. Rows are `stride` bytes apart, which may be more than `width × bytes per pixel`.
- **Every cell remembers how it is drawn** (`Cell`: character, colors, bold), and `shown` what the framebuffer shows, so `flush` can repaint any cell exactly and skip the ones that did not change. Nothing else writes the framebuffer: the kernel draws on it only for its panic screen.
- **The grid size is reported once,** at start. A program that wants the size asks the TTY with `TIOCGWINSZ`.
- **Reads are non-blocking.** `render_loop` sets `O_NONBLOCK` on fd 0 and fd 3 and sleeps 50 ms when there is no data and no key, so the cursor can blink every 500 ms.
- If no font loads, `render_loop_no_font` keeps draining both pipes so writers never block on a full pipe.

## Files

| File | Role |
|---|---|
| `src/main.rs` | Entry point, `read_scrollback_screens`, `publish_window_size`, `render_loop`, `Stream` (`feed`, `dispatch_csi`), `parse_csi_number`. |
| `src/sgr.rs` | `Color`, the 16-color `PALETTE`, `indexed_color` (the 256), `Ink`, `Attributes` (SGR parsing, the stream default, the erase background). Pure: host tests. |
| `src/scrollback.rs` | `Scrollback` ring buffer and `screens_from_config`. Pure: host tests. |
| `src/pixel_format.rs` | `PixelFormat`, `Channel`: checking a framebuffer layout and packing colors. Pure: host tests. |
| `src/text_renderer.rs` | `TextRenderer`: cell grid (up to 128 x 256), cursor, pen, wrap and the rows it started, scroll, the saved main screen (`SavedScreen`), the scrollback view, `flush` with `shown` and the cell images. |
| `src/cell_image_cache.rs` | `CellImageCache`: the rendered cell images, sized from the screen, with CLOCK eviction. Pure: host tests. |
| `src/framebuffer.rs` | `FramebufferSurface`: the mapped framebuffer and its primitives on packed pixels (`fill_rect`, `blit`, `scroll_up`). |
| `../bzdisplayd-tests/` | Host unit tests of the four pure files, included with `#[path]` (`make test`). |

## Tests

- Host (`cargo test --manifest-path userspace/Cargo.toml -p bzdisplayd-tests`): SGR parsing and colors, the 256 colors, `38`/`48` and their bad forms, the erase background (`tests/sgr.rs`), scrollback ring and sizing and the configuration value (`tests/scrollback.rs`), pixel packing and storing for XRGB8888, XBGR8888, RGB565, RGB555, 24 bpp and 10-bit channels and the refusals (`tests/pixel_format.rs`), the cell image cache's size, its CLOCK eviction, a working set larger than a screen that keeps hitting and hot cells that survive a stream of new ones (`tests/cell_image_cache.rs`).
- QEMU (`tests/run_qemu.py`, cases `display: *` and `tput: *`): palette pixels on a screendump, stderr red, an explicit color on stderr wins, stdout and stderr in write order, Shift-PgUp shows earlier lines and a key brings the live screen back (screendumps compared), no scrollback on the alternate screen, the prompts of `su`, `passwd` and the shell `su` starts are not red, `ESC[2J`/`ESC[K`/scrolled-in lines and the alternate screen take the background color, 256-color and true-color backgrounds, a 420 KB `cat` takes under 2 s, Shift-PgUp never reaches the program, `ESC[A`/`B`/`G`/`J` and `ESC[A` out of the deferred wrap draw the same pixels as the text printed plainly, a cooked-mode erase goes back over a wrap, and the echo of keys typed while bzdisplayd is stopped and its pipe full is on screen once it reads again. The case `sh: editing a line that wraps past the screen width` checks `sh`'s editing across a wrap on screendumps. QEMU's ramfb is 32 bpp, so 16 and 24 bpp are covered by the host tests only.

## Limitations

- Limitation: the window size is never updated after start, and there is no `SIGWINCH`.
- Limitation: a program that writes a prompt to stderr without choosing a color shows it in red; `sh`, `su` and `passwd` do not.
- Limitation: the SGR colon form (`38:2::r:g:b`) is skipped; only the `;` form sets a 256 or true color.
- Limitation: Shift-PgUp and Shift-PgDn come only from the virtio keyboard; the serial console has no Shift key events (its host terminal keeps its own scrollback).
