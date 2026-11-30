# RFC 0007: Path-Level Capability Restrictions

- Status: accepted
- Start date: unknown
- Tracking issue: none

Note: written for the earlier C kernel; paths cited are historical.

Partly present in a different form: the BPM per-process
`granted_permissions` patterns are checked in `sys_open`
(`kernel/src/systemcalls/io.rs`), but only for `//scheme:` paths, an empty set
allows everything, and there is no spawn-time option.

## Summary

Give each process an optional whitelist of path prefixes. When it is
non-empty, `open()` of any path outside it fails with `-EACCES` before the
filesystem driver is consulted.

Original priority: Medium. Implement alongside
[FD Capabilities](0002-fd-capabilities.md).

## Motivation

[FD Capabilities](0002-fd-capabilities.md) restrict what a process can do with
an already-open file descriptor. Path-Level Capabilities restrict which paths
a process is allowed to open in the first place.

## Guide-level explanation

```c
// At spawn time, parent can restrict child to a subtree:
spawn("//system:/bin/shell", argv, (spawn_options_t){
    .allowed_path_prefixes = { "//ram:/sandbox/", NULL },
});
// Child can only open paths under //ram:/sandbox/, nothing else.
```

### Relationship to FD Capabilities

| Layer | What it restricts |
|---|---|
| Path-Level Capabilities | Which paths can be opened (before open) |
| FD Capabilities | What can be done with an open fd (after open) |

Both layers are independent and composable.

## Reference-level explanation

Area (historical): `kernel/filesystem/`, `kernel/arch/arm64/systemcall/`.

Each process has an optional **path whitelist**: a list of path prefixes the
process is permitted to open. If the whitelist is non-empty, any `open()` call
for a path outside the whitelist returns `-EACCES` before the filesystem
driver is consulted.

This is enforced in the VFS layer before scheme resolution
([RFC 0003](0003-vfs-explicit-scheme-paths.md)), so it applies uniformly to
all filesystem types.

## Drawbacks

Not written yet.

## Rationale and alternatives

Not written yet.

## Prior art

Not written yet.

## Unresolved questions

Not written yet.
