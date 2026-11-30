//! edit — a small screen text editor in the style of kilo.
//!
//!   edit [file]
//!
//! Ctrl-S saves, Ctrl-Q quits, Ctrl-F searches (arrows move between
//! matches, Enter keeps the position, Esc goes back). Ctrl-C only shows
//! which keys quit, save and find. The screen is drawn
//! with the escape sequences bzdisplayd understands (see CLAUDE.md).

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::raw;
use bazzulto_system::signal::Signal;
use coreutils::{die_of_signal, TERMINATING_SIGNALS};
use coreutils::{args, c_path, open_file, read_file, read_retrying, strerror, target_status, write_all, write_stderr};
use coreutils::{O_CREAT, O_TRUNC, O_WRONLY};

const TAB_STOP: usize = 8;
const TIOCGWINSZ: u64 = 0x5413;
const TCSANOW: i32 = 0;
const ENOENT: i64 = -2;
const DEFAULT_MODE: u32 = 0o644;
const HELP: &str = "Ctrl-S save | Ctrl-Q quit | Ctrl-F find";
const CONTROL_C_HELP: &str = "Ctrl-Q quits, Ctrl-S saves, Ctrl-F finds";

// struct termios as the kernel lays it out (drivers/tty.rs): four u32 flag
// words, then c_cc. Bit values follow Linux include/uapi/asm-generic/termbits.h.
const TERMIOS_SIZE: usize = 48;
const INPUT_FLAGS_OFFSET: usize = 0;
const LOCAL_FLAGS_OFFSET: usize = 12;
const ICRNL: u32 = 0x100;
const IXON: u32 = 0x400;
const ISIG: u32 = 0x1;
const ICANON: u32 = 0x2;
const ECHO: u32 = 0x8;
const IEXTEN: u32 = 0x8000;

const fn control(key: u8) -> u8 {
    key & 0x1f
}

#[derive(Clone, Copy, PartialEq)]
enum Key {
    Byte(u8),
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Delete,
    Escape,
}

// ---------------------------------------------------------------------------
// Terminal
// ---------------------------------------------------------------------------

static mut TERMINAL: i32 = -1;
static mut SAVED_TERMIOS: [u8; TERMIOS_SIZE] = [0; TERMIOS_SIZE];

fn flags_at(termios: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([termios[offset], termios[offset + 1], termios[offset + 2], termios[offset + 3]])
}

fn set_flags_at(termios: &mut [u8], offset: usize, flags: u32) {
    termios[offset..offset + 4].copy_from_slice(&flags.to_le_bytes());
}

/// Put the keyboard in raw mode and return it with the window size.
fn enable_raw_mode() -> Result<(i32, usize, usize), &'static str> {
    let terminal = open_file("/dev/tty").map_err(|_| "cannot open /dev/tty")?;
    let mut termios = [0u8; TERMIOS_SIZE];
    if raw::raw_tcgetattr(terminal, termios.as_mut_ptr()) < 0 {
        return Err("not a terminal");
    }
    unsafe {
        TERMINAL = terminal;
        SAVED_TERMIOS = termios;
    }
    let input_flags = flags_at(&termios, INPUT_FLAGS_OFFSET) & !(ICRNL | IXON);
    let local_flags = flags_at(&termios, LOCAL_FLAGS_OFFSET) & !(ICANON | ECHO | ISIG | IEXTEN);
    set_flags_at(&mut termios, INPUT_FLAGS_OFFSET, input_flags);
    set_flags_at(&mut termios, LOCAL_FLAGS_OFFSET, local_flags);
    raw::raw_tcsetattr(terminal, TCSANOW, termios.as_ptr());
    // A kill from another process (or a hangup) must not leave the keyboard
    // raw and the alternate screen up. SIGINT is caught too: ISIG is off,
    // so it can only come from `kill`.
    for signal in TERMINATING_SIGNALS {
        let _ = Signal::handle(signal, restore_terminal_and_die);
    }
    // Draw on the alternate screen, so the shell's screen comes back when
    // restore_terminal leaves it (bzdisplayd README, "Supported escape
    // sequences").
    let _ = write_all(1, b"\x1b[?1049h");

    let mut window_size = [0u16; 4];
    let (rows, cols) = if raw::raw_ioctl(terminal, TIOCGWINSZ, window_size.as_mut_ptr() as u64) == 0
        && window_size[0] > 0
        && window_size[1] > 0
    {
        (window_size[0] as usize, window_size[1] as usize)
    } else {
        (24, 80)
    };
    Ok((terminal, rows.max(3), cols.max(10)))
}

