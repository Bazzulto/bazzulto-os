# Debt: init and services (`bzinit`)

`bzinit` is PID 1: `userspace/system/bzinit/src/main.rs` reads the service files in `/system/config/services/`, `supervisor.rs` spawns, reaps and restarts services, and `control.rs` serves the control socket that `bzctl` (`userspace/system/bzctl`) uses.
Missing services (`bzlogd`, `bztimed`, `bztty`, health checks) are not debt: they are roadmap M11 (bz-dj0).
What counts as debt, and how to add an item: [README](README.md).

### Services started with `spawn` inherit bzinit's descriptors

- Where: `kernel/src/systemcalls/process.rs` `sys_spawn` (copies the caller's whole descriptor table with `clone_for_fork`); used by `userspace/system/bzinit/src/supervisor.rs` `spawn_process` for services without `user` or `arguments`.
- Limitation: `FD_CLOEXEC` is ignored, so such a service gets bzinit's listening control socket and any `bzctl` connection open at that instant.
- Impact: the service can hold the server end of a finished `bzctl` connection (one socket table slot) until it exits; `bzctl` copes by reading only up to the closing reply line.
- Fix: close the descriptors marked `FD_CLOEXEC` in the child's copy in `sys_spawn`, as `exec` does.
- Issue: none yet.

### The main loop polls every 100 ms

- Where: `userspace/system/bzinit/src/main.rs`, the main loop (`MAXIMUM_SLEEP_MILLISECONDS`).
- Limitation: bzinit wakes at least every 100 ms to reap with `WNOHANG`, because no kernel call blocks until "a child exited or a deadline came" and `poll` reports every descriptor as ready.
- Impact: an exit is noticed up to 100 ms late, and PID 1 wakes ten times a second when idle.
- Fix: a `poll` that really waits (and a `signalfd` or `pidfd`-like readiness for children), then sleep until the next deadline only.
- Issue: none yet.

### The control socket is on disk, not in `//ram:/run/`

- Where: `userspace/system/bzinit/src/protocol.rs` `CONTROL_SOCKET_PATH` (`/system/run/bzinit.sock`).
- Limitation: `docs/specs/system-files-and-folders.md` puts runtime sockets in `//ram:/run/`, which the kernel cannot resolve and userspace cannot mount.
- Impact: the dead name survives a reboot on the Btrfs root; `start_control_socket` must unlink it before `bind`.
- Fix: a RAM file system at `/run` (or the `//ram:` scheme), then move the socket there.
- Issue: none yet.
