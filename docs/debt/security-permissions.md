# Debt: security and the Binary Permission Model

The Binary Permission Model (BPM) is `kernel/src/permission/` (start with its [README](../../kernel/src/permission/README.md)) plus `userspace/system/permissiond` and `bzpermctl`; the spec is [binary-permission-model.md](../specs/binary-permission-model.md).
Missing BPM features (Tier 3 per-resource permissions, Ed25519 signatures, `sys_request_cap`, `sys_restrict_self`) are not debt: they are roadmap N8 and N9 (bz-d71).
What counts as debt, and how to add an item: [README](README.md).

## Binary Permission Model

### The hash does not cover shared libraries

- Where: `kernel/src/crypto/binary_hash.rs`; the `PT_INTERP` path in `kernel/src/loader/mod.rs`.
- Limitation: a dynamically linked program is identified by its own segments only, not by `libc.so` or `libbsl.so.1`.
- Impact: replacing a library changes what an approved program runs without a new prompt.
- Fix: evaluate libraries too (hash them at load, or require them under `/system/lib`); see [RFC 0001](../rfcs/0001-developer-experience.md).
- Issue: none yet.

### The kernel policy store is dead code

- Where: `kernel/src/permission/policy_store.rs` (`PolicyStore`, declared in `permission/mod.rs`, never called).
- Limitation: policy lives in `permissiond` (`/system/config/policies/<hash>`); the kernel store duplicates it unused.
- Impact: two models of the same data; readers take the wrong one for the real one.
- Fix: delete it, or wire it in as the kernel cache that roadmap N8 describes.
- Issue: none yet.

## Accounts and randomness

### Password hashes use iterated SHA-256

- Where: `userspace/programs/accounts/src/password.rs` (`$5b$` format, `PASSWORD_ROUNDS`), shared by `su`, `passwd` and `useradd`.
- Limitation: the shadow hash is salted, iterated SHA-256, not a slow standard key-derivation function (yescrypt, bcrypt, Argon2).
- Impact: offline guessing is cheap if `/system/config/shadow` leaks.
- Fix: a memory-hard KDF in `password.rs`, with a new prefix so old hashes still verify until changed.
- Issue: none yet.

### `getrandom` is not cryptographic

- Where: `kernel/src/systemcalls/system.rs` `sys_getrandom`; `kernel/src/loader/mod.rs` `read_aslr_entropy` (also feeds `AT_RANDOM`).
- Limitation: both mix `CNTPCT_EL0`, `CNTFRQ_EL0`, `TTBR1_EL1` and a counter through Xorshift. The comments say so. `flags` are ignored.
- Impact: password salts, musl's stack canary (`AT_RANDOM`) and ASLR offsets are predictable to a local attacker.
- Fix: a seeded CSPRNG (ChaCha20) with entropy from the virtio-rng device or `RNDR` when present (roadmap N10 plans a secure RNG and `/dev/random`).
- Issue: none yet.