/// Restore the saved terminal mode and go back to the main screen, as it
/// was before edit started. Every exit after `enable_raw_mode` goes through
/// here: the end of `_start`, the panic handler and the handler of the
/// terminating signals. Before raw mode there is
/// nothing to restore.
fn restore_terminal() {
    let terminal = unsafe { TERMINAL };
    if terminal < 0 {
        return;
    }
    unsafe {
        raw::raw_tcsetattr(terminal, TCSANOW, (&raw const SAVED_TERMIOS) as *const u8);
    }
    let _ = write_all(1, b"\x1b[m\x1b[?25h\x1b[?1049l");
}

/// Handler for `TERMINATING_SIGNALS`: put the terminal back, then die of
/// the signal. Async-signal-safe: restore_terminal only makes system calls.
unsafe extern "C" fn restore_terminal_and_die(signal_number: i32) {
    restore_terminal();
    die_of_signal(signal_number);
}

fn read_byte(terminal: i32) -> Option<u8> {
    let mut byte = [0u8; 1];
    if read_retrying(terminal, &mut byte) == 1 {
        Some(byte[0])
    } else {
        None
    }
}

/// Keyboard decoder. The kernel queues a whole escape sequence at once, so
/// the bytes after ESC are read without a timeout; a byte that does not
/// continue a sequence is kept for the next key.
struct Keyboard {
    terminal: i32,
    pending: Option<u8>,
}

impl Keyboard {
    fn next_byte(&mut self) -> Option<u8> {
        self.pending.take().or_else(|| read_byte(self.terminal))
    }

    fn read_key(&mut self) -> Option<Key> {
        let byte = self.next_byte()?;
        if byte != 0x1b {
            return Some(Key::Byte(byte));
        }
        let introducer = self.next_byte()?;
        if introducer != b'[' && introducer != b'O' {
            self.pending = Some(introducer);
            return Some(Key::Escape);
        }
        let key = match self.next_byte()? {
            b'A' => Key::Up,
            b'B' => Key::Down,
            b'C' => Key::Right,
            b'D' => Key::Left,
            b'H' => Key::Home,
            b'F' => Key::End,
            digit @ b'0'..=b'9' => {
                if self.next_byte()? != b'~' {
                    return Some(Key::Escape);
                }
                match digit {
                    b'1' | b'7' => Key::Home,
                    b'4' | b'8' => Key::End,
                    b'3' => Key::Delete,
                    b'5' => Key::PageUp,
                    b'6' => Key::PageDown,
                    _ => Key::Escape,
                }
            }
            _ => Key::Escape,
        };
        Some(key)
    }
}

// ---------------------------------------------------------------------------
// Rows
// ---------------------------------------------------------------------------

/// Column on screen of byte `cx` in `chars`, with tabs expanded.
fn render_column(chars: &[u8], cx: usize) -> usize {
    chars[..cx.min(chars.len())].iter().fold(0, |column, &byte| {
        if byte == b'\t' {
            column + TAB_STOP - column % TAB_STOP
        } else {
            column + 1
        }
    })
}

/// The line as it is shown: tabs become spaces, other control bytes `?`.
fn render(chars: &[u8]) -> Vec<u8> {
    let mut shown = Vec::with_capacity(chars.len());
    for &byte in chars {
        if byte == b'\t' {
            shown.push(b' ');
            while shown.len() % TAB_STOP != 0 {
                shown.push(b' ');
            }
        } else if byte < 0x20 || byte == 0x7f {
            shown.push(b'?');
        } else {
            shown.push(byte);
        }
    }
    shown
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from > haystack.len() {
        return None;
    }
    haystack[from..].windows(needle.len()).position(|window| window == needle).map(|index| index + from)
}

