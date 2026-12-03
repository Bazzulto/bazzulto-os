//! bzdisplayd — Bazzulto Display Server
//!
//! The only process that draws on the screen. It maps the boot-time
//! framebuffer (`sys_framebuffer_map`), loads the console font, and draws as
//! terminal text everything the programs on screen write to their stdout
//! and stderr: two pipes bzinit hands it on fd 0 and fd 3. It also keeps
//! the scrollback, moved with Shift-PgUp / Shift-PgDn, which the kernel
//! terminal passes it as "display keys".
//!
//! Start reading at `main`, then `render_loop`. The README has the whole
//! output path and the escape-sequence table.

#![no_std]
#![no_main]

extern crate alloc;

mod cell_image_cache;
mod framebuffer;
mod pixel_format;
mod scrollback;
mod sgr;
mod text_renderer;

use bazzulto_system::raw;
use bazzulto_display::font_manager::{FontManager, FontVariant};
use framebuffer::{FramebufferSurface, FramebufferError};
use sgr::{Attributes, Color, DEFAULT_FOREGROUND, STDERR_FOREGROUND};
use text_renderer::{TextRenderer, FONT_FAMILY};

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    main();
    raw::raw_exit(0)
}

fn write_stderr(message: &str) {
    raw::raw_write(2, message.as_ptr(), message.len());
}

/// The stdout display pipe (bzinit `DisplayPipe`).
const OUTPUT_FD: i32 = 0;
/// The stderr display pipe (bzinit `DISPLAY_ERROR_INPUT_FD`).
const ERROR_OUTPUT_FD: i32 = 3;
/// Where the scrollback size is configured (bzdisplayd README).
const CONFIG_PATH: &[u8] = b"/system/config/bzdisplayd.conf\0";

/// Exit status for "this machine has no screen I can draw on": bzinit's
/// `EXIT_UNAVAILABLE` (`EX_UNAVAILABLE`, BSD `<sysexits.h>`), which bzinit
/// takes as a final failure and does not restart (bzinit README, "Restart").
const EXIT_UNAVAILABLE: i32 = 69;

fn main() {
    // --- Step 1: map the framebuffer ---
    // No framebuffer, or one in a format the renderer cannot draw, is a
    // fact of the machine (baseline §12: a machine without a screen boots
    // with the UART console only): exit EXIT_UNAVAILABLE so bzinit does not
    // restart a display server that can never start. A failed mapping may
    // be transient and exits 1, which bzinit retries.
    let mut surface = match FramebufferSurface::open() {
        Ok(surface) => surface,
        Err(FramebufferError::NotAvailable) => {
            write_stderr("bzdisplayd: no framebuffer: no screen console on this machine; not restarting (exit 69)\n");
            raw::raw_exit(EXIT_UNAVAILABLE);
        }
        Err(FramebufferError::MappingFailed) => {
            write_stderr("bzdisplayd: sys_framebuffer_map failed\n");
            raw::raw_exit(1);
        }
        Err(FramebufferError::UnsupportedFormat(reason)) => {
            write_stderr("bzdisplayd: unsupported framebuffer pixel format: ");
            write_stderr(reason);
            write_stderr("; not restarting (exit 69)\n");
            raw::raw_exit(EXIT_UNAVAILABLE);
        }
    };

    // --- Step 2: initialise font manager ---
    let mut font_manager = FontManager::new();

    // Try to load the preferred console font.
    let font_id = match font_manager.load_font(FONT_FAMILY, FontVariant::default()) {
        Ok(font_id) => font_id,
        Err(_) => {
            write_stderr(
                "bzdisplayd: no font available\
                 — place JetBrainsMono-Regular.ttf in /system/fonts/JetBrainsMono/\n",
            );
            // Stay resident; a future fontmanager install will populate
            // /system/fonts/ and a service restart will find the font.
            render_loop_no_font();
        }
    };

    // --- Step 3: render initial frame ---
    let black = surface.format().pack(0, 0, 0);
    surface.clear(black);

    let renderer = TextRenderer::new(
        13.0,
        8, // left margin (pixels)
        8, // top margin (pixels)
        font_id,
        &mut font_manager,
        &surface,
        read_scrollback_screens(),
    );

    // --- Step 4: main render loop ---
    //
    // bzinit wired the two display pipes to the stdout and stderr of every
    // service that has `display_output = true`, so their output arrives
    // here, on fd 0 and fd 3. What programs write to the terminal itself
    // (/dev/tty) comes on fd 0 too, once the kernel is told so.
    publish_window_size(renderer.grid_size());
    register_terminal_output();
    let mut terminal = Terminal { renderer, font_manager, surface, cursor_enabled: true };
    render_loop(&mut terminal);
}

