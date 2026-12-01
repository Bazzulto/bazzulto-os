# Specs

A spec states a contract exactly: an ABI, a file format, an encoding, an invariant.
Specs are normative: they describe current behaviour, and a change to the contract updates its spec in the same change as the code.
A proposal for new behaviour is an [RFC](../rfcs/README.md), not a spec.

## Current-behaviour specs (verified against the code)

| Spec | Contract |
|---|---|
| [syscall-abi.md](syscall-abi.md) | Syscall number from the SVC immediate, registers, errors, vDSO pages and slots, SIGSYS outside the vDSO, the full slot table |
| [wait-status.md](wait-status.md) | POSIX wait status encoding: exited, killed, stopped, continued |
| [signal-masks.md](signal-masks.md) | Kernel bit n versus user `sigset_t` bit n-1, where the shift happens |
| [bpm-policy-record.md](bpm-policy-record.md) | Binary hash, the `/system/config/policies/<hash>` record, the kernel-permissiond channel (syscalls 167-169) |
| [bzdisplayd-escapes.md](bzdisplayd-escapes.md) | Escape sequences `bzdisplayd` handles, deferred wrap, `TIOCSWINSZ` at start |
| [bsl-stability.md](bsl-stability.md) | What is stable in the BSL today, and what is not decided |

## Hardware baseline (normative target of 1.1; not implemented yet, bz-i35)

| Spec | Contract |
|---|---|
| [arm-platform-baseline.md](arm-platform-baseline.md) | What Bazzulto requires, supports and never assumes from a machine, per Arm BSA, BBR (SBBR/EBBR), ACPI, devicetree and PSCI; discovery order ACPI, then devicetree, else refuse; fixtures in [`tests/firmware/`](../../tests/firmware/README.md) |

## Design specs (moved from `docs/features/`; mostly not implemented)

These describe a target design. Large parts do not match the code; see the list below.

| Spec | Subject |
|---|---|
| [binary-permission-model.md](binary-permission-model.md) | Binary Permission Model: tiers, prompts, policies |
| [app-permission-model.md](app-permission-model.md) | App Permission Model: manifests, path-pattern permissions |
| [system-files-and-folders.md](system-files-and-folders.md) | `//scheme:authority/path` namespace and device table |
| [system-time-and-timezones.md](system-time-and-timezones.md) | Monotonic, UTC and local time; timezones |
| [bazzulto-crypto.md](bazzulto-crypto.md) | Planned `Bazzulto.Crypto` library |

## Known inconsistencies

Found while restructuring the docs on 2026-11-28. None is resolved yet; each needs an owner decision, then a fix to the doc or the code.

### Between the design specs

1. **Disk and user path syntax.** system-files-and-folders.md uses `//dev:disk:0/`, `//home:/arael/` and `//user:` (and `//home:<user>/` in its own POSIX table); RFC 0003 uses `//disk:0/`, `//data:/`; RFC 0001 uses `//home:user/...` and `//dev:diskd:1/`.
2. **Virtual devices.** system-files-and-folders.md puts them under `//ram:/dev/`; RFC 0001, bazzulto-crypto.md and the kernel use `/dev`.
3. **Policy storage.** binary-permission-model.md says both a kernel namespace `//sys:policy:{merkle_root}` and `~/.config/apps/<hash>.policy`; app-permission-model.md and system-files-and-folders.md say `//system:/etc/apps/<app-name>.policy` (keyed by name, not hash); RFC 0001 and the code use `/system/config/policies/<hash>`.
4. **Policy key.** binary-permission-model.md says "Merkle root" in one place and `{sha256}` in another.
5. **Manifest format.** app-permission-model.md: `manifest.xml`, and argues against an ELF section; binary-permission-model.md: an ELF section plus `manifest.toml`; RFC 0001: TOML.
6. **Permissions ELF section.** `.bazzulto_permissions` with strings (binary-permission-model.md) versus `.bz_permissions` with an array of pointers (system-files-and-folders.md).
7. **Grant durations.** "This session" ends at process exit (app-permission-model.md) or shell session exit (binary-permission-model.md); "once" covers one `open()` or one `exec()`.
8. **Prompt limits.** More than 10 patterns in 5 s (app-permission-model.md) versus 3 denials in 60 s (binary-permission-model.md).
9. **Alias patterns.** app-permission-model.md's category table (`//dev:gps:*`, `//dev:cam:**`, `//dev:usb:*/**`) differs from its own pattern table and from binary-permission-model.md.
10. **Temporary directory.** `//user:/tmp/**` in binary-permission-model.md Tier 4; `//ram:/tmp/**` everywhere else.
11. **Approval levels.** binary-permission-model.md says three and its table lists four.
12. **Signature algorithm.** ECDSA P-256 (bazzulto-crypto.md) versus Ed25519 (binary-permission-model.md, RFC 0001).
13. **RTC name.** system-time-and-timezones.md calls the RTC "PL011-compatible"; PL011 is the UART, the RTC is a PL031.
14. **`/system/lib`.** "Static libraries" (system-files-and-folders.md) versus shared libraries (RFC 0001, `Makefile`).

