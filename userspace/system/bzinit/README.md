# bzinit

`bzinit` is PID 1, the first userspace process and the service manager.
It mounts the extra disks, creates the directories the rest of the system expects, reads the service files, starts each service in dependency order, restarts the ones that die (with a growing delay, and up to a limit), and stops or starts them when root asks through `bzctl`.
It also reaps every orphan, because the kernel reparents orphans to PID 1.
It does not start the shell directly; the shell is just another service.

See [ARCHITECTURE.md](../../../ARCHITECTURE.md) for where it sits, [the boot walkthrough](../../../docs/explanation/walkthroughs/boot-to-shell.md) for the full path from power-on, and [the glossary](../../../docs/glossary.md) for terms such as capability and service.

## Start reading here

1. `src/main.rs` `_start` and `main`: the boot sequence, steps 1 to 6, and the main loop. Read this first; every other file is one of its steps.
2. `src/service.rs` `ServiceDefinition::from_bytes`: what a `.service` file may say. The numbers that drive restarts are in `src/service_policy.rs` `ServicePolicy::from_toml`.
3. `src/supervisor.rs` `spawn_service` and `spawn_process`: how a service gets its standard file descriptors and its identity (uid, capabilities). The comment "Service output" there explains how its stdout and stderr reach its log.
4. `src/supervisor.rs` `reap_children`, `handle_child_exit` and `run_due_timers`: the life of a service after it starts (the state diagram below).
5. `src/control.rs` `open_control_socket`, `serve_one` and `answer`: the control socket that `bzctl` talks to; the wire format is `src/protocol.rs`.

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
    H --> I["control::open_control_socket, open_child_exit_pipe"]
    I --> J["main loop: reap_children, run_due_timers, write_state,<br/>poll child-exit pipe + control socket + service output pipes<br/>until the next deadline"]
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
| `restart` | `never` | `always`: start it again after an exit, with the backoff below. Anything else: an exit leaves it `failed`. An exit with status 69 always leaves it `failed` (see "Unavailable on this machine"). |
| `restart_delay_max_seconds` | 60 | Longest wait between two restarts. The wait is 1 s, 2 s, 4 s, ... up to this. |
| `restart_limit` | 5 | Quick exits in a row after which the service is `failed` (at least 1). |
| `restart_window_seconds` | 10 | A run this long or shorter is a quick exit; a longer one resets the count. |
| `stop_timeout_seconds` | 5 | How long `bzctl stop` waits after `SIGTERM` before `SIGKILL`. |
| `log_max_bytes` | 1048576 | Before a write would make the service log larger than this, bzinit renames it to `<name>.log.1` (replacing the previous one) and starts a new one, while the service runs (see Logs). |
| `autostart` | `true` | `"false"`: do not start at boot, only on `bzctl start`. |
| `capabilities` | none | `display` (`CAP_DISPLAY`, map the framebuffer) and `setcap` (`CAP_SETCAP`). Unknown names are ignored. |
| `is_display_server` | `false` | The service gets the read ends of the display pipes: stdout's as stdin (fd 0), stderr's as fd 3. Only `bzdisplayd`, which must be started by `spawn` (no `user`, no `arguments`), since the fork path closes fd 3. |
| `display_output` | `false` | The service writes its stdout to the stdout display pipe and its stderr to the stderr display pipe; otherwise both go to its log file. |
| `user` | root | Run as this user, looked up in `/system/config/passwd`. |

The parser is a small TOML subset (`src/toml_parser.rs` `parse`): sections, `key = "string"` and `key = ["a", "b"]`. Numbers and booleans may be written with or without quotes. An array item may not contain a comma.
The files `test-chatty.service`, `test-crash.service`, `test-sleeper.service` and `test-slow.service` are fixtures for the `services:` cases of `tests/run_qemu.py`; they have `autostart = "false"` and never run unless started by hand.

## The life of a service

