# Devicetree reader

How the kernel learns the machine when the firmware describes it with a devicetree (the Arm EBBR recipe, EBBR §2.4).
Limine passes the flattened devicetree blob (DTB) it got from UEFI (Limine PROTOCOL.md "Device Tree Blob Feature"); this folder reads it and answers the questions booting needs: how many CPUs, which interrupt controller and where, which interrupts the Generic Timer raises, which UART is the console, how to call PSCI, whether there is a PL031 clock, and where the virtio-mmio devices are.
The answers are the values in [`../description.rs`](../description.rs), which the [ACPI reader](../acpi/README.md) produces too, so nothing after discovery knows which of the two described the machine.
It does not program any device: `kernel/src/platform/` takes the answers and brings the hardware up, and `docs/specs/arm-platform-baseline.md` says which answers are required and how a machine without them is refused.

Nothing here allocates, because the kernel needs the device addresses before its heap exists (it must map the registers first), and nothing here uses more than `core`, so the same files are compiled and tested on the host.

Background: [ARCHITECTURE.md](../../../../ARCHITECTURE.md), [the Arm platform baseline](../../../../docs/specs/arm-platform-baseline.md) sections 1 and 13, [ADR 0011](../../../../docs/decisions/0011-generic-arm-platform-baseline.md), and the fixtures in [`tests/firmware/`](../../../../tests/firmware/README.md).
Sources: the Devicetree Specification v0.4 (DTSpec) and the Linux devicetree bindings it and EBBR defer to (`Documentation/devicetree/bindings/`, Linux v7.3).

## Start reading here

1. `fdt.rs` header comment: the blob layout, and `Fdt::new`, which checks the whole blob once so nothing later can read outside it.
2. `fdt.rs` `Node`: a node is a position in the structure block; `properties`, `children`, `parent`, `find_node`, `find_phandle`.
3. `machine.rs` `describe`: every fact the kernel boots from, each with the node or property it comes from.
4. `machine.rs` `translate` and `resolve`: the two generic steps every device needs, `ranges` address translation and interrupt routing through `interrupt-parent` and `interrupt-map`.

## What is read, and from where

