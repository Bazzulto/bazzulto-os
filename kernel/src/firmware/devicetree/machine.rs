// firmware/devicetree/machine.rs - What the devicetree says the machine is.
//
// `describe` turns a checked devicetree (`fdt.rs`) into the facts the
// kernel needs to boot: how many CPUs there are and that the boot CPU is
// one of them, which interrupt controller and where, the Generic Timer's
// interrupts, the console UART, the PSCI conduit, an optional PL031 RTC,
// and the virtio-mmio devices. Every value comes from a node or property
// named by the devicetree specification (DTSpec v0.4) or by the Linux
// devicetree bindings that EBBR and DTSpec defer to; each function cites
// the one it reads. docs/specs/arm-platform-baseline.md says which of them
// Bazzulto requires and how it refuses a machine without them.
//
// ```mermaid
// flowchart LR
//     F["Fdt (fdt.rs)"] --> D["describe()"]
//     D --> C["/cpus/cpu@*: count, boot CPU listed"]
//     D --> G["GIC node: v2 or v3, register regions"]
//     D --> T["arm,armv8-timer: virt and hyp-phys PPIs"]
//     D --> U["/chosen stdout-path: PL011 or 16550"]
//     D --> P["/psci: hvc or smc"]
//     D --> R["arm,pl031 (optional)"]
//     D --> E["pci-host-ecam-generic (optional): reg, bus-range, ranges, msi-map"]
//     D --> M["arm,gic-v3-its and arm,gic-v2m-frame (optional): MSI controllers"]
//     G --> I["interrupts: interrupt-parent, interrupt-map"]
//     U --> I
//     T --> I
// ```
//
// Two things every device lookup needs are done here once, generically:
//
// - **Address translation.** A `reg` address is in the address space of
//   the node's parent bus; each bus up to the root maps it with its
//   `ranges` (DTSpec §2.3.8). An empty `ranges` is the identity; a bus
//   without `ranges` cannot be reached from the CPU.
// - **Interrupt resolution.** A device's `interrupts` are read with its
//   interrupt parent's `#interrupt-cells`; the parent is `interrupt-parent`
//   or, without it, the devicetree parent, the first such node with
//   `#interrupt-cells` (DTSpec §2.4.1). A parent with `interrupt-map` is a
//   nexus that translates the specifier to its own parent (DTSpec §2.4.3).
//   The walk ends at the GIC, whose three cells are decoded as the Linux
//   binding `interrupt-controller/arm,gic.yaml` says.
//
// Like `fdt.rs`, this file uses only `core` so the host tests can build it.

use super::fdt::{cell, read_cells, Fdt, Node};
// The values ACPI and the devicetree both produce (`firmware/description.rs`),
// re-exported so callers of this reader find them here too.
pub use super::description::{
    ConsoleUart, EcamWindow, Interrupt, MsiFrame, MsiRoute, PciRange, PciSpace, PsciConduit, Region, TimerInterrupts,
    Trigger, UartKind,
};

/// The interrupt controller the devicetree describes.
#[derive(Clone, Copy)]
pub enum InterruptController<'a> {
    /// `arm,gic-400` or `arm,cortex-a15-gic`: `reg` is the distributor,
    /// then the CPU interface (binding `arm,gic.yaml`).
    GicV2 { distributor: Region, cpu_interface: Region },
    /// `arm,gic-v3`: `reg` is the distributor, then
    /// `#redistributor-regions` redistributor regions (binding
    /// `arm,gic-v3.yaml`).
    GicV3 { distributor: Region, redistributors: RedistributorRegions<'a> },
}

/// The redistributor regions of a GICv3 node, read on demand so there is
/// no limit on how many there are.
#[derive(Clone, Copy)]
pub struct RedistributorRegions<'a> {
    node: Node<'a>,
    count: usize,
    /// `redistributor-stride` when the node has one: the distance between
    /// two redistributors when it is not the architectural 128 KiB or
    /// 256 KiB (binding `arm,gic-v3.yaml`).
    pub stride: Option<u64>,
}

impl<'a> RedistributorRegions<'a> {
    pub fn iter(&self) -> impl Iterator<Item = Region> + 'a {
        regions(self.node).skip(1).take(self.count).filter_map(|region| region.ok())
    }
}

