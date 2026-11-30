# RFC 0003: VFS with Explicit-Scheme Paths

- Status: draft
- Start date: unknown
- Tracking issue: none

Note: written for the earlier C kernel; paths cited are historical.

Current state: the VFS root is POSIX (`/system/bin`, `/home/user`, `/proc`);
`//scheme:` paths survive only as BPM pattern syntax, `//proc:` in `sys_open`,
and mount sources named `//dev:disk<letter>:<partition>/`.

## Summary

Every path names its resource type before any resolution happens, in the form
`//<scheme>:<authority>/<path>`, instead of hiding the origin of a file behind
Unix mount points.

Original priority: High. A design decision that must be made before the VFS is
implemented.

## Motivation

Unix mounts everything under a single `/` root and hides the origin of files
behind mount points. This makes it impossible to tell from a path alone
whether a file lives on disk, in RAM, on the network, or in a virtual
filesystem. Windows uses drive letters (`C:\`) which expose the device but not
its type.

Bazzulto uses **explicit-scheme paths**: the scheme prefix identifies the type
of resource before any path resolution occurs. The origin is never ambiguous.

## Guide-level explanation

### Path format

```
//<scheme>:<authority>/<path>
```

| Component | Meaning |
|---|---|
| `scheme` | Type of filesystem or resource |
| `authority` | Device index, label, or hostname (optional) |
| `path` | File path within that resource |

### Defined schemes

| Scheme | Meaning | Examples |
|---|---|---|
| `ram` | In-memory filesystem (ramfs) | `//ram:/tmp/scratch.txt` |
| `disk` | Persistent block device | `//disk:0/home/user/file.txt` |
| `system` | Read-only OS partition | `//system:/bin/shell` |
| `data` | User data partition | `//data:/home/user/foto.jpg` |
| `usb` | Removable device | `//usb:0/transfer/doc.pdf` |
| `net` | Network resource | `//net:192.168.1.1/share/file` |
| `proc` | Per-process virtual filesystem | `//proc:42/memory` |
| `pipe` | Named pipe | `//pipe:/ipc/logger` |

### Multiple disks

When more than one block device is present, the authority field
disambiguates:

```
//disk:0/...      → first disk (by enumeration order)
//disk:1/...      → second disk
//disk:main/...   → disk with label "main"
//disk:sda/...    → disk by device name
```

### Comparison with Unix and Windows

| | Unix | Windows | Bazzulto |
|---|---|---|---|
| Local file | `/home/user/file` | `C:\Users\file` | `//disk:0/home/user/file` |
| Temp file | `/tmp/scratch` | `%TEMP%\scratch` | `//ram:/tmp/scratch` |
| Network | `/mnt/share/file` | `\\server\share\file` | `//net:server/share/file` |
| Process info | `/proc/42/maps` | N/A | `//proc:42/maps` |

Unix hides the origin. Windows exposes the device but not the type. Bazzulto
makes both explicit in every path.

## Reference-level explanation

Area (historical): `kernel/filesystem/`, `include/bazzulto/virtual_file_system.h`.

The kernel maintains a **device registry** that maps authority strings to
mounted block devices. The VFS resolves the authority before calling into the
filesystem driver.

### VFS resolution algorithm

```
parse_scheme(path)
  → look up scheme in scheme_registry[]
  → parse authority (device index or label)
  → look up device in device_registry[]
  → call device->filesystem->open(remaining_path)
```

The syscall layer never sees device details: it passes the full path to
`vfs_open()` and gets back an fd.

## Drawbacks

Programs that open files using these paths are not portable to Linux/macOS.
For portability, provide a POSIX compatibility layer that maps `/tmp` to
`//ram:/tmp`, `/` to `//system:/`, etc. This layer is optional and can be added
later.

## Rationale and alternatives

Not written yet.

## Prior art

Unix single-root mounts and Windows drive letters, compared above.

## Unresolved questions

Not written yet.
