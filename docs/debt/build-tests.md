# Debt: build, release image and tests

The build is the top-level `Makefile`; the regression suite is `tests/run_qemu.py` (see [Run the tests](../guides/run-the-tests.md)).
What counts as debt, and how to add an item: [README](README.md).

### The test hook is built into every kernel

- Where: `kernel/src/systemcalls/io.rs` `sys_write` (the "mirror fd=1 and fd=2 writes to UART" block).
- Limitation: every write of 1 to 8192 bytes to descriptor 1 or 2 is copied to the serial port as `[stdout]`/`[stderr]` lines, in every build and whatever the descriptor points to (also a redirected file). Larger writes are not mirrored.
- Impact: anything a program writes to stdout or stderr, such as a file being created by redirection, appears on the serial console; tests cannot see output written in chunks over 8192 bytes.
- Fix: put the mirror behind a test-only kernel feature or command-line flag, and mirror only terminal writes.
- Issue: none yet.

### The `Makefile` assumes macOS with Homebrew

- Where: `Makefile` (`UEFI_FW := /opt/homebrew/share/qemu/edk2-aarch64-code.fd`, `-display cocoa` in the run targets).
- Limitation: other hosts must override `UEFI_FW` and the display by hand.
- Impact: `make run` fails out of the box on Linux.
- Fix: detect the host (`uname`) and pick the firmware path and display (`gtk`/`sdl`) accordingly.
- Issue: none yet.
