# 0011: Target the Arm generic platform standards (BSA, BBR, SystemReady), discover everything at run time

- Status: accepted
- Date: 2026-12-01
- Deciders: project owner

## Context and problem statement

Up to 1.0, Bazzulto ran on one machine, QEMU `virt`, and the kernel knew it:
addresses, interrupt numbers, the timer, the UART clock and the number of disks
were constants. The goal of 1.1 is to run on real hardware. The first plan for
that took one machine, VirtualBox on Apple Silicon, as both the design target
and the exit test. That only swaps QEMU assumptions for VirtualBox
assumptions.

What should Bazzulto design against, so that "real hardware" means any
conforming ARM machine and not one more specific box?

## Decision drivers

- The rule set by the owner: no code may hardcode a resolution or assume any
  hardware it did not discover at run time (CLAUDE.md, "No hardcoded
  hardware").
- One kernel image for every machine.
- A design that can be checked against a written source, as the rest of the
  kernel is checked against the ARM ARM, the GIC spec and POSIX.
- Machines Bazzulto cannot test in CI must still be covered by evidence.

## Considered options

- Design against one machine at a time (QEMU, then VirtualBox, then the next).
- Design against the Arm generic platform standards and validate on several
  machines.
- Support board after board through compile-time platform modules (ADR 0009
  steps 3 and 4).

## Decision outcome

Chosen option: "design against the Arm generic platform standards and validate
on several machines", because the standards are exactly the written definition
of "a generic ARM machine" and every conforming machine then works without
code of its own.

The standards:

| Standard | Defines | What Bazzulto takes from it |
|---|---|---|
| Arm BSA (Base System Architecture, DEN0094) | The hardware a generic system must have | Generic Timer, GICv2 or GICv3 (with or without ITS), a PL011-compatible Generic UART or a 16550, PCIe with ECAM, memory and interrupt rules |
| Arm BBR (Base Boot Requirements, DEN0044) | What firmware hands the OS | UEFI, plus ACPI (the SBBR recipe, servers and PCs) or a devicetree (the EBBR recipe, embedded boards) |
| Arm SystemReady (SR, ES, IR) | Certification bundling BSA and BBR | The list of real machines that are "generic ARM": servers (Ampere, AWS Graviton), workstations, the Raspberry Pi 4/5 with UEFI firmware, VMs that follow the recipes |

Rules that follow:

1. Bazzulto keeps a normative baseline, `docs/specs/arm-platform-baseline.md`,
   that says what it requires (a feature the standards make mandatory) and
   what it never assumes (anything the standards leave optional or
   implementation-defined: GIC version, ITS, UART type, PSCI conduit,
   storage controller, core count, memory layout, screen). A machine outside
   the baseline is refused with a clear message, never guessed at.
2. Every value comes from the firmware description (ACPI first, devicetree
   when there is no ACPI) or from the device itself.
3. No machine is a design target. QEMU, VirtualBox, UTM, Parallels, a
   SystemReady server and a Raspberry Pi with UEFI are validation targets:
   their ACPI and devicetree dumps are kept as test fixtures, and host tests
   run the parsers on all of them.
4. A fix found on one machine is accepted only if it follows the standards;
   a machine-specific workaround needs its own ADR naming the deviation and
   the standard it breaks.

### Consequences

- Good: any conforming machine works with no code of its own; reviews can cite
  the standard; tests cover many machines through their table dumps.
- Good: ADR 0009's per-board compile-time modules are no longer needed.
- Bad: reading two more Arm specifications, and parsing ACPI as well as
  devicetrees.
- Bad: non-conforming hardware (most cheap boards without UEFI) is out until a
  separate decision adds it.

### Confirmation

- [`docs/specs/arm-platform-baseline.md`](../specs/arm-platform-baseline.md)
  exists and every hardware driver cites the baseline row it implements.
- The fixture dumps live in [`tests/firmware/`](../../tests/firmware/README.md)
  with their provenance.
- The hardcoded-value check in `make test` (bz-cu2) passes.
- Host parser tests run on the fixture dumps of at least three different
  machines.
- The 1.1 exit: Bazzulto boots on QEMU with ACPI and PCIe-only devices, and on
  at least one machine from another vendor (a VM or real hardware).

## Pros and cons of the options

### Design against one machine at a time

- Good: quick to start; the machine at hand gives immediate feedback.
- Bad: every machine adds its own assumptions; there is no source to check a
  driver against; the next machine repeats the work.

### Arm generic platform standards, validated on several machines

- Good: one target with a written definition; conforming machines come free.
- Bad: more reading up front; firmware tables must be parsed.

### Compile-time board modules (ADR 0009 steps 3 and 4)

- Good: each board is simple and explicit.
- Bad: one image per board; the kernel keeps knowing which board it is on,
  which the owner's rule forbids.

## More information

- Supersedes the per-board steps of [0009](0009-hardware-abstraction-layer.md);
  its HAL routing (steps 1, 2 and 5) stands.
- Roadmap: P1 "Full HAL and real hardware" in
  [docs/releases/roadmap.md](../releases/roadmap.md); epic bz-i35.