/// Last match that starts before `before`.
fn rfind(haystack: &[u8], needle: &[u8], before: usize) -> Option<usize> {
    if needle.is_empty() || before == 0 {
        return None;
    }
    let end = (before - 1 + needle.len()).min(haystack.len());
    haystack[..end].windows(needle.len()).rposition(|window| window == needle)
}

// ---------------------------------------------------------------------------
// Editor
// ---------------------------------------------------------------------------

struct Editor {
    keyboard: Keyboard,
    rows: Vec<Vec<u8>>,
    /// Cursor: byte `cx` of row `cy`; `cy == rows.len()` is the line after the end.
    cx: usize,
    cy: usize,
    row_offset: usize,
    column_offset: usize,
    screen_rows: usize,
    screen_cols: usize,
    filename: Option<String>,
    dirty: bool,
    quit_armed: bool,
    message: String,
}

impl Editor {
    fn new(keyboard: Keyboard, rows: usize, cols: usize) -> Editor {
        Editor {
            keyboard,
            rows: Vec::new(),
            cx: 0,
            cy: 0,
            row_offset: 0,
            column_offset: 0,
            screen_rows: rows - 2,
            screen_cols: cols,
            filename: None,
            dirty: false,
            quit_armed: false,
            message: String::from(HELP),
        }
    }

    fn load(&mut self, contents: &[u8]) {
        let text = contents.strip_suffix(b"\n").unwrap_or(contents);
        if !contents.is_empty() {
            self.rows = text.split(|&byte| byte == b'\n').map(Vec::from).collect();
        }
    }

    fn row_length(&self, row: usize) -> usize {
        self.rows.get(row).map_or(0, Vec::len)
    }

    /// Width of the line-number column, including its trailing space.
    fn gutter_width(&self) -> usize {
        let mut digits = 1;
        let mut count = self.rows.len();
        while count >= 10 {
            count /= 10;
            digits += 1;
        }
        digits.max(3) + 1
    }

    fn text_cols(&self) -> usize {
        self.screen_cols.saturating_sub(self.gutter_width()).max(1)
    }

    // --- editing ---

    fn insert_byte(&mut self, byte: u8) {
        if self.cy == self.rows.len() {
            self.rows.push(Vec::new());
        }
        self.rows[self.cy].insert(self.cx, byte);
        self.cx += 1;
        self.dirty = true;
    }

    fn insert_newline(&mut self) {
        if self.cy == self.rows.len() {
            self.rows.push(Vec::new());
        } else {
            let tail = self.rows[self.cy].split_off(self.cx);
            self.rows.insert(self.cy + 1, tail);
        }
        self.cy += 1;
        self.cx = 0;
        self.dirty = true;
    }

    /// Delete the byte before the cursor, joining lines at column 0.
    fn backspace(&mut self) {
        if self.cy == self.rows.len() {
            if self.cy == 0 {
                return;
            }
            self.cy -= 1;
            self.cx = self.row_length(self.cy);
            return;
        }
        if self.cx > 0 {
            self.rows[self.cy].remove(self.cx - 1);
            self.cx -= 1;
        } else if self.cy > 0 {
            let line = self.rows.remove(self.cy);
            self.cy -= 1;
            self.cx = self.rows[self.cy].len();
            self.rows[self.cy].extend_from_slice(&line);
        } else {
            return;
        }
        self.dirty = true;
    }

    fn delete_forward(&mut self) {
        if self.cy < self.rows.len() && (self.cx < self.row_length(self.cy) || self.cy + 1 < self.rows.len()) {
            self.move_cursor(Key::Right);
            self.backspace();
        }
    }

    // --- movement ---