/// `scrollback_screens` from `/system/config/bzdisplayd.conf`, or the
/// default when the file is missing (`scrollback::screens_from_config`).
fn read_scrollback_screens() -> usize {
    let mut text = [0u8; 1024];
    let mut length = 0;
    let file = raw::raw_open(CONFIG_PATH.as_ptr(), 0 /* O_RDONLY */, 0);
    if file >= 0 {
        while length < text.len() {
            let count = raw::raw_read(file as i32, text[length..].as_mut_ptr(), text.len() - length);
            if count <= 0 {
                break;
            }
            length += count as usize;
        }
        raw::raw_close(file as i32);
    }
    scrollback::screens_from_config(core::str::from_utf8(&text[..length]).unwrap_or(""))
}

/// Report the text grid to the kernel TTY so TIOCGWINSZ returns what is
/// really on screen, not the kernel console's 8x8 cell grid.
fn publish_window_size((rows, cols): (u32, u32)) {
    const TIOCSWINSZ: u64 = 0x5414; // Linux include/uapi/asm-generic/ioctls.h
    let terminal = raw::raw_open(b"/dev/tty\0".as_ptr(), 0, 0);
    if terminal < 0 {
        return;
    }
    let window_size: [u16; 4] = [rows as u16, cols as u16, 0, 0];
    raw::raw_ioctl(terminal as i32, TIOCSWINSZ, window_size.as_ptr() as u64);
    raw::raw_close(terminal as i32);
}

/// Bazzulto ioctl: make the pipe whose read end is `arg` the terminal's
/// display output (kernel `systemcalls/terminal.rs`, `drivers/tty.rs`
/// "Terminal output"). `_IOW('B', 3, int)`.
const BZ_TIOCSDISPLAYPIPE: u64 = 0x4004_4203;

/// Ask the kernel to put what programs write to /dev/tty (the password
/// prompts of `su` and `passwd`), and the echo of typed keys, into the
/// stdout display pipe. Without this they would reach only the serial
/// console. Drawn there in the terminal's default colors, like any stdout.
fn register_terminal_output() {
    let terminal = raw::raw_open(b"/dev/tty\0".as_ptr(), 0, 0);
    if terminal < 0 {
        return;
    }
    if raw::raw_ioctl(terminal as i32, BZ_TIOCSDISPLAYPIPE, OUTPUT_FD as u64) < 0 {
        write_stderr("bzdisplayd: the terminal's own output will not be shown\n");
    }
    raw::raw_close(terminal as i32);
}

// ---------------------------------------------------------------------------
// The terminal: what every stream draws on
// ---------------------------------------------------------------------------

struct Terminal {
    renderer: TextRenderer,
    font_manager: FontManager,
    surface: FramebufferSurface,
    /// `ESC[?25l` / `ESC[?25h`.
    cursor_enabled: bool,
}

// ---------------------------------------------------------------------------
// Streams: the stdout and stderr display pipes
// ---------------------------------------------------------------------------

/// ANSI escape sequence parser state.
///
/// Recognises the subset of CSI (Control Sequence Introducer) sequences
/// listed in `dispatch_csi`. Any unrecognised sequence is silently
/// discarded once the final byte (an ASCII letter) is received.
#[derive(Clone, Copy, PartialEq)]
enum AnsiState {
    /// Normal text rendering.
    Normal,
    /// Received ESC (0x1B), waiting for `[`.
    Escape,
    /// Inside a CSI sequence (`ESC [`), accumulating parameter bytes.
    Csi,
}

/// One display pipe and everything that belongs to its byte stream: the
/// escape-sequence parser, a partial UTF-8 character, and the SGR state.
/// Each pipe has its own, so a color set on stdout does not leak into
/// stderr, and a sequence split across two writes is still understood even
/// when the other pipe's bytes are drawn in between.
struct Stream {
    fd: i32,
    /// Foreground of text whose program chose none: white on stdout, red
    /// on stderr (`sgr.rs`, "The stream default").
    default_foreground: Color,
    attributes: Attributes,
    ansi_state: AnsiState,
    /// Room for the longest sequence bzdisplayd understands with some to
    /// spare: `1;38;2;255;255;255;48;2;255;255;255` is 34 bytes.
    csi_buffer: [u8; 64],
    csi_length: usize,
    /// UTF-8 accumulator — holds a partial multibyte sequence between reads.
    utf8_buffer: [u8; 4],
    utf8_length: usize,
}

