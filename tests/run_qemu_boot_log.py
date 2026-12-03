#!/usr/bin/env python3
"""Boot Bazzulto in QEMU without a display and check the serial log.

Usage: run_qemu_boot_log.py <pattern>... -- <qemu command line...>

Waits for each regular expression, in order, in the serial log, then for
two more seconds, and fails on a kernel panic, an exception, an unexpected
interrupt or a pattern that does not appear. `make test-matrix` uses it for
the configurations that cannot reach a shell, such as QEMU `virt` under
ACPI (release 1.1 phase P3): there the kernel discovers the machine from
the ACPI tables, brings up the GIC, timer, console and PSCI, then refuses
to go on because QEMU describes its virtio-mmio disks only in AML.
"""
import sys
import time

from run_qemu import BOOT_TIMEOUT, Guest

FAILURE_MARKERS = ("KERNEL PANIC", "--- EXCEPTION:", "IRQ: unexpected INTID")


def main():
    if "--" not in sys.argv:
        sys.exit(__doc__)
    separator = sys.argv.index("--")
    patterns, qemu_command = sys.argv[1:separator], sys.argv[separator + 1:]
    guest = Guest(qemu_command)
    try:
        for pattern in patterns:
            match = guest.wait_for(pattern, BOOT_TIMEOUT, stdout_only=False)
            if not match:
                print(f"FAIL boot log: no {pattern!r}\n" + guest.log()[-3000:])
                return 1
            # The next pattern must come after this one.
            guest.offset += match.end()
            print(f"PASS boot log: {pattern}")
        # The timer keeps interrupting after the last line: give a broken
        # interrupt path time to show itself.
        time.sleep(2)
        log = guest.log()
        failures = [marker for marker in FAILURE_MARKERS if marker in log]
        if failures:
            print(f"FAIL boot log: {failures}\n" + log[-3000:])
            return 1
    finally:
        guest.stop()
    print(f"\nOK: serial log: {guest.serial_path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