/// What `stdout-path` gave.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Console<'a> {
    None,
    Uart(ConsoleUart),
    /// A node the kernel has no driver for; its first `compatible`.
    Unsupported(&'a str),
}

/// Why a devicetree cannot boot the kernel. The kernel prints these with
/// the message forms of docs/specs/arm-platform-baseline.md.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Refusal {
    /// `[dt] refused: <what> missing or malformed (<citation>)`.
    Devicetree(&'static str),
    /// `[platform] refused: no GIC distributor described (BSA DEN0094 RB_GIC_01)`.
    NoGic,
    /// `[platform] refused: boot CPU MPIDR <x> is not in the firmware CPU list (BBR DEN0044 §5)`.
    BootCpuNotListed(u32),
}

/// The machine, as far as booting needs it.
#[derive(Clone, Copy)]
pub struct MachineDescription<'a> {
    pub tree: Fdt<'a>,
    /// Nodes under `/cpus` with `device_type = "cpu"` (DTSpec §3.7, §3.8).
    pub cpu_count: u32,
    pub interrupt_controller: InterruptController<'a>,
    gic_node: Node<'a>,
    pub timer: TimerInterrupts,
    pub console: Console<'a>,
    /// `None` without a `/psci` node compatible with PSCI 0.2 or later.
    pub psci: Option<PsciConduit>,
    /// An enabled `arm,pl031` RTC (binding `rtc/arm,pl031.yaml`), if any.
    pub real_time_clock: Option<Region>,
}

/// A `virtio,mmio` node (binding `virtio/mmio.yaml`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VirtioMmioNode {
    pub registers: Region,
    pub interrupt: Option<Interrupt>,
    /// The node has the empty `dma-coherent` property (DTSpec §2.3, as the
    /// baseline cites it): its DMA is cache-coherent. Absent means
    /// non-coherent (baseline section 4, decision D14). Only the node itself
    /// is looked at, not its parents.
    pub dma_coherent: bool,
}

// ---------------------------------------------------------------------------
// Cells, addresses and regions
// ---------------------------------------------------------------------------

/// `#address-cells` of `node` for its children; 2 when absent (DTSpec §2.3.5).
fn address_cells(node: Node) -> u32 {
    node.property_u32("#address-cells").unwrap_or(2)
}

/// `#size-cells` of `node` for its children; 1 when absent (DTSpec §2.3.5).
fn size_cells(node: Node) -> u32 {
    node.property_u32("#size-cells").unwrap_or(1)
}

/// Map `address`, in the address space of `bus`'s children, to a CPU
/// physical address by applying `ranges` of `bus` and of each ancestor
/// (DTSpec §2.3.8).
pub fn translate(bus: Node, address: u64) -> Option<u64> {
    let mut bus = bus;
    let mut address = address;
    loop {
        let Some(parent) = bus.parent() else { return Some(address) };
        let ranges = bus.property("ranges")?;
        if !ranges.is_empty() {
            let child_cells = address_cells(bus);
            let parent_cells = address_cells(parent);
            let length_cells = size_cells(bus);
            let entry_bytes = ((child_cells + parent_cells + length_cells) * 4) as usize;
            if entry_bytes == 0 {
                return None;
            }
            let mut mapped = None;
            for entry in ranges.chunks_exact(entry_bytes) {
                let child_base = read_cells(entry, child_cells)?;
                let parent_base = read_cells(&entry[(child_cells * 4) as usize..], parent_cells)?;
                let length = read_cells(&entry[((child_cells + parent_cells) * 4) as usize..], length_cells)?;
                if address >= child_base && address - child_base < length {
                    mapped = Some(parent_base + (address - child_base));
                    break;
                }
            }
            address = mapped?;
        }
        bus = parent;
    }
}