    fn move_cursor(&mut self, key: Key) {
        match key {
            Key::Left => {
                if self.cx > 0 {
                    self.cx -= 1;
                } else if self.cy > 0 {
                    self.cy -= 1;
                    self.cx = self.row_length(self.cy);
                }
            }
            Key::Right => {
                if self.cy < self.rows.len() {
                    if self.cx < self.row_length(self.cy) {
                        self.cx += 1;
                    } else {
                        self.cy += 1;
                        self.cx = 0;
                    }
                }
            }
            Key::Up => self.cy = self.cy.saturating_sub(1),
            Key::Down => self.cy = (self.cy + 1).min(self.rows.len()),
            Key::Home => self.cx = 0,
            Key::End => self.cx = self.row_length(self.cy),
            Key::PageUp => self.cy = self.row_offset.saturating_sub(self.screen_rows),
            Key::PageDown => {
                self.cy = (self.row_offset + 2 * self.screen_rows - 1).min(self.rows.len());
            }
            _ => {}
        }
        self.cx = self.cx.min(self.row_length(self.cy));
    }

    // --- screen ---

    fn scroll(&mut self) {
        if self.cy < self.row_offset {
            self.row_offset = self.cy;
        }
        if self.cy >= self.row_offset + self.screen_rows {
            self.row_offset = self.cy + 1 - self.screen_rows;
        }
        let rx = self.rows.get(self.cy).map_or(0, |row| render_column(row, self.cx));
        let text_cols = self.text_cols();
        if rx < self.column_offset {
            self.column_offset = rx;
        }
        if rx >= self.column_offset + text_cols {
            self.column_offset = rx + 1 - text_cols;
        }
    }

    fn refresh(&mut self) {
        self.scroll();
        let gutter = self.gutter_width();
        let text_cols = self.text_cols();
        let mut frame: Vec<u8> = Vec::with_capacity(self.screen_rows * (self.screen_cols + 16));
        frame.extend_from_slice(b"\x1b[?25l");
        for screen_row in 0..self.screen_rows {
            frame.extend_from_slice(format!("\x1b[{};1H", screen_row + 1).as_bytes());
            let file_row = screen_row + self.row_offset;
            if let Some(row) = self.rows.get(file_row) {
                frame.extend_from_slice(format!("{:>width$} ", file_row + 1, width = gutter - 1).as_bytes());
                let shown = render(row);
                let start = self.column_offset.min(shown.len());
                let end = (start + text_cols).min(shown.len());
                frame.extend_from_slice(&shown[start..end]);
            } else {
                frame.push(b'~');
            }
            frame.extend_from_slice(b"\x1b[K");
        }
        self.draw_status_bar(&mut frame);
        frame.extend_from_slice(format!("\x1b[{};1H\x1b[K", self.screen_rows + 2).as_bytes());
        let message = self.message.as_bytes();
        frame.extend_from_slice(&message[..message.len().min(self.screen_cols)]);

        let rx = self.rows.get(self.cy).map_or(0, |row| render_column(row, self.cx));
        let cursor_row = self.cy - self.row_offset + 1;
        let cursor_col = rx - self.column_offset + gutter + 1;
        frame.extend_from_slice(format!("\x1b[{};{}H\x1b[?25h", cursor_row, cursor_col).as_bytes());
        let _ = write_all(1, &frame);
    }

    fn draw_status_bar(&self, frame: &mut Vec<u8>) {
        let name = self.filename.as_deref().unwrap_or("[No Name]");
        let left = format!(" {}{} - {} lines", name, if self.dirty { " [+]" } else { "" }, self.rows.len());
        let rx = self.rows.get(self.cy).map_or(0, |row| render_column(row, self.cx));
        let right = format!("Ln {}, Col {} ", self.cy + 1, rx + 1);
        let mut bar: Vec<u8> = Vec::from(left.as_bytes());
        if bar.len() + right.len() <= self.screen_cols {
            bar.resize(self.screen_cols - right.len(), b' ');
            bar.extend_from_slice(right.as_bytes());
        } else {
            bar.resize(self.screen_cols, b' ');
        }
        frame.extend_from_slice(format!("\x1b[{};1H\x1b[7m", self.screen_rows + 1).as_bytes());
        frame.extend_from_slice(&bar);
        frame.extend_from_slice(b"\x1b[m");
    }

    fn set_message(&mut self, message: String) {
        self.message = message;
    }

