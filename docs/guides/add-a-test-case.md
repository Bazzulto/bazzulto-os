# Add a test case

The regression suite is the `CASES` list in [`tests/run_qemu.py`](../../tests/run_qemu.py).
Each entry is a tuple:

```python
# (name, command, expected exit status, substrings expected on stdout, options)
("sh: pipeline", "echo one two three | wc -w", 0, ["3"], ()),
```

- **name**: `area: what`. The prefix lets you run a group with `CASE_PREFIX=area:`.
- **command**: one shell line, typed into `sh` as is.
- **expected exit status**: the status `sh` reports for the command.
- **substrings**: each must appear in a `[stdout]` line of the serial log.
- **options**: a tuple, usually empty.

## Options

| Option | Effect |
|---|---|
| `"yes"`, `"no"`, `"always"` | Answers the Binary Permission Model prompt. Any program outside `/system/bin` triggers the prompt, so it needs one of these. |
| `"interrupt"` | Presses Ctrl-C while the command runs. |
| `"suspend"` | Presses Ctrl-Z. |
| `"end-of-file"` | Presses Ctrl-D. |
| `"keys:..."` | Types keys while the command runs; `<name>` is a QEMU key name (`<ret>`, `<ctrl-s>`). |
| `"known-failure"` | Reports the case without failing the run. |

The full list is the comment above `CASES`.

## Assert on what a later command reads back

The serial mirror also shows output that was redirected to a file.
So a case like `echo data > f` would "find" `data` even if the file stayed empty.
Read the result back instead:

```python
("sh: redirect", "echo data > /home/user/t.txt; wc -c < /home/user/t.txt", 0, ["5"], ()),
```

## Add a C test program

1. Write `tests/libc/test_<name>.c` (static) or `tests/dynlink/test_<name>.c` (dynamically linked). The `Makefile` builds every `.c` file in those folders.
2. Add `tests/libc/test_<name>:/data/test/test_<name> \` to `DISK_FILES` in the `Makefile`, so it lands on `disk.img`.
3. Add a case that runs `/data/test/test_<name>` with the `"yes"` option, because `/data/test` is outside `/system/bin`.

Then run `CASE_PREFIX=libc: make test`.