/// The `reg` regions of `node`, translated to CPU physical addresses
/// (DTSpec §2.3.6). An entry that cannot be read or translated is `Err`.
pub fn regions<'a>(node: Node<'a>) -> impl Iterator<Item = Result<Region, ()>> + 'a {
    let parent = node.parent();
    let (address_width, size_width) = match parent {
        Some(parent) => (address_cells(parent), size_cells(parent)),
        None => (2, 1),
    };
    let entry_bytes = ((address_width + size_width) * 4) as usize;
    let reg = node.property("reg").unwrap_or(&[]);
    let chunks = if entry_bytes == 0 { reg.chunks_exact(4).take(0) } else { reg.chunks_exact(entry_bytes).take(usize::MAX) };
    chunks.map(move |entry| {
        let address = read_cells(entry, address_width).ok_or(())?;
        let size = read_cells(&entry[(address_width * 4) as usize..], size_width).ok_or(())?;
        let base = translate(parent.ok_or(())?, address).ok_or(())?;
        Ok(Region { base, size })
    })
}

fn parent_address_cells(node: Node) -> u32 {
    node.parent().map(address_cells).unwrap_or(2)
}

fn first_region(node: Node) -> Option<Region> {
    regions(node).next()?.ok()
}

// ---------------------------------------------------------------------------
// Interrupts
// ---------------------------------------------------------------------------

/// The interrupt parent of `node`: its `interrupt-parent`, or else its
/// devicetree parent, repeated until a node with `#interrupt-cells`
/// (DTSpec §2.4.1).
fn interrupt_parent<'a>(node: Node<'a>) -> Option<Node<'a>> {
    let mut current = node;
    for _ in 0..super::fdt::MAX_DEPTH {
        let next = match current.property_u32("interrupt-parent") {
            Some(phandle) => node.tree().find_phandle(phandle)?,
            None => current.parent()?,
        };
        if next.property("#interrupt-cells").is_some() {
            return Some(next);
        }
        current = next;
    }
    None
}

/// Decode a GIC interrupt specifier: `<type number flags>`, type 0 = SPI
/// (INTID 32 + number), 1 = PPI (INTID 16 + number); flags bits [3:0] are
/// the trigger, 1 or 2 edge, 4 or 8 level (binding `arm,gic.yaml`;
/// INTID ranges GIC IHI 0048B §2.2.1, IHI 0069 §2.2.1).
fn decode_gic_specifier(specifier: &[u8]) -> Option<Interrupt> {
    let kind = cell(specifier, 0)?;
    let number = cell(specifier, 1)?;
    let flags = cell(specifier, 2)?;
    let intid = match kind {
        0 => 32 + number,
        1 => 16 + number,
        _ => return None,
    };
    let trigger = match flags & 0xF {
        1 | 2 => Trigger::Edge,
        4 | 8 => Trigger::Level,
        _ => return None,
    };
    if intid >= 1020 {
        return None;
    }
    Some(Interrupt { intid, trigger })
}

/// Follow `specifier`, sent by `device` to `controller`, through any
/// `interrupt-map` nexus to `gic`, and decode it there (DTSpec §2.4.3).
fn resolve<'a>(gic: Node<'a>, device: Node<'a>, controller: Node<'a>, specifier: &[u8]) -> Option<Interrupt> {
    let mut device = device;
    let mut controller = controller;
    let mut specifier_storage = [0u8; 64];
    let mut specifier_length = specifier.len().min(specifier_storage.len());
    specifier_storage[..specifier_length].copy_from_slice(&specifier[..specifier_length]);
    for _ in 0..super::fdt::MAX_DEPTH {
        let specifier = &specifier_storage[..specifier_length];
        if controller == gic {
            return decode_gic_specifier(specifier);
        }
        let map = controller.property("interrupt-map")?;
        let child_address_cells = controller.property_u32("#address-cells").unwrap_or(0) as usize;
        let child_interrupt_cells = controller.property_u32("#interrupt-cells")? as usize;
        let key_cells = child_address_cells + child_interrupt_cells;
        // The child unit address is the device's first `reg` address.
        let mut key = [0u32; 8];
        if key_cells > key.len() || specifier.len() != child_interrupt_cells * 4 {
            return None;
        }
        let device_reg = device.property("reg").unwrap_or(&[]);
        for index in 0..child_address_cells {
            key[index] = cell(device_reg, index).unwrap_or(0);
        }
        for index in 0..child_interrupt_cells {
            key[child_address_cells + index] = cell(specifier, index)?;
        }
        let mask = controller.property("interrupt-map-mask");
        for index in 0..key_cells {
            key[index] &= mask.and_then(|mask| cell(mask, index)).unwrap_or(u32::MAX);
        }
        // Each entry: child address, child specifier, parent phandle,
        // parent address (#address-cells of the parent, 0 if absent),
        // parent specifier (#interrupt-cells of the parent).
        let mut position = 0usize;
        let mut found = None;
        while position + key_cells < map.len() / 4 {
            let matches = (0..key_cells).all(|index| cell(map, position + index) == Some(key[index]));
            let parent = controller.tree().find_phandle(cell(map, position + key_cells)?)?;
            let parent_address_cells = parent.property_u32("#address-cells").unwrap_or(0) as usize;
            let parent_interrupt_cells = parent.property_u32("#interrupt-cells")? as usize;
            let parent_specifier_start = position + key_cells + 1 + parent_address_cells;
            let entry_end = parent_specifier_start + parent_interrupt_cells;
            if matches {
                let bytes = map.get(parent_specifier_start * 4..entry_end * 4)?;
                found = Some((parent, bytes));
                break;
            }
            position = entry_end;
        }
        let (parent, bytes) = found?;
        specifier_length = bytes.len().min(specifier_storage.len());
        specifier_storage[..specifier_length].copy_from_slice(&bytes[..specifier_length]);
        device = controller;
        controller = parent;
    }
    None
}

