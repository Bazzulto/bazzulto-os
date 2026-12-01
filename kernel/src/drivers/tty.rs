// drivers/tty.rs — Simple TTY backed by the PL011 UART.
//
// Implements line-buffered (cooked) mode for normal use and raw mode for
// character-by-character reading.
//
// Input arrives only by interrupt: the virtio keyboard
// (`keyboard_virtio::keyboard_irq_handler`) and the PL011 receive interrupt
// (`uart::receive_interrupt`) both call `tty_receive_char`, which runs the
// line discipline and announces the change on `TTY_READINESS`. A reader
// with nothing to read, and a poller of the terminal, sleep in
// `fs::poll::wait_for_change` on that key: they wake when a byte arrives
// (or a signal does), never on a timer.
//
// Signal delivery:
//   Ctrl+C (0x03) → SIGINT  (signal 2)  to foreground process.
//   Ctrl+Z (0x1A) → SIGTSTP (signal 20) to foreground process.
//   Ctrl+\ (0x1C) → SIGQUIT (signal 3)  to foreground process.
//
// Reference:
//   POSIX.1-2017 §11 (General Terminal Interface).
//   Linux tty/n_tty.c (line discipline reference).

use core::cell::UnsafeCell;

// ---------------------------------------------------------------------------
// POSIX signal numbers used here
// ---------------------------------------------------------------------------

/// SIGINT — interactive attention signal.
const SIGINT: u8 = 2;

/// SIGQUIT — quit signal (Ctrl+\).
const SIGQUIT: u8 = 3;

/// SIGTSTP — terminal stop signal (Ctrl+Z).
const SIGTSTP: u8 = 20;

// ---------------------------------------------------------------------------
// POSIX termios flag constants (c_lflag bits)
// ---------------------------------------------------------------------------

/// ICANON — enable canonical (line-buffered) mode.
pub const TERMIOS_ICANON: u32 = 0x0002;

/// ECHO — enable echo of input characters.
pub const TERMIOS_ECHO: u32 = 0x0008;

// ---------------------------------------------------------------------------
// POSIX termios structure
// ---------------------------------------------------------------------------

/// Subset of POSIX `struct termios`.
///
/// Only the fields relevant to the current TTY implementation are used.
/// Reference: POSIX.1-2017 §11.1.
#[derive(Clone, Copy)]
#[repr(C)]
pub struct Termios {
    /// Input mode flags (not yet interpreted by this driver).
    pub c_iflag: u32,
    /// Output mode flags (not yet interpreted by this driver).
    pub c_oflag: u32,
    /// Control mode flags (not yet interpreted by this driver).
    pub c_cflag: u32,
    /// Local mode flags.  ICANON and ECHO are the two active ones.
    pub c_lflag: u32,
    /// Control characters array (POSIX NCCS = 32).
    pub c_cc: [u8; 32],
}

impl Termios {
    /// Default cooked-mode termios: ICANON | ECHO set.
    pub const fn cooked_defaults() -> Self {
        Self {
            c_iflag: 0,
            c_oflag: 0,
            c_cflag: 0,
            c_lflag: TERMIOS_ICANON | TERMIOS_ECHO,
            c_cc: [0u8; 32],
        }
    }
}

// ---------------------------------------------------------------------------
// TTY modes
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TtyMode {
    /// Line-buffered mode.  Input is delivered to the process after Enter.
    Cooked,
    /// Character-by-character mode.  No line buffering, no echo processing.
    Raw,
}

// ---------------------------------------------------------------------------
// TTY line buffer
// ---------------------------------------------------------------------------

/// Maximum characters in the cooked-mode line buffer.
///
/// POSIX MAX_CANON: at least 255.  We use 4096 to match Linux's N_TTY_BUF_SIZE.
const TTY_LINE_BUFFER_CAPACITY: usize = 4096;

// ---------------------------------------------------------------------------
// Window size globals
// ---------------------------------------------------------------------------

/// Terminal row count, set by the console driver after framebuffer init.
static mut TERMINAL_ROWS: u16 = 25;

/// Terminal column count, set by the console driver after framebuffer init.
static mut TERMINAL_COLS: u16 = 80;

