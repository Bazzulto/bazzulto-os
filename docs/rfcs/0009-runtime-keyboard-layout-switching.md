# RFC 0009: Runtime Keyboard Layout Switching

- Status: draft
- Start date: unknown
- Tracking issue: none

Note: written for the earlier C kernel; paths cited are historical.

## Summary

Let the user switch the keyboard layout at runtime with a `keymap <name>`
shell command that loads a `.bkm` file through a new `SYS_SET_KEYMAP` syscall,
and persist the choice across reboots.

Original priority: Medium. Implement after the VFS is functional.
Dependencies: VFS (to read `.bkm` files from `//system:/etc/keymaps/`).

## Motivation

The keyboard driver loads an embedded US QWERTY keymap at init time. There is
no way to change the layout at runtime. The `.bkm` files in
`resources/keymaps/standard/querty/` are available (us, us-intl, es, latam)
but cannot be loaded without a filesystem.

## Guide-level explanation

```bash
keymap latam       # switches to Latin American layout
keymap us-intl     # switches to US International with dead keys
```

## Reference-level explanation

Area (historical): `kernel/drivers/keyboard/keyboard.c`,
`kernel/drivers/keyboard/keymap.c`.

### Implementation plan

1. Add a syscall `SYS_SET_KEYMAP` that accepts a path to a `.bkm` file.
2. The kernel reads the file via VFS, parses it with `keymap_parse()`, and
   replaces `active_keymap`.
3. Add a shell command `keymap <name>` that calls `SYS_SET_KEYMAP` with the
   path `//system:/etc/keymaps/<name>.bkm`.
4. Store the active layout name in `//system:/etc/keyboard.conf` so it
   persists across reboots.

The keymap format was documented in `docs/wiki/Keymaps.md` (no longer in the
repository). Available layouts: `resources/keymaps/standard/querty/`.

## Drawbacks

Not written yet.

## Rationale and alternatives

Not written yet.

## Prior art

Not written yet.

## Unresolved questions

Not written yet.