/// The `index`-th interrupt of `node`, from `interrupts-extended` or
/// `interrupts` (DTSpec §2.4.1), as a GIC interrupt. `None` when there is
/// none or it does not reach the GIC.
pub fn interrupt(gic: Node, node: Node, index: usize) -> Option<Interrupt> {
    if let Some(extended) = node.property("interrupts-extended") {
        let mut position = 0usize;
        let mut current = 0usize;
        while position < extended.len() / 4 {
            let controller = node.tree().find_phandle(cell(extended, position)?)?;
            let cells = controller.property_u32("#interrupt-cells")? as usize;
            let specifier = extended.get((position + 1) * 4..(position + 1 + cells) * 4)?;
            if current == index {
                return resolve(gic, node, controller, specifier);
            }
            current += 1;
            position += 1 + cells;
        }
        return None;
    }
    let interrupts = node.property("interrupts")?;
    let controller = interrupt_parent(node)?;
    let cells = controller.property_u32("#interrupt-cells")? as usize;
    let specifier = interrupts.get(index * cells * 4..(index + 1) * cells * 4)?;
    resolve(gic, node, controller, specifier)
}

/// The interrupt named `name` in `interrupt-names`, else the one at
/// `position` when the node has no names.
fn named_interrupt(gic: Node, node: Node, name: &str, position: usize) -> Option<Interrupt> {
    if node.property("interrupt-names").is_some() {
        let index = node.property_strings("interrupt-names").position(|entry| entry == name)?;
        interrupt(gic, node, index)
    } else {
        interrupt(gic, node, position)
    }
}

// ---------------------------------------------------------------------------
// PCIe host bridges
// ---------------------------------------------------------------------------

/// Linux binding `pci/host-generic-pci.yaml`: a host bridge whose
/// configuration space is ECAM. (`pci-host-cam-generic` is the older CAM
/// layout, with 256 bytes per function, and other controllers use their
/// own layouts: neither is read.)
const ECAM_HOST_COMPATIBLE: &str = "pci-host-ecam-generic";

const PCI_BUS_COUNT: u64 = 256;

/// The empty property that says a device's DMA is cache-coherent.
const DMA_COHERENT: &str = "dma-coherent";

fn ecam_hosts<'a>(tree: Fdt<'a>) -> impl Iterator<Item = Node<'a>> + 'a {
    tree.nodes().filter(|node| node.is_enabled() && node.is_compatible(ECAM_HOST_COMPATIBLE))
}

