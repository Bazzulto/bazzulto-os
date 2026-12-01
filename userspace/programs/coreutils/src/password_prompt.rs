//! Reading a password from the terminal with echo off.
//!
//! Shared by `su` (this crate) and `passwd` (the accounts crate, which
//! depends on this one), so every program that asks for a password asks
//! the same way.
//!
//! The password is read from /dev/tty, the controlling terminal, not from
//! standard input: a password must come from the person at the keyboard,
//! never from a pipe or a file another program prepared (the same choice as
//! getpass(3), Linux passwd and su). So `printf 'id\n' | su` still pipes the
//! commands to the new shell, but the password is typed. The terminal keeps
//! its line editing (ICANON) but its ECHO flag is cleared, so the kernel's
//! line discipline does not print the keys (kernel/src/drivers/tty.rs).
//!
//! The prompt is written to /dev/tty as well, never to stderr: it is a
//! question to the person, not an error, and bzdisplayd draws stderr in
//! red. The kernel shows what is written to the terminal through
//! bzdisplayd's stdout pipe, in the terminal's default colors (tty.rs,
//! "Terminal output").
//!
//! Turning echo off is a change to a shared device: if the program died with
//! echo off, the shell would be left typing blind. So the saved mode is
//! written back on every way out: the normal end, and a handler for the
//! terminating signals (SIGHUP, SIGINT, SIGQUIT, SIGTERM) that restores it
//! and then dies of the same signal. SIGKILL cannot be caught; for it, the
//! shell restores the terminal mode after a foreground job dies of a signal.
//! Ctrl-Z is ignored while echo is off, since a stopped program cannot put
//! echo back.

use alloc::vec::Vec;
use bazzulto_system::raw;
use bazzulto_system::signal::Signal;
use crate::{c_path, die_of_signal, write_all, TERMINATING_SIGNALS};

// Linux open(2) flag (kernel systemcalls/mod.rs).
const O_RDWR: i32 = 0x2;

// struct termios is 48 bytes here; c_lflag is the u32 at offset 12.
const TERMIOS_SIZE: usize = 48;
const LOCAL_FLAGS_OFFSET: usize = 12;
const ECHO: u32 = 0x8;
const TCSANOW: i32 = 0;

// Read by the signal handler, so plain statics: set once before the
// handlers are installed.
static mut TERMINAL: i32 = -1;
static mut SAVED_TERMIOS: [u8; TERMIOS_SIZE] = [0; TERMIOS_SIZE];

fn restore_terminal() {
    unsafe {
        if TERMINAL >= 0 {
            raw::raw_tcsetattr(TERMINAL, TCSANOW, (&raw const SAVED_TERMIOS) as *const u8);
        }
    }
}

/// Handler for the terminating signals while echo is off. Async-signal-safe:
/// it only makes system calls.
unsafe extern "C" fn restore_terminal_and_die(signal_number: i32) {
    restore_terminal();
    unsafe {
        let _ = write_all(TERMINAL, b"\n");
    }
    die_of_signal(signal_number);
}

/// Ask each of `prompts` in turn on the terminal and return the lines typed,
/// without their newline. Err when there is no terminal or it reaches end of
/// file (Ctrl-D).
pub fn read_passwords(prompts: &[&str]) -> Result<Vec<Vec<u8>>, &'static str> {
    let terminal = raw::raw_open(c_path("/dev/tty").as_ptr(), O_RDWR, 0);
    if terminal < 0 {
        return Err("no terminal to read the password from");
    }
    let terminal = terminal as i32;
    let mut termios = [0u8; TERMIOS_SIZE];
    if raw::raw_tcgetattr(terminal, termios.as_mut_ptr()) < 0 {
        raw::raw_close(terminal);
        return Err("no terminal to read the password from");
    }
    unsafe {
        SAVED_TERMIOS = termios;
        TERMINAL = terminal;
    }
    for signal in TERMINATING_SIGNALS {
        let _ = Signal::handle(signal, restore_terminal_and_die);
    }
    let _ = Signal::ignore(Signal::Tstp);

    let flags = u32::from_le_bytes(termios[LOCAL_FLAGS_OFFSET..LOCAL_FLAGS_OFFSET + 4].try_into().unwrap_or([0; 4]));
    termios[LOCAL_FLAGS_OFFSET..LOCAL_FLAGS_OFFSET + 4].copy_from_slice(&(flags & !ECHO).to_le_bytes());
    raw::raw_tcsetattr(terminal, TCSANOW, termios.as_ptr());

    let mut answers: Vec<Vec<u8>> = Vec::new();
    for prompt in prompts {
        let _ = write_all(terminal, prompt.as_bytes());
        let line = read_line(terminal);
        // The newline the user typed was not echoed either.
        let _ = write_all(terminal, b"\n");
        match line {
            Some(line) => answers.push(line),
            None => break,
        }
    }

    restore_terminal();
    unsafe {
        TERMINAL = -1;
    }
    raw::raw_close(terminal);
    for signal in TERMINATING_SIGNALS {
        let _ = Signal::reset(signal);
    }
    let _ = Signal::reset(Signal::Tstp);
    if answers.len() == prompts.len() { Ok(answers) } else { Err("end of input") }
}

/// One line from the terminal, without "\n" (or "\r\n"); None at end of file.
fn read_line(terminal: i32) -> Option<Vec<u8>> {
    let mut line: Vec<u8> = Vec::new();
    let mut byte = [0u8; 1];
    loop {
        if raw::raw_read(terminal, byte.as_mut_ptr(), 1) != 1 {
            return None;
        }
        match byte[0] {
            b'\n' => break,
            other => line.push(other),
        }
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    Some(line)
}