| Fact | Node or property | Standard |
|---|---|---|
| CPU count, boot CPU listed | `/cpus/*` with `device_type = "cpu"`, `reg` = MPIDR affinity | DTSpec §3.7, §3.8; binding `arm/cpus.yaml` |
| Interrupt controller | node with `interrupt-controller` and `arm,gic-v3`, `arm,gic-400` or `arm,cortex-a15-gic`; `reg` | bindings `interrupt-controller/arm,gic-v3.yaml`, `arm,gic.yaml` |
| GICv3 redistributors | `reg` entries 1 to `#redistributor-regions`, optional `redistributor-stride` | binding `arm,gic-v3.yaml` |
| Timer interrupts | `arm,armv8-timer` `interrupts`, by `interrupt-names` `virt` / `hyp-phys` or positions 2 / 3 | binding `timer/arm,arch_timer.yaml` |
| Console UART | `/chosen` `stdout-path` (a path or an alias, `:options` ignored); `arm,pl011`, `arm,sbsa-uart`, `ns16550a`, `ns16550` with `reg-shift`, `reg-io-width` | EBBR Table 2.7; DTSpec §3.6; bindings `serial/pl011.yaml`, `serial/arm,sbsa-uart.yaml`, `serial/8250.yaml` |
| PSCI conduit | `arm,psci-0.2` or `arm,psci-1.0` node, `method` = `hvc` or `smc` | binding `arm/psci.yaml` |
| Real-time clock | enabled `arm,pl031` | binding `rtc/arm,pl031.yaml` |
| MSI controllers | enabled `arm,gic-v3-its` nodes (`reg` is the 128 KiB control and translation frames) and `arm,gic-v2m-frame` nodes (`reg`, optional `arm,msi-base-spi` and `arm,msi-num-spis`) | bindings `arm,gic-v3.yaml`, `arm,gic.yaml` |
| MSI route of a PCIe function | host bridge `msi-map` (`<rid-base &controller msi-base length>`, with `msi-map-mask`) or else `msi-parent`; the DeviceID is `msi-base + (requester ID - rid-base)`, or the requester ID with `msi-parent` | Linux `msi-map` binding (file name not verified) |
| Block and input devices | enabled `virtio,mmio` nodes, `reg` and `interrupts` | binding `virtio/mmio.yaml` |
| PCIe ECAM windows | enabled `pci-host-ecam-generic` nodes: `reg` (the ECAM region, starting at the first bus), `bus-range` (default 0-255), `linux,pci-domain` (the segment, else the node's index) | binding `pci/host-generic-pci.yaml`; PCIe Base §7.2.2 |
| PCIe host bridge windows | the same node's `ranges`: three-cell PCI addresses (space in `phys.hi` bits 25:24) to the parent's CPU addresses | PCI bus binding §2.2.1; DTSpec §2.3.8 |
| Device enabled | `status` absent, `"okay"` or `"ok"` | DTSpec §2.3.4 |
| Register address | `reg` with the parent's `#address-cells` / `#size-cells` (default 2 / 1), translated by every ancestor's `ranges` | DTSpec §2.3.5, §2.3.6, §2.3.8 |
| Interrupt | `interrupts-extended`, or `interrupts` read with the interrupt parent's `#interrupt-cells`; nexus `interrupt-map` / `interrupt-map-mask`; GIC cells `<type number flags>` | DTSpec §2.4; binding `arm,gic.yaml` |

`memory@` nodes are never read: Limine removes them, and RAM comes from the Limine memory map (baseline §1 rule 4).
`/chosen` is read only for `stdout-path`; Limine warns that the rest of `/chosen` may be stale.

## Who calls it, and what it calls

- Called by: `kernel/src/platform/mod.rs` (`discover`, which runs `Fdt::from_address` and `describe` before `memory_init`, and the bring-up that reads the description), and the host tests in `userspace/libraries/bsl/bsl-tests/tests/devicetree.rs`.
- Calls: nothing outside `core`.

## Contracts

- **Check once, then trust.** `Fdt::new` walks the whole structure block: tokens in range, properties before children, balanced nodes at most `MAX_DEPTH` deep, a single root, a final `FDT_END`. Every other function relies on it.
- **No allocation, no limit on counts.** Lists (redistributor regions, virtio nodes) are iterators over the blob, so a machine may have any number of them.
- **Interrupts must reach the GIC.** An interrupt whose routing ends anywhere else (another controller, a missing `interrupt-map` entry) is `None`; the caller decides whether that is a refusal (the timer) or a polled device (the UART).
- **Polarity is read, not used.** The GIC programs only edge or level (`Trigger`); level-low and level-high both become `Level`.

## Files

| File | Role |
|---|---|
| `mod.rs` | Module list. |
| `fdt.rs` | The blob: header checks (`FdtError`), `Node`, properties, paths, aliases, phandles, parents. |
| `machine.rs` | `describe` and `MachineDescription`: CPUs, GIC, timer, console, PSCI, RTC, virtio-mmio, PCIe ECAM windows and host bridge ranges (`ecam_windows`, `pci_ranges`); `translate`, `regions`, `interrupt`. Re-exports the shared values of `../description.rs` (`Region`, `Interrupt`, `Trigger`, `TimerInterrupts`, `UartKind`, `ConsoleUart`, `PsciConduit`, `EcamWindow`, `PciRange`, `PciSpace`). |

## Limitations

- Limitation: `interrupt-map` child unit addresses of more than eight cells together with the specifier are not matched (no fixture or binding uses more than four).
- Limitation: `translate` and `regions` handle cell counts up to 2; a node whose `ranges` use PCI's three-cell child addresses is read by `pci_ranges` (the PCIe host bridge reader) and by no other code, so a device below a PCI host in the tree is not found. No device Bazzulto uses sits there (PCIe functions come from enumeration, `drivers/pcie`).