```mermaid
stateDiagram-v2
    [*] --> running: boot (autostart)
    [*] --> stopped: boot (autostart = false)
    running --> waiting: exit, restart = always, fewer than restart_limit quick exits
    running --> failed: exit, restart_limit quick exits in a row (or restart = never, or exit status 69)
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

**Unavailable on this machine.** A service that exits with status 69 (`EX_UNAVAILABLE` from BSD `<sysexits.h>`, `service_policy::EXIT_UNAVAILABLE`) says that this machine cannot run it, so a restart would fail the same way: `handle_child_exit` marks it `failed` at once, whatever `restart` says, and logs `failed: unavailable on this machine (exit 69); not restarted`. `bzctl start` still tries again. bzdisplayd uses it when the machine has no framebuffer, or one it cannot draw on (a UART-only machine, baseline §12); before, it was restarted five times, printing "no framebuffer" each time. A signal or any other status goes through the backoff below. The status is a property of the exit, not of the service file, so a service needs no key for it.

**The backoff.** `src/service_policy.rs` `decide_after_exit` counts quick exits: an exit at most `restart_window_seconds` after the start adds one, a later exit resets the count to zero. The delay before the next start is `restart_delay_seconds`: 1 s for the first exit in a row, doubling for each further quick exit, capped at `restart_delay_max_seconds`. With the defaults, a service that dies at once is started again after 1, 2, 4 and 8 seconds, and its fifth quick exit makes it `failed`. `bzctl status` shows the count as RETRIES. A spawn that fails counts as a run of zero seconds. `bzctl start` and `bzctl restart` reset the count.

**One loop, one `poll`.** A restart may be due while nothing else happens, and while one service waits, another may exit or `bzctl` may ask for something. So bzinit keeps a deadline per service (`ServiceState::restart_at`, `ServiceState::kill_at`, on the monotonic clock) and the main loop in `main.rs` does one round at a time: reap with `WNOHANG`, act on the deadlines that have passed, then sleep in `poll` until the next deadline (no deadline: no time limit), on these descriptors:

- the read end of the child-exit pipe. The kernel sends SIGCHLD to bzinit when a child exits, and the handler `on_child_exit` writes one byte to the pipe (the "self-pipe trick"). An exit between the reap and the `poll` thus still wakes the `poll`: the byte is waiting. Both ends are non-blocking and close-on-exec;
- the control socket: a `bzctl` connection waits;
- the read end of each running service's output pipe: the service wrote something (see Logs).

So an exit is noticed at once, and an idle bzinit sleeps in the kernel (`State: blocked` in `/proc/1/status`) instead of waking on a timer.

```mermaid
sequenceDiagram
    participant S as service
    participant K as kernel
    participant B as bzinit (main loop)
    B->>K: poll(child-exit pipe, control socket, timeout = next deadline)
    S->>K: exit
    K->>B: SIGCHLD: on_child_exit writes 1 byte to the pipe
    K-->>B: poll returns (EINTR or POLLIN)
    B->>B: drain the pipe, reap_children, run_due_timers, write_state
    B->>K: poll again
```

## The control socket

`bzctl start`, `stop` and `restart` are requests to bzinit on the `AF_UNIX` stream socket `/run/bzinit.sock` (`protocol::CONTROL_SOCKET_PATH`).

```mermaid
sequenceDiagram
    participant C as bzctl
    participant M as bzinit main loop (main.rs)
    C->>M: connect (poll: POLLIN on the listener), "stop test-sleeper\n"
    M->>M: control::serve_one, apply_command: SIGTERM, status stopping, kill_at
    M-->>C: "ok\n", close
    M->>M: next rounds: kill_at passed? SIGKILL; exit reaped: status stopped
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
- Errors: `empty request`, `unknown command`, `missing service name`, `too many arguments`, `unknown service`, `request too long, too slow or not UTF-8` (more than 256 bytes before the newline, or no newline within `REQUEST_TIMEOUT_MILLISECONDS`, 1 s: bzinit answers on its only thread, so a silent client must not hold back restarts and reaping).
- The client reads up to the closing `ok` or `error` line; bzinit closes the connection right after it.

**Who may use it.** The socket file belongs to root with mode 0600, and the kernel refuses `connect` without write permission on the socket file (`kernel/src/ipc/socket.rs` `sys_connect`, as Linux does). So only root gets a connection, and every request on the socket, `status` included, comes from root. The kernel has no `SO_PEERCRED` (`getsockopt` is not implemented), so bzinit cannot ask who is on the other end; the file mode is the whole check. Other users read the state from `/data/logs/services.state` instead (`bzctl status` does that for them).