// ---------------------------------------------------------------------------
// TTY state
// ---------------------------------------------------------------------------

struct TtyState {
    mode: TtyMode,
    termios: Termios,
    line_buffer: [u8; TTY_LINE_BUFFER_CAPACITY],
    line_buffer_length: usize,
    /// True when a complete line (terminated by '\n') is available in the buffer.
    line_ready: bool,
    /// Where the terminal's output is shown: the read end of the display
    /// server's stdout pipe, registered by bzdisplayd with the ioctl
    /// `BZ_TIOCSDISPLAYPIPE` (see "Terminal output" below). `None` until
    /// then, and on a machine without a display: the output goes to the
    /// UART only. Holding the description keeps the pipe buffer alive.
    display_output: Option<alloc::sync::Arc<crate::fs::vfs::FileDescriptor>>,
    /// Keys meant for the display server, not for programs, oldest first
    /// (see "Display keys" below).
    display_keys: [u8; DISPLAY_KEY_CAPACITY],
    display_key_count: usize,
    /// Echo that has not fit in the display pipe yet, oldest first (see
    /// "Echo when the display falls behind" below).
    pending_echo: [u8; PENDING_ECHO_CAPACITY],
    pending_echo_length: usize,
    /// A refused key was reported on the UART since the queue last emptied.
    refused_key_reported: bool,
    /// The signal of a key typed while the foreground group had no process
    /// to take it, or 0 (see "Signal delivery" below).
    held_signal: u8,
}

impl TtyState {
    const fn new() -> Self {
        Self {
            mode: TtyMode::Cooked,
            termios: Termios::cooked_defaults(),
            line_buffer: [0u8; TTY_LINE_BUFFER_CAPACITY],
            line_buffer_length: 0,
            line_ready: false,
            display_output: None,
            display_keys: [0; DISPLAY_KEY_CAPACITY],
            display_key_count: 0,
            pending_echo: [0; PENDING_ECHO_CAPACITY],
            pending_echo_length: 0,
            refused_key_reported: false,
            held_signal: 0,
        }
    }
}

struct SyncTtyState(UnsafeCell<TtyState>);
// SAFETY: single-core; IRQs must be disabled when calling TTY functions.
unsafe impl Sync for SyncTtyState {}

static TTY: SyncTtyState = SyncTtyState(UnsafeCell::new(TtyState::new()));

// ---------------------------------------------------------------------------
// Readiness
// ---------------------------------------------------------------------------

/// What readers and pollers of the terminal sleep on (`fs::poll`). Its
/// input side changes when a byte arrives; the terminal is always writable.
static TTY_READINESS: crate::fs::poll::Readiness = crate::fs::poll::Readiness::new();

/// The terminal's `Readiness`, for `fs::poll::descriptor_readiness` and
/// `/dev/tty`.
pub fn tty_readiness() -> &'static crate::fs::poll::Readiness {
    &TTY_READINESS
}

// ---------------------------------------------------------------------------
// TTY read — called from the VFS layer
// ---------------------------------------------------------------------------

const EINTR: i64 = -4;

fn interrupted_by_signal() -> bool {
    unsafe {
        crate::scheduler::with_scheduler(|scheduler| {
            scheduler.current_process().map(|process| process.has_actionable_signal()).unwrap_or(false)
        })
    }
}

