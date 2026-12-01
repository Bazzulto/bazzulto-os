# accounts: `passwd`, `useradd`, `groups`

This crate builds the account tools: `passwd` changes a password, `useradd`
adds a user, and `groups` prints the groups a user belongs to. Each is a
`no_std` executable in `src/bin/`, installed as `/system/bin/<name>` like the
[coreutils](../coreutils/README.md), whose helper library it uses. They edit
the three account files in `/system/config`: `passwd`, `shadow` and `group`.
They do not log anyone in: `su` (in coreutils) does that, with the same
password hash and the same terminal prompt.

New to the code base? Read the root [ARCHITECTURE.md](../../../ARCHITECTURE.md)
first. Terms are defined in the [glossary](../../../docs/glossary.md).

## Start reading here

1. `src/bin/passwd.rs` `_start`: the whole life of a password change, from
   who may change what to the new shadow file. Its header explains why the
   program is setuid root and why its rules use the real uid.
2. `src/password.rs`: the shadow hash format, `$5b$<salt>$<hex>`, with
   `hash_password` and `password_matches`. It is the only copy of that
   code: `su` includes this file with `#[path]`.
3. `src/records.rs`: the text of the account files. Pure functions with no
   system calls (`replace_shadow_field`, `add_group_member`,
   `next_free_id`, ...), tested on the host.
4. `src/lib.rs` `AccountLock`, `replace_file`: the parts that need the
   system. The lock, with its stale-lock reclaim, and the crash-safe
   rewrite.
5. `../coreutils/src/password_prompt.rs` `read_passwords`: reading a
   password from the terminal with echo off. It is in the coreutils library
   because `su` uses it too; this crate re-exports it.

## What happens when a user runs `passwd`

```mermaid
sequenceDiagram
    participant shell as sh (uid 1000)
    participant kernel as kernel exec
    participant passwd as passwd (real 1000, effective 0)
    participant tty as /dev/tty
    participant files as /system/config
    shell->>kernel: exec /system/bin/passwd (mode 4755, owner 0)
    kernel->>passwd: S_ISUID sets the effective uid to 0
    passwd->>files: read passwd, find the real uid's user
    passwd->>tty: clear ECHO, ask "Current password"
    passwd->>files: read shadow (0600 root), password_matches
    passwd->>tty: ask the new password twice, restore ECHO
    passwd->>files: AccountLock::acquire: link /run/accounts.lock (holds the PID)
    passwd->>files: replace_file(shadow): write shadow.new, fsync, chown, chmod, rename
    passwd->>files: release the lock
```

The program file is `/system/bin/passwd`, mode `4755` owned by root
(`tools/mkfs_btrfs` gives it that mode, as it does `su`). The kernel's `exec`
sees the set-user-ID bit (`S_ISUID`) and starts the program with effective
uid 0, the owner of the file (`kernel/src/systemcalls/process.rs`, the
"S_ISUID" comment). The effective uid is what the kernel checks when the
program opens `shadow`. The real uid stays the caller's, and `passwd` uses
it to decide what the caller may do:

| Real uid | May change | Must type the current password |
|---|---|---|
| 0 (root) | any user's password | no |
| any other | only its own | yes |

The Binary Permission Model does not prompt for it: it lives in
`/system/bin`, the trusted Tier 1 path.

## The account files

| File | Line | Mode |
|---|---|---|
| `passwd` | `name:x:uid:gid:comment:home:shell` | `0644` |
| `shadow` | `name:hash:lastchg:min:max:warn:inactive:expire:` | `0600`, root |
| `group` | `name:x:gid:member,member,...` | `0644` |

The hash field is described at the top of `src/password.rs`. `!` or `*`
there locks the account: no password matches. `useradd` writes `!`, so a
new account cannot be entered until root runs `passwd <name>`.

## Contracts

- **Passwords come from the terminal.** `read_passwords`
  (`coreutils::password_prompt`, shared with `su`) opens `/dev/tty`, not
  standard input, so a password is typed by a person, never piped in.
  It clears only the `ECHO` flag of the terminal and keeps line editing.
  The saved mode is written back on the normal path and by a handler for
  SIGHUP, SIGINT, SIGQUIT and SIGTERM, which then dies of the same signal.
  Ctrl-Z is ignored while echo is off. SIGKILL cannot be caught; `sh` restores
  the terminal mode after a foreground job dies of a signal.
- **One writer at a time.** Every read-modify-write of the account files
  holds `AccountLock`: the file `/run/accounts.lock`, which holds the PID
  of its holder. A second tool exits with "account files are busy
  (process N holds ...)" (status 5). While the lock is held, the
  terminating signals and Ctrl-Z are ignored, so the holder always removes
  it, unless it dies by SIGKILL or the machine crashes.
- **A stale lock is reclaimed.** A lock whose PID names no process
  (`kill(pid, 0)` answers ESRCH) is taken over by the next tool, and a
  crash cannot leave one behind: `/run` is a tmpfs, empty at every boot.
  The steps, and why two tools cannot both reclaim it, are below.
- **A crash never leaves half a file.** `replace_file` writes
  `<file>.new` in the same directory, fsyncs it, gives it the owner, group
  and mode of the original, then renames it over the original. A Btrfs
  rename is one transaction (`BtrfsVolume::apply`), so after a crash the
  name points at the complete old file or the complete new one.
- **Salts are random.** `new_salt` takes 8 bytes from the `getrandom`
  system call (`raw_getrandom`, vDSO slot 29). No salt is written in the
  code.
