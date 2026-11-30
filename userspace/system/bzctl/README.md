# bzctl

`bzctl` is the command-line view of the services that [bzinit](../bzinit/README.md) runs.
It prints each service's status, PID and restart count, and it can restart a service by sending it `SIGTERM`.
It does not talk to `bzinit` directly: it reads the state file that `bzinit` rewrites, and it relies on `bzinit` noticing the exit and applying the service's restart policy.
It cannot stop a service, start a stopped one or show logs.

See [ARCHITECTURE.md](../../../ARCHITECTURE.md), [the boot walkthrough](../../../docs/explanation/walkthroughs/boot-to-shell.md) and [the glossary](../../../docs/glossary.md).

## Start reading here

1. `src/main.rs` `_start`: argument dispatch.
2. `src/main.rs` `cmd_status`: parses the state file and prints the table.
3. `src/main.rs` `cmd_restart`: finds the PID and sends `SIGTERM`.
4. The writer: `userspace/system/bzinit/src/supervisor.rs` `write_state`.

## Usage

```
$ bzctl status
NAME                STATUS     PID     RETRIES
----                ------     ---     -------
bzdisplayd          running    2       0
permissiond         running    3       0
shell               running    4       0
$ bzctl status shell
$ bzctl restart permissiond
```

The PIDs above are an example. `bzctl` with no arguments is `bzctl status`. A wrong command prints the usage and exits with 2.

## Who calls it, and what it calls

- Run by a user from the shell. It is a normal `/system/bin` program.
- Reads `/data/logs/services.state` (`STATE_PATH`) through `bazzulto_io::file::File`.
- `cmd_restart` calls `raw::raw_kill(pid, SIGTERM)`. The kernel decides whether the caller may signal that PID; the services run as uid 0, so in practice only uid 0 can restart them.

## Contracts

- **State file format,** one line per service, written by `write_state` after every boot step and every child exit:

  ```
  <name> <status> pid=<PID> retries=<N>
  ```

  `<status>` is one of `pending`, `starting`, `running`, `failed`, `stopped` (`ServiceStatus::as_str` in `userspace/system/bzinit/src/service.rs`). `pid=0` means not running. A change to this format must change `write_state`, `cmd_status` and `cmd_restart` together.
- **Restart is a kill.** The service comes back only if its `restart` policy says so. A `restart = "never"` service stays down after `bzctl restart`.

## Files

| File | Role |
|---|---|
| `src/main.rs` | The whole tool: `cmd_status`, `cmd_restart`, `pad_right`. |

## Limitations

- No `stop` and no `logs` subcommand; both need a control channel into `bzinit`. Issue bz-ryy.
- The state file can be stale: it reflects the last time `bzinit` wrote it, and `bzinit` only writes after an exit it has reaped.