/// Read up to `destination.len()` bytes from the TTY, applying the current mode.
///
/// In cooked mode: blocks until a full line is entered, then delivers up to
/// `destination.len()` bytes.  The '\n' is included.
///
/// In raw mode: reads exactly one character and returns it immediately.
///
/// Returns the byte count, EINTR when a signal arrives while waiting, or the
/// error of `terminal_read_check` for a background process.
///
/// # Safety
/// Must be called with IRQs disabled (for scheduler interactions).
pub unsafe fn tty_read_bytes(destination: &mut [u8]) -> i64 {
    if destination.is_empty() {
        return 0;
    }
    let job_control = crate::systemcalls::terminal_read_check();
    if job_control != 0 {
        return job_control;
    }

    // Sleep until `read` can return: a byte in raw mode, a whole line in
    // cooked mode. The state is read through the raw pointer on every
    // round, because the interrupt handlers change it while this task
    // sleeps.
    loop {
        let seen = crate::fs::poll::sequence();
        if tty_input_ready() {
            break;
        }
        if interrupted_by_signal() { return EINTR; }
        crate::fs::poll::wait_for_change(seen, None, &[TTY_READINESS.key()]);
    }

    let state = &mut *TTY.0.get();
    match state.mode {
        TtyMode::Raw => {
            // Raw mode: one byte at a time.
            let byte = state.line_buffer[0];
            let remaining = state.line_buffer_length - 1;
            if remaining > 0 {
                state.line_buffer.copy_within(1..1 + remaining, 0);
            }
            state.line_buffer_length = remaining;
            state.line_ready = false;
            destination[0] = byte;
            1
        }
        TtyMode::Cooked => {
            // Copy the line into the destination.
            let to_copy = destination.len().min(state.line_buffer_length);
            destination[..to_copy].copy_from_slice(&state.line_buffer[..to_copy]);

            // Shift remaining bytes left (partial reads).
            let remaining = state.line_buffer_length - to_copy;
            if remaining > 0 {
                state.line_buffer.copy_within(to_copy..state.line_buffer_length, 0);
            }
            state.line_buffer_length = remaining;
            if remaining == 0 {
                state.line_ready = false;
            }
            to_copy as i64
        }
    }
}

/// True once a read would return at once: any byte in raw mode, a whole
/// line in cooked (canonical) mode (POSIX.1-2017 §11.1.5 "Canonical Mode
/// Input Processing").
///
/// # Safety
/// IRQs masked (the interrupt handlers write the same state).
unsafe fn tty_input_ready() -> bool {
    let state = &*TTY.0.get();
    match state.mode {
        TtyMode::Raw => state.line_buffer_length > 0,
        TtyMode::Cooked => state.line_ready,
    }
}

/// Process one byte in cooked mode.
///
/// Handles:
///   - '\r' (0x0D): convert to '\n' and mark line ready.
///   - '\n' (0x0A): append to buffer and mark line ready.
///   - BS / DEL (0x08 / 0x7F): erase last character with VT100 backspace sequence.
///   - ETX (0x03): send SIGINT to the foreground process.
///   - SUB (0x1A): send SIGTSTP to the foreground process.
///   - FS  (0x1C): send SIGQUIT to the foreground process.
///   - All other printable bytes: append to buffer and echo.
fn cooked_mode_process_byte(state: &mut TtyState, byte: u8) {
    if let Some((signal, echo)) = signal_key(byte) {
        unsafe { deliver_signal_to_foreground(state, signal) };
        // Shown like any echo, as Linux does with ECHOCTL.
        tty_echo_bytes(state, echo);
        return;
    }
    match byte {
        // Ctrl+D: hand over what was typed without a newline; an empty line
        // makes the read return 0, which is end of file.
        0x04 => state.line_ready = true,
        0x08 | 0x7F => {
            // Backspace / DEL: erase last character.
            if state.line_buffer_length > 0 {
                state.line_buffer_length -= 1;
                tty_echo_bytes(state, b"\x08 \x08"); // VT100 backspace-space-backspace
            }
        }
        b'\r' | b'\n' => {
            if state.line_buffer_length < TTY_LINE_BUFFER_CAPACITY {
                state.line_buffer[state.line_buffer_length] = b'\n';
                state.line_buffer_length += 1;
            }
            state.line_ready = true;
            tty_echo_bytes(state, b"\r\n");
        }
        printable if printable >= 0x20 && printable < 0x7F => {
            if state.line_buffer_length < TTY_LINE_BUFFER_CAPACITY {
                state.line_buffer[state.line_buffer_length] = printable;
                state.line_buffer_length += 1;
                // Echo the character to UART and display pipe.
                tty_echo_bytes(state, &[printable]);
            }
        }
        _ => {} // ignore other control characters
    }
}

/// The keys that send a signal in canonical mode, with the signal and
/// the echo that shows them: Ctrl+C SIGINT, Ctrl+Z SIGTSTP, Ctrl+\ SIGQUIT.
fn signal_key(byte: u8) -> Option<(u8, &'static [u8])> {
    match byte {
        0x03 => Some((SIGINT, b"^C\r\n")),
        0x1A => Some((SIGTSTP, b"^Z\r\n")),
        0x1C => Some((SIGQUIT, b"^\\\r\n")),
        _ => None,
    }
}

