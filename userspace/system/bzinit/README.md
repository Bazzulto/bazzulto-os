# bzinit

`bzinit` is PID 1, the first userspace process and the service manager.
It mounts the extra disks, creates the directories the rest of the system expects, reads the service files, starts each service in dependency order, restarts the ones that die (with a growing delay, and up to a limit), and stops or starts them when root asks through `bzctl`.
It also reaps every orphan, because the kernel reparents orphans to PID 1.
It does not start the shell directly; the shell is just another service.

See [ARCHITECTURE.md](../../../ARCHITECTURE.md) for where it sits, [the boot walkthrough](../../../docs/explanation/walkthroughs/boot-to-shell.md) for the full path from power-on, and [the glossary](../../../docs/glossary.md) for terms such as capability and service.

## Start reading here

1. `src/main.rs` `_start` and `main`: the boot sequence, steps 1 to 6, and the main loop. Read this first; every other file is one of its steps.
2. `src/service.rs` `ServiceDefinition::from_bytes`: what a `.service` file may say. The numbers that drive restarts are in `src/service_policy.rs` `ServicePolicy::from_toml`.
3. `src/supervisor.rs` `spawn_service` and `spawn_process`: how a service gets its standard file descriptors and its identity (uid, capabilities).
4. `src/supervisor.rs` `reap_children`, `handle_child_exit` and `run_due_timers`: the life of a service after it starts (the state diagram below).
5. `src/control.rs` `start_control_socket` and `answer`: the control socket that `bzctl` talks to; the wire format is `src/protocol.rs`.

## What happens at boot

```mermaid
flowchart TD
    A["kernel_main: spawn_from_vfs(/system/bin/bzinit)"] --> B["process_disk_mounts"]
    B --> C["raw_sethostname from /system/config/hostname"]
    C --> D["compat::validate_compat_targets"]
    D --> E["load_service_files"]
    E --> F["dependency::topological_order"]
    F --> G["DisplayPipe::create"]
    G --> H["boot_services"]
    H --> I["control::start_control_socket (thread)"]
    I --> J["main loop: reap_children, run_due_timers, write_state, sleep"]
```

- `process_disk_mounts` reads `/system/config/disk-mounts`. Each line is `device mountpoint filesystem` (`fat32`, `bafs` or `tmpfs`). The kernel has already mounted the root Btrfs volume; this step adds the rest, such as the second disk at `/home/user`. A failed mount is logged and skipped.
- `compat::validate_compat_targets` creates the directories in `REQUIRED_DIRS` (`/data/logs`, `/system/share/zoneinfo/...`, `/home/user/.bin`, ...) and the symlinks in `COMPAT_SYMLINKS`. Today there is one: `/etc -> /system/config`, so programs that hard-code `/etc/passwd` still work.
- `load_service_files` parses every `/system/config/services/*.service`. The sources live in `userspace/config/services/` and the Makefile copies them into the disk image.
- `boot_services` starts every service whose `autostart` is not `"false"`; the others are `stopped` until `bzctl start`.

## A service file

`userspace/config/services/shell.service`:

```toml
[Service]
name           = "shell"
binary         = "/system/bin/sh"
after          = ["bzdisplayd"]
restart        = "always"
display_output = "true"
user           = "user"
```

| Key | Default | Meaning |
|---|---|---|
| `name`, `binary` | required | A file without them is rejected. |
| `arguments` | none | `["-c", "..."]`: `argv[1..]` of the binary. A service with arguments is started with `fork` + `exec` (see Contracts). |
| `after` | none | Names of services that must be started first. Unknown names are ignored. |
| `restart` | `never` | `always`: start it again after an exit, with the backoff below. Anything else: an exit leaves it `failed`. |
| `restart_delay_max_seconds` | 60 | Longest wait between two restarts. The wait is 1 s, 2 s, 4 s, ... up to this. |
| `restart_limit` | 5 | Quick exits in a row after which the service is `failed` (at least 1). |
| `restart_window_seconds` | 10 | A run this long or shorter is a quick exit; a longer one resets the count. |
| `stop_timeout_seconds` | 5 | How long `bzctl stop` waits after `SIGTERM` before `SIGKILL`. |
| `log_max_bytes` | 1048576 | A service log larger than this is renamed to `<name>.log.1` when the service next starts. |
| `autostart` | `true` | `"false"`: do not start at boot, only on `bzctl start`. |
| `capabilities` | none | `display` (`CAP_DISPLAY`, map the framebuffer) and `setcap` (`CAP_SETCAP`). Unknown names are ignored. |
| `is_display_server` | `false` | The service gets the read end of the display pipe as stdin. Only `bzdisplayd`. |
| `display_output` | `false` | The service writes to the display pipe on stdout and stderr; otherwise to its log file. |
| `user` | root | Run as this user, looked up in `/system/config/passwd`. |

