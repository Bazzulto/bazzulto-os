# Debt: coreutils and the editor (`edit`)

Each command is one file in `userspace/programs/coreutils/src/bin/`; shared code (regular expressions, `find` globs, the ustar format) is in `userspace/programs/coreutils/src/`. The editor is `userspace/programs/edit/src/main.rs`.
Terminal limits that these tools inherit (`stty`, raw-mode keys) are in [drivers-tty-display.md](drivers-tty-display.md); file-time limits that affect `find -newer/-mtime/-mmin` are in [filesystems.md](filesystems.md).
What counts as debt, and how to add an item: [README](README.md).

## Coreutils

### `sed` lacks branches and several commands

- Where: `userspace/programs/coreutils/src/bin/sed.rs`.
- Limitation: no labels or branches (`:`, `b`, `t`), and no `c`, `l`, `=`, `r` or `w`.
- Impact: common multi-line `sed` scripts fail.
- Fix: add the missing commands from POSIX.1-2017 `sed`.
- Issue: none yet.

### The regex matcher is leftmost-first, not leftmost-longest

- Where: `userspace/programs/coreutils/src/regex.rs` (backtracking VM used by `grep` and `sed`).
- Limitation: it takes the first alternative and the longest repetition at each step, like Perl, not the longest overall match that POSIX requires. Back-references can take exponential time.
- Impact: `grep -o` and `sed s///` can match a different span than other systems; a crafted pattern can hang.
- Fix: a POSIX leftmost-longest engine (a Thompson/Pike VM with longest-match tracking), keeping backtracking only for back-references with a step limit.
- Issue: none yet (moving the engine to the BSL: bz-p3k).

### `tar` format limits

- Where: `userspace/programs/coreutils/src/bin/tar.rs`, `userspace/programs/coreutils/src/ustar.rs`.
- Limitation: writes only ustar, so names over 255 bytes, symlink targets over 100 bytes and files of 8 GiB or more are not archived. Reads pax (`x`; `g` ignored) but skips GNU `L`/`K` headers. Hard links (type `1`) are skipped on extract. Restores mode and mtime, not owner. Tested against bsdtar only, not GNU tar.
- Impact: archives from or for other systems lose members silently.
- Fix: write pax extended headers when needed; read GNU long names; create hard links on extract; restore owner when run as root.
- Issue: none yet.

### `xargs -I` does not interpret quotes

- Where: `userspace/programs/coreutils/src/bin/xargs.rs` (the `-I` path bypasses `split_quoted`).
- Limitation: with `-I`, each input line is taken literally.
- Impact: quoted input behaves differently with and without `-I`.
- Fix: apply the same quote handling, as POSIX.1-2017 `xargs` specifies.
- Issue: none yet.

### `cp -r` detects copying into itself by text

- Where: `userspace/programs/coreutils/src/bin/cp.rs` (`destination.starts_with(&source_prefix)`).
- Limitation: the check compares path strings, so `cp -r a ./a/b` is not detected.
- Impact: endless recursion until the disk fills.
- Fix: compare `(st_dev, st_ino)` of the source with each destination ancestor.
- Issue: none yet.

### `diff` gives up on minimality past 1000 edits

- Where: `userspace/programs/coreutils/src/bin/diff.rs` `shortest_edit_script` (`ponytail:` comment, `MAXIMUM_EDITS`).
- Limitation: the trace takes O(D²) memory, so beyond 1000 edits the result is "delete everything, insert everything": correct, not minimal.
- Impact: large diffs are unreadable.
- Fix: the linear-space refinement of Myers' algorithm.
- Issue: none yet.

### `less` limitations

- Where: `userspace/programs/coreutils/src/bin/less.rs`.
- Limitation: several files are shown concatenated (no `:n`/`:p`); matches are not highlighted; no backward search with `?`; text that fits on one screen is copied without waiting (like `less -F`); Ctrl-C is ignored.
- Impact: differs from what users expect of `less`.
- Fix: per-file buffers, `?` search, highlighting with reverse video.
- Issue: none yet.

### Missing options in `nl`, `seq` and `du`

- Where: `userspace/programs/coreutils/src/bin/nl.rs`, `seq.rs`, `du.rs`.
- Limitation: `nl` does not recognise logical page sections (`\:`); `seq` has no `-f`; `du` has no `-x`, `-H`/`-L` or `-c`.
- Impact: scripts that use these options fail.
- Fix: add them.
- Issue: none yet.

## Editor (`edit`)

### The editor works byte by byte

- Where: `userspace/programs/edit/src/main.rs`.
- Limitation: cursor movement and columns count bytes, not characters.
- Impact: with multi-byte UTF-8 text the cursor and the screen drift apart.
- Fix: move and measure by UTF-8 sequence (and by display width).
- Issue: none yet.

### Saving replaces a symlink and changes the owner

- Where: `userspace/programs/edit/src/main.rs` `save` (writes a temporary file and renames it over the path).
- Limitation: saving over a symlink replaces the link with a regular file, and the saved file belongs to whoever edits it.
- Impact: shared or linked configuration files change shape and owner.
- Fix: resolve the link first and save to its target; copy mode and owner to the temporary file before the rename.
- Issue: none yet.

### The editor always adds a final newline

- Where: `userspace/programs/edit/src/main.rs` (save path).
- Limitation: a file without a trailing newline gains one on save.
- Impact: byte-exact files (fixtures, some data formats) change.
- Fix: remember whether the file ended with a newline and keep it.
- Issue: none yet.
