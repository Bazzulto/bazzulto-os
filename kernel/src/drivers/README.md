# Character drivers: terminal, console, UART

This folder holds the kernel's text devices: the terminal line discipline (`tty.rs`), pseudo-terminals (`pty.rs`), the framebuffer text console (`console.rs`) and the PL011 serial port (`uart.rs`).
Together they turn key presses into the bytes a shell reads, and bytes a program writes into characters on the serial line and the screen.
They do not own interrupts or virtio devices: the keyboard driver and the interrupt controller live in [`../platform/`](../platform/README.md), and the keyboard driver pushes bytes into `tty.rs`.
They do not draw the graphical terminal either: that is the userspace server `bzdisplayd`, which maps the framebuffer through [`../display/`](../display/README.md).

Background: [`ARCHITECTURE.md`](../../../ARCHITECTURE.md), [`docs/glossary.md`](../../../docs/glossary.md) (cooked mode, foreground process group, PTY), and [`boot-to-shell.md`](../../../docs/explanation/walkthroughs/boot-to-shell.md) for when each piece comes up.

## Start reading here

1. `kernel/src/drivers/tty.rs` `tty_read_bytes`: what a `read` of the terminal does in cooked and raw mode, including the job-control check and how it waits for input.
2. `kernel/src/drivers/tty.rs` `cooked_mode_process_byte`: the line discipline. Ctrl-C, Ctrl-Z, Ctrl-\, Ctrl-D, backspace, Enter and echo are all handled here.
3. `kernel/src/drivers/tty.rs` `tty_receive_char`: the entry point for keyboard bytes, called from interrupt context.
4. `kernel/src/systemcalls/scheduler.rs` `terminal_read_check` and `terminal_foreground_pgid`: the job-control state the terminal consults (it lives in the syscall layer, next to `sys_tcsetpgrp`).

## How a key reaches the shell

```mermaid
sequenceDiagram
    participant KB as keyboard_irq_handler (platform)
    participant TTY as tty_receive_char
    participant LD as cooked_mode_process_byte
    participant SH as sh in tty_read_bytes
    KB->>TTY: byte from virtio keyboard
    TTY->>LD: cooked mode
    LD->>LD: append to line_buffer, echo to UART and echo pipe
    LD-->>SH: Enter sets line_ready
    SH->>SH: copy line to the user buffer, return
```

Input has two sources.
The virtio keyboard interrupt calls `tty_receive_char`.
Serial input is polled: while it waits, `tty_read_bytes` calls `uart_receive_nonblocking` and feeds each byte to the same `cooked_mode_process_byte`.

`poll`, `select` and `epoll_wait` ask `tty_poll_events`: the terminal is readable once a read would return at once, a whole line in cooked mode and any byte in raw mode (POSIX.1-2017 §11.1.5), and always writable. `tty_receive_char` announces a key with `fs::poll::readiness_changed`; serial bytes announce nothing, so a poller watching the terminal looks again every tick (`fs::poll::needs_periodic_scan`).

While nothing is ready, the reader calls `scheduler::schedule_next`, then unmasks IRQs and executes `WFI` (Wait For Interrupt), then masks them again.
Why: if the shell is the only runnable process, `schedule_next` returns at once with IRQs still masked, and the keyboard interrupt could never fire.
An unmasked pending IRQ makes `WFI` return immediately, so no key is lost (ARM ARM DDI 0487, "WFI").

## Cooked and raw mode

| | Cooked (`TtyMode::Cooked`, the default) | Raw (`TtyMode::Raw`) |
|---|---|---|
| A read returns | one whole line, `\n` included, after Enter or Ctrl-D | one byte, as soon as there is one |
| Echo | yes, to the UART and to the echo pipe | no |
| Ctrl-C / Ctrl-Z / Ctrl-\ | `SIGINT` / `SIGTSTP` / `SIGQUIT` to the foreground group | delivered as plain bytes |
| Switched by | `tty_tcsetattr` with `ICANON` set, or `tty_set_cooked_mode` | `tty_tcsetattr` with `ICANON` clear, or `tty_set_raw_mode` |

Ctrl-D in cooked mode hands over what was typed without a newline; on an empty line the read returns 0, which the program sees as end of file.

The **echo pipe** exists because the terminal on screen is drawn by `bzdisplayd`, not by the kernel.
`sys_read` (`kernel/src/systemcalls/io.rs`) checks whether the reader's fd 1 is the write end of a pipe; if so it registers that pipe with `tty_set_echo_sink` for the duration of the read, so echoed characters reach the display.

## Job control hooks

The terminal belongs to one process group, set with `tcsetpgrp` (`TIOCSPGRP` in `sys_ioctl`, `kernel/src/systemcalls/terminal.rs`).

