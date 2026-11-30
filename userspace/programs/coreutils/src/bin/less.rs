// less [file...] — pager that scrolls both ways
//
//   j ENTER DOWN   line down        k y UP        line up
//   SPACE f PGDN   page down        b PGUP        page up
//   d / u          half page        g < / G >     top / end
//   /regex ENTER   search forward   n / N         next / previous match
//   q              quit
// Files are shown one after the other. Text that fits on one screen is
// written out without waiting (as less -F), and without a reachable
// keyboard the text is copied through, like more.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::raw;
use bazzulto_system::signal::Signal;
use coreutils::regex::Regex;
use coreutils::{die_of_signal, TERMINATING_SIGNALS};
use coreutils::{args, is_terminal, open_file, read_input, read_retrying, write_bytes_stdout, write_error};

// c_lflag bits and offset in struct termios (kernel drivers/tty.rs).
const ICANON: u32 = 0x0002;
const ECHO: u32 = 0x0008;
const LOCAL_FLAGS_OFFSET: usize = 12;
const TIOCGWINSZ: u64 = 0x5413;
const TCSANOW: i32 = 0;
const TAB_WIDTH: usize = 8;

enum Key {
    Byte(u8),
    Up,
    Down,
    PageUp,
    PageDown,
    Quit,
}

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let mut text: Vec<u8> = Vec::new();
    let mut exit_code = 0;
    let standard_input = [String::from("-")];
    for path in if arguments.len() == 1 { &standard_input[..] } else { &arguments[1..] } {
        match read_input(path) {
            Ok(mut bytes) => text.append(&mut bytes),
            Err(errno) => {
                write_error("less", path, errno);
                exit_code = 1;
            }
        }
    }

    // As in more: paging needs a keyboard, standard input when it is the
    // terminal, otherwise /dev/tty.
    let keyboard = if arguments.len() > 1 && is_terminal(0) { 0 } else { open_file("/dev/tty").unwrap_or(-1) };
    let mut window_size = [0u16; 4];
    let has_window = keyboard >= 0
        && raw::raw_ioctl(keyboard, TIOCGWINSZ, window_size.as_mut_ptr() as u64) == 0
        && window_size[0] > 1
        && window_size[1] > 1;
    let page = window_size[0] as usize - 1;
    // One column short of the width, so a full row never wraps by itself.
    let rows = if has_window { wrap(&text, window_size[1] as usize - 1) } else { Vec::new() };
    if !has_window || rows.len() <= page {
        write_bytes_stdout(&text);
        raw::raw_exit(exit_code);
    }

    let _ = Signal::ignore(Signal::Int);
    let mut saved_termios = [0u8; 48];
    raw::raw_tcgetattr(keyboard, saved_termios.as_mut_ptr());
    unsafe {
        KEYBOARD = keyboard;
        SAVED_TERMIOS = saved_termios;
    }
    // Killed by another process or a hangup, still put the terminal back
    // (SIGINT stays ignored: Ctrl-C does not end less).
    for signal in TERMINATING_SIGNALS.into_iter().filter(|signal| *signal != Signal::Int) {
        let _ = Signal::handle(signal, restore_terminal_and_die);
    }
    let mut raw_termios = saved_termios;
    let flags_bytes = &mut raw_termios[LOCAL_FLAGS_OFFSET..LOCAL_FLAGS_OFFSET + 4];
    let local_flags = u32::from_le_bytes([flags_bytes[0], flags_bytes[1], flags_bytes[2], flags_bytes[3]]) & !(ICANON | ECHO);
    flags_bytes.copy_from_slice(&local_flags.to_le_bytes());
    raw::raw_tcsetattr(keyboard, TCSANOW, raw_termios.as_ptr());
    // Page on the alternate screen; leaving it on exit brings back what was
    // on screen before (bzdisplayd README, "Supported escape sequences").
    write_bytes_stdout(b"\x1b[?1049h");

    let last_top = rows.len() - page;
    let mut top = 0usize;
    let mut pattern: Option<Regex> = None;
    let mut message: &str = "";
    loop {
        draw(&rows[top..(top + page).min(rows.len())], page, if !message.is_empty() { message } else if top == last_top { "(END)" } else { ":" });
        message = "";
        let mut search_from: Option<(usize, bool)> = None;
        match read_key(keyboard) {
            Key::Quit | Key::Byte(b'q') | Key::Byte(b'Q') => break,
            Key::Down | Key::Byte(b'j') | Key::Byte(b'\n') | Key::Byte(b'\r') | Key::Byte(b'e') => top += 1,
            Key::Up | Key::Byte(b'k') | Key::Byte(b'y') => top = top.saturating_sub(1),
            Key::PageDown | Key::Byte(b' ') | Key::Byte(b'f') => top += page,
            Key::PageUp | Key::Byte(b'b') => top = top.saturating_sub(page),
            Key::Byte(b'd') => top += page / 2,
            Key::Byte(b'u') => top = top.saturating_sub(page / 2),
            Key::Byte(b'g') | Key::Byte(b'<') => top = 0,
            Key::Byte(b'G') | Key::Byte(b'>') => top = last_top,
            Key::Byte(b'/') => match read_pattern(keyboard).map(|text| Regex::compile(text.as_bytes(), false)) {
                Some(Ok(regex)) => {
                    pattern = Some(regex);
                    search_from = Some((top + 1, true));
                }
                Some(Err(_)) => message = "Invalid pattern",
                None => {}
            },
            Key::Byte(b'n') => search_from = Some((top + 1, true)),
            Key::Byte(b'N') => search_from = Some((top, false)),
            _ => {}
        }
        if let (Some((start, forward)), Some(regex)) = (search_from, &pattern) {
            let matches = |index: &usize| regex.find_at(rows[*index], 0).is_some();
            let found = if forward { (start..rows.len()).find(matches) } else { (0..start).rev().find(matches) };
            match found {
                Some(index) => top = index,
                None => message = "Pattern not found",
            }
        }
        top = top.min(last_top);
    }

    restore_terminal();
    raw::raw_exit(exit_code)
}

