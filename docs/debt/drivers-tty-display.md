# Debt: drivers, TTY and display

The terminal line discipline is `kernel/src/drivers/tty.rs` and `drivers/pty.rs` (start with the [drivers README](../../kernel/src/drivers/README.md)); terminal `ioctl`s are in `kernel/src/systemcalls/terminal.rs`; the screen is drawn by `userspace/system/bzdisplayd`.
What counts as debt, and how to add an item: [README](README.md).

### Kernel echo goes only to the UART

- Where: `kernel/src/drivers/tty.rs` (cooked-mode echo of `^C` and of keys with no reader).
- Limitation: the echo is written to the serial port, not to the screen.
- Impact: on the window, Ctrl-C shows no `^C` and type-ahead is invisible.
- Fix: send the echo through the same path as program output (to `bzdisplayd`).
- Issue: none yet.

### Programs cannot tell the terminal from a pipe

- Where: `userspace/system/bzinit` (stdout and stderr of interactive programs are pipes to `bzdisplayd`); `kernel/src/systemcalls/terminal.rs` (`TIOCGWINSZ` succeeds on any descriptor).
- Limitation: `tcgetattr` returns `ENOTTY` on those pipes, but `TIOCGWINSZ` succeeds on them, so musl's `isatty` is always true.
- Impact: programs that change behaviour on a terminal (colours, `more`, line buffering) guess wrong when really writing to a pipe; `more` decides by looking at the keyboard instead.
- Fix: give interactive programs a PTY slave as stdout/stderr, with `bzdisplayd` on the master; make `TIOCGWINSZ` fail with `ENOTTY` on non-terminals.
- Issue: none yet.

### The PTY has no line discipline

- Where: `kernel/src/drivers/pty.rs`.
- Limitation: the PTY slave stores termios but has no line discipline: no line editing, no echo to the master, Ctrl-C and Ctrl-Z do nothing, and its reads do not block.
- Impact: a program on a PTY sees raw, non-blocking input. No program in the tree uses PTYs yet.
- Fix: share one line discipline between the console (`tty.rs`) and PTY slaves, with a foreground process group per PTY.
- Issue: bz-hvx.

### Missing termios controls

- Where: `kernel/src/drivers/tty.rs`.
- Limitation: there is no `ISIG`, `ICRNL`, `ONLCR`, `VMIN`/`VTIME` or `c_cc`. The Ctrl-C, Ctrl-Z and Ctrl-\ signals and the `\r` conversion exist only in canonical mode. `stty` offers only `icanon`, `echo` and the window size for that reason.
- Impact: raw-mode programs cannot keep Ctrl-C as a signal; the editor recognises a lone Esc only when the next key arrives (no `VTIME`).
- Fix: implement these flags in the line discipline (POSIX.1-2017 §11.2), then widen `stty`.
- Issue: none yet (related: bz-8kt).

### Serial input is polled, so `poll` on the terminal looks every tick

- Where: `kernel/src/drivers/tty.rs` (`uart_receive_nonblocking`, `tty_poll_events`); `fs/poll.rs` `needs_periodic_scan`.
- Limitation: the PL011 receive interrupt is not used: bytes typed on the serial port are found only when something reads the UART. A task in `poll`, `select` or `epoll_wait` on the terminal therefore wakes once per tick (10 ms) to look; keyboard input (virtio) wakes it at once.
- Impact: up to 10 ms latency and a wake-up per tick while a program polls the terminal; cooked `read` of the terminal still spins with `wfi` in the same way.
- Fix: enable the PL011 RX interrupt (UARTIMSC.RXIM, PL011 TRM DDI 0183 §3.3.10), feed bytes to `tty_receive_char` from the handler, and drop the periodic scan.
- Issue: none yet.
