# RFC 0005: Extensible Inode Metadata

- Status: draft
- Start date: unknown
- Tracking issue: none

Note: written for the earlier C kernel; paths cited are historical.

## Summary

Give every inode a list of key-value extended attributes as a first-class
feature, with `getxattr`, `setxattr` and `removexattr` syscalls.

Original priority: Medium. Implement alongside or after
[typed inodes](0004-typed-inodes.md).

## Motivation

Ext2/ext4 inodes have a fixed set of fields. Adding new metadata (content
type, encryption flag, thumbnail hash) requires either changing the on-disk
format and migrating all data, or using the `xattr` mechanism which was
designed as an afterthought.

Bazzulto inodes support **extended attributes** as a first-class feature, not
an add-on.

## Guide-level explanation

### Example attributes

```
inode 1042  (foto.jpg)
├── [builtin]  size = 2457600, permissions = rw-r--r--
├── [extended] "content_type"   = "image/jpeg"
├── [extended] "thumbnail_hash" = "sha256:abc123..."
└── [extended] "encrypted"      = "false"
```

## Reference-level explanation

Area (historical): `kernel/filesystem/`.

Each inode carries a list of key-value pairs alongside its builtin fields:

```c
typedef struct {
    char     key[64];
    uint8_t *value;
    size_t   value_length;
} inode_attribute_t;

typedef struct {
    // ... builtin fields (see Typed Inodes) ...
    inode_attribute_t *extended_attributes;
    size_t             extended_attribute_count;
} inode_t;
```

### Syscalls

```c
/// Read an extended attribute by key.
/// Returns value length, or -1 if not found.
int64_t getxattr(int fd, const char *key, void *buf, size_t buf_len);

/// Set or replace an extended attribute.
/// Returns 0 on success, -1 on error.
int setxattr(int fd, const char *key, const void *value, size_t value_length);

/// Remove an extended attribute.
int removexattr(int fd, const char *key);
```

## Drawbacks

Not written yet.

## Rationale and alternatives

Not written yet.

## Prior art

- macOS Extended Attributes: `man getxattr`
- Linux xattr: `man attr`

## Unresolved questions

Not written yet.
