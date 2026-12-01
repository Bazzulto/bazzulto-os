# Technical debt

Note: this folder supersedes [`docs/DEBT.md`](../DEBT.md) (Spanish), `docs/debts/` and `docs/tech-debt/`.
`docs/DEBT.md` stays only until the work in progress that edits it lands; it will then be removed.
Every item below was checked against the working tree on 2026-11-28.

Start with the [index](#index) and open the file of the area you are working on.
Issue ids are [beads](../../AGENTS.md) issues: run `bd show <id>`.

## What counts as debt

Technical debt is a shortcut, a limitation or a known defect in something that **exists** in the code:

- a workaround or a hard-coded value;
- a missing edge case, or a case that silently does the wrong thing;
- a `ponytail:` or `shortcut:` comment in the source;
- a known bug in a feature that is implemented.

A feature that has not been built yet is **not** debt.
"There is no network stack" is not debt: it belongs in the [roadmap](../releases/roadmap.md) or in an [RFC](../rfcs/README.md).
A missing option of a tool that exists (`sed` without `b`) is debt, because the tool claims the job and does part of it.

When a debt item is fixed, delete it from these files. Do not mark it "done": the history is in git.

## How to add an item

1. Find the area file in the index. Add a new file only when no area fits.
2. Write the item in this shape, and keep it short:

```markdown
### <Short title>

- Where: `<file>` `<symbol>`.
- Limitation: <what is wrong or missing, one or two sentences>.
- Impact: <who notices, and how>.
- Fix: <the proper fix, not the next workaround>.
- Issue: bz-xxx (or "none yet").
```

3. Point at symbols, not line numbers (see [the writing rules](../../.claude/skills/bazzulto-docs/SKILL.md)).
4. If you leave a `ponytail:` comment in the code, add the matching item here in the same change.
5. Open a beads issue for anything that needs work before a release, and put its id in the item.
6. Update the item count in the index below.

## Index

| Area | Items | File |
|---|---|---|
| Kernel memory and user-memory access | 10 | [kernel-memory.md](kernel-memory.md) |
| Kernel scheduler, signals, threads and IPC waits | 23 | [kernel-scheduler-signals.md](kernel-scheduler-signals.md) |
| Kernel platform, portability and SMP assumptions | 4 | [kernel-platform.md](kernel-platform.md) |
| Filesystems (VFS, Btrfs, other filesystems) | 21 | [filesystems.md](filesystems.md) |
| Drivers, TTY and display | 4 | [drivers-tty-display.md](drivers-tty-display.md) |
| Security and the Binary Permission Model | 8 | [security-permissions.md](security-permissions.md) |
| Shell (`sh`) | 8 | [shell.md](shell.md) |
| Coreutils and the editor (`edit`) | 12 | [coreutils.md](coreutils.md) |
| BSL and musl | 8 | [bsl-libc.md](bsl-libc.md) |
| Init and services (`bzinit`) | 3 | [init-services.md](init-services.md) |
| Build, release image and tests | 2 | [build-tests.md](build-tests.md) |

Total: 106 items.
