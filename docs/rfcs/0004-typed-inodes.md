# RFC 0004: Typed Inodes

- Status: implemented
- Start date: unknown
- Tracking issue: none

Note: written for the earlier C kernel; paths cited are historical.

Implemented differently: `Inode::inode_type()` returns `InodeType` (RegularFile,
Directory, CharDevice, Fifo, Symlink) in `kernel/src/fs/inode.rs`, but
`InodeStat.mode` still carries POSIX type bits and there are no network,
process or block-device types.

## Summary

Store the inode type as an explicit, strongly-typed field separate from the
permission bits.

Original priority: Medium. Implement when the VFS layer is built.

## Motivation

In Unix (ext2/ext4), the type of a filesystem node (regular file, directory,
symlink, device, socket) is encoded in the upper bits of the `mode` field, a
historical accident. The type is mixed with permission bits in a single
`uint16_t`, requiring bitmask extraction to read (`S_ISDIR(mode)`,
`S_ISLNK(mode)`, etc.).

Bazzulto defines inode type as an explicit, strongly-typed field separate from
permissions.

## Guide-level explanation

- `inode.type` is always readable without bitmask arithmetic.
- Adding a new type does not change the permissions field or break existing
  permission checks.
- `INODE_TYPE_NETWORK_ENDPOINT` and `INODE_TYPE_PROCESS` are first-class
  types, not hacks bolted onto regular files.
- The `void *private_data` field lets each filesystem store what it needs
  without changing the shared inode struct.

## Reference-level explanation

Area (historical): `include/bazzulto/virtual_file_system.h`, `kernel/filesystem/`.

```c
typedef enum {
    INODE_TYPE_FILE,              // Regular file
    INODE_TYPE_DIRECTORY,         // Directory
    INODE_TYPE_SYMLINK,           // Symbolic link
    INODE_TYPE_PIPE,              // Anonymous pipe
    INODE_TYPE_NAMED_PIPE,        // Named pipe (//pipe: scheme)
    INODE_TYPE_DEVICE_BLOCK,      // Block device (disk, usb)
    INODE_TYPE_DEVICE_CHAR,       // Character device (uart, keyboard)
    INODE_TYPE_NETWORK_ENDPOINT,  // Socket as a first-class inode
    INODE_TYPE_PROCESS,           // //proc:PID, process as a filesystem node
} inode_type_t;

typedef struct {
    uint32_t       inode_number;
    inode_type_t   type;          // explicit, not encoded in permissions
    uint16_t       permissions;   // rwxrwxrwx only, no type bits
    uint16_t       owner_uid;
    uint32_t       size_bytes;
    uint32_t       time_created;
    uint32_t       time_modified;
    uint32_t       time_accessed;
    uint16_t       hard_link_count;
    void          *private_data;  // filesystem-specific (block list, symlink target, etc.)
} inode_t;
```

The `//pipe:` scheme is defined in
[RFC 0003](0003-vfs-explicit-scheme-paths.md).

## Drawbacks

Not written yet.

## Rationale and alternatives

Not written yet.

## Prior art

Unix `mode` type bits (`S_ISDIR`, `S_ISLNK`) in ext2/ext4, described under
Motivation.

## Unresolved questions

Not written yet.