/// The ECAM window of host bridge `node`, the `index`-th in the tree.
///
/// - `reg`: the ECAM region, whose first byte is the configuration space of
///   the first bus of `bus-range` (binding `host-generic-pci.yaml`);
/// - `bus-range`: `<first last>`, default `<0 255>` (binding
///   `pci/pci-bus-common.yaml`, PCI bus binding §2.1);
/// - `linux,pci-domain`: the segment number; without it the bridges are
///   numbered in tree order (binding `pci-host-bridge.yaml`).
fn ecam_window(node: Node, index: usize) -> Result<EcamWindow, Refusal> {
    let malformed = Refusal::Devicetree("pci-host-ecam-generic reg, bus-range or linux,pci-domain missing or malformed (binding pci/host-generic-pci.yaml)");
    let (first, last) = match node.property("bus-range") {
        Some(range) => (cell(range, 0).ok_or(malformed)?, cell(range, 1).ok_or(malformed)?),
        None => (0, 255),
    };
    let segment = match node.property("linux,pci-domain") {
        Some(_) => node.property_u32("linux,pci-domain").ok_or(malformed)?,
        None => index as u32,
    };
    let region = first_region(node).ok_or(malformed)?;
    if last < first || last as u64 >= PCI_BUS_COUNT || segment > u16::MAX as u32 {
        return Err(malformed);
    }
    let window = EcamWindow { segment: segment as u16, first_bus: first as u8, last_bus: last as u8, base: region.base };
    if region.size < window.region().size || region.base.checked_add(region.size).is_none() {
        return Err(Refusal::Devicetree("pci-host-ecam-generic reg smaller than its bus-range needs, 1 MiB per bus (PCIe Base §7.2.2)"));
    }
    Ok(window)
}

/// The host bridge windows of `node` (`ranges`, PCI bus binding §2.2.1):
/// entries of `<phys.hi phys.mid phys.lo> <CPU address> <size>`, where the
/// CPU address takes the parent's `#address-cells` and the size the node's
/// `#size-cells`. `phys.hi` bits [25:24] say the space (0 configuration,
/// 1 I/O, 2 32-bit memory, 3 64-bit memory); bit 30 prefetchable, unused
/// here. Configuration space entries are skipped.
fn pci_ranges<'a>(node: Node<'a>, segment: u16) -> impl Iterator<Item = PciRange> + 'a {
    const PCI_ADDRESS_CELLS: u32 = 3;
    let parent = node.parent();
    let parent_cells = parent_address_cells(node);
    let length_cells = size_cells(node);
    let entry_bytes = ((PCI_ADDRESS_CELLS + parent_cells + length_cells) * 4) as usize;
    node.property("ranges").unwrap_or(&[]).chunks_exact(entry_bytes).filter_map(move |entry| {
        let space = match (cell(entry, 0)? >> 24) & 3 {
            1 => PciSpace::Io,
            2 => PciSpace::Memory32,
            3 => PciSpace::Memory64,
            _ => return None,
        };
        let pci_address = read_cells(&entry[4..], 2)?;
        let cpu_address = translate(parent?, read_cells(&entry[12..], parent_cells)?)?;
        let size = read_cells(&entry[((PCI_ADDRESS_CELLS + parent_cells) * 4) as usize..], length_cells)?;
        Some(PciRange { segment, space, pci_address, cpu_address, size })
    })
}

// ---------------------------------------------------------------------------
// The description
// ---------------------------------------------------------------------------

