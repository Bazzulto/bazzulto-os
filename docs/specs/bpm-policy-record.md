# Binary Permission Model policy record and permissiond channel

This spec is the on-disk policy record of the Binary Permission Model (BPM) and the system call channel between the kernel and `permissiond`. When a process `exec`s a binary outside `/system/bin`, the kernel hashes the binary, queues a request, and blocks the process. `permissiond` reads the request, looks for a record at `/system/config/policies/<hash>`, asks the user if there is none, and answers. `bzpermctl` reads and writes the same records from the shell. It describes the code as it is; the larger design in [binary-permission-model.md](binary-permission-model.md) is mostly not implemented (see "Contradictions" at the end).

Start reading at `kernel/src/systemcalls/process.rs` `sys_exec`, the tier dispatch block that starts at `let binary_hash = crate::crypto::binary_hash(elf_data)`. Then read `userspace/system/permissiond/src/main.rs` `_start`.

## Source of truth

| What | Where |
|---|---|
| Binary identity hash | `kernel/src/crypto/binary_hash.rs` `binary_hash`; hex: `kernel/src/crypto/sha256.rs` `hex_digest` |
| Same hash in userspace | `userspace/system/bzpermctl/src/main.rs` compiles `binary_hash.rs` and `sha256.rs` with `#[path]` |
| Request and decision | `kernel/src/systemcalls/process.rs` `sys_exec`; `kernel/src/permission/ipc_channel.rs` `PermRequest`, `PermDecision` |
| Channel syscalls | `kernel/src/systemcalls/bpm.rs` `sys_register_permissiond`, `sys_bpm_read_request`, `sys_bpm_respond` |
| Record reader and writer | `userspace/system/permissiond/src/main.rs` `policy_file`, `stored_decision`, `store_decision`, `ask_user` |
| Record tool | `userspace/system/bzpermctl/src/main.rs` `record_path`, `record`, `remove`, `verify`, `list` |
| BSL wrappers | `userspace/libraries/bsl/Bazzulto.System/src/raw.rs` `raw_bpm_register`, `raw_bpm_read_request`, `raw_bpm_respond` |
| Directory in the image | `Makefile` `BSL_DIRS` (`DIR:/system/config/policies`) |

## Example

```text
$ /data/test/test_string            (not under /system/bin)
[bazzulto] /data/test/test_string has no permission record.
           Allow execution? [yes/No/always/never]: always

$ cat /system/config/policies/<64 lowercase hex digits>
allow
/data/test/test_string

$ bzpermctl verify /data/test/test_string
allow
```

## The contract

### Binary identity

Identity version 2, as specified in [RFC 0001 §4.3](../rfcs/0001-developer-experience.md). `binary_hash(elf)` is SHA-256 over, in this order:

1. the 6 bytes `BZID2\0` (domain separation and version, `BINARY_IDENTITY_TAG`);
2. the ELF header, bytes `0 .. 64`, with the section header fields `e_shoff`, `e_shentsize`, `e_shnum` and `e_shstrndx` set to 0;
3. the program header table, bytes `e_phoff .. e_phoff + e_phnum * e_phentsize`;
4. the file bytes of every `PT_LOAD` segment (`p_offset .. p_offset + p_filesz`, clamped to the file), in program-header order. Segments with `p_filesz == 0` are skipped.

- The headers are hashed because the loader obeys them: with `bsl.ld` they lie outside every segment, so without them the entry point, the segment flags or the load addresses could change while a stored `allow` still matched (bz-2i4).
- It returns `None` when the file is shorter than 64 bytes, `e_phoff == 0`, `e_phentsize < 56`, `e_phnum == 0`, the program header table runs past the end of the file, or there is no non-empty `PT_LOAD`.
- Section headers, section data outside segments and shared libraries are not hashed: the loader never maps anything from them, and `strip` rewrites them. Nothing the kernel trusts may come from them.
- The key is the 32-byte digest as 64 lowercase hex characters (`hex_digest`).

