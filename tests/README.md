# Regression tests

This folder holds the QEMU regression suite and the guest programs it runs.
`run_qemu.py` boots Bazzulto headless, types shell commands into the guest as if a person pressed the keys, and checks the exit status and output of each command.
The C programs in `libc/` and `dynlink/` and the Rust programs in `bsl/` are copied onto the root disk at `/data/test` and run by that suite.
This folder does not hold the host unit tests: those live next to the code they test (`userspace/programs/sh-tests`, `userspace/programs/coreutils-tests`, `userspace/libraries/bsl/bsl-tests`).

New to the project? Read [ARCHITECTURE.md](../ARCHITECTURE.md) first, and [the boot walkthrough](../docs/explanation/walkthroughs/boot-to-shell.md) to see what the suite waits for before the first case.
Terms such as BPM and vDSO are in [the glossary](../docs/glossary.md).

## Start reading here
1. `run_qemu.py` `CASES`: the list of test cases. Each case is one shell command line and what it must produce. Adding a test almost always means adding one tuple here.
2. `run_qemu.py` `run_case`: how one case is typed, how prompts and control keys are answered, and how the result is judged.
3. `run_qemu.py` `Guest`: starts QEMU, types through the QEMU monitor (`Guest.press`, `Guest.type`) and reads the serial log (`Guest.new_output`).
4. `kernel/src/systemcalls/io.rs` `sys_write`: the kernel side of the trick. Every write to file descriptor 1 or 2 is also copied to the serial port as a `[stdout] ` or `[stderr] ` line. Without it the script could not see what the guest printed.

## How one case runs

```mermaid
sequenceDiagram
    participant Script as run_qemu.py run_case
    participant Monitor as QEMU monitor (sendkey)
    participant Shell as sh in the guest
    participant Kernel as kernel sys_write
    participant Log as serial.log
    Script->>Monitor: type "command; echo E-N-D $?"
    Monitor->>Shell: key presses
    Shell->>Kernel: write(1, ...) / write(2, ...)
    Kernel->>Log: "[stdout] ..." / "[stderr] ..."
    Script->>Log: Guest.wait_for("E-N-D (\d+)")
    Script->>Script: compare status and [stdout] text
```

