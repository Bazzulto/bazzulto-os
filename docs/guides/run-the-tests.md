# Run the tests

A change is done when `make test` passes.

```bash
make test
```

`make test` does two things, in this order:

1. Runs the host unit tests: `cargo test` on the `sh-tests`, `coreutils-tests` and `bsl-tests` crates.
2. Boots QEMU headless and runs the regression suite, [`tests/run_qemu.py`](../../tests/run_qemu.py).

`run_qemu.py` waits for the shell prompt, types each command through the QEMU monitor (`sendkey`) and reads the serial log.
The kernel mirrors every write to fd 1 and fd 2 to the serial port as `[stdout] ...` and `[stderr] ...` lines (`sys_write` in [`kernel/src/systemcalls/io.rs`](../../kernel/src/systemcalls/io.rs)).
A case passes when the command's exit status and the expected substrings match.

## Run part of the suite

| Goal | Command |
|---|---|
| Only the cases whose name starts with a prefix | `CASE_PREFIX=coreutils: make test` |
| Only the BSL tests (host unit tests plus `bsl:` cases) | `make test-bsl` |
| The whole suite, booted from the ISO | `make test-iso` |
| One host test crate | `cargo test --manifest-path userspace/Cargo.toml -p sh-tests` |

Run the `cargo test` command from the repository root, not from `userspace/`: the cargo configuration in `userspace/` forces the bare-metal target.

## When a case fails

The runner prints the case name and the error.
`kernel panic` in the error means the kernel crashed; decode `ESR_EL1` first and match `ELR_EL1` with `addr2line` before changing code (see [`CLAUDE.md`](../../CLAUDE.md), "Standards for low-level code").

## Next

- [Add a test case](add-a-test-case.md)