**Version change from v1 to v2.** Identity v1 hashed only the `PT_LOAD` contents, with no tag. Every record written under v1 has a key that v2 never produces, so it stops matching: the first `exec` of each binary after the upgrade asks again, and the answer `always` or `never` writes a v2 record. Old v1 files stay in `/system/config/policies/` as harmless orphans; `bzpermctl list` still shows them, and they can be deleted. A future change to what is hashed must change the tag (`BZID3\0`). A test vector in `userspace/programs/coreutils-tests/tests/binary_hash.rs` pins the v2 digest of a fixed ELF.

### Policy record

Path: `/system/config/policies/<key>`, where `<key>` is the 64-character lowercase hex digest. `permissiond` refuses any key that is not exactly that (`policy_file`).

Content: UTF-8 text, two lines, each ending in `\n`.

| Line | Content |
|---|---|
| 1 | `allow` or `deny` |
| 2 | the binary path when the record was written (informational, never matched) |

Example: `allow\n/data/test/test_string\n`.

Reading rules:

- `permissiond` `stored_decision` reads at most the first 8 bytes. A record that starts with `allow` means run; one that starts with `deny` means refuse; anything else counts as no record and the user is asked.
- `bzpermctl list` prints, per file: line 1, the first 12 characters of the file name, line 2.
- `bzpermctl verify` prints line 1, or `no record` with exit code 1.

Writers:

| Writer | When | Line 2 |
|---|---|---|
| `permissiond` `store_decision` | user answers `always` (allow) or `never` (deny) | the path from the kernel request |
| `bzpermctl add` / `deny` | `allow` / `deny` | the argument exactly as typed |
| `bzpermctl remove` | unlinks the record | n/a |

Both writers use `CREAT`, which truncates an existing record. They pass mode `0o644`, but `sys_creat` ignores the mode argument. `bzpermctl` reports failure as "are you uid 0?"; the permissions of the directory itself are set by the image builder and are unverified here.

### Request flow in `sys_exec`

1. Hash the binary and check for a `.bazzulto_permissions` section.
2. Tier 1: if the canonical path of the file that runs starts with `/system/bin/`, `/system/sbin/`, `//system:/bin/` or `//system:/sbin/` (`permission::is_system_binary_path`), no request is made. The canonical path comes from `fs::vfs_resolve_with_path` after the path is made absolute: symbolic links, `.` and `..` are resolved first, so neither a link placed in `/system/bin` nor `/system/bin/../../x` is trusted (bz-hb4). A built-in found only in the kernel ramfs is classified by its exact name.
3. If `permissiond` is registered and the hash exists, queue a `PermRequest` (`ipc_channel::submit_request`) and block the caller.
4. After the wake-up, `take_response` decides: `Granted(patterns)` uses those patterns, `GrantedInherited` keeps the parent's permissions, `Denied` makes `exec` return `EPERM`, no response keeps the parent's permissions.
5. With no `permissiond`, a full queue or no hash, the binary runs with the parent's permissions (Tier 4) and the kernel logs a warning.

Only `sys_exec` makes requests. `sys_spawn` calls `permission::resolve_exec_permissions` directly and never asks `permissiond`.

### Channel system calls

| N | Constant | Arguments | Returns |
|---|---|---|---|
| 167 | `BPM_REGISTER` | none | 0; `EPERM` (-1) without the `RegisterPermissiond` action or when a process is already registered |
| 168 | `BPM_READ_REQUEST` | `x0` buffer, `x1` length | the size of the next request; 0 when the queue is empty or the caller is not the registered process; `EFAULT`. A size larger than `x1` means nothing was copied and the request is still queued |
| 169 | `BPM_RESPOND` | `x0` blocked pid token (`u32`), `x1` decision, `x2` patterns, `x3` patterns length | 0; `EPERM` (-1) when the caller is not the registered process; `ESRCH` (-3) when no process waits under that token; `EINVAL`; `EFAULT` |

