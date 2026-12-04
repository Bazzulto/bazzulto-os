# PCIe enumeration

The code that finds every PCI Express function the firmware described and reads what firmware left in its configuration space: identity, class, Base Address Registers (BARs), bridge bus numbers and the capability list.
It does not assign addresses or drive anything: the drivers that use the functions (virtio-pci since P6, then NVMe, AHCI and xHCI) start from the list this folder keeps. It also gives a driver message-signalled interrupts (MSI and MSI-X, phase P5): see [MSI and MSI-X](#msi-and-msi-x) below and the walkthrough [what happens when a PCIe device raises a message-signalled interrupt](../../../../docs/explanation/walkthroughs/message-signalled-interrupt.md).

Where the configuration space is comes from the firmware, never from the kernel: ACPI's MCFG table ([`../../firmware/acpi/mcfg.rs`](../../firmware/acpi/mcfg.rs)) or a devicetree `pci-host-ecam-generic` node ([`../../firmware/devicetree/machine.rs`](../../firmware/devicetree/machine.rs)), both reduced to the same `EcamWindow` in [`../../firmware/description.rs`](../../firmware/description.rs).
`platform::init` hands the windows to `init` here; the HAL door for later drivers is [`../../hal/pcie.rs`](../../hal/pcie.rs).

Background: [ARCHITECTURE.md](../../../../ARCHITECTURE.md), [the Arm platform baseline](../../../../docs/specs/arm-platform-baseline.md) section 8, [ADR 0011](../../../../docs/decisions/0011-generic-arm-platform-baseline.md), [release 1.1](../../../../docs/releases/1.1.md) phase P4, and the fixtures in [`tests/firmware/`](../../../../tests/firmware/README.md).
Sources: PCI Express Base Specification (section numbers as recalled from revision 5.0; the cited layouts are the ones every revision keeps), PCI Firmware Specification 3.3 §4.1.2 (MCFG), Linux binding `pci/host-generic-pci.yaml`, Arm BSA DEN0094 (RPCI_IN_01 to 03), Arm BBR DEN0044 §6.3.5 and §7.3.1.9.

## Start reading here

1. `config.rs` header comment: the configuration header layout and the walk (`enumerate`) as a flowchart.
2. `config.rs` `size_bars`: how a BAR is sized and why firmware's assignment survives it.
3. `config.rs` `enumerate`: buses, devices, multi-function and ARI.
4. `mod.rs` `init`: the windows are walked, each function is logged, one with an unassigned BAR is refused.

## MSI and MSI-X

A driver asks `hal::pcie::enable_interrupts(device, &[(handler, argument); n])` and gets `n` vectors without knowing the interrupt controller. `interrupt.rs` `enable` does four things in order: find the function's MSI-X capability (preferred) or MSI capability, ask the firmware where its message goes (`hal::platform::msi_route`: ACPI IORT or devicetree `msi-map`), ask the interrupt controller for vectors (`arch::arm64::gic::msi::allocate`: a GICv3 ITS or a GICv2m frame), register the handlers and enable the vectors, then program the function (`msi.rs`). Why MSI replaces INTx, the ITS tables and how a DeviceID and an EventID become an LPI are in the walkthrough linked above.

1. `interrupt.rs` header comment: the sequence from driver to function.
2. `msi.rs` header comment: the two capability layouts as tables, and the enable order (function masked while the table is written, bus mastering on).
3. `selftest.rs`: the proof. An `edu` device (QEMU's test device: a register write makes it send its MSI) proves MSI; a modern virtio-rng, driven through the smallest possible virtio-pci transport, proves MSI-X including the table in a BAR. The kernel logs `[msi] self-test: MSI vector of edu <addr> fired (INTID n via ITS|GICv2m)` and the MSI-X line, and `make test` and `make test-matrix` assert them on GICv3 + ITS, GICv3 + GICv2m and GICv2 + GICv2m, from the devicetree and from ACPI. Why these two devices: they are the simplest QEMU devices that can raise each kind of vector without a full driver (edu has no queue and no DMA; virtio-rng needs one queue and one buffer); the real virtio-pci driver ([`../virtio/README.md`](../virtio/README.md), P6) does not replace the self-test's own minimal transport, which still drives the virtio-rng so that the proof stays independent of the driver.

Every refusal prints `[msi] <ssss:bb:dd.f>: <reason>: device refused`: no capability, no controller named by the firmware, no vectors left, a doorbell above 4 GiB for a 32-bit MSI address.

Contracts:

- **No INTx.** A function with neither capability gets no interrupts.
- **The function does the writing**, so Bus Master Enable must be on: `msi::prepare_function` sets it (and Memory Space Enable, and Interrupt Disable) writing only the Command half of the dword, because the Status half is write-1-to-clear.
- **Handlers before enable, enable before the function.** `interrupt::enable` registers each handler, enables each vector at the controller and only then writes the message into the function, so the first interrupt finds its handler.
- **Multi-message MSI needs consecutive, aligned vectors**: the function picks vector `i` by changing the low bits of the data. The allocators hand out a power-of-two block aligned to its size (a v2m run, or consecutive EventIDs from 0 with data 0).
- **Vectors are never given back** and a function is enabled once: there is no hot-unplug.
- **BARs are mapped at enumeration.** `init` maps every memory BAR of a usable function Device-nGnRE at the HHDM address of its CPU address (`Device::bar_virtual_address`), translating through the host bridge window (`translate_bar`); the MSI-X table is reached that way.
- **MSI-X masking is per vector in the table; MSI masks only with Per-Vector Masking** (`DeviceInterrupts::set_masked` says so).
- **virtio-pci uses this door.** `drivers/virtio/pci.rs` takes the functions from `hal::pcie::devices`, reads their registers from the BARs mapped here (`Device::bar_virtual_address`) and asks `enable_interrupts` for one vector; it needs MSI-X, so a function with only MSI is refused there. See [the walkthrough](../../../../docs/explanation/walkthroughs/virtio-pci-device.md).
- **DMA addresses** (the virtio queues) are CPU physical addresses: no IOMMU is programmed ("Not in 1.1").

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
| `msi.rs` | Pure (`core` only, host-tested): the MSI and MSI-X capability layouts, `prepare_function`, `Msi::enable`, `Msix::enable`, masking. |
| `interrupt.rs` | `enable`: route, vectors, handlers, programming; `DeviceInterrupts`. |
| `selftest.rs` | The edu (MSI) and virtio-rng (MSI-X) self-tests behind the `[msi] self-test:` lines. |
| `mod.rs` | The kernel side: `Ecam` (volatile access through the HHDM), the list of usable `Device`s, the boot log, `init`. |

## Who calls it, and what it calls

- Called by: `platform::init` (`init`, after the virtio devices, before IRQs are unmasked; `run_selftests` after they are unmasked); later drivers through `hal::pcie::devices` and `hal::pcie::enable_interrupts`.
- Calls: the `firmware::description` values only; `drivers::uart` for the log.
- Host tests: `userspace/libraries/bsl/bsl-tests/tests/pcie.rs` runs `enumerate` on a fake configuration space (BAR sizing, restores, unassigned and out-of-window BARs, bridges, multi-function, ARI, capability loops); the MSI and MSI-X cases of the same file run `msi.rs` on it; `tests/its.rs` checks the ITS command encodings; `tests/acpi.rs` and `tests/devicetree.rs` read the IORT, the ITS and MSI frames, `msi-map`, and the MCFG and the `pci-host-ecam-generic` nodes of the fixtures.

## Limitations

- Limitation: PCIe extended capabilities are read only to find ARI; the classic list is what is logged. MSI-X (P5) and virtio-pci (P6) need only the classic list.
- Limitation: expansion ROM BARs and the bridge memory windows are not read.
- Limitation: a header type 2 (CardBus) function is listed without BARs; Arm machines have none.
- Limitation: `pci-host-cam-generic` (256 bytes per function) and controllers with their own layout (Raspberry Pi 4's `brcm,bcm2711-pcie`) are not read: such a machine has no PCIe here.
- Limitation: under ACPI the host bridge windows are AML, so a BAR value is taken as a CPU address; under a devicetree `ranges` translate it (`Device::bar_cpu_address`).
- Limitation: vectors are never released and an ITS keeps one collection (the boot PE): there is no hot-unplug and one CPU runs in 1.1. The ITS device table is flat, sized for the largest DeviceID of the enumerated functions; a two-level (indirect) table is not used, so an ITS that offers only indirect tables is refused.
- Limitation: an ITS or redistributor that does not snoop its tables (Inner Shareable refused) is refused: cache maintenance is not implemented.