**Where it lives.** In `/run`, the runtime directory of the FHS spec (`docs/specs/system-files-and-folders.md`): a tmpfs the kernel mounts at boot (`fs/mount.rs` `vfs_init`), owned by root with mode 0755 and empty at every boot, so no dead name from an earlier boot is left to remove. The socket is created with `SOCK_CLOEXEC`, so no service inherits it (the kernel's `spawn` closes close-on-exec descriptors as `exec` does).

**One thread.** The request is answered on the main loop's thread, between two rounds. `apply_command` only changes states and deadlines; `start` sets `restart_at` to now, and the next round starts the service at once. Only this thread spawns and waits: the kernel makes a child the child of the thread that created it.

## Logs

| File | Written by | Content |
|---|---|---|
| `/data/logs/bazzulto.log` | `log_event` | One line per event: `[time] [bzinit] service 'name' started as pid 7`, `exited with status 256`, `restarting in 2 s`, `failed: 5 quick exits in a row; ...`, `bzctl stop`, `did not stop within 1 s of SIGTERM, sent SIGKILL`, `stopped`, `log rotated to ...`. |
| `/data/logs/<service>.log` | `append_service_log` | The service's stdout and stderr, for every service that is not `display_output`. Appended across runs. |
| `/data/logs/<service>.log.1` | `append_service_log` | The previous log, after a rotation. |
| `/data/logs/services.state` | `write_state` | One `name status pid=PID retries=N` line per service, rewritten after every change. |

All are mode 0644: anyone may read them (`bzctl logs`, `bzctl status`), only root writes. bzinit opens each file through `open_log_file`, which first recreates `/data/logs` if it was removed.

**Service output goes through bzinit.** A service does not write its log file itself: its fd 1 and 2 are the write end of a pipe whose read end only bzinit holds (`ServiceState::output_pipe`). Because bzinit is the only writer of the file, it can rotate it at any moment:

```mermaid
sequenceDiagram
    participant S as service (fd 1, fd 2)
    participant C as a child the service left behind
    participant P as its output pipe
    participant B as bzinit main loop
    participant F as /data/logs/name.log
    S->>P: write "line\n"
    P-->>B: poll: POLLIN
    B->>P: read one chunk (at most 4 KiB)
    B->>F: open (O_APPEND), size = lseek(SEEK_END)
    alt size + chunk <= log_max_bytes
        B->>F: write the chunk
    else it would pass the limit
        B->>F: write the whole lines that still fit
        B->>F: rename to name.log.1, log "log rotated"
        B->>F: the rest goes to a new name.log
    end
    S->>S: exit
    B->>B: reap: the pipe becomes a leftover
    C->>P: a child of the service still writes
    B->>P: read it into name.log, like a running service
    B->>P: end of file (or 30 s): close the pipe
```

- **No line is lost or split by a rotation.** The cut falls after the last newline that still fits; only a single line longer than `log_max_bytes` is cut. Only one old generation (`.log.1`) is kept, so a service's logs take at most about twice the limit.
- **The loop is not held up.** The read ends are non-blocking and one round reads at most `LOG_CHUNK_BYTES` (4 KiB) from each readable pipe, so a chatty service cannot starve reaping, restarts or `bzctl`. The disk write is synchronous; while it runs, a service that fills its pipe (64 KiB) waits in `write`, which bounds bzinit's memory.
- **Exit.** When a service is reaped, its pipe is not closed: a child it started (`sh -c 'job &'`, a daemon that forked) may hold a write end and write after its parent is gone. `keep_reading_after_exit` moves the read end to `ServiceState::leftover_output`; the main loop polls it and reads it into the same log until every writer has closed it (end of file), which for a service without such children is the next round. A child that detached and never closes its descriptors would pin the pipe, and a descriptor in PID 1, forever (one more per restart of a crash-looping service), so after 30 s (`LEFTOVER_OUTPUT_MILLISECONDS`) bzinit reads what is left (at most 64 KiB), closes the pipe and logs `closed the output of its children after 30 s`; the child's later writes get `EPIPE`. The fixture `test-orphan` exercises it.
- **No `/data/logs`.** The file is opened for every chunk through `open_log_file`, so a removed directory or log file is created again with the next line.
- **No pipe.** If `pipe` fails, the service writes `/data/logs/<name>.log` directly, as before this design, and that file is rotated only when the service starts.

## Who calls it, and what it calls

- Caller: the kernel. `kernel/src/main.rs` `kernel_main` marks `/system/bin/bzinit` kernel-exec-only (`vfs_mark_kernel_exec_only`), spawns it with `loader::spawn_from_vfs`, records it with `Scheduler::set_init_pid`, and gives it uid 0 and `CAP_ALL`. No userspace process can exec `bzinit` again.
- It starts `bzdisplayd`, `permissiond` and `sh` (see their READMEs: [bzdisplayd](../bzdisplayd/README.md), [permissiond](../permissiond/README.md)).
- [bzctl](../bzctl/README.md) talks to it on the control socket and reads its state and log files.
- It uses the Bazzulto Standard Library (BSL, `userspace/libraries/bsl`): `bazzulto_system::raw` for system calls (`raw_socket`, `raw_bind`, `raw_listen`, `raw_accept`, `raw_poll` among them), `bazzulto_system::signal` for the SIGCHLD handler, and `bazzulto_io` for files, directories and `mount`.

## Contracts

- **Standard descriptors of a service.** `spawn_service` points bzinit's own fd 0/1/2 where the child's must go, spawns, and restores them from `dup` copies: the display server reads the stdout display pipe on fd 0 and the stderr one on fd 3 (`DISPLAY_ERROR_INPUT_FD`, saved and restored like 0 to 2); a `display_output` service writes the stdout pipe on fd 1 and the stderr pipe on fd 2 (two pipes so bzdisplayd can draw error output in red; the kernel's write numbering keeps their order); any other service writes its own output pipe on fd 1 and 2. Any new spawn path must restore them too, or bzinit's own messages go into a pipe. bzinit closes its copy of the output pipe's write end right after the spawn, so the pipe reaches end of file once the service is gone.
- **Two ways to spawn.** A service without `user` and without `arguments` is started with `raw_spawn_with_capabilities`, which inherits uid 0 and receives the `capabilities` mask (the kernel checks `CAP_SETCAP` in `sys_spawn`). Any other is started with `fork`, `setgid`/`setuid` when it has a `user`, then `exec`; it receives no `capabilities` mask and a fixed environment (`PATH=/system/bin`, `LD_LIBRARY_PATH=/system/lib`, `HOME=/home/user`). An `exec` failure exits with 127.
- **Close inherited descriptors.** The forked child closes fds 3 to 63 before `exec`, so a service gets none of bzinit's other descriptors (the display pipe's ends, the saved copies of 0 to 2). The `spawn` path relies on close-on-exec instead, for the descriptors that have it.
- **`argv[0]` is never empty.** musl's dynamic loader reads `argv[0]` before anything else, so `spawn_process` always passes the binary path.
- **One thread spawns and reaps.** See "One thread".
- The exit status in the log is the POSIX-encoded wait status (exit code in bits 15:8, signal in bits 6:0).

## Files

| File | Role |
|---|---|
| `src/main.rs` | Entry point, boot steps, disk mounts, service file loading, main loop, SIGCHLD and the child-exit pipe. |
| `src/service.rs` | `ServiceDefinition` (parsed file), `ServiceState` and `ServiceStatus` (run time), user and capability lookup. |
| `src/service_policy.rs` | `ServicePolicy` (restart, stop and log keys), `decide_after_exit`, `restart_delay_seconds`. No system calls. |
| `src/supervisor.rs` | `DisplayPipe`, spawning, exits, deadlines, `apply_command`, `write_state`, `log_event`, service output pipes and log rotation. |
| `src/control.rs` | The control socket: open it, answer one connection. |
| `src/protocol.rs` | Request parsing and reply framing, shared with `bzctl`. No system calls. |
| `src/dependency.rs` | `topological_order`: Kahn's algorithm over the `after` lists. On a cycle the remaining services are started in file order. |
| `src/compat.rs` | Required directories and POSIX compatibility symlinks. |
| `src/toml_parser.rs` | Minimal TOML parser for `.service` files. |

Host unit tests: `userspace/system/bzinit-tests` includes `service_policy.rs`, `toml_parser.rs` and `protocol.rs` (`cargo test --manifest-path userspace/Cargo.toml -p bzinit-tests`). The QEMU cases are the `services:` cases in `tests/run_qemu.py`.

## Limitations

- `resolve_user` reads at most the first 1024 bytes of `/system/config/passwd`.
- The status of a service spawned with `fork` is set to `running` before `exec` has succeeded; an `exec` failure shows up later as an exit with status 127.