The parser is a small TOML subset (`src/toml_parser.rs` `parse`): sections, `key = "string"` and `key = ["a", "b"]`. Numbers and booleans may be written with or without quotes. An array item may not contain a comma.
The files `test-crash.service`, `test-sleeper.service` and `test-slow.service` are fixtures for the `services:` cases of `tests/run_qemu.py`; they have `autostart = "false"` and never run unless started by hand.

## The life of a service

```mermaid
stateDiagram-v2
    [*] --> running: boot (autostart)
    [*] --> stopped: boot (autostart = false)
    running --> waiting: exit, restart = always, fewer than restart_limit quick exits
    running --> failed: exit, restart_limit quick exits in a row (or restart = never)
    waiting --> running: restart_at reached
    running --> stopping: bzctl stop / restart (SIGTERM)
    stopping --> stopped: exit (SIGKILL after stop_timeout_seconds)
    stopping --> running: exit, after bzctl restart
    waiting --> stopped: bzctl stop
    failed --> stopped: bzctl stop
    stopped --> running: bzctl start / restart
    failed --> running: bzctl start / restart
```

`waiting` and `stopping` are the names `bzctl status` prints; the states are `ServiceStatus` in `src/service.rs`.

**The backoff.** `src/service_policy.rs` `decide_after_exit` counts quick exits: an exit at most `restart_window_seconds` after the start adds one, a later exit resets the count to zero. The delay before the next start is `restart_delay_seconds`: 1 s for the first exit in a row, doubling for each further quick exit, capped at `restart_delay_max_seconds`. With the defaults, a service that dies at once is started again after 1, 2, 4 and 8 seconds, and its fifth quick exit makes it `failed`. `bzctl status` shows the count as RETRIES. A spawn that fails counts as a run of zero seconds. `bzctl start` and `bzctl restart` reset the count.

**Why there is no sleep in the loop.** A restart may be due while nothing else happens, and while one service waits, another may exit or `bzctl` may ask for something. So bzinit keeps a deadline per service (`ServiceState::restart_at`, `ServiceState::kill_at`, on the monotonic clock) and the main loop in `main.rs` does one tick at a time: reap with `WNOHANG`, act on the deadlines that have passed, then sleep until the next deadline, but never longer than `MAXIMUM_SLEEP_MILLISECONDS` (100 ms). The cap exists because the kernel has no single blocking call that wakes on "a child exited, a socket is readable or a time came" (`poll` reports every descriptor as ready at once), so bzinit notices an exit at most 100 ms late.

## The control socket

`bzctl start`, `stop` and `restart` are requests to bzinit on the `AF_UNIX` stream socket `/system/run/bzinit.sock` (`protocol::CONTROL_SOCKET_PATH`).

```mermaid
sequenceDiagram
    participant C as bzctl
    participant T as bzinit control thread (control.rs serve)
    participant M as bzinit main loop (main.rs)
    C->>T: connect, "stop test-sleeper\n"
    T->>T: lock table, apply_command: SIGTERM, status stopping, kill_at
    T-->>C: "ok\n", close
    M->>M: tick: kill_at passed? SIGKILL; exit reaped: status stopped
```

**The protocol** (`src/protocol.rs`), one request per connection:

```text
client: <command> [<service>]\n             command: status | start | stop | restart
server: service <name> <status> pid=<pid> retries=<n>\n     status only, one line per service
server: ok\n          or          error <message>\n            always the last line
```

