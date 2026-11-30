# permissiond

`permissiond` is the userspace half of the Binary Permission Model (BPM): the rule that a program outside `/system/bin` may not run until someone allows it.
The kernel stops such an `exec` and sends a request to `permissiond`.
`permissiond` looks for a stored decision under `/system/config/policies/`; if there is none, it asks on the terminal.
Its answer either lets the program run with the permissions of the process that started it, or makes `exec` fail with `EPERM`.
It does not grant per-resource permissions, does not check signatures, and does not interpret a binary's `.bazzulto_permissions` section.

See [ARCHITECTURE.md](../../../ARCHITECTURE.md), [the boot walkthrough](../../../docs/explanation/walkthroughs/boot-to-shell.md), [the glossary](../../../docs/glossary.md) (BPM, binary hash, policy record) and the design document [`docs/specs/binary-permission-model.md`](../../../docs/specs/binary-permission-model.md).

## Start reading here

1. `src/main.rs` `_start`: registers with the kernel, then loops forever reading requests and answering them. The request byte layout is decoded inline here.
2. `src/main.rs` `stored_decision` and `policy_file`: where a decision is stored and how it is read.
3. `src/main.rs` `ask_user`: the prompt and the four answers.
4. Kernel side: `kernel/src/systemcalls/process.rs` `sys_exec`, the "Binary Permission Model — tier dispatch" block, which builds the request and blocks the caller.

## One request, end to end

```mermaid
sequenceDiagram
    participant P as process calling exec (e.g. sh child)
    participant K as kernel sys_exec
    participant C as permission::ipc_channel
    participant D as permissiond
    P->>K: exec("/home/user/a.out")
    K->>K: crypto::binary_hash (identity v2: ELF header, program headers, PT_LOAD segments)
    K->>C: submit_request(PermRequest)
    K->>K: block_current
    D->>C: raw_bpm_read_request
    D->>D: stored_decision, else ask_user
    D->>C: raw_bpm_respond(pid, DECISION_INHERIT or DECISION_DENIED)
    C-->>K: take_response
    K-->>P: exec continues, or EPERM
```

The prompt reads:

```
[bazzulto] /home/user/a.out has no permission record.
           Allow execution? [yes/No/always/never]:
```

| Answer | Effect |
|---|---|
| `yes` or `y` | Run this time. Nothing is stored. |
| `always` | Run, and store `allow`. |
| `never` | Refuse, and store `deny`. |
| anything else, or empty | Refuse this time. |

The regression tests in `tests/run_qemu.py` answer this prompt with the `"yes"` option.

## Who calls it, and what it calls

- Started by [bzinit](../bzinit/README.md) from `userspace/config/services/permissiond.service` (uid 0, `restart = "always"`, `display_output = "true"`). Its stdout and stderr go to the display pipe, so the prompt appears on screen. Its stdin is inherited from `bzinit`, which is the TTY, so it reads the keyboard.
- Kernel calls, through `bazzulto_system::raw`:
  - `raw_bpm_register` (syscall 167, `sys_register_permissiond`). Only one process may register, and it needs the `RegisterPermissiond` action permission. The kernel gives that permission to every Tier 1 binary, that is every binary under `/system/bin` (`kernel/src/permission/mod.rs` `resolve_exec_permissions`).
  - `raw_bpm_read_request` (168, `sys_bpm_read_request`). Returns 0 when the queue is empty; `permissiond` then yields and polls again. A result bigger than the buffer is the size of the next request, which stays queued: the buffer (512 bytes at first) grows to that size and the call is repeated, so a path of any length up to `PATH_MAX` gets through.
  - `raw_bpm_respond` (169, `sys_bpm_respond`). Decision 0 is denied, 1 is granted with path patterns (unused here), 2 is granted with the parent's permissions.
- [bzpermctl](../bzpermctl/README.md) reads and writes the same policy records.

## Contracts

- **Request layout** (little-endian, written by `sys_bpm_read_request`):

  | Offset | Size | Field |
  |---|---|---|
  | 0 | 4 | blocked process (index part of its PID) |
  | 4 | 4 | caller uid |
  | 8 | 1 | binary has a `.bazzulto_permissions` section |
  | 9 | 1 | caller has a TTY |
  | 10 | 2 | hash length h |
  | 12 | h | hash, lowercase hex |
  | 12+h | 2 | path length p |
  | 14+h | p | canonical path of the binary that runs |

- **Policy record.** One file per binary, `/system/config/policies/<hash>`, where `<hash>` is the 64-character hex SHA-256 computed by `kernel/src/crypto/binary_hash.rs` `binary_hash`. The file holds `allow` or `deny` on the first line and the binary's path on the second. The path is informational; the hash is the identity, so a renamed binary keeps its decision and a rebuilt binary is asked about again.
- **Same hash on both sides.** `bzpermctl` compiles the kernel's `binary_hash.rs` and `sha256.rs` directly (`#[path]`), so the two cannot drift apart.
- `policy_file` rejects any hash that is not exactly 64 lowercase hex characters, because the hash becomes a file name.
- A malformed request is answered with "denied".
- While `permissiond` waits for an answer, the process that called `exec` stays blocked, and so does every other `exec` of an unknown binary.

## Files

| File | Role |
|---|---|
| `src/main.rs` | The whole daemon: registration, request loop, policy record read and write, prompt. |
| `Cargo.toml` | Depends on `bazzulto-system`, and on `coreutils`, which `src/main.rs` links with `extern crate` but does not call. |

## Limitations

- The kernel always reports `has_tty = 1`, and `permissiond` ignores the flag, so a program started without a terminal is not auto-denied; the prompt waits for a keyboard that may not be there. Issue bz-tc4.
- Only allow or deny per binary: no per-resource permissions, no signed system binaries, no password re-prompt. Issue bz-d71.
- If no answer comes back, `sys_exec` falls back to Tier 4 (inherit the parent's permissions) instead of denying.