/// Write echo bytes to UART and, if one is registered, to the display pipe.
///
/// Called for every character typed, in both modes. Nothing is echoed while
/// ECHO is clear: a password prompt (su) clears it so the password never
/// reaches the screen, and full-screen programs clear it because they draw
/// what they want themselves.
/// Writing directly to the pipe buffer avoids the scheduler and is safe
/// here because IRQs are disabled (single-core invariant). This runs in
/// the keyboard interrupt, which cannot wait for room: what does not fit
/// waits in `pending_echo` (see "Echo when the display falls behind").
///
/// Reference: POSIX.1-2017 §11.2.5 "Local Modes" (ECHO).
fn tty_echo_bytes(state: &mut TtyState, bytes: &[u8]) {
    if state.termios.c_lflag & TERMIOS_ECHO == 0 {
        return;
    }
    for &b in bytes {
        crate::drivers::uart::putc(b);
    }
    if state.display_output.is_none() {
        return;
    }
    // `tty_receive_char` refused the key unless its echo fits here.
    let length = state.pending_echo_length;
    let count = bytes.len().min(PENDING_ECHO_CAPACITY - length);
    state.pending_echo[length..length + count].copy_from_slice(&bytes[..count]);
    state.pending_echo_length += count;
    flush_pending_echo(state);
}

// ---------------------------------------------------------------------------
// Echo when the display falls behind
// ---------------------------------------------------------------------------
//
// The echo of a key is written into bzdisplayd's stdout pipe from the
// keyboard interrupt, which cannot sleep until the pipe has room. When a
// program floods the screen faster than bzdisplayd draws, the pipe (64 KiB)
// is full, and the echo waits in `pending_echo`, behind any echo already
// waiting. It moves into the pipe as soon as bzdisplayd reads: every read
// of a pipe ends in `pipe::space_freed`, which calls `tty_flush_pending_echo`
// before it wakes a blocked writer, so the echo keeps its place before
// whatever the program writes next.
//
//   key --> line discipline --echo--> pending_echo --(room?)--> display pipe
//                                          ^                         |
//                                          +--- space_freed <-- bzdisplayd reads
//
// The queue is bounded (`PENDING_ECHO_CAPACITY`). A key whose echo would
// not fit is refused, like a key typed into a full line buffer: what the
// program reads and what the screen shows stay the same. It is never
// dropped silently: the first refusal until the queue empties is reported
// on the UART. A key that sends a signal still sends it, so Ctrl-C can stop
// the program that floods the screen.

/// Echo bytes kept while the display pipe is full: about a thousand keys
/// typed while bzdisplayd is 64 KiB behind.
const PENDING_ECHO_CAPACITY: usize = 4096;

/// The longest echo of one key (`^C\r\n`).
const LONGEST_KEY_ECHO: usize = 4;

/// Move as much of `pending_echo` as fits into the display pipe, and wake
/// its reader if anything moved.
fn flush_pending_echo(state: &mut TtyState) {
    if state.pending_echo_length == 0 {
        return;
    }
    let Some(crate::fs::vfs::FileDescriptor::Pipe(handle)) = state.display_output.as_deref() else { return };
    let buffer = handle.buffer_mut();
    let written = buffer.write_bytes(&state.pending_echo[..state.pending_echo_length]);
    if written == 0 {
        return;
    }
    state.pending_echo.copy_within(written..state.pending_echo_length, 0);
    state.pending_echo_length -= written;
    if state.pending_echo_length == 0 {
        state.refused_key_reported = false;
    }
    buffer.wake_blocked_reader();
}

/// Called by `pipe::space_freed` after any pipe was read: if echo is
/// waiting, the display pipe may have room for it now.
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn tty_flush_pending_echo() {
    flush_pending_echo(&mut *TTY.0.get());
}

/// False when the echo of one more key might not fit in `pending_echo`.
fn echo_has_room(state: &TtyState) -> bool {
    state.termios.c_lflag & TERMIOS_ECHO == 0
        || state.display_output.is_none()
        || PENDING_ECHO_CAPACITY - state.pending_echo_length >= LONGEST_KEY_ECHO
}

