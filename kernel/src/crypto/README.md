# Cryptographic primitives

SHA-256 and the binary identity hash used by the Binary Permission Model.
Both are pure Rust, `no_std`, with no dependencies, and need no heap.
This folder does not sign, verify signatures, encrypt or generate random numbers (`/dev/urandom` lives in [`../fs/devfs.rs`](../fs/README.md)).
Btrfs uses its own CRC32C, in [`../fs/btrfs/crc32c.rs`](../fs/btrfs/README.md).

Background: [`ARCHITECTURE.md`](../../../ARCHITECTURE.md), [`docs/glossary.md`](../../../docs/glossary.md) (binary identity, policy record), and [`../permission/README.md`](../permission/README.md) for where the hash is used.

## Start reading here

1. `kernel/src/crypto/binary_hash.rs` `binary_hash`: what "the identity of a program" means (identity v2, [RFC 0001 §4.3](../../../docs/rfcs/0001-developer-experience.md)): SHA-256 over the tag `BZID2\0`, the ELF header with its section header fields zeroed, the program header table and the file bytes of every `PT_LOAD` segment, in program-header order. The headers are in it because the loader obeys them: the entry point and the segment flags are part of what the program does.
2. `kernel/src/crypto/sha256.rs` struct `Sha256` (`new`, `update`, `finalize`): a streaming SHA-256 (NIST FIPS 180-4 §6.2).
3. `kernel/src/crypto/sha256.rs` `hex_digest`: the 64-character lowercase hex form used as the policy record file name.

## Who calls it, and what it calls

```mermaid
flowchart LR
    EXEC["sys_exec (systemcalls/process.rs)"] --> BH["binary_hash"]
    PCTL["bzpermctl (userspace)"] -->|"#[path] include of binary_hash.rs"| BH
    BH --> SHA["Sha256"]
    EXEC --> HEX["hex_digest"]
```

- `sys_exec` hashes the ELF it is about to run and sends the hex digest to `permissiond` in a `PermRequest`.
- `userspace/system/bzpermctl/src/main.rs` compiles the same `binary_hash.rs` with `#[path]`, so the command-line tool and the kernel compute the same key for `/system/config/policies/<hash>`.
- Nothing here calls into the rest of the kernel.

## Contracts

- **`binary_hash.rs` must stay self-contained.** It may use only its sibling `sha256` module, because `bzpermctl` compiles it outside the kernel.
- **Changing the hash invalidates every stored policy record.** Kernel and `bzpermctl` must change together, and `BINARY_IDENTITY_TAG` changes, so a key of one version is never taken for a key of another. Going from v1 to v2 made every record written before stop matching: each binary is asked about once more. `userspace/programs/coreutils-tests/tests/binary_hash.rs` pins a v2 test vector.
- **`binary_hash` returns `None`** for a file shorter than 64 bytes, a missing program header table or one that runs past the end of the file, or an ELF with no non-empty `PT_LOAD`. `sys_exec` then treats the binary as Tier 4.

## Files

| File | Role |
|---|---|
| `mod.rs` | Re-exports `binary_hash`, `Sha256`, `sha256`, `hex_digest`. |
| `sha256.rs` | SHA-256: `Sha256`, one-shot `sha256`, `hex_digest`. |
| `binary_hash.rs` | `binary_hash`: identity v2, SHA-256 over the ELF header, the program header table and the `PT_LOAD` segment contents. |

## Limitations

- Limitation: section headers and file bytes outside every segment are not hashed; the loader does not read them.
- Limitation: for a dynamically linked program, only the main executable is hashed, not its shared libraries.
