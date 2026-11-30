# RFC 0002: FD Capabilities

- Status: draft
- Start date: unknown
- Tracking issue: none

Note: written for the earlier C kernel; paths cited are historical.

## Summary

Add a rights bitmask to every file descriptor. The kernel checks it on every
syscall, and a process can only reduce rights when it duplicates or transfers
a descriptor, never escalate them. Inspired by Fuchsia handles, closer in
practice to FreeBSD Capsicum.

Original priority: Medium. Implement after VFS is complete and multi-process
is stable.

## Motivation

Today, any process that holds an open FD can do everything that FD allows. If
a process passes an FD to a child via `spawn`, the child inherits the same
rights with no restriction. There is no way to say "you can read this file but
not write it, and you cannot pass it to anyone else."

Fuchsia solves this with capability handles: rights are sealed into the handle
by the kernel and cannot be escalated. Bazzulto will adopt this model on top of
the existing Unix-compatible FD interface.

## Guide-level explanation

### Behavior

- `open()` grants full rights by default (READ | WRITE | SEEK | DUPLICATE | TRANSFER).
- `open(..., O_RDONLY)` grants READ | SEEK | DUPLICATE | TRANSFER, no WRITE.
- A process can only **reduce** rights when duplicating or transferring, never escalate.
- stdin/stdout/stderr get READ | WRITE but no SEEK, DUPLICATE, or TRANSFER.

### Example

```c
// Parent opens a config file for reading:
int fd = open("/etc/config", O_RDONLY);
// fd rights: READ | SEEK | DUPLICATE | TRANSFER

// Create a restricted copy with only READ: no seek, no passing it further:
int locked_fd = dup(fd, FD_RIGHT_READ);
// locked_fd rights: READ only

// Spawn a child and give it the locked fd:
send_fd(child_pid, locked_fd);
// Child can only call read(); seek(), write(), dup(), send_fd() all return -EPERM
```

### Compatibility

Existing code using `open`/`read`/`write`/`close`/`seek` is unaffected. Rights
are additive by default: programs that do not use capabilities behave exactly
as before. Capabilities only restrict when explicitly used.

## Reference-level explanation

Area (historical): `include/bazzulto/virtual_file_system.h`,
`kernel/filesystem/virtual_file_system.c`,
`kernel/arch/arm64/systemcall/systemcall.c`.

Add a `rights` field to `file_descriptor_t`:

```c
// Capability rights: bitmask stored in every file descriptor.
#define FD_RIGHT_READ      (1 << 0)  // Can call read()
#define FD_RIGHT_WRITE     (1 << 1)  // Can call write()
#define FD_RIGHT_SEEK      (1 << 2)  // Can call seek()
#define FD_RIGHT_DUPLICATE (1 << 3)  // Can duplicate this FD (dup syscall)
#define FD_RIGHT_TRANSFER  (1 << 4)  // Can pass this FD to another process

typedef struct {
    fd_type_t            type;
    const struct ramfs_file *file;
    size_t               offset;
    uint32_t             rights;   // new: capability bitmask
} file_descriptor_t;
```

The kernel checks rights on every syscall before dispatching:

```c
// In sys_write():
if (!(fds[fd].rights & FD_RIGHT_WRITE)) return -EPERM;

// In sys_seek():
if (!(fds[fd].rights & FD_RIGHT_SEEK))  return -EPERM;
```

### New syscalls needed

```c
/// Duplicate an FD with equal or fewer rights.
/// x0 = source fd, x1 = rights mask (subset of source rights).
/// Returns new fd, or -1 if source lacks FD_RIGHT_DUPLICATE or rights exceed source.
#define SYS_DUP  10

/// Transfer an FD to another process with equal or fewer rights.
/// x0 = target pid, x1 = source fd, x2 = rights mask.
/// Returns the fd number assigned in the target process, or -1 on error.
/// Requires FD_RIGHT_TRANSFER on source fd.
#define SYS_SEND_FD  11
```

The current FD implementation cited by the original text was
`include/bazzulto/virtual_file_system.h`.

## Drawbacks

Not written yet.

## Rationale and alternatives

This is not a full Fuchsia-style capability system. Fuchsia replaces all OS
primitives with handles. Bazzulto keeps Unix FDs as the primary interface and
adds rights as a security layer on top, closer to Capsicum (FreeBSD) than
Fuchsia.

## Prior art

- Fuchsia handles and rights: `fuchsia.dev/fuchsia-src/concepts/kernel/handles`
- Capsicum (FreeBSD capability model): `man4.freebsd.org/capsicum`

## Unresolved questions

- The syscall numbers above predate the frozen ABI: today 10 is `PIPE` and 11
  is `DUP` (one-argument POSIX `dup`) in `kernel/src/systemcalls/mod.rs`,
  frozen by `kernel/src/vdso/abi_verify.rs`. New numbers would be needed.