- `status` without a name lists every service; with a name, only that one (`error unknown service` if there is none).
- `start` starts a `stopped`, `failed` or `waiting` service now; it does nothing to a `running` one, and makes a `stopping` one start again once it has exited.
- `stop` sends `SIGTERM` to a running service and `SIGKILL` `stop_timeout_seconds` later if it is still alive. A `waiting` or `failed` service becomes `stopped` at once. A `stopped` service is never restarted until `start` or `restart`.
- `restart` is `stop` then `start` for a running service, and `start` otherwise.
- Errors: `empty request`, `unknown command`, `missing service name`, `too many arguments`, `unknown service`, `request too long or not UTF-8` (more than 256 bytes before the newline).
- The client reads up to the closing `ok` or `error` line, not to end of file: a service started while the connection is open may inherit bzinit's end of it (see Limitations).

**Who may use it.** The socket file belongs to root with mode 0600, and the kernel refuses `connect` without write permission on the socket file (`kernel/src/ipc/socket.rs` `sys_connect`, as Linux does). So only root gets a connection, and every request on the socket, `status` included, comes from root. The kernel has no `SO_PEERCRED` (`getsockopt` is not implemented), so bzinit cannot ask who is on the other end; the file mode is the whole check. Other users read the state from `/data/logs/services.state` instead (`bzctl status` does that for them).

**Where it lives.** The FHS spec (`docs/specs/system-files-and-folders.md`) puts sockets in `//ram:/run/`, a RAM file system. That path does not exist yet: the kernel has no `//ram:` scheme and no way to mount a tmpfs from userspace. So the socket is in `/system/run` on the Btrfs root, and its name survives a reboot as a dead socket. `start_control_socket` removes that name before `bind`, which would otherwise fail with `EADDRINUSE`.

**Why a thread.** `accept` and `read` block, and the kernel has no working `poll` for sockets, so a second thread (`bazzulto_system::thread::Thread::spawn`) serves the socket while the main thread runs the loop. They share the service table through a `bazzulto_concurrency::Mutex`. The control thread never spawns: the kernel makes a child the child of the thread that created it, and the main loop's `wait` would not see it. `apply_command` only changes states and deadlines; `start` sets `restart_at` to now and the main loop starts the service on its next tick.

## Logs

| File | Written by | Content |
|---|---|---|
| `/data/logs/bazzulto.log` | `log_event` | One line per event: `[time] [bzinit] service 'name' started as pid 7`, `exited with status 256`, `restarting in 2 s`, `failed: 5 quick exits in a row; ...`, `bzctl stop`, `did not stop within 1 s of SIGTERM, sent SIGKILL`, `stopped`, `log rotated to ...`. |
| `/data/logs/<service>.log` | the service | Its stdout and stderr, for every service that is not `display_output`. Appended across runs. |
| `/data/logs/<service>.log.1` | `open_service_log` | The previous log, after a rotation. |
| `/data/logs/services.state` | `write_state` | One `name status pid=PID retries=N` line per service, rewritten after every change. |

All are mode 0644: anyone may read them (`bzctl logs`, `bzctl status`), only root writes. bzinit opens each file through `open_log_file`, which first recreates `/data/logs` if it was removed.
Rotation is checked when a service starts, because bzinit only owns the file at that moment; afterwards the service writes to it directly.

## Who calls it, and what it calls

- Caller: the kernel. `kernel/src/main.rs` `kernel_main` marks `/system/bin/bzinit` kernel-exec-only (`vfs_mark_kernel_exec_only`), spawns it with `loader::spawn_from_vfs`, records it with `Scheduler::set_init_pid`, and gives it uid 0 and `CAP_ALL`. No userspace process can exec `bzinit` again.
- It starts `bzdisplayd`, `permissiond` and `sh` (see their READMEs: [bzdisplayd](../bzdisplayd/README.md), [permissiond](../permissiond/README.md)).
- [bzctl](../bzctl/README.md) talks to it on the control socket and reads its state and log files.
- It uses the Bazzulto Standard Library (BSL, `userspace/libraries/bsl`): `bazzulto_system::raw` for system calls (`raw_socket`, `raw_bind`, `raw_listen`, `raw_accept` among them), `bazzulto_system::thread` for the control thread, `bazzulto_concurrency::Mutex`, and `bazzulto_io` for files, directories and `mount`.

