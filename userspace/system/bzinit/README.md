# bzinit

`bzinit` is PID 1, the first userspace process and the service manager.
It mounts the extra disks, creates the directories the rest of the system expects, reads the service files, starts each service in dependency order and restarts the ones that die.
It also reaps every orphan, because the kernel reparents orphans to PID 1.
It does not take commands at run time: there is no control socket, so `bzctl` can only read its state file and send signals.
It does not start the shell directly either; the shell is just another service.

See [ARCHITECTURE.md](../../../ARCHITECTURE.md) for where it sits, [the boot walkthrough](../../../docs/explanation/walkthroughs/boot-to-shell.md) for the full path from power-on, and [the glossary](../../../docs/glossary.md) for terms such as capability and service.

## Start reading here

1. `src/main.rs` `_start` and `main`: the boot sequence, steps 1 to 5, in order. Read this first; every other file is one of its steps.
2. `src/service.rs` `ServiceDefinition::from_bytes`: what a `.service` file may say and how each key is parsed.
3. `src/supervisor.rs` `spawn_with_binary` and `spawn_process`: how a service gets its standard file descriptors and its identity (uid, capabilities).
4. `src/supervisor.rs` `handle_child_exit`: the restart policy, called from the wait loop in `main`.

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
    H --> I["wait loop: raw_wait + handle_child_exit + write_state"]
```

- `process_disk_mounts` reads `/system/config/disk-mounts`. Each line is `device mountpoint filesystem` (`fat32`, `bafs` or `tmpfs`). The kernel has already mounted the root Btrfs volume; this step adds the rest, such as the second disk at `/home/user`. A failed mount is logged and skipped.
- `compat::validate_compat_targets` creates the directories in `REQUIRED_DIRS` (`/data/logs`, `/system/share/zoneinfo/...`, `/home/user/.bin`, ...) and the symlinks in `COMPAT_SYMLINKS`. Today there is one: `/etc -> /system/config`, so programs that hard-code `/etc/passwd` still work.
- `load_service_files` parses every `/system/config/services/*.service`. The sources live in `userspace/config/services/` and the Makefile copies them into the disk image.

## A service file

`userspace/config/services/shell.service`:

```toml
[Service]
name           = "shell"
binary         = "/system/bin/sh"
after          = ["bzdisplayd"]
restart        = "always"
max_retries    = "0"
display_output = "true"
user           = "user"
```

| Key | Meaning |
|---|---|
| `name`, `binary` | Required. A file without them is rejected. |
| `after` | Names of services that must be started first. Unknown names are ignored. |
| `restart` | `always`, `exponential-backoff` or anything else (`never`). |
| `max_retries`, `fallback` | Used only by `exponential-backoff`: after `max_retries` restarts, start `fallback` or give up. |
| `capabilities` | `display` (`CAP_DISPLAY`, map the framebuffer) and `setcap` (`CAP_SETCAP`). Unknown names are ignored. |
| `is_display_server` | The service gets the read end of the display pipe as stdin. Only `bzdisplayd`. |
| `display_output` | The service gets the write end of the display pipe as stdout and stderr. |
| `user` | Run as this user, looked up in `/system/config/passwd`. |

The parser is a small TOML subset (`src/toml_parser.rs` `parse`): sections, `key = "string"` and `key = ["a", "b"]`. Numbers and booleans are written as strings.

## Who calls it, and what it calls

- Caller: the kernel. `kernel/src/main.rs` `kernel_main` marks `/system/bin/bzinit` kernel-exec-only (`vfs_mark_kernel_exec_only`), spawns it with `loader::spawn_from_vfs`, records it with `Scheduler::set_init_pid`, and gives it uid 0 and `CAP_ALL`. No userspace process can exec `bzinit` again.
- It starts `bzdisplayd`, `permissiond` and `sh` (see their READMEs: [bzdisplayd](../bzdisplayd/README.md), [permissiond](../permissiond/README.md)).
- It writes `/data/logs/services.state`, which [bzctl](../bzctl/README.md) reads, and appends events to `/data/logs/bazzulto.log`.
- It uses the Bazzulto Standard Library (BSL, `userspace/libraries/bsl`): `bazzulto_system::raw` for system calls, `bazzulto_io` for files, directories and `mount`.

## Contracts

- **The display pipe.** `DisplayPipe::create` makes one pipe. The display server reads it on fd 0; every `display_output` service writes it on fd 1 and fd 2. `bzinit` passes the right ends by `dup2`-ing them onto its own fd 0/1/2 just before the spawn and restoring them after. Any new spawn path must restore them too, or `bzinit`'s own logs go into the pipe.
- **Two ways to spawn.** A service without `user` is started with `raw_spawn_with_capabilities`, which inherits uid 0 and receives the `capabilities` mask (the kernel checks `CAP_SETCAP` in `sys_spawn`). A service with `user` is started with `fork`, `setgid`, `setuid`, `exec`; it receives no capabilities and a fixed environment (`PATH=/system/bin`, `LD_LIBRARY_PATH=/system/lib`, `HOME=/home/user`).
- **Close inherited descriptors.** The forked child closes fds 3 to 63 before `exec`. Without that, the shell keeps copies of the pipe ends, and the pipe's writer count can reach zero at the wrong time; `bzdisplayd` then reads end-of-file and stops drawing.
- **`argv[0]` is never empty.** musl's dynamic loader reads `argv[0]` before anything else, so `spawn_process` always passes the binary path.
- **A stop is not a failure.** `handle_child_exit` does not restart a service whose status is `Stopped`. Nothing sets `Stopped` yet (see Limitations).
- The exit status passed to `handle_child_exit` is the POSIX-encoded wait status (exit code in bits 15:8, signal in bits 6:0); it is only logged.

## Files

| File | Role |
|---|---|
| `src/main.rs` | Entry point, boot steps, disk mounts, service file loading, wait loop. |
| `src/service.rs` | `ServiceDefinition` (parsed file), `ServiceState` and `ServiceStatus` (run time), user and capability lookup. |
| `src/supervisor.rs` | `DisplayPipe`, spawning, restart policy, `write_state`, `log_event`. |
| `src/dependency.rs` | `topological_order`: Kahn's algorithm over the `after` lists. On a cycle the remaining services are started in file order. |
| `src/compat.rs` | Required directories and POSIX compatibility symlinks. |
| `src/toml_parser.rs` | Minimal TOML parser for `.service` files. |

## Limitations

- `restart = "always"` restarts at once, with no delay and no limit; a service that dies at start loops forever. The `exponential-backoff` strategy sleeps inside the wait loop, so `bzinit` reaps nothing during the backoff. Issue bz-ryy.
- No `bzctl stop` and no log viewer, because there is no control channel into `bzinit`. Issue bz-ryy.
- `resolve_user` reads at most the first 1024 bytes of `/system/config/passwd`.
- The status of a service spawned with `fork` is set to `Running` before `exec` has succeeded; an `exec` failure shows up later as an exit with status 1.
