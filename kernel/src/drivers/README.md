# Character drivers: terminal, console, UART

This folder holds the kernel's text devices: the terminal line discipline (`tty.rs`), pseudo-terminals (`pty.rs`), the framebuffer text console (`console.rs`) and the serial console (`uart.rs`: PL011, Arm Generic UART or 16550), plus two device drivers the platform layer starts: the PL031 real-time clock (`pl031.rs`), the virtio disks and keyboard ([`virtio/`](virtio/README.md)), the NVMe disks ([`nvme/`](nvme/README.md)) and the PCIe enumeration ([`pcie/`](pcie/README.md): every function behind the firmware's ECAM windows, with its BARs; drivers for them come in later phases).
Together they turn key presses into the bytes a shell reads, and bytes a program writes into characters on the serial line and the screen.
They do not own the interrupt controller or decide which devices exist: the GIC lives in [`../arch/arm64/gic/`](../arch/README.md), and [`../platform/`](../platform/README.md) reads from the firmware which UART, clock and virtio devices the machine has and where. The keyboard driver's interrupt and the UART's receive interrupt (`uart::receive_interrupt`, registered for the INTID the devicetree gives and called by `hal::irq::dispatch`) both push bytes into `tty.rs`.
They do not draw the graphical terminal either: that is the userspace server `bzdisplayd`, which maps the framebuffer through [`../display/`](../display/README.md).

Background: [`ARCHITECTURE.md`](../../../ARCHITECTURE.md), [`docs/glossary.md`](../../../docs/glossary.md) (cooked mode, foreground process group, PTY), and [`boot-to-shell.md`](../../../docs/explanation/walkthroughs/boot-to-shell.md) for when each piece comes up.

## Start reading here

1. `kernel/src/drivers/tty.rs` `tty_read_bytes`: what a `read` of the terminal does in cooked and raw mode, including the job-control check and how it waits for input.
2. `kernel/src/drivers/tty.rs` `cooked_mode_process_byte`: the line discipline. Ctrl-C, Ctrl-Z, Ctrl-\, Ctrl-D, backspace, Enter and echo are all handled here.
3. `kernel/src/drivers/tty.rs` `tty_receive_char`: the entry point for every input byte, keyboard or serial, called from interrupt context.
4. `kernel/src/systemcalls/scheduler.rs` `terminal_read_check` and `terminal_foreground_pgid`: the job-control state the terminal consults (it lives in the syscall layer, next to `sys_tcsetpgrp`).

## How a key reaches the shell

```mermaid
sequenceDiagram
    participant KB as keyboard_irq_handler or uart::receive_interrupt
    participant TTY as tty_receive_char
    participant LD as cooked_mode_process_byte
    participant SH as sh asleep in tty_read_bytes
    SH->>SH: no whole line: wait_for_change on TTY_READINESS
    KB->>TTY: byte from the virtio keyboard or the PL011 FIFO
    TTY->>LD: cooked mode
    LD->>LD: append to line_buffer, echo to UART and display pipe
    TTY->>SH: TTY_READINESS.changed(POLLIN) wakes it
    SH->>SH: Enter set line_ready: copy line to the user buffer, return
```

Input has two sources, both interrupts.
The virtio keyboard interrupt calls `tty_receive_char`.
The UART raises its receive interrupt when a byte arrives on the serial line (a PL011's receive or receive-timeout interrupt, PL011 TRM DDI 0183G §3.3.10 UARTIMSC, §3.4.3; a 16550's "received data available"); `uart::receive_interrupt` reads until nothing is left and hands each byte to `tty_receive_char`. Nothing polls the UART, so serial input works the same whether or not a program is reading, and Ctrl-C typed on the serial line reaches the foreground group at once. `uart::enable_receive_interrupt` runs in `platform::init` after the GIC is up and the handler is registered (`hal::irq::set_handler`), and only when the devicetree gave the UART an interrupt; output stays polled, so boot messages need nothing.