    /// Read a line on the message bar. `on_key` sees every key with the
    /// text typed so far. Returns None when the user presses Esc.
    fn prompt(&mut self, label: &str, mut on_key: impl FnMut(&mut Editor, &[u8], Key)) -> Option<Vec<u8>> {
        let mut input: Vec<u8> = Vec::new();
        loop {
            let text = String::from_utf8_lossy(&input).into_owned();
            self.set_message(format!("{}{}", label, text));
            self.refresh();
            let key = self.keyboard.read_key().unwrap_or(Key::Escape);
            match key {
                Key::Escape => {
                    on_key(self, &input, key);
                    self.set_message(String::new());
                    return None;
                }
                Key::Byte(b'\n') | Key::Byte(b'\r') => {
                    on_key(self, &input, key);
                    self.set_message(String::new());
                    return Some(input);
                }
                Key::Byte(0x08) | Key::Byte(0x7f) => {
                    input.pop();
                }
                Key::Byte(byte) if (0x20..0x7f).contains(&byte) => input.push(byte),
                _ => {}
            }
            on_key(self, &input, key);
        }
    }

    // --- commands ---

    fn save(&mut self) {
        if self.filename.is_none() {
            match self.prompt("Save as: ", |_, _, _| {}) {
                Some(name) if !name.is_empty() => self.filename = Some(String::from_utf8_lossy(&name).into_owned()),
                _ => {
                    self.set_message(String::from("Save aborted"));
                    return;
                }
            }
        }
        let Some(path) = self.filename.clone() else { return };
        let mut contents: Vec<u8> = Vec::new();
        for row in &self.rows {
            contents.extend_from_slice(row);
            contents.push(b'\n');
        }
        match write_atomically(&path, &contents) {
            Ok(()) => {
                self.dirty = false;
                self.set_message(format!("\"{}\" {} bytes written", path, contents.len()));
            }
            Err(errno) => self.set_message(format!("Cannot save: {}", strerror(errno))),
        }
    }

    fn find(&mut self) {
        let (saved_cx, saved_cy) = (self.cx, self.cy);
        let (saved_row_offset, saved_column_offset) = (self.row_offset, self.column_offset);
        let mut current: Option<(usize, usize)> = None;
        let accepted = self.prompt("Search (arrows: next/prev, Enter, Esc): ", |editor, query, key| {
            let found = match key {
                Key::Down | Key::Right => current.and_then(|from| editor.search(query, from, true)),
                Key::Up | Key::Left => current.and_then(|from| editor.search(query, from, false)),
                Key::Byte(b'\n') | Key::Byte(b'\r') | Key::Escape => return,
                _ => editor.search_from_start(query, (saved_cy, saved_cx)),
            };
            if let Some((row, column)) = found {
                current = found;
                editor.cy = row;
                editor.cx = column;
            }
        });
        if accepted.is_none() {
            self.cx = saved_cx;
            self.cy = saved_cy;
            self.row_offset = saved_row_offset;
            self.column_offset = saved_column_offset;
        }
    }

    /// First match at or after `(row, column)`, wrapping around the file.
    fn search_from_start(&self, query: &[u8], (row, column): (usize, usize)) -> Option<(usize, usize)> {
        if let Some(column) = self.rows.get(row).and_then(|line| find(line, query, column)) {
            return Some((row, column));
        }
        self.search(query, (row, usize::MAX), true)
    }

    /// The next (or previous) match after the one at `(row, column)`.
    fn search(&self, query: &[u8], (row, column): (usize, usize), forward: bool) -> Option<(usize, usize)> {
        let count = self.rows.len();
        if count == 0 {
            return None;
        }
        let row = row.min(count - 1);
        let in_row = if forward {
            find(&self.rows[row], query, column.saturating_add(1))
        } else {
            rfind(&self.rows[row], query, column.min(self.rows[row].len()))
        };
        if let Some(column) = in_row {
            return Some((row, column));
        }
        for step in 1..=count {
            let candidate = if forward { (row + step) % count } else { (row + count - step % count) % count };
            let line = &self.rows[candidate];
            let found = if forward { find(line, query, 0) } else { rfind(line, query, line.len()) };
            if let Some(column) = found {
                return Some((candidate, column));
            }
        }
        None
    }

