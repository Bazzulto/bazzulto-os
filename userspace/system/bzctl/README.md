# bzctl

`bzctl` is the command-line control of the services that [bzinit](../bzinit/README.md) runs.
It shows each service's state, starts, stops and restarts services by asking `bzinit` on its control socket, and prints a service's log.
Changing a service needs root (uid 0); showing the state and the logs does not.

See [ARCHITECTURE.md](../../../ARCHITECTURE.md), [the boot walkthrough](../../../docs/explanation/walkthroughs/boot-to-shell.md) and [the glossary](../../../docs/glossary.md).

## Start reading here

1. `src/main.rs` `_start`: argument dispatch.
2. `src/main.rs` `request` and `exchange`: one request on the control socket, read up to the closing line.
3. `src/main.rs` `cmd_status`: the socket first, the state file as fallback, then the table.
4. `src/main.rs` `cmd_logs` and `start_of_last_lines`: the log file and `-n`.
5. The other end: `userspace/system/bzinit/src/control.rs` `answer`, and the shared `userspace/system/bzinit/src/protocol.rs`, which `bzctl` includes with `#[path]`.

## Usage

```
$ bzctl status
NAME                STATUS     PID     RETRIES
----                ------     ---     -------
bzdisplayd          running    2       0
permissiond         running    3       0
shell               running    4       0
test-crash          stopped    0       0
$ bzctl status shell
# bzctl stop permissiond
# bzctl start permissiond
# bzctl restart permissiond
$ bzctl logs bzdisplayd
$ bzctl logs -n 20 bzdisplayd
```

| Command | Who | What it does |
|---|---|---|
| `bzctl [status [service]]` | anyone | One line per service: name, status, PID (0 when not running) and RETRIES, the quick exits in a row. |
| `bzctl start <service>` | root | Start a `stopped`, `failed` or `waiting` service now, with its retry count reset. |
| `bzctl stop <service>` | root | `SIGTERM`, then `SIGKILL` after the service's `stop_timeout_seconds` (default 5). It stays down until `start` or `restart`. |
| `bzctl restart <service>` | root | Stop it if it runs, then start it. Also brings back a `failed` service. |
| `bzctl logs [-n N] <service>` | anyone | Print `/data/logs/<service>.log`, or only its last N lines. `-n` may also follow the name. |

The statuses are `pending`, `running`, `waiting` (to restart after a backoff delay), `stopping`, `failed` and `stopped`; [the bzinit README](../bzinit/README.md#the-life-of-a-service) draws how a service moves between them. `start`, `stop` and `restart` return as soon as `bzinit` has accepted the request: the service starts right after the reply, and `stop` may take up to the stop timeout. Use `bzctl status` to see the result.

Exit status: 0 on success; 1 when `bzinit` refuses the request (`unknown service`), cannot be reached, or the caller is not root, with the reason on stderr; 2 for a wrong command line, with the usage on stderr.

## Who calls it, and what it calls

- Run by a user from the shell. It is a normal `/system/bin` program.
- `start`, `stop`, `restart` and `status` connect to `/run/bzinit.sock` (`protocol::CONTROL_SOCKET_PATH`) with `raw_socket` and `raw_connect`, send one line and read the reply; the protocol is in [the bzinit README](../bzinit/README.md#the-control-socket).
- `status` reads `/data/logs/services.state` when the connection is refused, which is the case for every user but root.
- `logs` reads `/data/logs/<service>.log` through `bazzulto_io::file::File`.

## Contracts

- **Root only, by file mode.** The socket is mode 0600, owned by root, and the kernel requires write permission on it in `connect`. A refused `connect` (`EACCES`) is reported as `permission denied: only root may control services`; the kernel has no `SO_PEERCRED`, so there is no finer check.
- **The reply ends at its last line.** `exchange` stops reading at the `ok` or `error ...` line (`protocol::reply_is_complete`), not at end of file, because a service started meanwhile may keep `bzinit`'s end of the connection open. End of file before that line is reported as `bzinit closed the connection before replying`.
- **State file format,** one line per service, written by `bzinit` `write_state` after every change; the socket's `status` reply has the same lines after a `service ` prefix:

  ```
  <name> <status> pid=<PID> retries=<N>
  ```

  A change to this format must change `supervisor.rs` `status_line` and `print_status` together.
- **Log names.** `logs` refuses a name with `/`, so it reads only files in `/data/logs`.

## Files

| File | Role |
|---|---|
| `src/main.rs` | The whole tool: dispatch, the socket client, `status`, `logs`, `pad_right`. |
| `../bzinit/src/protocol.rs` | Socket path, request words and `reply_is_complete`, shared with `bzinit`. |

## Limitations

- Limitation: a user who is not root sees the state from the file, which `bzinit` rewrites after every change; the socket and the file never disagree for long, but the file is a snapshot.
- Limitation: `logs` shows only the current file, not `<service>.log.1` after a rotation, and has no follow mode (`tail -f`).