`tty_receive_char` announces every byte on the terminal's `Readiness` (`TTY_READINESS`, see `fs/poll.rs`).
A reader with nothing to read sleeps in `fs::poll::wait_for_change` on that key, and so do `poll`, `select` and `epoll_wait` when they watch the terminal. They wake when a byte arrives or a signal does, never on a timer.
`tty_poll_events` answers `poll`: the terminal is readable once a read would return at once, a whole line in cooked mode and any byte in raw mode (POSIX.1-2017 §11.1.5), and always writable.

## Cooked and raw mode

| | Cooked (`TtyMode::Cooked`, the default) | Raw (`TtyMode::Raw`) |
|---|---|---|
| A read returns | one whole line, `\n` included, after Enter or Ctrl-D | one byte, as soon as there is one |
| Echo | yes (while `ECHO` is set), to the UART and to the display pipe | yes while `ECHO` is set, the byte as is |
| Ctrl-C / Ctrl-Z / Ctrl-\ | `SIGINT` / `SIGTSTP` / `SIGQUIT` to the foreground group | delivered as plain bytes |
| Switched by | `tty_tcsetattr` with `ICANON` set, or `tty_set_cooked_mode` | `tty_tcsetattr` with `ICANON` clear, or `tty_set_raw_mode` |

Ctrl-D in cooked mode hands over what was typed without a newline; on an empty line the read returns 0, which the program sees as end of file.

The **display pipe** exists because the terminal on screen is drawn by `bzdisplayd`, not by the kernel. See "Output" below.

## Display keys

`bzdisplayd` keeps the terminal's scrollback but does not read the keyboard, so the TTY passes it the keys it needs (`tty.rs` "Display keys"):