- **`useradd` is all or nothing.** It checks everything first, then
  creates the home directory, then replaces `group`, `shadow` and `passwd`
  in that order. If a step fails, it undoes the steps already done in
  reverse order (the replaced files get their old text back through
  `replace_file`, the new home is removed) and exits 1 with "user 'name'
  not added". passwd comes last because a user exists for `su` and `id`
  only once its passwd line does: even a crash halfway, when no undo
  runs, never leaves a user without a shadow entry.

## The lock in detail

```mermaid
flowchart TD
    A["publish_pid_file: write PID to accounts.lock.new-PID,<br/>link it to accounts.lock, unlink the private name"] -->|linked| H["lock held"]
    A -->|EEXIST| B["read the holder's PID X"]
    B -->|"kill(X, 0) succeeds or EPERM"| BUSY["busy: exit 5"]
    B -->|"ESRCH: X is dead"| C["take accounts.lock.reclaim-X<br/>(the same way, recursively)"]
    C -->|"a live reclaimer holds it"| BUSY
    C -->|taken| D["read accounts.lock again:<br/>still X? unlink it"]
    D --> E["unlink accounts.lock.reclaim-X"]
    E --> A
```

Why each step (the full reasoning is the comment "The lock" in
`src/lib.rs`):

- **link, not `O_CREAT|O_EXCL`.** `link` publishes the private file
  under the lock name only if that name is free, in one step, and the file
  already holds the PID. With `O_EXCL` the lock would exist empty for a
  moment; a holder killed in that moment would leave a lock that names
  nobody.
- **`/run`.** PIDs start again at every boot, so a lock from before a
  crash could name an unrelated live process. `/run` is empty at boot.
- **The reclaim marker.** If tools A and B both saw the dead PID X and
  simply removed the lock, A could take a fresh lock and B then remove
  it. A reclaimer of X therefore first takes `accounts.lock.reclaim-X`,
  then removes the lock only if it still holds X. Nothing can put a new
  lock in place meanwhile (a new holder needs the name free, another
  reclaimer of X needs the marker), and a late B reads A's PID and is
  busy. The marker is a lock of the same kind, so a reclaimer killed
  while holding it is reclaimed the same way.
- **A zombie counts as alive.** `kill(pid, 0)` succeeds for a dead process
  that its parent has not reaped yet, as on Linux. The parent reaps it
  soon; until then the files are busy.

## `useradd` in detail

`useradd [-d home] [-s shell] [-g group] [-G group,...] name` runs only as
root (real uid 0); anyone else gets "only root may add users", status 1.

- The name must be 1 to 32 characters of `a-z`, `0-9`, `_` and `-`, not
  starting with a digit or `-`.
- The new uid is the lowest number from 1000 up that is neither a uid nor a
  gid. Without `-g`, a group with the user's name and that same number is
  created. With `-g`, the named group (or number) becomes the primary group.
- `-G` adds the user to the member list of each listed group.
- The home is `/home/<name>` on the root volume, or the `-d` path. It is
  created with mode `0700` and given to the new user. An existing path is
  refused, so `useradd` never takes over someone else's directory.
  `/home/user` is a separate disk mounted for the default user; `useradd`
  never touches it.
- The shell defaults to `/system/bin/sh`.

Exit statuses follow Linux useradd(8): 1 a file could not be written
(everything undone), 2 usage, 3 invalid argument, 5 busy, 6 unknown group,
9 name in use, 12 home directory not created.

## Who calls it, and what it calls

- Called by: the shell, through `PATH`. `su` includes `src/password.rs`.
- Calls: the coreutils library (`parse_options`, `read_file`,
  `file_status`, `write_all`, `TERMINATING_SIGNALS`,
  `password_prompt::read_passwords`),
  `bazzulto_system::raw` (system calls), `bazzulto_system::signal`, and
  `kernel/src/crypto/sha256.rs`, compiled in with `#[path]`.

## Testing

Host unit tests for `records.rs` and `password.rs` are in
`userspace/programs/accounts-tests`. They check the hash against the
default accounts in `userspace/config/system_config/shadow`, whose hashes
were computed outside this code:

```bash
cargo test --manifest-path userspace/Cargo.toml -p accounts-tests
```

The `"accounts: ..."` cases in `tests/run_qemu.py` run the tools in QEMU.
They type the passwords with the `keys:` option, because `passwd` and `su`
read the terminal. Besides the normal paths they cover:

- `useradd -d`, `-s`, `-g` and `-G`, and an unknown `-g` group;
- a lock held by a live process (busy, status 5), then reclaimed once that
  process was killed with SIGKILL;
- a failing `useradd`: a directory named `/system/config/passwd.new` makes
  the last step fail (`replace_file` cannot create its temporary file), and
  the case checks that group, shadow and passwd are unchanged, the home is
  gone and the lock is released. No test hook is needed in the program;
- Ctrl-C at the `passwd` prompt: the program dies of SIGINT with echo back
  on, and the account files are untouched.

## Files

| File | Role |
|---|---|
| `src/lib.rs` | Salt, lock, crash-safe replacement; re-exports `read_passwords`. |
| `src/password.rs` | The shadow hash (also compiled into `su`). |
| `src/records.rs` | Parsing and editing the account files. |
| `src/bin/passwd.rs` | `passwd [user]`. |
| `src/bin/useradd.rs` | `useradd [-d home] [-s shell] [-g group] [-G groups] name`. |
| `src/bin/groups.rs` | `groups [user...]`. |

## Limitations

- The hash is iterated SHA-256, not a memory-hard function, and
  `getrandom` is not a cryptographic source yet. Both are in
  [docs/debt/security-permissions.md](../../../docs/debt/security-permissions.md).
- `groups` reads the group file. It does not ask the kernel for the
  supplementary groups of the running process.
- No `userdel`, `usermod`, `groupadd` or password ageing: the shadow
  ageing fields are kept as they are, never checked.
