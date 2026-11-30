# Binary Permission Model (kernel side)

The Binary Permission Model (BPM) decides, at `exec` time, which resources a new program may touch.
A program's rights are two lists stored on its `Process`: `granted_permissions` (path patterns such as `//user:/home/**`) and `granted_actions` (capabilities such as `MountFilesystem`).
This folder holds the pattern matcher, the tier rules the kernel can apply on its own, and the channel through which the kernel asks the userspace daemon `permissiond` to decide (and, if needed, prompt the user).
It does not prompt, read policy files or remember answers: `permissiond` and `bzpermctl` do that in userspace, from records in `/system/config/policies/<hash>`.
It does not do POSIX owner/group/mode checks either; those are `vfs_check_access` in [`../fs/inode.rs`](../fs/README.md).

The full design, including parts not built yet, is [`docs/specs/binary-permission-model.md`](../../../docs/specs/binary-permission-model.md).
Background: [`ARCHITECTURE.md`](../../../ARCHITECTURE.md), [`docs/glossary.md`](../../../docs/glossary.md) (tier, canonical path, policy record, binary identity), and [`boot-to-shell.md`](../../../docs/explanation/walkthroughs/boot-to-shell.md) (when `permissiond` registers).

## Start reading here

1. `kernel/src/systemcalls/process.rs` `sys_exec`, the block after "Binary Permission Model — tier dispatch at exec time": the whole decision in one place. Read it first even though it lives outside this folder.
2. `kernel/src/permission/mod.rs` `resolve_exec_permissions`: the rules the kernel applies without `permissiond` (Tier 1 and Tier 4).
3. `kernel/src/permission/ipc_channel.rs` `submit_request`, `peek_next_request`, `take_request`, `submit_response`, `take_response`: the request queue between the kernel and `permissiond`.
4. `kernel/src/permission/mod.rs` `PathPattern::matches` and `permission_allows`: how a granted pattern is checked against a path at `open`.

## The flow at exec

```mermaid
sequenceDiagram
    participant P as process calling exec
    participant K as sys_exec
    participant C as ipc_channel
    participant D as permissiond
    K->>K: binary_hash(elf), elf_has_bazzulto_permissions_section
    alt canonical path under /system/bin or /system/sbin (Tier 1)
        K->>K: wildcard //:** and all actions except GrantPermissions
    else permissiond registered
        K->>C: submit_request(PermRequest)
        K->>K: block_current
        D->>C: sys_bpm_read_request
        D->>D: policy record lookup or user prompt
        D->>C: sys_bpm_respond(pid, decision)
        C-->>K: take_response
        K->>K: Granted, GrantedInherited, or Denied gives EPERM
    else no permissiond (Tier 4)
        K->>K: inherit parent's sets, log a warning
    end
```

Step by step, for `exec("/home/user/app")` from the shell:

1. `sys_exec` resolves the path to its canonical form (links, `.` and `..` gone), reads the whole ELF file and computes its identity with `crypto::binary_hash` (identity v2: SHA-256 over the ELF header, the program header table and the `PT_LOAD` segments; see [`../crypto/`](../crypto/README.md)).
2. The canonical path is not a system binary, and `permissiond` has registered, so the kernel builds a `PermRequest` (blocked pid, canonical path, hash in hex, whether the ELF has a `.bazzulto_permissions` section, caller uid) and queues it with `submit_request`.
3. The caller is blocked with `Scheduler::block_current`.
4. `permissiond` reads the request with `sys_bpm_read_request` (`kernel/src/systemcalls/bpm.rs`; the request leaves the queue only once it is in `permissiond`'s buffer, which grows when the kernel reports a bigger size), looks for a policy record keyed by the hash, prompts on the terminal if there is none, and answers with `sys_bpm_respond`. `submit_response` stores the decision, then `sys_bpm_respond` wakes the blocked process with `Scheduler::unblock`.
5. Back in `sys_exec`, `take_response` gives the decision: `Granted(patterns)` replaces the access list and keeps the parent's actions, `GrantedInherited` keeps the parent's lists, `Denied` makes `exec` fail with `EPERM`.

The answer is applied to the new image; a child created by `sys_spawn` gets the same treatment through `resolve_exec_permissions`, without the `permissiond` round trip.

## Where the lists are enforced

- **Access permissions** are checked in `sys_open` (`kernel/src/systemcalls/io.rs`) for canonical paths that start with `//`. `is_impossible_namespace` rejects `//sys:policy:` and `//sys:perm:` with `EPERM`; otherwise the path must match one granted pattern, or the call fails with `EACCES` before any inode is looked up, so a denied caller cannot learn whether the file exists. An empty list means "no restriction" (Tier 4 transitional mode).
- **Action permissions** are checked in the syscall that performs the action: `sys_mount` calls `check_action_permission` for `MountFilesystem`, and `sys_register_permissiond` looks for `RegisterPermissiond` in `granted_actions`.
- **Kernel-exec-only binaries.** `vfs_mark_kernel_exec_only("/system/bin/bzinit")` at boot makes `sys_exec` refuse to run `bzinit` again from userspace.

## Who calls it, and what it calls

- Callers: `sys_exec` and `sys_spawn` (`kernel/src/systemcalls/process.rs`), `sys_open` (`kernel/src/systemcalls/io.rs`), `sys_mount` (`kernel/src/systemcalls/vfs.rs`), the three BPM syscalls in `kernel/src/systemcalls/bpm.rs`, and `Scheduler` process teardown, which calls `unregister_permissiond` when `permissiond` exits.
- Callees: `drivers::uart::puts` for the Tier 4 warning. The hash comes from `crypto`; blocking and waking from the scheduler, in the callers.

## Contracts

- **Tier 1 is decided on the canonical path** of the file that runs (`fs::vfs_resolve_with_path`), never on the text passed to `exec`: otherwise `/system/bin/../../home/user/x`, or a symbolic link placed in `/system/bin`, would get full trust (bz-hb4). `is_system_binary_path` expects that canonical path.
- **One `permissiond`.** The first process holding `RegisterPermissiond` that calls `sys_register_permissiond` wins; `sys_bpm_respond` accepts answers only from that pid.
- **Shared hash.** The policy record key is `kernel/src/crypto/binary_hash.rs`, compiled into both the kernel and `bzpermctl` (`#[path]` include). Changing it invalidates every stored record.
- **At most 16 requests** wait at once (`MAX_PENDING_REQUESTS`). When the queue is full, `exec` falls back to Tier 4.
- **`GrantPermissions` is never in a granted list.** Only `permissiond` acts on grants, and the kernel checks the pid, not the list.

## Waiting for a decision

A process blocked in `exec` is named to `permissiond` by a token, `ipc_channel::pid_token`: its slot index in the low 16 bits and its generation above. `permissiond` echoes the token back in `sys_bpm_respond`, and the kernel accepts the answer only for a process still waiting under that exact PID. A slot index alone is not enough: two waiters could share it, or a new process could take the slot of one that left and receive its answer.

Any signal wakes a blocked process, so a wake-up proves nothing. `sys_exec` sleeps again until a decision is there. If the process has a signal to act on (Ctrl-C, a stop), it withdraws its request (`withdraw_request`) and `exec` returns `EINTR`; a late answer is then refused with `ESRCH`. Taking the wake-up as "no answer" would grant the parent's rights without the user saying yes.

A process has a terminal when its session controls the console (`systemcalls::session_has_terminal`): the shell's session, background jobs included. A service started by `spawn` leads a session of its own. `permissiond` denies a binary with no stored decision when its process has no terminal, because nobody could answer the prompt.

## Files

| File | Role |
|---|---|
| `mod.rs` | `ApprovalLevel`, `NAMESPACE_SENSITIVITY`, `PathPattern`, `ActionPermission`, `permission_allows`, `is_impossible_namespace`, `check_action_permission`, `elf_has_bazzulto_permissions_section`, `resolve_exec_permissions`, `is_system_binary_path`. |
| `ipc_channel.rs` | The `permissiond` channel: `PermRequest`, `PermDecision`, register, queue, response. |
| `policy_store.rs` | `PolicyStore`, an in-memory parser for policy records. Not used by the kernel: the records are read by `permissiond`. |

## Limitations

- Limitation: access permissions apply only to `//scheme:` paths; ordinary POSIX paths such as `/home/user/x` are not checked against `granted_permissions`.
- Limitation: the header comment of `mod.rs` still says Tier 2/3 are deferred, while `sys_exec` already asks `permissiond`.
- Not implemented: Tier 1 signature checks (Ed25519), and per-resource Tier 3 grants (bz-d71).
