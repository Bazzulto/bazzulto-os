# What happens when a PCIe device raises a message-signalled interrupt

A PCIe function has something to tell the CPU: a disk finished a request, a key was pressed.
It does not raise a wire. It writes a few bytes to an address, and a few microseconds later a kernel handler runs.
This page follows that write from the device to the handler on the two interrupt controllers Bazzulto supports for it, and shows how the kernel set everything up first.

Start reading at `kernel/src/drivers/pcie/interrupt.rs` `enable`: it is the one function a driver calls, and it ties together the three parts below (firmware route, controller vectors, device capability).
The proof that it works is `kernel/src/drivers/pcie/selftest.rs`.

## Why MSI replaces the wired INTx lines

Conventional PCI gave each slot four shared lines, INTA to INTD.
Four problems follow, and message-signalled interrupts (MSI and MSI-X) remove each:

| Wired INTx | MSI / MSI-X |
|---|---|
| The kernel must know the board's wiring: which slot's INTA is which controller input, swizzled at every bridge. That is a devicetree `interrupt-map` or AML `_PRT`. | There is no wire. The device is told an address and a value; nothing about the board matters. |
| Lines are shared: a handler must ask every device on the line whether it was the one. | A vector belongs to one function (and one purpose): a handler knows who fired. |
| One line per function. | One function can have many vectors (up to 32 for MSI, 2048 for MSI-X), for example one per queue. |
| A level interrupt must be cleared at the device before the CPU can finish, and the write that clears it may be posted behind the data it announces. | The message is an ordered memory write that follows the data it announces (PCIe ordering rules), so the data is visible when the handler runs. |

Bazzulto therefore uses no INTx at all ([release 1.1](../../releases/1.1.md), "Not in 1.1").
A function with neither capability is refused with `[msi] <function>: function has neither MSI nor MSI-X ...: device refused`.

## The whole path

```mermaid
sequenceDiagram
    participant D as PCIe function
    participant RC as host bridge
    participant C as interrupt controller (ITS or v2m frame)
    participant R as GIC redistributor / distributor
    participant CPU as CPU interface (ICC_IAR1_EL1 or GICC_IAR)
    participant H as hal::irq::dispatch and the driver handler
    D->>RC: memory write: address A, data V (tagged with the requester ID)
    RC->>C: the write reaches A
    C->>R: ITS: (DeviceID, EventID V) -> LPI p ; v2m: SPI V pending
    R->>CPU: signal IRQ to the PE
    CPU->>H: IRQ exception, acknowledge returns INTID
    H->>H: handler table[INTID](argument), then end of interrupt
```

## Step 0: the firmware says where the write must go

Where: `kernel/src/firmware/acpi/iort.rs` `Iort::its_route`, `kernel/src/firmware/devicetree/machine.rs` `host_msi_route`; both reached through `hal::platform::msi_route`.
What happens: the host bridge puts the function's **requester ID** (`bus << 8 | device << 3 | function`) on every transaction it forwards.
An ITS does not know requester IDs; it knows **DeviceIDs**, numbers the platform assigns. The firmware gives the mapping.

- **ACPI** gives it in the IO Remapping Table (IORT, Arm DEN0049). A *root complex* node has ID mappings `(input base, number of IDs, output base, output reference)`; the output reference points at the next node, which is either an ITS group (end of the walk: the output ID is the DeviceID and the group names the ITS by the `GIC ITS ID` of a MADT structure) or an SMMU that maps the ID once more. `its_route` follows that chain. QEMU's table maps requester IDs `0..0xFFFF` to DeviceIDs `0..0xFFFF` unchanged (fixture `tests/firmware/qemu-virt/acpi-edk2/IORT.gicv3-its`).
- **Devicetree** gives it in the host bridge's `msi-map = <rid-base &controller msi-base length>`: a requester ID in `rid-base .. rid-base + length` becomes `msi-base + (rid - rid-base)`. Without `msi-map`, `msi-parent` names one controller and the DeviceID is the requester ID.