// ---------------------------------------------------------------------------
// Signal delivery
// ---------------------------------------------------------------------------

// A signal key goes to the terminal's foreground process group (POSIX.1-2017
// §11.1.9). Between the moment the last process of a foreground job exits
// and the moment its shell takes the terminal back (`tcsetpgrp` right after
// `waitpid`), that group has no process: a Ctrl-C typed then would reach no
// one. On Linux that gap lasts microseconds. Here system calls run with IRQs
// masked, so a key typed while the job exits is only taken when the shell
// returns from `waitpid` to EL0, before its `tcsetpgrp`: the key always
// lands in the gap. `while true; do id; done` ran one short job after the
// other and ignored Ctrl-C about one time in twenty (the regression suite
// then typed every later command into the still-running loop).
//
// So a signal key that finds no live process in the foreground group is
// held, and sent to the next group made the foreground
// (`tty_foreground_changed`, from `tcsetpgrp`): the shell's own group when
// it takes the terminal back. The shell gets the Ctrl-C exactly as if it
// had been typed a moment later, at its prompt. A later key replaces a
// held one.
//
//   job exits --> fg group empty --Ctrl-C--> held --tcsetpgrp(shell)--> SIGINT to the shell

/// Send the given signal to the terminal's foreground process group (set
/// with `tcsetpgrp`), or hold it when that group has no live process.
/// Nothing happens before a group has been set.
///
/// # Safety
/// Must be called with IRQs disabled, without the scheduler lock held.
unsafe fn deliver_signal_to_foreground(state: &mut TtyState, signal: u8) {
    let pgid = crate::systemcalls::terminal_foreground_pgid();
    if pgid == 0 {
        return;
    }
    let delivered = crate::scheduler::with_scheduler(|scheduler| {
        let has_live_process = scheduler.processes().any(|process| {
            process.pgid == pgid && !matches!(process.state, crate::process::ProcessState::Zombie { .. })
        });
        if has_live_process {
            scheduler.send_signal_to_group(pgid, signal);
        }
        has_live_process
    });
    state.held_signal = if delivered { 0 } else { signal };
}

/// The terminal has a new foreground group (`tcsetpgrp`): send it the
/// signal key held while the old one had no process.
///
/// # Safety
/// Must be called with IRQs disabled, without the scheduler lock held.
pub unsafe fn tty_foreground_changed() {
    let state = &mut *TTY.0.get();
    let signal = core::mem::take(&mut state.held_signal);
    if signal != 0 {
        deliver_signal_to_foreground(state, signal);
    }
}

// ---------------------------------------------------------------------------
// Terminal output — what a program writes to the terminal itself
// ---------------------------------------------------------------------------
//
// A program's stdout and stderr reach the screen through bzdisplayd's two
// display pipes, which bzinit gives it. But a program may also write to
// the terminal directly, by opening /dev/tty: su and passwd ask for a
// password there (getpass(3) does the same), because the prompt belongs to
// the person at the keyboard even when stdout is a pipe. Such writes, and
// the echo of the keys typed, go to the UART (the serial console) and into
// the display pipe bzdisplayd registered, the stdout one, so they are drawn
// like normal output in the terminal's default colors, never in the red of
// stderr, and in order with everything else (every pipe write is numbered,
// `fs/pipe.rs`).
//
//   program --write(/dev/tty)--> tty_write --+--> UART
//                                            +--> display pipe --> bzdisplayd
//   keyboard IRQ --> line discipline --echo--+

/// Make `description` (the read end of a pipe) the terminal's display
/// output. bzdisplayd calls this through `BZ_TIOCSDISPLAYPIPE` at start,
/// and again after a restart, which replaces the old pipe.
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn tty_set_display_output(description: alloc::sync::Arc<crate::fs::vfs::FileDescriptor>) {
    (*TTY.0.get()).display_output = Some(description);
}