## Contracts

- **Standard descriptors of a service.** `spawn_service` points bzinit's own fd 0/1/2 where the child's must go, spawns, and restores them from `dup` copies: the display server reads the display pipe on fd 0; a `display_output` service writes the pipe on fd 1 and 2; any other service writes its log file on fd 1 and 2. Any new spawn path must restore them too, or bzinit's own messages go into the pipe or a log.
- **Two ways to spawn.** A service without `user` and without `arguments` is started with `raw_spawn_with_capabilities`, which inherits uid 0 and receives the `capabilities` mask (the kernel checks `CAP_SETCAP` in `sys_spawn`). Any other is started with `fork`, `setgid`/`setuid` when it has a `user`, then `exec`; it receives no `capabilities` mask and a fixed environment (`PATH=/system/bin`, `LD_LIBRARY_PATH=/system/lib`, `HOME=/home/user`). An `exec` failure exits with 127.
- **Close inherited descriptors.** The forked child closes fds 3 to 63 before `exec`. Without that, the shell keeps copies of the pipe ends, and the pipe's writer count can reach zero at the wrong time; `bzdisplayd` then reads end-of-file and stops drawing.
- **`argv[0]` is never empty.** musl's dynamic loader reads `argv[0]` before anything else, so `spawn_process` always passes the binary path.
- **Only the main thread spawns and reaps.** See "Why a thread".
- The exit status in the log is the POSIX-encoded wait status (exit code in bits 15:8, signal in bits 6:0).

## Files

| File | Role |
|---|---|
| `src/main.rs` | Entry point, boot steps, disk mounts, service file loading, main loop. |
| `src/service.rs` | `ServiceDefinition` (parsed file), `ServiceState` and `ServiceStatus` (run time), user and capability lookup. |
| `src/service_policy.rs` | `ServicePolicy` (restart, stop and log keys), `decide_after_exit`, `restart_delay_seconds`. No system calls. |
| `src/supervisor.rs` | `DisplayPipe`, spawning, exits, deadlines, `apply_command`, `write_state`, `log_event`, service logs. |
| `src/control.rs` | The control socket and its thread. |
| `src/protocol.rs` | Request parsing and reply framing, shared with `bzctl`. No system calls. |
| `src/dependency.rs` | `topological_order`: Kahn's algorithm over the `after` lists. On a cycle the remaining services are started in file order. |
| `src/compat.rs` | Required directories and POSIX compatibility symlinks. |
| `src/toml_parser.rs` | Minimal TOML parser for `.service` files. |

Host unit tests: `userspace/system/bzinit-tests` includes `service_policy.rs`, `toml_parser.rs` and `protocol.rs` (`cargo test --manifest-path userspace/Cargo.toml -p bzinit-tests`). The QEMU cases are the `services:` cases in `tests/run_qemu.py`.

## Limitations

- Limitation: an exit is noticed up to 100 ms late (`MAXIMUM_SLEEP_MILLISECONDS`), because the kernel has no wait that combines children, sockets and time.
- Limitation: a service started with `spawn` (no `user`, no `arguments`) inherits every descriptor bzinit has open, the listening control socket included: the kernel's `sys_spawn` copies the whole table and ignores `FD_CLOEXEC`. If a `bzctl` connection is open at that moment, the service holds bzinit's end until it exits; that is why the client stops at the closing line instead of end of file. See `docs/debt/init-services.md`.
- Limitation: a service log is rotated only when the service starts, so one that runs for a long time and writes a lot grows past `log_max_bytes`. Rotating a file while its writer has it open needs a log daemon (`bzlogd`, roadmap M11, bz-dj0).
- Limitation: the control socket lives on disk in `/system/run`, not in `//ram:/run/` as the FHS spec says (see "Where it lives").
- `resolve_user` reads at most the first 1024 bytes of `/system/config/passwd`.
- The status of a service spawned with `fork` is set to `running` before `exec` has succeeded; an `exec` failure shows up later as an exit with status 127.