/// Build the machine description, or say why this devicetree cannot boot
/// the kernel. `boot_cpu_affinity` is the boot CPU's MPIDR affinity packed
/// as `arch::arm64::cpu::affinity` packs it.
pub fn describe(tree: Fdt, boot_cpu_affinity: u32) -> Result<MachineDescription, Refusal> {
    // CPUs: `/cpus` children with device_type "cpu"; `reg` is the MPIDR
    // affinity, Aff3 in the second cell's low byte when #address-cells is 2
    // (binding `arm/cpus.yaml`).
    let cpus = tree
        .find_node("/cpus")
        .ok_or(Refusal::Devicetree("/cpus missing or malformed (DTSpec v0.4 §3.7)"))?;
    let cpu_address_cells = cpus.property_u32("#address-cells").unwrap_or(1);
    let mut cpu_count = 0u32;
    let mut boot_cpu_listed = false;
    for cpu in cpus.children().filter(|child| child.property_str("device_type") == Some("cpu")) {
        let reg = cpu
            .property("reg")
            .and_then(|reg| read_cells(reg, cpu_address_cells))
            .ok_or(Refusal::Devicetree("/cpus/cpu reg missing or malformed (DTSpec v0.4 §3.8)"))?;
        let affinity = (((reg >> 32) & 0xFF) as u32) << 24 | (reg & 0x00FF_FFFF) as u32;
        boot_cpu_listed |= affinity == boot_cpu_affinity;
        cpu_count += 1;
    }
    if cpu_count == 0 {
        return Err(Refusal::Devicetree("/cpus/cpu nodes missing or malformed (DTSpec v0.4 §3.8)"));
    }
    if !boot_cpu_listed {
        return Err(Refusal::BootCpuNotListed(boot_cpu_affinity));
    }

    // Interrupt controller: the first enabled GIC node.
    let gic_node = tree
        .nodes()
        .find(|node| {
            node.is_enabled()
                && node.property("interrupt-controller").is_some()
                && (node.is_compatible("arm,gic-v3")
                    || node.is_compatible("arm,gic-400")
                    || node.is_compatible("arm,cortex-a15-gic"))
        })
        .ok_or(Refusal::NoGic)?;
    let mut gic_regions = regions(gic_node);
    let distributor = gic_regions.next().and_then(|region| region.ok()).ok_or(Refusal::NoGic)?;
    let interrupt_controller = if gic_node.is_compatible("arm,gic-v3") {
        let count = gic_node.property_u32("#redistributor-regions").unwrap_or(1) as usize;
        let stride = gic_node.property("redistributor-stride").and_then(|value| read_cells(value, 2));
        let redistributors = RedistributorRegions { node: gic_node, count, stride };
        if redistributors.iter().count() != count || count == 0 {
            return Err(Refusal::Devicetree("GICv3 redistributor regions missing or malformed (binding arm,gic-v3.yaml)"));
        }
        InterruptController::GicV3 { distributor, redistributors }
    } else {
        let cpu_interface = gic_regions
            .next()
            .and_then(|region| region.ok())
            .ok_or(Refusal::Devicetree("GICv2 CPU interface reg missing or malformed (binding arm,gic.yaml)"))?;
        InterruptController::GicV2 { distributor, cpu_interface }
    };

    // Generic Timer: positions 2 (virt) and 3 (hyp-phys) without names
    // (binding `timer/arm,arch_timer.yaml`).
    let timer_node = tree
        .nodes()
        .find(|node| node.is_compatible("arm,armv8-timer") || node.is_compatible("arm,armv7-timer"))
        .ok_or(Refusal::Devicetree("arm,armv8-timer node missing or malformed (binding timer/arm,arch_timer.yaml)"))?;
    let timer = TimerInterrupts {
        virtual_el1: named_interrupt(gic_node, timer_node, "virt", 2),
        physical_el2: named_interrupt(gic_node, timer_node, "hyp-phys", 3),
    };

    // Console: /chosen stdout-path (EBBR Table 2.7, DTSpec §3.6).
    let console = match tree
        .find_node("/chosen")
        .and_then(|chosen| chosen.property_str("stdout-path"))
        .and_then(|path| tree.find_node_by_path_or_alias(path))
    {
        None => Console::None,
        Some(node) => describe_console(gic_node, node),
    };

    // PSCI 0.2 or later (binding `arm/psci.yaml`); PSCI 0.1 has
    // per-machine function IDs and is not used.
    let psci = tree
        .nodes()
        .find(|node| node.is_compatible("arm,psci-0.2") || node.is_compatible("arm,psci-1.0"))
        .and_then(|node| match node.property_str("method") {
            Some("hvc") => Some(PsciConduit::Hvc),
            Some("smc") => Some(PsciConduit::Smc),
            _ => None,
        });

    let real_time_clock = tree
        .nodes()
        .find(|node| node.is_enabled() && node.is_compatible("arm,pl031"))
        .and_then(first_region);

    // PCIe host bridges: refuse a description that contradicts itself
    // instead of walking configuration space at a wrong address.
    for (index, node) in ecam_hosts(tree).enumerate() {
        let window = ecam_window(node, index)?;
        if ecam_hosts(tree).take(index).enumerate().any(|(earlier, other)| {
            ecam_window(other, earlier).is_ok_and(|other| other.conflicts_with(&window))
        }) {
            return Err(Refusal::Devicetree("two pci-host-ecam-generic nodes share a segment's buses or ECAM memory (binding pci/host-generic-pci.yaml)"));
        }
        let ranges = node.property("ranges").map_or(0, |ranges| ranges.len());
        let entry_bytes = ((3 + parent_address_cells(node) + size_cells(node)) * 4) as usize;
        if ranges % entry_bytes != 0 {
            return Err(Refusal::Devicetree("pci-host-ecam-generic ranges malformed (PCI bus binding §2.2.1)"));
        }
    }

    Ok(MachineDescription {
        tree,
        cpu_count,
        interrupt_controller,
        gic_node,
        timer,
        console,
        psci,
        real_time_clock,
    })
}

