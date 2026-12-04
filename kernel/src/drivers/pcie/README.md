# PCIe enumeration

The code that finds every PCI Express function the firmware described and reads what firmware left in its configuration space: identity, class, Base Address Registers (BARs), bridge bus numbers and the capability list.
It does not assign addresses, enable a device, route an interrupt or drive anything: MSI and MSI-X (phase P5) and the drivers that use the functions (virtio-pci in P6, then NVMe, AHCI and xHCI) start from the list this folder keeps.

Where the configuration space is comes from the firmware, never from the kernel: ACPI's MCFG table ([`../../firmware/acpi/mcfg.rs`](../../firmware/acpi/mcfg.rs)) or a devicetree `pci-host-ecam-generic` node ([`../../firmware/devicetree/machine.rs`](../../firmware/devicetree/machine.rs)), both reduced to the same `EcamWindow` in [`../../firmware/description.rs`](../../firmware/description.rs).
`platform::init` hands the windows to `init` here; the HAL door for later drivers is [`../../hal/pcie.rs`](../../hal/pcie.rs).

Background: [ARCHITECTURE.md](../../../../ARCHITECTURE.md), [the Arm platform baseline](../../../../docs/specs/arm-platform-baseline.md) section 8, [ADR 0011](../../../../docs/decisions/0011-generic-arm-platform-baseline.md), [release 1.1](../../../../docs/releases/1.1.md) phase P4, and the fixtures in [`tests/firmware/`](../../../../tests/firmware/README.md).
Sources: PCI Express Base Specification (section numbers as recalled from revision 5.0; the cited layouts are the ones every revision keeps), PCI Firmware Specification 3.3 §4.1.2 (MCFG), Linux binding `pci/host-generic-pci.yaml`, Arm BSA DEN0094 (RPCI_IN_01 to 03), Arm BBR DEN0044 §6.3.5 and §7.3.1.9.

## Start reading here

1. `config.rs` header comment: the configuration header layout and the walk (`enumerate`) as a flowchart.
2. `config.rs` `size_bars`: how a BAR is sized and why firmware's assignment survives it.
3. `config.rs` `enumerate`: buses, devices, multi-function and ARI.
4. `mod.rs` `init`: the windows are walked, each function is logged, one with an unassigned BAR is refused.

## What the boot log shows

```text
PCIe: segment 0 buses 0-255, ECAM <base>+<size>
  0000:00:00.0 1b36:0008 class 060000 (host bridge) rev 00 cmd 0x0000
  0000:01:00.0 1af4:1044 class 00ff00 (other device) rev 01 cmd 0x0006
    BAR1 mem32 0x<address>+0x1000
    BAR4 mem64 0x<address>+0x4000 prefetchable
    capabilities: 0x11@0xdc 0x09@0xc8 ...
[pcie] 0000:03:01.0: BAR 0 not assigned by firmware: device skipped (BBR DEN0044 §6.3.5)
PCIe: 9 function(s) usable
```

Addresses are `segment:bus:device.function` (`lspci -D`); `cmd` is the Command register as firmware left it (bit 0 I/O decode, bit 1 memory decode); a capability is `id@offset`.
The tests in `tests/run_qemu.py` (`pcie_enumeration_case`, devicetree boot) and the `make test-matrix` ACPI boot-log cases (`PCIE_LOG_PATTERNS` in the `Makefile`) assert these lines for the devices `QEMU_PCIE` gives the machine.

## How the walk goes

```mermaid
sequenceDiagram
    participant P as platform::init
    participant I as pcie::init
    participant E as config::enumerate
    participant X as Ecam (volatile dword reads)
    P->>I: EcamWindow list, host bridge ranges
    loop each window, bus, device
        E->>X: Vendor ID of function 0
        X-->>E: 0xFFFF (nothing) or the header
        E->>X: header, then per BAR: Command off, write all ones, read, restore
        E->>E: place each BAR (assigned, unassigned, inside the windows)
        E-->>I: Function
    end
    I->>I: log it; keep it, or log the refusal
```