- The virtio keyboard driver (`keyboard_virtio.rs` `handle_key_event`) hands Shift-PgUp and Shift-PgDn to `tty_receive_display_key` and returns: they never enter the line buffer, so the foreground program never sees them.
- `tty_receive_char` notes every other input byte, keyboard or serial, as `DISPLAY_KEY_OTHER` (several bytes in a row count once, so an arrow key's `ESC [ A` is one note).
- Up to 16 notes wait in `TtyState::display_keys`; later ones are dropped. `tty_take_display_keys` hands them out, through the Bazzulto ioctl `BZ_TIOCGDISPLAYKEYS`, only to a process holding `CAP_DISPLAY` ([syscall ABI spec](../../../docs/specs/syscall-abi.md), "Bazzulto ioctl requests").

## Job control hooks

The terminal belongs to one process group, set with `tcsetpgrp` (`TIOCSPGRP` in `sys_ioctl`, `kernel/src/systemcalls/terminal.rs`).

- `deliver_signal_to_foreground` sends Ctrl-C / Ctrl-Z / Ctrl-\ signals to `terminal_foreground_pgid()` with `Scheduler::send_signal_to_group`. Nothing is sent before a group has been set.
- A signal key that finds no live process in the foreground group is held, and sent by `tty_foreground_changed` to the next group made the foreground (`set_terminal_foreground_pgid`, from `tcsetpgrp`). The group is empty between a job's exit and its shell's `tcsetpgrp`; system calls run with IRQs masked, so a key typed while the job exits is taken exactly in that gap, when the shell returns from `waitpid`. Without the hold, `while true; do id; done` ignored Ctrl-C about one time in twenty. Regression case: `jobs: ctrl-c with an empty foreground group` (`tests/libc/test_emptyfg.c`).
- `tty_read_bytes` first calls `terminal_read_check`. A process of the terminal's session that is not in the foreground group gets `SIGTTIN` for its group and the read returns `EINTR`; if it ignores or blocks `SIGTTIN`, the read returns `EIO` (POSIX.1-2017 §11.1.4).
- While waiting, the read returns `EINTR` as soon as `Process::has_actionable_signal()` is true, so Ctrl-Z can stop a process blocked in a read.

## Output

Programs on screen write their stdout and stderr into `bzdisplayd`'s two display pipes, which `bzinit` gives them; the kernel is not involved. What a program writes to the terminal itself goes through `tty.rs` ("Terminal output"):

```mermaid
flowchart LR
    W["write to /dev/tty or a Tty descriptor"] --> TW["tty_write"]
    K["typed key, ECHO set"] --> E["tty_echo_bytes"]
    TW --> U["uart::putc (serial console)"]
    E --> U
    TW --> P["display pipe registered by bzdisplayd"]
    E --> Q["pending_echo (4 KiB)"]
    Q -->|"room in the pipe"| P
    P --> D["bzdisplayd: drawn like stdout"]
    D -->|"read: pipe::space_freed"| Q
```

- A write to the terminal (`FileDescriptor::Tty` in `kernel/src/fs/vfs.rs`, or `DevTty` in `kernel/src/fs/devfs.rs`) calls `tty_write`. It sends every byte to `uart::putc`, then into the display pipe, waiting while that pipe is full like any pipe writer (`EINTR` if a signal comes first).
- The echo of a typed key goes the same two ways (`tty_echo_bytes`), from the keyboard interrupt, which cannot wait. On its way to the pipe it passes through `TtyState::pending_echo`, where it stays while the pipe is full (a program floods the screen faster than bzdisplayd draws). Every read of a pipe ends in `pipe::space_freed`, which calls `tty_flush_pending_echo` before it wakes a blocked writer, so the waiting echo enters the pipe as soon as there is room, ahead of the output that was blocked; `tty_write` flushes it first too. The queue holds 4096 bytes. A key whose echo (at most 4 bytes, `^C\r\n`) would not fit is refused, as a key typed into a full line buffer is, and the first refusal until the queue empties is reported on the UART; a key that sends a signal still sends it. See "Echo when the display falls behind" in `tty.rs`.
- The cooked-mode echo of an erase is `BS SPACE BS`. The line discipline does not know which column the line started at, so it cannot tell when the erased character is on the row above; bzdisplayd knows which rows a wrap started and takes a backspace at their left margin back to the row above ([bzdisplayd README](../../../userspace/system/bzdisplayd/README.md), "Contracts").
- The display pipe is the read end of bzdisplayd's stdout pipe, which it registers at start with the Bazzulto ioctl `BZ_TIOCSDISPLAYPIPE` ([syscall ABI spec](../../../docs/specs/syscall-abi.md)), allowed only with `CAP_DISPLAY`: whoever holds it sees what is typed. `TtyState::display_output` keeps the description, so the buffer lives as long as the registration. Until then (and on a machine without a display) terminal output goes to the UART only.
- Why the stdout pipe: `su` and `passwd` ask for a password on `/dev/tty` (`userspace/programs/coreutils/src/password_prompt.rs`), and a prompt is not an error. bzdisplayd draws the stderr pipe in red.

`sys_write` also mirrors every write to fd 1 and fd 2 onto the serial log as `[stdout]` / `[stderr]` lines; the QEMU regression suite reads those lines.

`console.rs` keeps the framebuffer address and geometry Limine gave and draws 8x8 glyphs for the panic screen (`console_panic_screen`) and the boot refusal screen (`console_refusal_screen`), the only times the kernel draws on the screen.
It reports its grid to the terminal with `tty_set_winsize`; once `bzdisplayd` starts, `TIOCSWINSZ` overwrites that size with the grid that is really on screen.

## Pseudo-terminals

`pty.rs` keeps a fixed table of 16 pairs (`PTY_MAX`).
Opening `/dev/ptmx` calls `pty_allocate` and returns the master; opening `/dev/pts/N` returns the slave. Both paths are special-cased by name in `sys_open` (`kernel/src/systemcalls/io.rs`). `TIOCGPTN` (musl's `ptsname`) finds the pair through `Inode::pty_master_index`, and the pair returns to the pool when the master's last descriptor is closed. Each side is readable while the other side's writes wait and writable while its outgoing ring has room; every read and write announces the change on the other side's `Readiness` (`PTY_READINESS`, see `fs/poll.rs`), so only that side's pollers wake.
Each pair is two ring buffers: master writes go to `master_to_slave`, slave writes go to `slave_to_master`.

## Who calls it, and what it calls

- Callers: `sys_read` / `sys_write` / `sys_ioctl` through `FileDescriptor::Tty` and `DevTty`; `keyboard_irq_handler` (`virtio/keyboard.rs`) through `tty_receive_char`; `hal::uart::init` (`uart::init`), `platform::init` (`pl031`, `virtio::register`, the UART receive interrupt), `kernel_main` (`console::init`); panic, refusal and log code for `uart::puts` and `console::console_refusal_screen`.
- Callees: the scheduler (`schedule_next`, `send_signal_to_group`), `terminal_read_check` and `terminal_foreground_pgid` in the syscall layer, and the PL011 registers through the Higher Half Direct Map (HHDM).

## Contracts

- **IRQs masked.** `TTY` and `PTY_TABLE` are single global `UnsafeCell`s; every caller must hold IRQs masked on the single core. `tty_receive_char` runs in IRQ context and touches the same line buffer as the reader.
- **The display pipe** is set only by `tty_set_display_output` (ioctl `BZ_TIOCSDISPLAYPIPE`, `CAP_DISPLAY`). `tty_write` clones the description before it may wait, so it never holds a borrow of `TTY` while asleep.
- **The UART is the firmware's.** `uart::init` takes the type and physical base the devicetree `/chosen` `stdout-path` node gives (`hal::uart::init`) and programs nothing: firmware set the line, and the kernel never writes the PL011 `UARTIBRD`, `UARTFBRD`, `UARTLCR_H` or `UARTCR`, nor the 16550 `LCR` or divisor (baseline §7, decision D11). On a PL011 or Arm Generic UART it uses only the BSA Appendix B subset: `UARTDR` (`0x000`), `UARTFR` (`0x018`, bits 4 `RXFE` and 5 `TXFF`), `UARTIMSC` (`0x038`, bits 4 `RXIM` and 6 `RTIM`) and `UARTICR` (`0x044`). On a 16550 register n is at `n << reg-shift`, `reg-io-width` 1 or 4 bytes wide; it uses `RBR`/`THR`, `IER`, `MCR.OUT2` and `LSR`.
- **No UART, no serial output.** Before `uart::init`, and on a machine whose `stdout-path` names no UART the kernel can drive, `putc` does nothing; boot refusals then show only on the framebuffer (`console_refusal_screen`).
- **A new blocking read must check `has_actionable_signal()`**, as `tty_read_bytes` does, or the process cannot be stopped there.

## Files

| File | Role |
|---|---|
| `tty.rs` | Line discipline, cooked/raw mode, termios, window size, terminal output (`tty_write`, the display pipe), display keys, foreground signals. |
| `pty.rs` | PTY pair table, `PtyMasterInode`, `PtySlaveInode`. |
| `console.rs` | Framebuffer geometry and 8x8 glyphs for the panic and refusal screens; `print_str` (kernel log to the UART). |
| `uart.rs` | Serial console, PL011 / Generic UART and 16550: `init`, transmit (`putc`, `puts`, `put_hex`, `put_dec`), receive interrupt (`enable_receive_interrupt`, `receive_interrupt`). |
| `pl031.rs` | PL031 real-time clock (`Pl031Rtc`), used for the boot time only when the bootloader gave none. |
| `virtio/` | virtio-mmio block and keyboard drivers ([README](virtio/README.md)). |
| `input.rs` | Empty file, not declared in `mod.rs`: not compiled. |
| `mod.rs` | Module list. |

## Limitations

- Limitation: there is one terminal. `TTY` is a single global, so `/dev/tty` is the same device for every process.
- Limitation: the PTY slave has no line discipline. Its `termios` is stored but reads return raw bytes, and Ctrl-C written to the master is not turned into a signal. Reads do not block when the buffer is empty.