fn describe_console<'a>(gic: Node<'a>, node: Node<'a>) -> Console<'a> {
    let kind = if node.is_compatible("arm,pl011") || node.is_compatible("arm,sbsa-uart") {
        UartKind::Pl011
    } else if node.is_compatible("ns16550a") || node.is_compatible("ns16550") {
        UartKind::Ns16550 {
            reg_shift: node.property_u32("reg-shift").unwrap_or(0),
            reg_io_width: node.property_u32("reg-io-width").unwrap_or(1),
        }
    } else {
        return Console::Unsupported(node.property_strings("compatible").next().unwrap_or("(no compatible)"));
    };
    match first_region(node) {
        Some(registers) if node.is_enabled() => {
            Console::Uart(ConsoleUart { kind, registers, interrupt: interrupt(gic, node, 0) })
        }
        _ => Console::Unsupported(node.property_strings("compatible").next().unwrap_or("(no compatible)")),
    }
}

/// An ITS has two 64 KiB frames: the control frame, then the translation
/// frame holding `GITS_TRANSLATER` (GIC IHI 0069, "The ITS register map");
/// the node's `reg` names the control frame and spans both (binding
/// `interrupt-controller/arm,gic-v3.yaml`, ITS child node).
const ITS_COMPATIBLE: &str = "arm,gic-v3-its";
const V2M_COMPATIBLE: &str = "arm,gic-v2m-frame";

/// The MSI controller `phandle` names (binding `msi-controller.yaml`), as
/// the route its function's MSIs take. An ITS gives `device_id`; a GICv2m
/// frame needs none.
fn msi_controller(tree: Fdt, phandle: u32, device_id: u32) -> Option<MsiRoute> {
    let node = tree.find_phandle(phandle)?;
    let registers = first_region(node)?.base;
    if node.is_compatible(ITS_COMPATIBLE) {
        Some(MsiRoute::Its { registers, device_id })
    } else if node.is_compatible(V2M_COMPATIBLE) {
        Some(MsiRoute::Frame { registers })
    } else {
        None
    }
}

/// The MSI route of requester ID `requester_id` behind host bridge `node`.
///
/// `msi-map` (the Linux binding `pci/pci-msi.txt`, whose text moved to the
/// devicetree-schema `pci-host-bridge.yaml`; the exact file name is not
/// verified here) is a list of `<rid-base msi-controller msi-base
/// length>`: a requester ID `r` with `r & msi-map-mask` (default all ones)
/// in `rid-base .. rid-base + length` becomes `msi-base + (r - rid-base)`
/// at the controller, which is the ITS DeviceID. `msi-base` takes the
/// controller's `#msi-cells` cells (1 for an ITS); a GICv2m frame has no
/// such property, the entry is still four cells and `msi-base` is unused.
/// Without `msi-map`, `msi-parent = <&controller>` names one controller for
/// every function, and the DeviceID is the requester ID itself.
fn host_msi_route(tree: Fdt, node: Node, requester_id: u32) -> Option<MsiRoute> {
    if let Some(map) = node.property("msi-map") {
        let mask = node.property_u32("msi-map-mask").unwrap_or(u32::MAX);
        let masked = requester_id & mask;
        let mut entries = map;
        while entries.len() >= 16 {
            let (rid_base, phandle, msi_base, length) = (cell(entries, 0)?, cell(entries, 1)?, cell(entries, 2)?, cell(entries, 3)?);
            entries = &entries[16..];
            if masked >= rid_base && (masked - rid_base) < length {
                return msi_controller(tree, phandle, msi_base + (masked - rid_base));
            }
        }
        return None;
    }
    let phandle = cell(node.property("msi-parent")?, 0)?;
    msi_controller(tree, phandle, requester_id)
}