- `deliver_signal_to_foreground` sends Ctrl-C / Ctrl-Z / Ctrl-\ signals to `terminal_foreground_pgid()` with `Scheduler::send_signal_to_group`. Nothing is sent before a group has been set.
- `tty_read_bytes` first calls `terminal_read_check`. A process of the terminal's session that is not in the foreground group gets `SIGTTIN` for its group and the read returns `EINTR`; if it ignores or blocks `SIGTTIN`, the read returns `EIO` (POSIX.1-2017 §11.1.4).
- While waiting, the read returns `EINTR` as soon as `Process::has_actionable_signal()` is true, so Ctrl-Z can stop a process blocked in a read.

## Output

A write to the terminal (`FileDescriptor::Tty` in `kernel/src/fs/vfs.rs`, or `DevTty` in `kernel/src/fs/devfs.rs`) sends every byte to `uart::putc` and to `console::print_char`.
`sys_write` also mirrors every write to fd 1 and fd 2 onto the serial log as `[stdout]` / `[stderr]` lines; the QEMU regression suite reads those lines.

`console.rs` draws 8x8 glyphs straight into the Limine framebuffer and understands a small ANSI CSI subset (`J`, `H`, `A`-`D`, `K`, `m`).
It is the boot console and the panic screen (`console_panic_screen`).
It reports its grid to the terminal with `tty_set_winsize`; once `bzdisplayd` starts, `TIOCSWINSZ` overwrites that size with the grid that is really on screen.

## Pseudo-terminals

`pty.rs` keeps a fixed table of 16 pairs (`PTY_MAX`).
Opening `/dev/ptmx` calls `pty_allocate` and returns the master; opening `/dev/pts/N` returns the slave. Both paths are special-cased by name in `sys_open` (`kernel/src/systemcalls/io.rs`). `TIOCGPTN` (musl's `ptsname`) finds the pair through `Inode::pty_master_index`, and the pair returns to the pool when the master's last descriptor is closed. Each side is readable while the other side's writes wait and writable while its outgoing ring has room; every read and write calls `fs::poll::readiness_changed`.
Each pair is two ring buffers: master writes go to `master_to_slave`, slave writes go to `slave_to_master`.

## Who calls it, and what it calls

- Callers: `sys_read` / `sys_write` / `sys_ioctl` through `FileDescriptor::Tty` and `DevTty`; `keyboard_irq_handler` (`kernel/src/platform/qemu_virt/keyboard_virtio.rs`) through `tty_receive_char`; `kernel_main` for `uart::early_init` and `console::init`; panic and log code for `uart::puts`.
- Callees: the scheduler (`schedule_next`, `send_signal_to_group`), `terminal_read_check` and `terminal_foreground_pgid` in the syscall layer, and the PL011 registers through the Higher Half Direct Map (HHDM).

## Contracts

- **IRQs masked.** `TTY` and `PTY_TABLE` are single global `UnsafeCell`s; every caller must hold IRQs masked on the single core. `tty_receive_char` runs in IRQ context and touches the same line buffer as the reader.
- **The echo sink pointer** set by `tty_set_echo_sink` must be cleared with `tty_clear_echo_sink` before the caller releases its fd table lock, or the pipe could be freed under it.
- **PL011 address.** `uart::early_init` computes `hhdm_offset + 0x09000000`, the PL011 base from the QEMU `virt` device tree (see CLAUDE.md "Verified machine facts"; PL011 TRM DDI 0183). `uart_receive_nonblocking` reads `UARTFR` (offset `0x018`, bit 4 `RXFE`) and `UARTDR` (offset `0x000`).
- **A new blocking read must check `has_actionable_signal()`**, as `tty_read_bytes` does, or the process cannot be stopped there.

## Files

| File | Role |
|---|---|
| `tty.rs` | Line discipline, cooked/raw mode, termios, window size, echo sink, foreground signals. |
| `pty.rs` | PTY pair table, `PtyMasterInode`, `PtySlaveInode`. |
| `console.rs` | Framebuffer text console with an 8x8 font and ANSI subset; panic screen. |
| `uart.rs` | PL011 transmit (`putc`, `puts`, `put_hex`) and base address. |
| `input.rs` | Empty file, not declared in `mod.rs`: not compiled. |
| `mod.rs` | Module list. |

## Limitations

- Limitation: there is one terminal. `TTY` is a single global, so `/dev/tty` is the same device for every process.
- Limitation: the PTY slave has no line discipline. Its `termios` is stored but reads return raw bytes, and Ctrl-C written to the master is not turned into a signal. Reads do not block when the buffer is empty.
- Limitation: serial input is polled, not interrupt-driven; `hal::uart::irq_handler` is empty.
- Limitation: `console.rs` has no off switch. A write to a `Tty` descriptor or to `/dev/tty` still draws on the framebuffer after `bzdisplayd` has mapped it, so both can draw on the same pixels.