### Between the docs and the code

15. **Syscall number source.** [`CLAUDE.md`](../../CLAUDE.md) ("Syscall number" contract) and the glossary entry "SVC" say the kernel uses `x8` when the SVC immediate is 0, and that vDSO slot 0 loads `x8 = 0`. The working-tree code reads only the immediate (`ESR & 0xFFFF`), slot 0 is a plain `svc #0; ret`, and any `svc` outside the vDSO page gets SIGSYS. See [syscall-abi.md](syscall-abi.md).
16. **"Usually through the vDSO".** [`ARCHITECTURE.md`](../../ARCHITECTURE.md) says userspace reaches the kernel usually through the vDSO; in the working tree it is always.
17. **Paths are POSIX.** All four design specs assume `//scheme:` paths. The real root is POSIX (`/system/bin`, `/home/user`), and `sys_open` runs the permission pattern check only for paths starting with `//`.
18. **BPM policy store.** binary-permission-model.md: a kernel-owned namespace nobody can write, granted through `grant_permissions`/`revoke_permissions`. Code: plain files written by `permissiond` and `bzpermctl`; `kernel/src/permission/policy_store.rs` is unused and describes a third, `key = value` format; only syscalls 167-169 exist. See [bpm-policy-record.md](bpm-policy-record.md).
19. **BPM record format.** One pattern per line (binary-permission-model.md) versus `allow`/`deny` then a path (code).
20. **BPM key.** A Merkle root over the binary and its libraries (binary-permission-model.md) versus identity v2, SHA-256 over the ELF header, the program header table and the `PT_LOAD` segments of the binary alone (`kernel/src/crypto/binary_hash.rs`).
21. **BPM channel.** A dedicated message queue read through an fd, with a `binary_hash: [u8; 32]` request (binary-permission-model.md, and the comments in `kernel/src/permission/ipc_channel.rs`) versus a 16-slot array that `permissiond` polls, hex text, and decisions 0/1/2 with no duration (code).
22. **Tier 1.** Ed25519-signed binaries under `//system:/bin` (binary-permission-model.md) versus a path-prefix check for `/system/bin/` and `/system/sbin/` on the canonical path of the file that runs (`is_system_binary_path`), with no signatures.
23. **BPM prompt and errors.** Allow/Deny/Customize with durations versus `[yes/No/always/never]` in `permissiond`; the Tier 4 warning goes to the UART, not to stderr; impossible namespaces return EPERM, not EACCES.
24. **BPM names.** binary-permission-model.md cites `kernel/src/syscall/`, `userspace/permissiond/`, binaries `shell`, `init`, `ifconfig`, `baz`, and `/etc/group`; the real names are `kernel/src/systemcalls/`, `userspace/system/permissiond/`, `sh`, `bzinit` (no `baz`), `/system/config/group`.
25. **Time.** system-time-and-timezones.md cites `kernel/drivers/rtc.c` (now `kernel/src/platform/qemu_virt/rtc.rs`), `SYS_TIME 17` and `SYS_CLOCK 18` (17 is now `GETPID`; time uses `CLOCK_GETTIME` 19 and `GETTIMEOFDAY` 48), calls the vDSO "future" (it exists, with a fast `clock_gettime`), cites `userspace/libc/time.h` (C uses musl), puts zone data in `//system:/etc/zoneinfo/` (the image uses `/system/share/zoneinfo`) and says `time_t` is 32-bit (64-bit on AArch64 musl).
26. **Crypto.** bazzulto-crypto.md names `userspace/lib/bsl/Bazzulto.Crypto/`; there is no such crate (the BSL is in `userspace/libraries/bsl/`; the kernel has only SHA-256). It names `/dev/random`; devfs provides only `/dev/urandom`.
27. **Source comments pointing at missing documents.** `kernel/src/vdso/abi_verify.rs` and `kernel/src/systemcalls/mod.rs` cite `docs/wiki/System-Calls.md` (the wiki submodule is not checked out); several kernel comments cite sections of the BPM spec that do not exist (`§INODE_KERNEL_EXEC_ONLY`, `§Tier Dispatch`, `§Access Permissions`, `§Action Permissions`, `§vfs_open check`, `§Merkle root computation`).

### Stale code comments found on the way

`kernel/src/systemcalls/mod.rs` header and musl's `bits/syscall.h.in` say "x8 = syscall number"; `kernel/src/vdso/mod.rs` gives the fast `clock_gettime` at offset 0x480 (the code uses 0xE00); `kernel/src/systemcalls/terminal.rs` says `TIOCSWINSZ` is for PTY pairs only (it also sets the console TTY); the BSL doc of `raw_bpm_read_request` says it blocks (it returns 0 at once).