/// Write `bytes` to the terminal: the UART, then the display pipe (see
/// "Terminal output"). Waits while the pipe is full, like any pipe writer.
/// Returns the byte count, or -4 (EINTR) when a signal came before any
/// byte reached the display.
///
/// # Safety
/// Must be called from system call context with IRQs disabled. The TTY
/// state is not borrowed while the write waits.
pub unsafe fn tty_write(bytes: &[u8]) -> i64 {
    for &byte in bytes {
        crate::drivers::uart::putc(byte);
    }
    // Echo typed before this write goes first; if it does not all fit, the
    // pipe is full and the write below waits, while `space_freed` moves
    // the echo in ahead of it.
    flush_pending_echo(&mut *TTY.0.get());
    let display = (*TTY.0.get()).display_output.clone();
    let Some(crate::fs::vfs::FileDescriptor::Pipe(handle)) = display.as_deref() else {
        return bytes.len() as i64;
    };
    match crate::fs::pipe::pipe_write_blocking(handle, bytes) {
        crate::fs::pipe::PipeWriteResult::Written(count) => count as i64,
        // bzdisplayd holds the read end, so this needs it gone and
        // replaced; the UART had the bytes.
        crate::fs::pipe::PipeWriteResult::BrokenPipe(_) => bytes.len() as i64,
        crate::fs::pipe::PipeWriteResult::Interrupted => -4,
    }
}

// ---------------------------------------------------------------------------
// tty_receive_char — inject a character from a keyboard driver
// ---------------------------------------------------------------------------

/// Receive one character from an input driver (IRQ context).
///
/// Runs the line discipline of the current mode on it. Called from
/// `keyboard_virtio::keyboard_irq_handler` and `uart::receive_interrupt`.
///
/// # Safety
/// Must be called from an IRQ handler with IRQs masked at EL1.
pub unsafe fn tty_receive_char(byte: u8) {
    let state = &mut *TTY.0.get();
    record_display_key(state, DISPLAY_KEY_OTHER);
    if !echo_has_room(state) {
        // See "Echo when the display falls behind".
        if !state.refused_key_reported {
            state.refused_key_reported = true;
            crate::drivers::uart::puts("\r\ntty: the display is not reading its pipe; typed keys are refused\r\n");
        }
        if state.mode == TtyMode::Cooked {
            if let Some((signal, _)) = signal_key(byte) {
                deliver_signal_to_foreground(state, signal);
            }
        }
        return;
    }
    match state.mode {
        TtyMode::Raw => {
            // Raw mode: put byte directly in buffer, no editing or signals;
            // echoed as is when the program left ECHO set.
            if state.line_buffer_length < TTY_LINE_BUFFER_CAPACITY {
                state.line_buffer[state.line_buffer_length] = byte;
                state.line_buffer_length += 1;
                tty_echo_bytes(state, &[byte]);
            }
        }
        TtyMode::Cooked => {
            cooked_mode_process_byte(state, byte);
        }
    }
    // A reader or poller waiting for input on the terminal looks again.
    TTY_READINESS.changed(crate::fs::poll::POLLIN);
}

// ---------------------------------------------------------------------------
// Display keys — keys the display server acts on itself
// ---------------------------------------------------------------------------
//
// bzdisplayd keeps the terminal's scrollback, but it does not read the
// keyboard: every key goes to this line discipline. So the keyboard driver
// hands Shift-PgUp and Shift-PgDn here instead of to `tty_receive_char`
// (they never reach the foreground program), and every byte that does go to
// programs is noted as "another key", which takes the view back to the
// bottom. bzdisplayd collects the notes with the Bazzulto ioctl
// `BZ_TIOCGDISPLAYKEYS` (`systemcalls/terminal.rs`), which only a process
// holding `CAP_DISPLAY` may make.

/// How many display keys wait for bzdisplayd; later ones are dropped.
const DISPLAY_KEY_CAPACITY: usize = 16;
/// Shift-PgUp: show the page of scrollback above.
pub const DISPLAY_KEY_PAGE_UP: u8 = 1;
/// Shift-PgDn: show the page below.
pub const DISPLAY_KEY_PAGE_DOWN: u8 = 2;
/// Any other key: back to the bottom.
pub const DISPLAY_KEY_OTHER: u8 = 3;

