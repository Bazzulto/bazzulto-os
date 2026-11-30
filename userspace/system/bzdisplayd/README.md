# bzdisplayd

`bzdisplayd` is the display server: the only process that draws on the screen.
It maps the boot framebuffer, loads a TrueType font, and renders as text every byte that arrives on its standard input.
That input is the display pipe that `bzinit` creates; the shell and the other services write their output into it.
It understands a small subset of ANSI escape sequences, enough for `sh`, `clear` and `edit`.
It is not a window system: there is no compositing, no client protocol, no colors beyond inverse video and no scrollback.
It does not read the keyboard; keyboard input goes to the kernel TTY, which echoes it into the same pipe through the shell's output.

See [ARCHITECTURE.md](../../../ARCHITECTURE.md), [the boot walkthrough](../../../docs/explanation/walkthroughs/boot-to-shell.md) and [the glossary](../../../docs/glossary.md) (framebuffer, TTY, CSI).

## Start reading here

1. `src/main.rs` `main`: map the framebuffer, load the font, publish the window size, enter the render loop.
2. `src/main.rs` `render_loop`: the byte loop. It runs an escape-sequence state machine (`AnsiState`), assembles UTF-8 code points and blinks the cursor while idle.
3. `src/main.rs` `dispatch_csi`: the table of supported escape sequences.
4. `src/text_renderer.rs` `TextRenderer`: the cursor, the fixed cell grid, wrapping and scrolling.

## How text reaches the screen

```mermaid
sequenceDiagram
    participant Shell as sh (fd 1 = pipe write end)
    participant Pipe as display pipe (bzinit DisplayPipe)
    participant D as bzdisplayd render_loop
    participant R as TextRenderer
    participant FB as FramebufferSurface
    Shell->>Pipe: write("ls\n")
    D->>Pipe: read(0) (non-blocking, 50 ms poll)
    D->>D: AnsiState machine / UTF-8 assembly
    D->>R: draw_str or dispatch_csi
    R->>FB: fill_rect, draw_bitmap, scroll_up
```

Each glyph comes from `bazzulto_display::font_manager::FontManager` (BSL, `userspace/libraries/bsl/Bazzulto.Display`), which rasterizes `JetBrainsMono` from `/system/fonts/JetBrainsMono/` into a coverage bitmap. `FramebufferSurface::draw_bitmap` blends it onto the pixels.

## Supported escape sequences

A CSI (Control Sequence Introducer) sequence is `ESC [`, parameter bytes, then one final byte in `0x40..0x7E`.

| Sequence | Effect | Handled by |
|---|---|---|
| `ESC[2J` | Clear the screen | `TextRenderer::clear_screen` |
| `ESC[H` | Cursor to row 1, column 1 | `TextRenderer::move_to` |
| `ESC[<row>;<col>H` (also `f`) | Cursor to a 1-based position, clamped to the grid | `TextRenderer::move_to` |
| `ESC[K` | Erase from the cursor to the end of the line | `TextRenderer::erase_to_end_of_line` |
| `ESC[<n>C` / `ESC[<n>D` | Cursor right / left by n (default 1) | `cursor_forward` / `cursor_backward` |
| `ESC[7m` | Inverse video on | `TextRenderer::set_inverse` |
| `ESC[m`, `ESC[0m`, `ESC[27m` | Inverse video off | `TextRenderer::set_inverse` |
| `ESC[?25l` / `ESC[?25h` | Hide / show the cursor | `render_loop` flag |
| `ESC[?1049h` / `ESC[?1049l` | Switch to the alternate screen / back to the main screen | `enter_alternate_screen` / `leave_alternate_screen` |

### The alternate screen

A full-screen program such as `edit` or `less` repaints the whole screen. Without help, when it exits the shell's earlier commands and their output are gone. xterm solved this with two screens: `ESC[?1049h` saves the cursor, puts the main screen away and shows a blank alternate screen; `ESC[?1049l` throws the alternate screen away and brings back the main one and the cursor. The program sends the first at start and the second on every way out.

`TextRenderer` keeps the main screen as a copy of its cell grid (`SavedScreen`: characters, cursor position, inverse-video flag), taken by `enter_alternate_screen`. `leave_alternate_screen` copies the grid back and repaints every cell, left to right, through the same `paint_cell` that drew it the first time, so the pixels are the same. A second `h` while on the alternate screen, or an `l` while on the main one, does nothing, as in xterm. The grid stores no attributes, so text that was in inverse video on the main screen comes back in normal video. The hide/show state of the cursor (`ESC[?25l`/`h`) is not part of the save; programs that hide it show it again before they leave.

Every other CSI sequence is read to its final byte and dropped. An `ESC` not followed by `[` is dropped. Outside sequences: `\n` is a new line, `\r` is ignored, and `\x08` (backspace) moves left and erases the cell, which is how the TTY's `BS SPACE BS` echo erases a character.

## Who calls it, and what it calls

- Started by [bzinit](../bzinit/README.md) from `userspace/config/services/bzdisplayd.service`, with `is_display_server = "true"` (fd 0 is the read end of the display pipe), `capabilities = ["display"]` and `restart = "always"`.
- `FramebufferSurface::open` calls `raw_framebuffer_map` (kernel `sys_framebuffer_map` in `kernel/src/systemcalls/threads.rs`). The kernel refuses unless the caller holds `CAP_DISPLAY`. The call returns the mapped address, width, height, stride and the bit position of each color channel.
- `publish_window_size` opens `/dev/tty` and calls `ioctl(TIOCSWINSZ)` with the text grid from `TextRenderer::grid_size`. The kernel (`kernel/src/systemcalls/terminal.rs` `sys_ioctl`) stores it with `tty_set_winsize`, so later `TIOCGWINSZ` calls from the shell or `edit` return the size that is really on screen, not the kernel console's own grid.

## Contracts

- **One writer.** Only a process with `CAP_DISPLAY` can map the framebuffer, and only `bzinit` can grant it. Other programs draw by writing text and escape sequences to stdout.
- **Wrap is deferred, like a VT100.** A character written in the last column leaves the cursor there; the next character wraps first (`TextRenderer::draw_char`). A full last row therefore does not scroll until something more is printed. `sh` line editing depends on this.
- **Pixel format.** Use `stride_words`, not `width`, for row offsets, and the channel shifts from the kernel, not a fixed RGB or BGR order (`src/framebuffer.rs` header).
- **The grid size is reported once,** at start. A program that wants the size asks the TTY with `TIOCGWINSZ`.
- **Reads are non-blocking.** `render_loop` sets `O_NONBLOCK` on fd 0 and sleeps 50 ms when there is no data, so the cursor can blink every 500 ms.
- If no font loads, `render_loop_no_font` keeps draining the pipe so writers never block on a full pipe.

## Files

| File | Role |
|---|---|
| `src/main.rs` | Entry point, `publish_window_size`, `render_loop`, `dispatch_csi`, `parse_csi_number`. |
| `src/text_renderer.rs` | `TextRenderer`: cell grid (`screen`, up to 128 x 256), cursor, inverse video, wrap, scroll, cursor drawing, the saved main screen (`SavedScreen`). |
| `src/framebuffer.rs` | `FramebufferSurface`: the mapped framebuffer and its pixel primitives (`fill_rect`, `draw_bitmap`, `scroll_up`). |

## Limitations

- No scrollback. Issue bz-8si.
- No colors, and stderr is not shown differently from stdout; no `tput`. Issue bz-7ta.
- The window size is never updated after start, and there is no `SIGWINCH`.