`make test` first runs the hardware boundary check (`tools/check_hardware_boundary.py`, see [`tools/README.md`](../tools/README.md)), then the host unit tests with `cargo test` (`-p sh-tests -p coreutils-tests -p bsl-tests`; `bsl-tests` includes `tests/devicetree.rs` and `tests/acpi.rs`, the kernel's devicetree and ACPI readers run on every DTB and ACPI table in [`firmware/`](firmware/README.md) and on broken copies of the ACPI tables), then starts `run_qemu.py` with the QEMU command line from the `Makefile`, and last runs the boot subset on the rest of the QEMU matrix (below).

## The QEMU configuration matrix

The full suite runs on the reference configuration: QEMU `virt` booted through ACPI, a Cortex-A72, one CPU, GICv2 with a GICv2m frame, and PCIe-only devices: a `virtio-keyboard-pci` and three `virtio-blk-pci` (the root disk, the home disk, the ESP) on the root bus, next to the PCIe test devices of phases P4 and P5. QEMU describes its virtio-mmio devices to ACPI only in AML, which Bazzulto does not read, so they exist only on the devicetree path (`QEMU_MACHINE_OPTIONS=virt,acpi=off`, and `QEMU_BUS=mmio` for the virtio-mmio devices). `make test-matrix` (run by `make test`) then boots the other configurations and runs only the cases whose name starts with `boot:` (`CASE_PREFIX=boot:`): the shell prompt, typing on the virtio keyboard, a file written and read back, Ctrl-C, a clock set from the firmware, bzdisplayd never restarted (without a framebuffer it exits 69 and stays `failed`), a PSCI reboot and a PSCI power-off. `boot: power off` ends the machine, so it is always the last case.

| Target | `-machine` / `-cpu` / `-smp` | What it exercises |
|---|---|---|
| `make test-matrix-el2` | `virt,virtualization=on` / `cortex-a76` | kernel entered at EL2 with VHE, EL2 physical timer, PSCI over SMC |
| `make test-matrix-smp4` | default / default / `4` | four CPUs listed, three left powered off |
| `make test-matrix-gicv3` | `virt,gic-version=3` | GICv3 with an ITS: redistributors from the MADT, MSI through the ITS |
| `make test-matrix-gicv3-v2m` | `virt,gic-version=3,msi=gicv2m` | GICv3 with a GICv2m frame instead of the ITS |
| `make test-matrix-noncoherent` | default, booted from `build/esp-noncoherent` (kernel command line `dma=noncoherent`) | every virtio device given DMA cache maintenance (`hal::dma`) as if the firmware had not said it is coherent |
| `make test-matrix-dt-mmio` | `virt,acpi=off`, `QEMU_BUS=mmio` | the devicetree path with legacy virtio-mmio disks and keyboard |
| `make test-matrix-dt-gicv3` | `virt,acpi=off,gic-version=3` | the PCIe devices through a devicetree host bridge, MSI through the ITS by `msi-map` |
| `make test-matrix-dt-gicv3-v2m` | `virt,acpi=off,gic-version=3,msi=gicv2m` | the same, MSI through the GICv2m frame |
| `make test-matrix-el2-gicv3-smp4` | all three | the combination |
| `make test-matrix-uart-only` | default, without `-device ramfb` (`QEMU_SCREEN=`) | no framebuffer: the kernel and the shell use the PL011 only |
| `make test-matrix-nodisk-gicv2` | `virt` (ACPI), no data disk | boot log: ACPI discovery, GICv2 + v2m frame, SPCR PL011, PSCI over HVC |
| `make test-matrix-nodisk-gicv3` | `virt,gic-version=3` (ACPI), no data disk | boot log: GICv3 with redistributors from MADT GICR structures, ITS listed |
| `make test-matrix-nodisk-gicv3-v2m` | `virt,gic-version=3,msi=gicv2m` (ACPI), no data disk | boot log: GICv3 with a GICv2m frame |
| `make test-matrix-nodisk-el2-gicv3-smp4` | `virt,virtualization=on,gic-version=3` / `cortex-a76` / `4` (ACPI), no data disk | boot log: kernel at EL2, EL2 timer from the GTDT, PSCI over SMC, four GICCs |

The `nodisk-*` configurations check the machine description and the refusal path: with no data disk (only the ESP) the kernel stops with `[storage] refused: no disk with a Btrfs volume labelled BAZZULTO on a supported controller`, and they run `run_qemu_boot_log.py` instead of the boot subset (`make test-boot-log`): it waits for the expected lines in order (the discovered machine, `GIC: GICv`, `PSCI: version`, the PCIe enumeration, `Exceptions: vectors set, IRQs unmasked`, the MSI self-test, the storage refusal), then two more seconds, and fails on a panic, an exception or an unexpected INTID.

Any configuration can also be run by hand: `make test-boot-subset QEMU_MACHINE_OPTIONS=... QEMU_CPU=... QEMU_SMP=... QEMU_SCREEN=... QEMU_BUS=pci|mmio ESP_DIR=...`, or the full suite with `make test` and the same variables. The EL2 configuration needs a CPU with FEAT_VHE: on an Armv8.0 CPU (the A72) Limine enters the kernel at EL1 even with `virtualization=on`. 
`Guest.__init__` removes the `-monitor`, `-serial` and `-display` options from that command line.
It adds its own: no display, serial output to a temporary `serial.log`, and the monitor on a local TCP port.

`main` waits up to `BOOT_TIMEOUT` seconds for `[stderr] $ `, the shell prompt (`sh` prints its prompt on stderr).
Then it runs each case in order, in the same shell session.
A case may therefore rely on files an earlier case created, for example the `sh: shared file offset` cases.

For each case, `run_case`:
1. calls `Guest.mark` so only new log text counts;
2. types the command followed by `; echo E-N-D $?` (the `MARKER`), so the exit status appears on stdout;
3. answers the permission prompt or presses keys when the options ask for it (below);
4. waits up to `COMMAND_TIMEOUT` seconds for `E-N-D <status>`;
5. fails on `KERNEL PANIC` in the log, a timeout, a different exit status, or any expected substring missing from the `[stdout]` text.

A kernel panic stops the whole run and prints the end of the serial log.

## Writing a case

A case is a tuple `(name, command, expected exit status, expected stdout substrings, options)`:

```python
("sh: pipeline", "echo one two three | wc -w", 0, ["3"], ()),
("libc: hello",  "/data/test/test_hello", 0, ["All libc tests passed."], ("yes",)),
("signal: ctrl-c sleep", "sleep 100", 130, [], ("interrupt",)),
```

The options are:

| Option | Effect |
|---|---|
| `"yes"`, `"no"`, `"always"` | Wait for `Allow execution?`, the Binary Permission Model (BPM) prompt printed by `userspace/system/permissiond`, and type that answer. Any program outside `/system/bin`, such as everything in `/data/test`, triggers it. |
| `"interrupt"` | Press Ctrl-C two seconds after the command starts. |
| `"suspend"` | Press Ctrl-Z instead. |
| `"end-of-file"` | Press Ctrl-D instead. |
| `"keys:..."` | Press a key sequence instead. `<name>` is a QEMU key name (`<ret>`, `<ctrl-s>`, `<pgdn>`); any other character is typed. Used by the `edit`, `more` and `less` cases. |
| `"known-failure"` | Report the case as `KNOWN-FAIL` without failing the run. A pass is reported with a note to remove the option. A kernel panic still fails. |

With a key option, a command may hold a second line after `\n`.
The first line is typed, the keys are pressed, and then the second line is typed with the marker (`"sleep 3\nfg"`).
Only the first key option of a case is used.

`CASE_PREFIX=bsl: python3 tests/run_qemu.py ...` runs only the cases whose name starts with the prefix.
`make test-bsl` uses this.

## Contracts

- **Assert on stdout only.** Expected substrings are searched in the `[stdout]` lines, not in `[stderr]`. Redirect with `2>&1` to check an error message (see `exec: ARG_MAX, E2BIG`).
- **The mirror shows writes, not files.** `sys_write` mirrors every write to fd 1 and 2, even when the shell has redirected that descriptor to a file. So `echo x > f` puts `x` in the log. Prove a file's contents by reading it back in a later command (`wc -c < f`, `cksum f`).
- **Long writes are not mirrored.** A single write longer than 8192 bytes does not reach the log (the limit in `sys_write`). Pipe big output through `wc` or `cksum`.
- **Many cases use `cksum`** to compare a whole output in one short string. Compute the expected value with POSIX `cksum` on the host.
- **Use your own names in `/data/temp` and `/home/user`.** The cases share one session and one disk, so a reused name collides with an earlier case. The disks are attached with `snapshot=on`, so nothing persists between runs.
- **The last case must stay last.** `kernel: stack high-water` reads `/proc/kstack` after everything else ran, so its numbers cover the whole suite.

## Guest test programs

The `Makefile` builds these and `mkfs_btrfs` copies them to `/data/test` on `disk.img` (see [tools/](../tools/README.md)).

- `libc/*.c`: statically linked against the patched musl (`userspace/libraries/libc`) with the `userspace/bsl.ld` linker script. Each prints `PASS test_<name>` and exits 0. `test_rawsvc.c` is special: it issues a raw `svc #0` outside the vDSO and expects the kernel to kill it with SIGSYS (`exception_handler_sync_el0` in `kernel/src/arch/arm64/exceptions/mod.rs`, check `svc_is_from_vdso`). Its parent dies the same way after printing `PASS`, so the case expects status 159 (128 + 31).
- `dynlink/*.c`: dynamically linked. The kernel reads the `PT_INTERP` program header and loads `/system/lib/ld-bazzulto.so.1`, which is musl's `libc.so` installed under that name. `test_dynamic.c` checks libc alone, `test_bsl_minimal.c` checks that `libbsl.so.1` loads, `test_bsl.c` calls into it, and `test_dynprocess.c` reuses `libc/test_process.c` as a dynamic binary.
- `bsl/`: one Rust program per Bazzulto Standard Library (BSL) module (`bsl_system`, `bsl_io`, `bsl_display`, `bsl_concurrency`, `bsl_diagnostics`). `bsl/src/lib.rs` provides `check` and `finish`, which print `FAIL <what>` or `PASS <program>`. It is a member of the `userspace` Cargo workspace.

## Files
| File | Role |
|---|---|
| `run_qemu.py` | The regression runner and the `CASES` list. |
| `run_qemu_boot_log.py` | Boots once and checks serial log lines in order; for configurations that stop before a shell (the `nodisk-*` ACPI configurations). |
| `libc/` | Static C programs that exercise musl on Bazzulto. |
| `dynlink/` | Dynamically linked C programs: dynamic linker, `libc.so`, `libbsl.so.1`. |
| `bsl/` | Rust programs for each BSL module, plus their shared check helpers. |

The data files under `/data/test` (`public.txt`, `root_secret.txt`, `script.sh`, `pax.tar`) come from `userspace/config/test_files/`. `mkfs_btrfs` gives them their own modes (`public.txt` and `pax.tar` 0644, `root_secret.txt` 0600, `script.sh` 0755); only ELF programs in `/data/test` are made executable (see `tools/README.md`).

## Limitations
- Every case shares one shell session. A case that leaves the shell broken makes all later cases fail. `sh: alive after tests` near the end detects this.
- Key presses use fixed sleeps (two seconds before the first key). A slow host can make interactive cases flaky.
- Only the `[stdout]` text is checked, so stderr content is untested unless a case redirects it.
- `test_rawsvc` passes, so svc pinning is in place, but issue bz-y3f ("Restrict syscalls to the vDSO page") is still open.
- The documentation check that `make test` should run (planned `tools/check_docs.py`) does not exist yet: bz-7a5.