    /// Handle one key. Returns false when the editor should exit.
    fn process_key(&mut self, key: Key) -> bool {
        let quit_armed = core::mem::replace(&mut self.quit_armed, false);
        self.message.clear();
        match key {
            Key::Byte(byte) if byte == control(b'q') => {
                if self.dirty && !quit_armed {
                    self.quit_armed = true;
                    self.set_message(String::from("Unsaved changes! Press Ctrl-Q again to quit without saving."));
                } else {
                    return false;
                }
            }
            Key::Byte(byte) if byte == control(b's') => self.save(),
            Key::Byte(byte) if byte == control(b'f') => self.find(),
            // Ctrl-C is a plain byte here (ISIG is off). Someone pressing it
            // wants out, so say how instead of doing nothing.
            Key::Byte(byte) if byte == control(b'c') => self.set_message(String::from(CONTROL_C_HELP)),
            Key::Byte(b'\n') | Key::Byte(b'\r') => self.insert_newline(),
            Key::Byte(0x08) | Key::Byte(0x7f) => self.backspace(),
            Key::Delete => self.delete_forward(),
            Key::Byte(byte) if byte == b'\t' || byte >= 0x20 => self.insert_byte(byte),
            Key::Byte(_) | Key::Escape => {}
            movement => self.move_cursor(movement),
        }
        true
    }
}

/// Write `contents` to a temporary file next to `path`, then rename it over
/// `path`, so a crash never leaves a half-written file. The permissions of
/// the existing file are kept.
fn write_atomically(path: &str, contents: &[u8]) -> Result<(), i64> {
    let mode = target_status(path).map(|status| status.permissions()).unwrap_or(DEFAULT_MODE);
    let temporary = match path.rsplit_once('/') {
        Some((directory, name)) => format!("{}/.{}.edit-tmp", directory, name),
        None => format!(".{}.edit-tmp", path),
    };
    let temporary_path = c_path(&temporary);
    let fd = raw::raw_open(temporary_path.as_ptr(), O_WRONLY | O_CREAT | O_TRUNC, mode);
    if fd < 0 {
        return Err(fd);
    }
    let fd = fd as i32;
    let mut result = write_all(fd, contents);
    if result.is_ok() {
        let synced = raw::raw_fsync(fd);
        if synced < 0 {
            result = Err(synced);
        }
    }
    raw::raw_close(fd);
    let finish = |result: i64| if result < 0 { Err(result) } else { Ok(()) };
    result = result
        .and_then(|_| finish(raw::raw_chmod(temporary_path.as_ptr(), mode)))
        .and_then(|_| finish(raw::raw_rename(temporary_path.as_ptr(), c_path(path).as_ptr())));
    if result.is_err() {
        raw::raw_unlink(temporary_path.as_ptr());
    }
    result
}

fn fail(subject: &str, problem: &str) -> ! {
    write_stderr(&format!("edit: {}: {}\n", subject, problem));
    raw::raw_exit(1)
}

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    if arguments.len() > 2 {
        fail("usage", "edit [file]");
    }
    let filename = arguments.get(1).cloned();
    let contents = match filename.as_deref().map(read_file) {
        None | Some(Err(ENOENT)) => Vec::new(),
        Some(Ok(contents)) => contents,
        Some(Err(errno)) => fail(filename.as_deref().unwrap_or(""), strerror(errno)),
    };
    let (terminal, rows, cols) = match enable_raw_mode() {
        Ok(terminal) => terminal,
        Err(problem) => fail("terminal", problem),
    };
    let mut editor = Editor::new(Keyboard { terminal, pending: None }, rows, cols);
    editor.load(&contents);
    editor.filename = filename;
    loop {
        editor.refresh();
        let Some(key) = editor.keyboard.read_key() else { break };
        if !editor.process_key(key) {
            break;
        }
    }
    restore_terminal();
    raw::raw_exit(0)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    restore_terminal();
    write_stderr("edit: internal error\n");
    raw::raw_exit(1)
}
