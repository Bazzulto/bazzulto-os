# RFC 0006: Inode Versioning (Copy-on-Write History)

- Status: draft
- Start date: unknown
- Tracking issue: none

Note: written for the earlier C kernel; paths cited are historical.

## Summary

Each `write()` to an existing inode creates a new version; the directory entry
points to the latest one, and earlier versions stay reachable as `path@N`
until a per-mount retention policy prunes them.

Original priority: Low. Implement after the mutable filesystem and VFS are
stable.

## Motivation

On current filesystems, every `write()` modifies data in place. There is no
way to recover a previous version of a file without a separate backup tool.
ZFS solves this at the dataset level with snapshots. Bazzulto proposes
per-file versioning at the inode level.

### Use cases

- Configuration file rollback without a separate backup
- Crash recovery: the previous version of a partially-written file is always
  available
- Audit trail for sensitive files

## Guide-level explanation

```
//disk:0/config.txt        → version 3 (current)
//disk:0/config.txt@2      → version 2
//disk:0/config.txt@1      → version 1 (original)
```

## Reference-level explanation

Area (historical): `kernel/filesystem/`.

Each `write()` that modifies an existing inode creates a new inode version.
The directory entry always points to the latest version. Previous versions are
retained until explicitly pruned or a version limit is reached.

The `@N` suffix is resolved by the VFS path parser before calling into the
filesystem driver. Filesystem drivers that do not support versioning return
`-ENOSYS` for `@N` paths; the VFS does not impose versioning on drivers that
opt out.

### Version retention policy

Configured per mount point:

```c
typedef struct {
    uint32_t max_versions;       // 0 = unlimited, N = keep last N versions
    uint64_t max_age_seconds;    // 0 = no age limit
} version_policy_t;
```

## Drawbacks

Not written yet.

## Rationale and alternatives

Not written yet.

## Prior art

- ZFS copy-on-write and snapshots: `openzfs.github.io/openzfs-docs`
- Btrfs per-file snapshots: `btrfs.wiki.kernel.org`

## Unresolved questions

Not written yet.