## Contracts

- **Every bus of every window is read**, not only those behind bridges, because MCFG does not say which buses are root buses and a machine may have several in one window (QEMU's `pxb-pcie`). The price is one read per device number per bus; the assumption is that a read of an absent function returns all ones (PCIe Base §2.3.1: Unsupported Request completions read as `0xFFFFFFFF` at the Root Complex). A controller that raises an SError instead is not supported yet.
- **Configuration accesses are 32-bit and aligned.** Some host bridges mishandle narrower ones (`Ecam::read32`, `write32`).
- **BARs are sized with decode off and restored.** While a BAR holds all ones the device must not decode it, so `size_bars` clears Command bits 0 and 1 first, and writes every register back. Boot is single-threaded; nothing else can touch the device meanwhile.
- **Size is the lowest set bit** of the address bits read back after writing all ones (PCIe Base §7.5.1.2.1), so a 64-bit BAR whose device implements fewer than 64 address bits is sized correctly.
- **No BAR allocation.** A BAR a device implements but firmware left at 0 is `Bar::Unassigned`; one outside every host bridge window (devicetree `ranges`) is `Bar::OutsideWindows`. The function is logged, refused and left out of `devices()`. Under ACPI the windows are AML (decision D4), so only the zero check applies and a BAR value is taken as a CPU address (baseline §8 limitation).
- **Decode is not required.** Firmware turns memory and I/O decode on only for devices it used. A device with a valid BAR and decode off is kept and `cmd` shows it; the driver that uses the device enables decode itself (this relaxes the sentence in baseline §8 that said such a device is skipped).
- **ECAM windows are mapped Device-nGnRE** by `memory_init`, as 2 MiB blocks where aligned (`PAGE_FLAGS_KERNEL_DEVICE_BLOCK`): an ECAM window is 1 MiB per bus, 256 MiB for a full segment, which as 4 KiB pages would be 65536 entries. BARs are not mapped here; the driver of a function maps its own (baseline §4: BARs are Device-nGnRE).
- **`Function` is a snapshot.** It records what was read at boot; `Device::ecam` and `config_address` let a later driver read or write live registers.

## Files

| File | Role |
|---|---|
| `config.rs` | Pure (`core` only, host-tested): `ConfigSpace` trait, `Function`, `Bar`, `Capability` walk, BAR sizing and placement, ARI, `enumerate`. |
| `mod.rs` | The kernel side: `Ecam` (volatile access through the HHDM), the list of usable `Device`s, the boot log, `init`. |

## Who calls it, and what it calls

- Called by: `platform::init` (`init`, after the virtio devices, before IRQs are unmasked); later drivers through `hal::pcie::devices`.
- Calls: the `firmware::description` values only; `drivers::uart` for the log.
- Host tests: `userspace/libraries/bsl/bsl-tests/tests/pcie.rs` runs `enumerate` on a fake configuration space (BAR sizing, restores, unassigned and out-of-window BARs, bridges, multi-function, ARI, capability loops); `tests/acpi.rs` and `tests/devicetree.rs` read the MCFG and the `pci-host-ecam-generic` nodes of the fixtures.

## Limitations

- Limitation: PCIe extended capabilities are read only to find ARI; the classic list is what is logged. MSI-X (P5) and virtio-pci (P6) need only the classic list.
- Limitation: expansion ROM BARs and the bridge memory windows are not read.
- Limitation: a header type 2 (CardBus) function is listed without BARs; Arm machines have none.
- Limitation: `pci-host-cam-generic` (256 bytes per function) and controllers with their own layout (Raspberry Pi 4's `brcm,bcm2711-pcie`) are not read: such a machine has no PCIe here.
- Limitation: devicetree `ranges` are checked but not yet used to translate BARs to CPU addresses; P6 maps BARs through `PciRange::cpu_address` once it needs it.