impl Stream {
    fn new(fd: i32, default_foreground: Color) -> Stream {
        Stream {
            fd,
            default_foreground,
            attributes: Attributes::RESET,
            ansi_state: AnsiState::Normal,
            csi_buffer: [0; 64],
            csi_length: 0,
            utf8_buffer: [0; 4],
            utf8_length: 0,
        }
    }

    /// Give the renderer this stream's colors.
    fn apply_pen(&self, terminal: &mut Terminal) {
        let (foreground, background) = self.attributes.colors(self.default_foreground);
        terminal.renderer.set_pen(foreground, background, self.attributes.bold, self.attributes.erase_background());
    }

    /// Draw bytes read from this stream.
    ///
    /// Bytes are accumulated in a 4-byte buffer until a complete UTF-8
    /// codepoint is formed before passing it to the text renderer.  This
    /// correctly handles multibyte sequences (2–4 bytes) such as accented
    /// characters, CJK ideographs, and emoji.  Invalid sequences are
    /// discarded after 4 bytes have accumulated without forming a valid
    /// codepoint — the same behavior as most terminals.
    ///
    /// CR (`\r`) bytes are dropped; LF (`\n`) is rendered as a newline.
    fn feed(&mut self, bytes: &[u8], terminal: &mut Terminal) {
        self.apply_pen(terminal);
        for &byte in bytes {
            // --- ANSI escape sequence state machine ---
            match self.ansi_state {
                AnsiState::Escape => {
                    if byte == b'[' {
                        self.ansi_state = AnsiState::Csi;
                        self.csi_length = 0;
                        continue;
                    }
                    // Not a CSI sequence — discard the ESC and process
                    // this byte as normal text.
                    self.ansi_state = AnsiState::Normal;
                }
                AnsiState::Csi => {
                    // CSI parameter bytes are 0x30–0x3F; intermediate 0x20–0x2F;
                    // final byte is 0x40–0x7E (an ASCII letter or symbol).
                    if (0x40..=0x7E).contains(&byte) {
                        let parameters = self.csi_buffer;
                        self.dispatch_csi(&parameters[..self.csi_length], byte, terminal);
                        self.ansi_state = AnsiState::Normal;
                    } else if self.csi_length < self.csi_buffer.len() {
                        self.csi_buffer[self.csi_length] = byte;
                        self.csi_length += 1;
                    }
                    // else: overflow — keep consuming until final byte.
                    continue;
                }
                AnsiState::Normal => {}
            }

            // ESC byte starts a potential escape sequence.
            if byte == 0x1B {
                // Flush any partial UTF-8 sequence before entering escape mode.
                self.utf8_length = 0;
                self.ansi_state = AnsiState::Escape;
                continue;
            }

            // Drop CR; it appears in CRLF line endings and has no display role.
            if byte == b'\r' {
                continue;
            }

            // If we encounter an ASCII byte while holding a partial sequence,
            // the previous sequence was invalid — discard it and start fresh.
            if byte < 0x80 && self.utf8_length > 0 {
                self.utf8_length = 0;
            }

            self.utf8_buffer[self.utf8_length] = byte;
            self.utf8_length += 1;

            match core::str::from_utf8(&self.utf8_buffer[..self.utf8_length]) {
                Ok(text) => {
                    terminal.renderer.draw_str(text);
                    self.utf8_length = 0;
                }
                // Four bytes never formed a valid codepoint — discard.
                Err(_) if self.utf8_length == 4 => self.utf8_length = 0,
                // Partial sequence — keep accumulating.
                Err(_) => {}
            }
        }
    }