/// The keyboard and its mode before less changed it, for restore_terminal.
/// -1: nothing to restore yet.
static mut KEYBOARD: i32 = -1;
static mut SAVED_TERMIOS: [u8; 48] = [0; 48];

/// Leave the alternate screen and put the keyboard mode back: on quit, on a
/// panic and on a terminating signal. Only system calls, so it may run in
/// a signal handler. A terminal ignores ESC[?1049l when it is not on the
/// alternate screen.
fn restore_terminal() {
    write_bytes_stdout(b"\x1b[?1049l");
    let keyboard = unsafe { KEYBOARD };
    if keyboard >= 0 {
        raw::raw_tcsetattr(keyboard, TCSANOW, (&raw const SAVED_TERMIOS) as *const u8);
    }
}

unsafe extern "C" fn restore_terminal_and_die(signal_number: i32) {
    restore_terminal();
    die_of_signal(signal_number);
}

/// Split text into screen rows of at most `width` columns, without newlines.
/// Tabs advance to the next multiple of eight; UTF-8 continuation bytes
/// take no column.
fn wrap(text: &[u8], width: usize) -> Vec<&[u8]> {
    let mut rows = Vec::new();
    for line in text.split(|&byte| byte == b'\n') {
        let mut start = 0;
        let mut column = 0;
        for (index, &byte) in line.iter().enumerate() {
            let advance = match byte {
                b'\t' => TAB_WIDTH - column % TAB_WIDTH,
                0x80..=0xBF => 0,
                _ => 1,
            };
            if column + advance > width {
                rows.push(&line[start..index]);
                start = index;
                column = 0;
            }
            column += if byte == b'\t' { TAB_WIDTH - column % TAB_WIDTH } else { advance };
        }
        rows.push(&line[start..]);
    }
    // The text's final newline does not open another row.
    if text.ends_with(b"\n") {
        rows.pop();
    }
    rows
}

fn draw(rows: &[&[u8]], page: usize, prompt: &str) {
    let mut screen: Vec<u8> = Vec::from(&b"\x1b[2J\x1b[H"[..]);
    for row in rows {
        screen.extend_from_slice(row);
        screen.push(b'\n');
    }
    for _ in rows.len()..page {
        screen.extend_from_slice(b"~\n");
    }
    screen.extend_from_slice(prompt.as_bytes());
    write_bytes_stdout(&screen);
}

/// A key press; end of input or an unreadable keyboard quits.
fn read_key(keyboard: i32) -> Key {
    let next = || {
        let mut key = [0u8; 1];
        if read_retrying(keyboard, &mut key) <= 0 { None } else { Some(key[0]) }
    };
    let first = match next() {
        Some(byte) => byte,
        None => return Key::Quit,
    };
    // ESC [ A/B and ESC [ 5~ / 6~ are the arrow and page keys.
    if first != 0x1b || next() != Some(b'[') {
        return Key::Byte(first);
    }
    match next() {
        Some(b'A') => Key::Up,
        Some(b'B') => Key::Down,
        Some(b'5') => {
            next();
            Key::PageUp
        }
        Some(b'6') => {
            next();
            Key::PageDown
        }
        _ => Key::Byte(0x1b),
    }
}

/// Read a search pattern after "/" on the prompt line, echoing it. ENTER
/// ends it; erasing past the start or ESC cancels.
fn read_pattern(keyboard: i32) -> Option<String> {
    write_bytes_stdout(b"\r/");
    let mut pattern = String::new();
    loop {
        let mut key = [0u8; 1];
        if read_retrying(keyboard, &mut key) <= 0 {
            return None;
        }
        match key[0] {
            b'\n' | b'\r' => return Some(pattern),
            0x1b => return None,
            0x7f | 0x08 => {
                pattern.pop()?;
                write_bytes_stdout(b"\x08 \x08");
            }
            byte if byte >= 0x20 && byte < 0x7f => {
                pattern.push(byte as char);
                write_bytes_stdout(&key);
            }
            _ => {}
        }
    }
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    restore_terminal();
    raw::raw_exit(1)
}
