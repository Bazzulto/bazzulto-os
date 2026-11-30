# bzpermctl

`bzpermctl` manages the policy store of the Binary Permission Model (BPM) by hand.
It lists the stored decisions, and it adds, changes, removes or shows the decision for one binary.
These are the same records that [permissiond](../permissiond/README.md) reads before it prompts, so `bzpermctl add` means "never ask about this binary again".
It does not talk to `permissiond` or the kernel; it only reads and writes files.

See [ARCHITECTURE.md](../../../ARCHITECTURE.md), [the boot walkthrough](../../../docs/explanation/walkthroughs/boot-to-shell.md), [the glossary](../../../docs/glossary.md) (BPM, binary hash, policy record) and [`docs/specs/binary-permission-model.md`](../../../docs/specs/binary-permission-model.md).

## Start reading here

1. `src/main.rs` `_start`: the subcommands.
2. `src/main.rs` `record_path`: reads the binary, hashes it, and turns the hash into a record path. This is the one place that must match the kernel.
3. `kernel/src/crypto/binary_hash.rs` `binary_hash`: the hash itself, compiled into this tool unchanged.

## Usage

```
bzpermctl list             every record: decision, first 12 hash digits, path
bzpermctl add <binary>     always allow this binary
bzpermctl deny <binary>    never run this binary
bzpermctl remove <binary>  forget the record; the user is asked again
bzpermctl verify <binary>  print allow or deny, or "no record" (exit status 1)
```

## Who calls it, and what it calls

- Run by a user from the shell. Writing records needs uid 0; a failed write prints "are you uid 0?".
- Reads and writes `/system/config/policies/<hash>` with `bazzulto_io::file::File`, `bazzulto_io::directory::read_dir`, `raw::raw_creat` and `raw::raw_unlink`.
- Uses the shared helpers `args`, `die`, `write_stdout` and `write_stderr` from the coreutils library (`userspace/programs/coreutils/src/lib.rs`).

## Contracts

- **The key must be the kernel's key.** The record name is the hex identity v2 from `binary_hash` (SHA-256 over the ELF header, the program header table and the `PT_LOAD` segments) formatted by `sha256::hex_digest`. `src/main.rs` pulls in `kernel/src/crypto/sha256.rs` and `kernel/src/crypto/binary_hash.rs` with `#[path]` instead of copying them, so a change to the kernel's identity hash changes this tool in the same build. Both files must therefore stay free of kernel-only dependencies.
- **Record format,** shared with `permissiond` (`store_decision`): first line `allow` or `deny`, second line the binary's path when the record was made. The path is only for people reading `list`.
- A file that is not an ELF executable with program headers makes `binary_hash` return `None`, and the tool stops with "not an executable".

## Files

| File | Role |
|---|---|
| `src/main.rs` | The whole tool: `list`, `record`, `remove`, `verify`, `record_path`. |

## Limitations

- Records written before identity v2 (bz-2i4) no longer match any binary: each binary is asked about once more. `list` still shows those old files; they can be deleted.
- Records are allow or deny only; no per-resource permissions. Issue bz-d71.
