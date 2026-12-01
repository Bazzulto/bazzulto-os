#!/usr/bin/env python3
"""Check that kernel code outside the platform layer hardcodes no board.

The rule (CLAUDE.md "No code may hardcode...", release 1.1 phase P1): the
kernel reaches hardware only through `kernel/src/hal/`, and the facts of one
machine (addresses, interrupt numbers) live only in `kernel/src/platform/`
until P2 replaces them with values read from the firmware. Three checks run
over every `.rs`, `.S` and `.s` file under `kernel/src/`, comments included:

1. `qemu_virt` (the board module's name) outside `platform/` and `hal/`.
2. A hex literal equal to a QEMU `virt` device address outside `platform/`.
3. A constant or variable whose name contains INTID or IRQ, set to nothing
   but a number literal below 1020, outside `platform/`. INTIDs 1020-1023 are the GIC's
   special values (IHI 0069 §2.2.1), the same on every machine.

A hit is accepted only if `tools/hardware_boundary_allowlist.txt` lists its
file and literal. The list only shrinks: an entry that no longer matches any
line is an error too, so fixed debt must be deleted from it.

Run from the repository root: `python3 tools/check_hardware_boundary.py`.
`make test` runs it first. Exit status 0 when clean, 1 otherwise.
"""

import pathlib
import re
import sys

KERNEL_SOURCE = pathlib.Path("kernel/src")
PLATFORM_DIRECTORY = KERNEL_SOURCE / "platform"
HAL_DIRECTORY = KERNEL_SOURCE / "hal"
ALLOWLIST_PATH = pathlib.Path("tools/hardware_boundary_allowlist.txt")
SOURCE_SUFFIXES = {".rs", ".S", ".s"}

# Device addresses of QEMU `virt`, read from the devicetrees in
# tests/firmware/qemu-virt/dtb/ (`reg` of each node). Two bases are left
# out on purpose: RAM at 0x40000000 (it is also 1 GiB, a common size) and
# the 32-bit PCIe window at 0x10000000 (it is also SA_RESTART and other
# flag values); neither is used by the kernel today.
QEMU_VIRT_DEVICE_ADDRESSES = {
    0x0800_0000: "GIC distributor (intc@8000000)",
    0x0801_0000: "GICv2 CPU interface (intc@8000000, second reg)",
    0x0802_0000: "GICv2m frame (v2m@8020000)",
    0x0808_0000: "GICv3 ITS (its@8080000)",
    0x080A_0000: "GICv3 redistributors (intc@8000000, second reg)",
    0x0900_0000: "PL011 UART (pl011@9000000)",
    0x0901_0000: "PL031 RTC (pl031@9010000)",
    0x0902_0000: "fw_cfg (fw-cfg@9020000)",
    0x0903_0000: "PL061 GPIO (pl061@9030000)",
    0x0A00_0000: "virtio-mmio window (virtio_mmio@a000000)",
    0x0C00_0000: "platform bus (platform-bus@c000000)",
    0x3EFF_0000: "PCIe I/O window (pcie@10000000 ranges)",
    0x40_1000_0000: "PCIe ECAM (pcie@10000000 reg)",
    0x80_0000_0000: "PCIe 64-bit window (pcie@10000000 ranges)",
}

FIRST_SPECIAL_INTID = 1020

HEX_LITERAL = re.compile(r"\b0[xX]([0-9a-fA-F_]+)\b")
INTID_ASSIGNMENT = re.compile(
    r"\b(?:const|static|let)\s+(?:mut\s+)?(\w*(?:INTID|IRQ)\w*)\s*(?::[^=;]+)?=\s*"
    r"(0[xX][0-9a-fA-F_]+|[0-9][0-9_]*)\s*;",
    re.IGNORECASE,
)
BOARD_MODULE = re.compile(r"\bqemu_virt\b")


def parse_integer(literal):
    literal = literal.replace("_", "")
    return int(literal, 16) if literal.lower().startswith("0x") else int(literal)


def findings_in_line(line, inside_platform, inside_hal):
    """Return (literal, reason) pairs for one source line."""
    findings = []
    if inside_platform:
        return findings
    if not inside_hal and BOARD_MODULE.search(line):
        findings.append(("qemu_virt", "names the board module; go through hal::"))
    for match in HEX_LITERAL.finditer(line):
        value = int(match.group(1).replace("_", ""), 16)
        if value in QEMU_VIRT_DEVICE_ADDRESSES:
            findings.append((match.group(0), "QEMU virt address: " + QEMU_VIRT_DEVICE_ADDRESSES[value]))
    for match in INTID_ASSIGNMENT.finditer(line):
        if parse_integer(match.group(2)) < FIRST_SPECIAL_INTID:
            findings.append((match.group(2), "interrupt number literal in " + match.group(1)))
    return findings


def self_test():
    """The rules on known lines, so a broken regex cannot pass silently."""
    assert findings_in_line("crate::platform::qemu_virt::timer::current_tick()", False, False)
    assert not findings_in_line("crate::platform::qemu_virt::timer::current_tick()", False, True)
    assert not findings_in_line("DtbInfo::qemu_virt_defaults()", False, False)
    assert findings_in_line("UART_BASE = (hhdm + 0x0900_0000) as usize;", False, False)
    assert findings_in_line("let base: u64 = 0x0A000000;", False, False)
    assert not findings_in_line("let base: u64 = 0x0A000000;", True, False)
    assert not findings_in_line("const FLAG: u32 = 0x10000000;", False, False)
    assert findings_in_line("pub const INTID_UART: u32 = 33;", False, False)
    assert findings_in_line("const irq_virtio_mmio_base: u32 = 0x30;", False, False)
    assert not findings_in_line("pub const INTID_SPURIOUS: u32 = 1023;", False, False)
    assert not findings_in_line("let intid = gic::acknowledge();", False, False)
    assert not findings_in_line("let intid = 32 + i;", False, False)


def load_allowlist():
    """Entries are `<path> <literal> <reason...>`; `#` starts a comment."""
    entries = {}
    for number, raw in enumerate(ALLOWLIST_PATH.read_text().splitlines(), 1):
        line = raw.split("#", 1)[0].strip()
        if not line:
            continue
        fields = line.split(None, 2)
        if len(fields) < 3:
            sys.exit(f"{ALLOWLIST_PATH}:{number}: expected '<path> <literal> <reason>'")
        entries[(fields[0], fields[1])] = number
    return entries


def main():
    self_test()
    allowlist = load_allowlist()
    used_entries = set()
    violations = []
    for path in sorted(KERNEL_SOURCE.rglob("*")):
        if path.suffix not in SOURCE_SUFFIXES or not path.is_file():
            continue
        inside_platform = PLATFORM_DIRECTORY in path.parents
        inside_hal = HAL_DIRECTORY in path.parents
        for number, line in enumerate(path.read_text(errors="replace").splitlines(), 1):
            for literal, reason in findings_in_line(line, inside_platform, inside_hal):
                key = (path.as_posix(), literal)
                if key in allowlist:
                    used_entries.add(key)
                else:
                    violations.append(f"{path}:{number}: {literal}: {reason}")
    for key, number in sorted(allowlist.items(), key=lambda item: item[1]):
        if key not in used_entries:
            violations.append(f"{ALLOWLIST_PATH}:{number}: stale entry {key[0]} {key[1]}: remove it")
    for violation in violations:
        print(violation)
    if violations:
        print(f"hardware boundary: {len(violations)} problem(s); see tools/check_hardware_boundary.py")
        return 1
    print("hardware boundary: ok")
    return 0


if __name__ == "__main__":
    sys.exit(main())