    /// Dispatch a completed CSI sequence.
    ///
    /// `params` contains the parameter bytes between `ESC [` and the final
    /// byte. `final_byte` is the command character (e.g. `J`, `H`, `K`).
    ///
    ///   ESC [ 2 J          — erase entire display (clear screen)
    ///   ESC [ J / 0 J      — erase from the cursor to the end of the display
    ///   ESC [ 1 J          — erase from the top of the display to the cursor
    ///   ESC [ H            — cursor home (move to row 1, col 1)
    ///   ESC [ <r> ; <c> H  — cursor position (1-based; `f` is a synonym)
    ///   ESC [ K            — erase to end of line
    ///   ESC [ <n> A / B    — cursor up / down, never scrolling
    ///   ESC [ <n> C / D    — cursor forward / backward
    ///   ESC [ <n> G        — cursor to column n (1-based)
    ///   ESC [ <n> ; ... m  — colors and attributes (`sgr.rs`)
    ///   ESC [ ? 25 l / h   — hide / show the cursor
    ///   ESC [ ? 1049 h / l — switch to the alternate screen / back to the main one
    fn dispatch_csi(&mut self, params: &[u8], final_byte: u8, terminal: &mut Terminal) {
        let Terminal { renderer, cursor_enabled, .. } = terminal;
        match final_byte {
            b'J' if params == b"2" => renderer.clear_screen(),
            b'J' if params.is_empty() || params == b"0" => renderer.erase_below(),
            b'J' if params == b"1" => renderer.erase_above(),
            b'H' | b'f' => {
                let mut fields = params.split(|&byte| byte == b';');
                let row = parse_csi_number(fields.next().unwrap_or(b""));
                let col = parse_csi_number(fields.next().unwrap_or(b""));
                renderer.move_to(row - 1, col - 1);
            }
            b'm' => {
                self.attributes.apply(params);
                self.apply_pen(terminal);
            }
            b'l' if params == b"?25" => *cursor_enabled = false,
            b'h' if params == b"?25" => *cursor_enabled = true,
            // xterm's alternate screen: a full-screen program enters it at
            // start and leaves it at exit, and the screen it covered comes back.
            b'h' if params == b"?1049" => renderer.enter_alternate_screen(),
            b'l' if params == b"?1049" => renderer.leave_alternate_screen(),
            b'K' => renderer.erase_to_end_of_line(),
            b'A' => renderer.cursor_up(parse_csi_number(params)),
            b'B' => renderer.cursor_down(parse_csi_number(params)),
            b'C' => renderer.cursor_forward(parse_csi_number(params)),
            b'D' => renderer.cursor_backward(parse_csi_number(params)),
            b'G' => renderer.cursor_to_column(parse_csi_number(params)),
            // Unrecognised — silently discard.
            _ => {}
        }
    }
}

/// Parse a CSI numeric parameter (e.g. "12" → 12). Returns 1 for empty params
/// (ANSI default for movement commands).
fn parse_csi_number(params: &[u8]) -> u32 {
    let mut value: u32 = 0;
    for &byte in params {
        if byte.is_ascii_digit() {
            value = value.saturating_mul(10).saturating_add((byte - b'0') as u32);
        }
    }
    value.max(1)
}

// ---------------------------------------------------------------------------
// Kernel interfaces of the render loop
// ---------------------------------------------------------------------------

/// Bazzulto ioctl: `[number, unread bytes]` of the oldest write in a pipe
/// (kernel `systemcalls/terminal.rs`).
const BZ_PIPE_OLDEST_WRITE: u64 = 0x8010_4201;
/// Bazzulto ioctl: take the waiting display keys from the terminal.
const BZ_TIOCGDISPLAYKEYS: u64 = 0x8010_4202;
/// Display keys (kernel `drivers/tty.rs`, "Display keys").
const DISPLAY_KEY_PAGE_UP: u8 = 1;
const DISPLAY_KEY_PAGE_DOWN: u8 = 2;

/// Set O_NONBLOCK on a file descriptor via fcntl(fd, F_SETFL, O_NONBLOCK).
fn set_nonblock(fd: i32) {
    const F_SETFL: i32 = 4;
    const O_NONBLOCK: u64 = 0x800;
    raw::raw_fcntl(fd, F_SETFL, O_NONBLOCK);
}

/// `(number, byte count)` of the oldest write waiting in `fd`, or `None`
/// when it is empty. If the pipe cannot say (not a pipe, an older kernel),
/// it is simply read last.
fn oldest_write(fd: i32) -> Option<(u64, usize)> {
    let mut answer = [0u64; 2];
    if raw::raw_ioctl(fd, BZ_PIPE_OLDEST_WRITE, answer.as_mut_ptr() as u64) < 0 {
        return Some((u64::MAX - 1, usize::MAX));
    }
    if answer[1] == 0 { None } else { Some((answer[0], answer[1] as usize)) }
}

// ---------------------------------------------------------------------------
// Render loop
// ---------------------------------------------------------------------------