The answer is an `MsiRoute`: `Its { registers, device_id }` or `Frame { registers }`. A GICv2m frame needs no DeviceID.
If the firmware names no controller for the function, it gets no interrupts and the log says so. Nothing is guessed.

## Step 1: the controller hands out vectors

Where: `kernel/src/arch/arm64/gic/msi.rs` `allocate`.
What happens: the caller asks for `n` vectors and receives a `VectorBlock`: the **address** the function must write, the **data** of vector 0 (vector `i` writes `data + i`) and the **INTID** of vector 0 (vector `i` arrives as `intid + i`).

### On a GICv2m frame

Where: `kernel/src/arch/arm64/gic/v2m.rs`.
A v2m frame is a 4 KiB page whose register `MSI_SETSPI_NS` (offset 0x40) turns a write of `n` into "SPI `n` is pending", as if its wire had been raised. The frame owns a range of SPIs (`MSI_TYPER`, or the firmware states it).
So the address is `frame + 0x40`, the data is the SPI's INTID, and the interrupt arrives like any wired SPI, edge-triggered. There are no tables and no DeviceID.

```mermaid
sequenceDiagram
    participant D as PCIe function
    participant F as v2m frame MSI_SETSPI_NS
    participant G as GIC distributor
    participant CPU as CPU interface
    D->>F: write data = SPI 80 to frame + 0x40
    F->>G: SPI 80 pending (edge)
    G->>CPU: signal (SPI 80 enabled, routed to this PE)
    CPU-->>CPU: GICC_IAR / ICC_IAR1_EL1 returns 80
```

### On a GICv3 ITS

Where: `kernel/src/arch/arm64/gic/its.rs`.
The ITS (Interrupt Translation Service) is a table-driven translator. A device writes an **EventID** (the data) to `GITS_TRANSLATER`; the ITS combines it with the **DeviceID** of the writer and looks in memory tables that software built with commands:

| Table | Indexed by | Holds | Built by |
|---|---|---|---|
| Device table | DeviceID | where that device's ITT is, and how many EventID bits it has | command `MAPD` |
| ITT (one per device) | EventID | the LPI number and the collection | command `MAPTI` |
| Collection table | collection ID (ICID) | which redistributor gets the interrupt | command `MAPC` |
| LPI configuration table (the redistributor's) | LPI number minus 8192 | enabled bit and priority, one byte | written by the kernel, then command `INV` |

Software never writes the ITS tables directly. It writes 32-byte commands into the **command queue** (`GITS_CBASER`, `GITS_CWRITER`, `GITS_CREADR`) and waits for the ITS to consume them (`Its::submit`).

**How DeviceID and EventID become an LPI.** `msi::allocate` for device `d` with `n` vectors picks LPIs `L .. L + n` (LPI INTIDs start at 8192) and calls `Its::map_device(d, n, L)`, which sends `MAPD d` (an ITT sized for `n` events) and, for each event `e`, `MAPTI d e (L + e) collection 0`.
When the function writes `e` to `GITS_TRANSLATER`, the ITS reads `device_table[d]`, finds the ITT, reads `ITT[e]`, gets LPI `L + e` and collection 0, reads `collection_table[0]`, and sets the pending bit of LPI `L + e` in that redistributor's pending table. The redistributor checks the configuration byte (enabled? priority?) and signals the CPU interface.

```mermaid
sequenceDiagram
    participant D as PCIe function (DeviceID d)
    participant T as GITS_TRANSLATER
    participant DT as device table[d]
    participant ITT as ITT of d [e]
    participant CT as collection table[0]
    participant R as redistributor
    D->>T: write EventID e
    T->>DT: which ITT?
    DT-->>T: ITT address
    T->>ITT: entry e
    ITT-->>T: LPI p = L + e, collection 0
    T->>CT: entry 0
    CT-->>T: this PE's redistributor
    T->>R: LPI p pending
    R->>R: configuration byte of p: enabled, priority
    R-->>R: signal the CPU interface, INTID p
```

Setting this up at boot, in order (`Its::new`): stop the ITS and wait for it to be quiescent; give each `GITS_BASER` table (devices, collections) memory (page size negotiated: the ITS reads back the one it accepted), long enough for the largest DeviceID any enumerated function uses; give the command queue a page; enable; send `MAPC` for collection 0 (the boot PE's redistributor, by address or processor number as `GITS_TYPER.PTA` says), `INVALL` and `SYNC`.
Before that `GicV3::enable_lpis` gave the redistributor its two LPI tables (`GICR_PROPBASER`, `GICR_PENDBASER`) and turned LPIs on (`GICR_CTLR.EnableLPIs`).
Enabling an LPI means writing its configuration byte and sending `INV` so the ITS re-reads it (`msi::enable`).

## Step 2: the handler is registered, then the vector is enabled

Where: `kernel/src/hal/irq.rs` `set_handler`, `kernel/src/arch/arm64/gic/msi.rs` `enable`.
What happens: `interrupt::enable` registers the driver's handler for `intid + i` (a small second table holds the LPIs, indexed by `INTID - 8192`) before the vector is enabled in the controller, and enables the controller before it tells the function.
Why: the first interrupt must find its handler, and the function must not fire into a disabled vector.

## Step 3: the function is told the address and the data

Where: `kernel/src/drivers/pcie/msi.rs` `Msix::enable`, `Msi::enable`.
What happens, MSI-X: the table is memory in one of the function's BARs (16 bytes per vector: address low, address high, data, vector control). The kernel sets MSI-X Enable and Function Mask together, writes each entry masked, unmasks it, and clears Function Mask last.
MSI: the message address and data go into the capability itself; Multiple Message Enable says how many vectors (a power of two); the function picks vector `i` by putting `i` in the low bits of the data it writes, which is why the controller hands out consecutive, aligned vectors.
Both need **Bus Master Enable**: the message is a memory write the function itself issues. `prepare_function` also turns the function's own INTx off.

## Step 4: the device writes, the CPU takes the interrupt

Where: `kernel/src/hal/irq.rs` `dispatch`.
What happens: the IRQ exception calls `dispatch`, which acknowledges at the CPU interface (it returns the INTID: a number in 32 to 1019 for a v2m SPI, 8192 and up for an ITS LPI), calls the handler found for it, and signals end of interrupt.

## Seeing it work

`kernel/src/drivers/pcie/selftest.rs` raises one MSI (QEMU's `edu` test device: a register write makes it send its message) and one MSI-X vector (a virtio-rng request completing) at boot and logs:

```text
[msi] ITS at 0x8080000: tables for DeviceIDs below 0x4101, LPIs 8192-8447
[msi] self-test: MSI vector of edu 0000:04:00.0 fired (INTID 8192 via ITS)
[msi] self-test: MSI-X vector of virtio-rng 0000:01:00.0 fired (INTID 8193 via ITS)
```

On a v2m machine the same lines end `(INTID 80 via GICv2m)`: SPIs 80 and up are the frame's range QEMU gives.

## Where to go next

- [`kernel/src/drivers/pcie/README.md`](../../../kernel/src/drivers/pcie/README.md): the PCIe module, its contracts and the MSI files.
- [`kernel/src/arch/README.md`](../../../kernel/src/arch/README.md) (GIC) and the header comments of `gicv3.rs`, `its.rs`, `its_command.rs`, `v2m.rs` and `msi.rs` in `kernel/src/arch/arm64/gic/`.
- [Arm platform baseline](../../specs/arm-platform-baseline.md) section 8 and the MSI section: what is required and what is refused.
- [Boot to shell](boot-to-shell.md): where `platform::init` runs.
- Sources: GIC Architecture Specification IHI 0069 (ITS, LPIs; section numbers are not cited here because they were not verified), IHI 0048B (GICv2m), PCI Express Base Specification §7.7.1 and §7.7.2, Arm IORT DEN0049, Linux devicetree binding for `msi-map`.
