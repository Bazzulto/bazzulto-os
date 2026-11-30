# RFCs

An RFC (request for comments) proposes a substantial change before it is built, in the style of Rust RFCs.
Start a new one from [`0000-template.md`](0000-template.md) with the next free number.
Status moves from draft to accepted (agreed, not built), implemented, or rejected.
A decision that is already taken goes to [`../decisions/`](../decisions/README.md) instead.

| RFC | Title | Status |
|---|---|---|
| [0001](0001-developer-experience.md) | Developer Experience 1.0 (SDK, app format, signing) | draft |
| [0002](0002-fd-capabilities.md) | FD capabilities | draft |
| [0003](0003-vfs-explicit-scheme-paths.md) | VFS with explicit-scheme paths (`//scheme:authority/path`) | draft; the system uses POSIX paths today |
| [0004](0004-typed-inodes.md) | Typed inodes | implemented, in a reduced form |
| [0005](0005-extensible-inode-metadata.md) | Extensible inode metadata | draft |
| [0006](0006-inode-versioning.md) | Inode versioning (copy-on-write history) | draft |
| [0007](0007-path-level-capability-restrictions.md) | Path-level capability restrictions | accepted |
| [0008](0008-dynamic-libraries.md) | Dynamic libraries | implemented, with musl's dynamic linker |
| [0009](0009-runtime-keyboard-layout-switching.md) | Runtime keyboard layout switching | draft |

RFCs 0002 to 0009 come from the former `docs/FEATURES.md`, written for the earlier C kernel; the paths they cite are historical.