/// Draw what arrives on both display pipes, in the order it was written,
/// act on the display keys, and blink the cursor while idle.
///
/// The pipes are non-blocking and polled every 50 ms. In each round, the
/// kernel tells which pipe holds the oldest write (`oldest_write`), and
/// that write is read and drawn before any newer one, so stdout and stderr
/// interleave on screen exactly as the programs wrote them.
///
/// Drawing changes only the cells; the pixels follow in one `flush` at the
/// end of the round (`text_renderer.rs`, "Drawing is deferred"). A round
/// stops reading after `FLUSH_EVERY` bytes, so a long burst of output is
/// still shown as it comes.
fn render_loop(terminal: &mut Terminal) -> ! {
    let mut streams = [Stream::new(OUTPUT_FD, DEFAULT_FOREGROUND), Stream::new(ERROR_OUTPUT_FD, STDERR_FOREGROUND)];
    let mut read_buffer = [0u8; 4096];
    const FLUSH_EVERY: usize = 64 * 1024;

    // The blink phase: the cursor is drawn when it is enabled and on.
    let mut cursor_visible = true;
    let mut idle_ticks: u32 = 0;
    const BLINK_INTERVAL: u32 = 10; // 10 × 50ms = 500ms

    for stream in &streams {
        set_nonblock(stream.fd);
    }
    // The display keys come through the terminal; without it there are
    // none, and scrollback is never shown.
    let keyboard = raw::raw_open(b"/dev/tty\0".as_ptr(), 0, 0) as i32;

    let mut drew = true;
    loop {
        // --- Display keys: Shift-PgUp / Shift-PgDn, any other key ---
        let mut keys = [0u8; 16];
        let key_count = if keyboard >= 0 {
            raw::raw_ioctl(keyboard, BZ_TIOCGDISPLAYKEYS, keys.as_mut_ptr() as u64).max(0) as usize
        } else {
            0
        };
        for &key in &keys[..key_count] {
            match key {
                DISPLAY_KEY_PAGE_UP => terminal.renderer.page_up(),
                DISPLAY_KEY_PAGE_DOWN => terminal.renderer.page_down(),
                _ => terminal.renderer.return_to_live(),
            }
            drew = true;
        }

        // --- Output, oldest write first ---
        let mut exhausted = [false; 2];
        let mut bytes_drawn = 0;
        while bytes_drawn < FLUSH_EVERY {
            let mut next: Option<(usize, u64, usize)> = None;
            for (index, stream) in streams.iter().enumerate() {
                if exhausted[index] {
                    continue;
                }
                match oldest_write(stream.fd) {
                    Some((number, count)) if next.map_or(true, |(_, oldest, _)| number < oldest) => {
                        next = Some((index, number, count));
                    }
                    Some(_) => {}
                    None => exhausted[index] = true,
                }
            }
            let Some((index, _, count)) = next else { break };
            let length = count.min(read_buffer.len());
            let bytes_read = raw::raw_read(streams[index].fd, read_buffer.as_mut_ptr(), length);
            if bytes_read <= 0 {
                exhausted[index] = true;
                continue;
            }
            // New output brings the view back to the live screen.
            terminal.renderer.return_to_live();
            drew = true;
            bytes_drawn += bytes_read as usize;
            streams[index].feed(&read_buffer[..bytes_read as usize], terminal);
        }

        let Terminal { renderer, font_manager, surface, cursor_enabled } = terminal;
        if drew {
            // The cursor shows at once where the output left it.
            drew = false;
            idle_ticks = 0;
            cursor_visible = true;
            renderer.flush(*cursor_enabled, font_manager, surface);
            if bytes_drawn > 0 {
                continue;
            }
        } else {
            // Nothing arrived — blink the cursor while idle.
            idle_ticks += 1;
            if idle_ticks >= BLINK_INTERVAL && *cursor_enabled {
                idle_ticks = 0;
                cursor_visible = !cursor_visible;
                renderer.flush(cursor_visible, font_manager, surface);
            }
        }
        let sleep_ts: [u64; 2] = [0, 50_000_000]; // 50ms
        raw::raw_nanosleep(sleep_ts.as_ptr());
    }
}

/// Called when no font is available.  Drains both display pipes so they do
/// not fill up and block writers, but produces no visual output.
fn render_loop_no_font() -> ! {
    let mut buffer = [0u8; 256];
    set_nonblock(OUTPUT_FD);
    set_nonblock(ERROR_OUTPUT_FD);
    loop {
        let output = raw::raw_read(OUTPUT_FD, buffer.as_mut_ptr(), buffer.len());
        let error_output = raw::raw_read(ERROR_OUTPUT_FD, buffer.as_mut_ptr(), buffer.len());
        if output <= 0 && error_output <= 0 {
            let sleep_ts: [u64; 2] = [0, 50_000_000]; // 50ms
            raw::raw_nanosleep(sleep_ts.as_ptr());
        }
    }
}

// ---------------------------------------------------------------------------
// Panic / alloc-error handlers
// ---------------------------------------------------------------------------

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_write(2, b"bzdisplayd: panic\n".as_ptr(), 18);
    raw::raw_exit(1)
}