fn record_display_key(state: &mut TtyState, key: u8) {
    // An escape sequence is several bytes for one key: one note is enough.
    let count = state.display_key_count;
    if key == DISPLAY_KEY_OTHER && count > 0 && state.display_keys[count - 1] == key {
        return;
    }
    if count < DISPLAY_KEY_CAPACITY {
        state.display_keys[count] = key;
        state.display_key_count += 1;
    }
}

/// A key for the display server (`DISPLAY_KEY_PAGE_UP` or `_DOWN`), from
/// the keyboard driver in IRQ context.
///
/// # Safety
/// Must be called with IRQs masked at EL1.
pub unsafe fn tty_receive_display_key(key: u8) {
    record_display_key(&mut *TTY.0.get(), key);
}

/// Move the waiting display keys, oldest first, into `destination`;
/// returns how many. Keys that do not fit stay for the next call.
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn tty_take_display_keys(destination: &mut [u8]) -> usize {
    let state = &mut *TTY.0.get();
    let taken = destination.len().min(state.display_key_count);
    destination[..taken].copy_from_slice(&state.display_keys[..taken]);
    state.display_keys.copy_within(taken..state.display_key_count, 0);
    state.display_key_count -= taken;
    taken
}

/// `poll` events of the terminal: readable once `read` would return at
/// once (`tty_input_ready`); always writable.
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn tty_poll_events() -> u32 {
    if tty_input_ready() {
        crate::fs::poll::POLLIN | crate::fs::poll::POLLOUT
    } else {
        crate::fs::poll::POLLOUT
    }
}

// ---------------------------------------------------------------------------
// Mode control
// ---------------------------------------------------------------------------

/// Switch the TTY to raw mode.
pub fn tty_set_raw_mode() {
    unsafe {
        let state = &mut *TTY.0.get();
        state.mode = TtyMode::Raw;
        state.termios.c_lflag &= !TERMIOS_ICANON;
    }
}

/// Switch the TTY to cooked (line-buffered) mode.
pub fn tty_set_cooked_mode() {
    unsafe {
        let state = &mut *TTY.0.get();
        state.mode = TtyMode::Cooked;
        state.termios.c_lflag |= TERMIOS_ICANON;
    }
}

// ---------------------------------------------------------------------------
// termios get/set
// ---------------------------------------------------------------------------

/// Copy the current termios settings into `*termios_ptr`.
///
/// # Safety
/// `termios_ptr` must be a valid, writable pointer to a `Termios`.
/// Must be called with IRQs disabled.
pub unsafe fn tty_tcgetattr(termios_ptr: *mut Termios) {
    let state = &*TTY.0.get();
    core::ptr::write(termios_ptr, state.termios);
}

/// Apply new termios settings from `*termios_ptr`.
///
/// If `c_lflag & ICANON == 0` the TTY switches to raw mode; otherwise cooked.
///
/// # Safety
/// `termios_ptr` must be a valid, readable pointer to a `Termios`.
/// Must be called with IRQs disabled.
pub unsafe fn tty_tcsetattr(termios_ptr: *const Termios) {
    let new_termios = core::ptr::read(termios_ptr);
    let state = &mut *TTY.0.get();
    state.termios = new_termios;
    if new_termios.c_lflag & TERMIOS_ICANON == 0 {
        state.mode = TtyMode::Raw;
    } else {
        state.mode = TtyMode::Cooked;
    }
}

// ---------------------------------------------------------------------------
// Window size
// ---------------------------------------------------------------------------

/// Record the terminal dimensions (called from console.rs after framebuffer init).
pub fn tty_set_winsize(rows: u16, cols: u16) {
    unsafe {
        TERMINAL_ROWS = rows;
        TERMINAL_COLS = cols;
    }
}

/// Write the terminal dimensions into the caller's variables.
///
/// # Safety
/// Both pointers must be valid and writable.
pub unsafe fn tty_get_winsize(rows: *mut u16, cols: *mut u16) {
    core::ptr::write(rows, TERMINAL_ROWS);
    core::ptr::write(cols, TERMINAL_COLS);
}

/// Return the terminal dimensions as a `(rows, cols)` tuple.
pub fn tty_get_winsize_pair() -> (u16, u16) {
    unsafe { (TERMINAL_ROWS, TERMINAL_COLS) }
}
