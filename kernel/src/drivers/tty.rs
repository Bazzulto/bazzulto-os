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
    /// Optional pipe buffer to receive echo output in addition to UART.
    ///
    /// When non-null, `cooked_mode_process_byte` writes echoed characters here
    /// so they appear on the graphical display (bzdisplayd) as well as serial.
    /// Set by `tty_set_echo_sink` before a TTY read; cleared after.
    ///
    /// SAFETY: the pointer is valid for the duration of the TTY read syscall
    /// (IRQs disabled, same execution context). Cleared before the caller's fd
    /// table lock is released, so the pipe buffer cannot be freed beneath us.
    echo_pipe_buffer: *mut crate::fs::pipe::PipeBuffer,
    /// Keys meant for the display server, not for programs, oldest first
    /// (see "Display keys" below).
    display_keys: [u8; DISPLAY_KEY_CAPACITY],
    display_key_count: usize,
}

impl TtyState {
    const fn new() -> Self {
        Self {
            mode: TtyMode::Cooked,
            termios: Termios::cooked_defaults(),
            line_buffer: [0u8; TTY_LINE_BUFFER_CAPACITY],
            line_buffer_length: 0,
            line_ready: false,
            echo_pipe_buffer: core::ptr::null_mut(),
            display_keys: [0; DISPLAY_KEY_CAPACITY],
            display_key_count: 0,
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
    match byte {
        0x03 => {
            // Ctrl+C: deliver SIGINT to the foreground process.
            unsafe { deliver_signal_to_foreground(SIGINT) };
            crate::drivers::uart::puts("^C\r\n");
        }
        0x1A => {
            // Ctrl+Z: deliver SIGTSTP to the foreground process.
            unsafe { deliver_signal_to_foreground(SIGTSTP) };
            crate::drivers::uart::puts("^Z\r\n");
        }
        0x1C => {
            // Ctrl+\: deliver SIGQUIT to the foreground process.
            unsafe { deliver_signal_to_foreground(SIGQUIT) };
            crate::drivers::uart::puts("^\\\r\n");
        }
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

/// Write echo bytes to UART and, if set, to the display pipe buffer.
///
/// Called for every character typed, in both modes. Nothing is echoed while
/// ECHO is clear: a password prompt (su) clears it so the password never
/// reaches the screen, and full-screen programs clear it because they draw
/// what they want themselves.
/// Writing directly to the pipe buffer avoids the scheduler and is safe
/// here because IRQs are disabled (single-core invariant).
///
/// Reference: POSIX.1-2017 §11.2.5 "Local Modes" (ECHO).
fn tty_echo_bytes(state: &TtyState, bytes: &[u8]) {
    if state.termios.c_lflag & TERMIOS_ECHO == 0 {
        return;
    }
    // Always echo to UART / serial.
    for &b in bytes {
        crate::drivers::uart::putc(b);
    }
    // Also write to the display pipe if one is registered.
    if !state.echo_pipe_buffer.is_null() {
        unsafe {
            let buf = &mut *state.echo_pipe_buffer;
            buf.write_bytes(bytes);
            // Wake a blocked reader (bzdisplayd) if there is one.
            buf.wake_blocked_reader();
        }
    }
}

// ---------------------------------------------------------------------------
// Signal delivery
// ---------------------------------------------------------------------------

/// Send the given signal to the terminal's foreground process group (set
/// with `tcsetpgrp`); nothing happens before a group has been set.
///
/// # Safety
/// Must be called with IRQs disabled.
unsafe fn deliver_signal_to_foreground(signal: u8) {
    let pgid = crate::systemcalls::terminal_foreground_pgid();
    if pgid != 0 {
        crate::scheduler::with_scheduler(|scheduler| {
            scheduler.send_signal_to_group(pgid, signal);
        });
    }
}

// ---------------------------------------------------------------------------
// Echo sink — lets sys_read route cooked-mode echo to the display pipe
// ---------------------------------------------------------------------------

/// Register a pipe buffer as the echo sink for the duration of a TTY read.
///
/// Called by `sys_read` immediately before blocking in cooked mode.  The
/// pointer must remain valid until `tty_clear_echo_sink` is called.
///
/// # Safety
/// Must be called with IRQs disabled.  `buf` must outlive the TTY read.
pub unsafe fn tty_set_echo_sink(buf: *mut crate::fs::pipe::PipeBuffer) {
    let state = &mut *TTY.0.get();
    state.echo_pipe_buffer = buf;
}

/// Clear the echo sink registered by `tty_set_echo_sink`.
///
/// # Safety
/// Must be called with IRQs disabled.
pub unsafe fn tty_clear_echo_sink() {
    let state = &mut *TTY.0.get();
    state.echo_pipe_buffer = core::ptr::null_mut();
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