`RegisterPermissiond` is granted to every Tier 1 binary (`resolve_exec_permissions`). The registration is cleared when that process exits (`Scheduler::exit_group` calls `unregister_permissiond`).

`BPM_READ_REQUEST` does not block. `permissiond` polls it and calls `YIELD` when it returns 0 or less. A request leaves the queue only after it was copied to the caller's buffer: when the buffer is too small the call returns the size needed (like `snprintf`) and `permissiond` grows its buffer and asks again. A request that left the queue without reaching `permissiond` would leave its process blocked in `exec` for ever.

### Request message (`BPM_READ_REQUEST`)

All integers little-endian. Total length `14 + H + P`.

| Offset | Size | Field | Meaning |
|---|---|---|---|
| 0 | 4 | `blocked_pid_token` | the process blocked in `exec`: `Pid::index` in bits 15:0, `Pid::generation` in bits 23:16. `BPM_RESPOND` takes it back unchanged and refuses it (`ESRCH`) unless that exact process is still waiting |
| 4 | 4 | `caller_uid` | real uid (`Process::uid`) of that process |
| 8 | 1 | `has_elf_section` | 1 if the binary has a `.bazzulto_permissions` section |
| 9 | 1 | `has_tty` | 1 if the process's session controls the terminal; `permissiond` denies an unknown binary when it is 0 |
| 10 | 2 | `H` | length of the hash text, 64 |
| 12 | H | `hash_hex` | lowercase hex SHA-256 (the record key) |
| 12 + H | 2 | `P` | length of the path |
| 14 + H | P | `binary_path` | the canonical path of the file `exec` runs (the name passed to `exec` for a ramfs built-in), not NUL-terminated. At most `PATH_MAX` bytes from the user, up to 4 bytes each once decoded, so `P` fits in 16 bits |

`permissiond` starts with a 512-byte buffer, grows it to the size the kernel reports, and reads only `blocked_pid_token`, `has_tty`, `H`, the hash, `P` and the path. If `P` overruns the bytes returned, it uses `?` as the path.

### Decision (`BPM_RESPOND`)

| `x1` | Name | Effect | `x2`/`x3` |
|---|---|---|---|
| 0 | `Denied` | `exec` returns `EPERM` | ignored |
| 1 | `Granted` | the process gets exactly these path patterns, plus the parent's actions | comma-separated UTF-8 patterns, trimmed, empty items dropped; length 0 means no patterns |
| 2 | `GrantedInherited` | the process keeps the parent's permissions and actions | ignored |
| other | | `EINVAL` | |

`permissiond` sends only 0 and 2: 2 for a stored `allow` or the answers `yes`, `y`, `always`; 0 for everything else. After storing the decision the kernel unblocks the process (`Scheduler::unblock`).

## Limitations

- Limitation: `kernel/src/permission/policy_store.rs` (`PolicyStore`, a `key = value` format with `{hash}:{uid}` keys) is not used anywhere. The format above is the only one in use.
- Not implemented: per-user records, grant scope (session, once), the Merkle root over shared libraries, and Tier 3 per-resource prompts (bz-d71).

## Contradictions with binary-permission-model.md

The design spec describes a different system. Where they differ, the code above is current behaviour:

- It stores policies in a kernel-only namespace `//sys:policy:{merkle_root}` that userspace cannot write. The code stores them as ordinary files in `/system/config/policies/`, written by `permissiond` and `bzpermctl` with `creat`.
- Its record format is one path pattern per line. The code's format is `allow`/`deny` plus a path.
- Its key is a Merkle root, or for a static binary "the SHA-256 of the binary's content". The code hashes a version tag, the ELF header, the program header table and the `PT_LOAD` segment bytes.
- Its `PermRequest` carries `binary_hash: [u8; 32]` and `patterns`, and the answer goes through `grant_permissions()` with a duration. The code sends hex text plus flags and answers through `BPM_RESPOND` with no duration.
- It describes the channel as a dedicated message queue that permissiond reads from an fd. The code is a fixed 16-entry array read by a polling syscall.