impl<'a> MachineDescription<'a> {
    /// The MSI route of requester ID `requester_id` on PCI segment
    /// `segment`, or `None` when its host bridge names no controller for it.
    pub fn msi_route(&self, segment: u16, requester_id: u32) -> Option<MsiRoute> {
        let (_, node) = ecam_hosts(self.tree)
            .enumerate()
            .find(|(index, node)| ecam_window(*node, *index).is_ok_and(|window| window.segment == segment))?;
        host_msi_route(self.tree, node, requester_id)
    }

    /// Whether the PCIe functions behind the host bridge of `segment` do
    /// cache-coherent DMA: the `pci-host-ecam-generic` node has the empty
    /// `dma-coherent` property (devicetree schema `dma-coherent`, DTSpec
    /// §2.3). Only the node itself is looked at, not its parents.
    pub fn pci_dma_coherent(&self, segment: u16) -> bool {
        ecam_hosts(self.tree)
            .enumerate()
            .find(|(index, node)| ecam_window(*node, *index).is_ok_and(|window| window.segment == segment))
            .is_some_and(|(_, node)| node.property(DMA_COHERENT).is_some())
    }

    /// The control frame of every enabled ITS node.
    pub fn its_frames(&self) -> impl Iterator<Item = Region> + 'a {
        self.tree
            .nodes()
            .filter(|node| node.is_enabled() && node.is_compatible(ITS_COMPATIBLE))
            .filter_map(first_region)
    }

    /// Every enabled GICv2m frame; `arm,msi-base-spi` and `arm,msi-num-spis`
    /// (binding `arm,gic.yaml`, v2m child node) override `MSI_TYPER`.
    pub fn msi_frames(&self) -> impl Iterator<Item = MsiFrame> + 'a {
        self.tree.nodes().filter(|node| node.is_enabled() && node.is_compatible(V2M_COMPATIBLE)).filter_map(|node| {
            let spis = match (node.property_u32("arm,msi-base-spi"), node.property_u32("arm,msi-num-spis")) {
                (Some(base), Some(count)) => Some((base, count)),
                _ => None,
            };
            Some(MsiFrame { registers: first_region(node)?, spis })
        })
    }

    /// Every ECAM window, in devicetree order; `describe` checked them.
    pub fn ecam_windows(&self) -> impl Iterator<Item = EcamWindow> + 'a {
        ecam_hosts(self.tree).enumerate().filter_map(|(index, node)| ecam_window(node, index).ok())
    }

    /// Every host bridge window of every ECAM host.
    pub fn pci_ranges(&self) -> impl Iterator<Item = PciRange> + 'a {
        ecam_hosts(self.tree)
            .enumerate()
            .filter_map(|(index, node)| Some(pci_ranges(node, ecam_window(node, index).ok()?.segment)))
            .flatten()
    }

    /// Every enabled `virtio,mmio` node, in devicetree order.
    pub fn virtio_mmio_nodes(&self) -> impl Iterator<Item = VirtioMmioNode> + 'a {
        let gic = self.gic_node;
        self.tree
            .nodes()
            .filter(|node| node.is_enabled() && node.is_compatible("virtio,mmio"))
            .filter_map(move |node| {
                Some(VirtioMmioNode {
                    registers: first_region(node)?,
                    interrupt: interrupt(gic, node, 0),
                    dma_coherent: node.property(DMA_COHERENT).is_some(),
                })
            })
    }

    /// Call `visit` with every device register range the kernel uses, so
    /// the kernel page table can map them (they are not in the memory map).
    pub fn for_each_device_region(&self, mut visit: impl FnMut(Region)) {
        match self.interrupt_controller {
            InterruptController::GicV2 { distributor, cpu_interface } => {
                visit(distributor);
                visit(cpu_interface);
            }
            InterruptController::GicV3 { distributor, redistributors } => {
                visit(distributor);
                redistributors.iter().for_each(&mut visit);
            }
        }
        if let Console::Uart(uart) = self.console {
            visit(uart.registers);
        }
        if let Some(rtc) = self.real_time_clock {
            visit(rtc);
        }
        self.virtio_mmio_nodes().for_each(|node| visit(node.registers));
        self.its_frames().for_each(&mut visit);
        self.msi_frames().for_each(|frame| visit(frame.registers));
        self.ecam_windows().for_each(|window| visit(window.region()));
    }
}
