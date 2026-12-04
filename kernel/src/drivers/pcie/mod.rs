// drivers/pcie/mod.rs - The PCIe functions the firmware described and
// configured.
//
// `config.rs` knows how to read configuration space; this file gives it
// memory: the ECAM windows the firmware named (ACPI MCFG or devicetree
// `pci-host-ecam-generic`, read by `firmware::{acpi,devicetree}`) are
// mapped Device-nGnRE by `memory_init`, `init` reads every function through
// them once at boot and keeps the list for the drivers of later phases
// (virtio-pci in P6, NVMe, AHCI and xHCI after). It also maps every memory
// BAR of a usable function Device-nGnRE (baseline §4), translated from PCI
// to CPU addresses through the host bridge windows, and `interrupt.rs` gives
// a driver MSI or MSI-X interrupts for a function (`msi.rs` programs the
// capability, `arch::arm64::gic::msi` is the controller side).
// Nothing here assigns addresses or enables a device.
//
// ```mermaid
// sequenceDiagram
//     participant P as platform::init
//     participant E as pcie::init
//     participant C as config::enumerate
//     participant D as a later driver
//     P->>E: ECAM windows, host bridge ranges
//     loop each window
//         E->>C: enumerate(Ecam, window, ranges)
//         C-->>E: Function (IDs, class, BARs, bridge buses)
//         E->>E: log it; keep it, or log "refused" for an unassigned BAR
//     end
//     D->>E: functions()
//     D->>E: Ecam::read32 / write32 for its own registers
// ```
//
// A function whose BAR firmware left unassigned is logged as refused and
// is not in `functions()`: the kernel has no PCI address allocator, and
// guessing an address could land on another device (baseline §8).

pub mod config;
pub mod interrupt;
pub mod msi;
mod selftest;

use alloc::vec::Vec;
use core::fmt::Write;
use core::ptr::{read_volatile, write_volatile};

use crate::drivers::uart;
use crate::firmware::description;
use crate::firmware::description::{EcamWindow, PciRange, PciSpace};
use config::{Bar, ConfigSpace, Function};

/// One ECAM window, reachable through the HHDM once `memory_init` has
/// mapped it.
#[derive(Clone, Copy)]
pub struct Ecam {
    window: EcamWindow,
    pub(crate) hhdm_offset: u64,
}

impl Ecam {
    /// The address of register `offset` of function `devfn` of `bus`, or
    /// `None` when `bus` is not in the window or `offset` is past the
    /// function's 4 KiB (PCIe Base §7.2.2, Table 7-1).
    fn address(&self, bus: u8, devfn: u8, offset: u16) -> Option<u64> {
        if bus < self.window.first_bus || bus > self.window.last_bus || offset >= 4096 {
            return None;
        }
        let within_window = ((bus - self.window.first_bus) as u64) << 20 | (devfn as u64) << 12 | offset as u64;
        Some(self.hhdm_offset + self.window.base + within_window)
    }
}

impl ConfigSpace for Ecam {
    fn read32(&self, bus: u8, devfn: u8, offset: u16) -> u32 {
        match self.address(bus, devfn, offset & !3) {
            // SAFETY: inside a window `memory_init` mapped as Device memory.
            Some(address) => unsafe { read_volatile(address as *const u32) },
            None => u32::MAX,
        }
    }

    fn write32(&self, bus: u8, devfn: u8, offset: u16, value: u32) {
        if let Some(address) = self.address(bus, devfn, offset & !3) {
            // SAFETY: as in `read32`.
            unsafe { write_volatile(address as *mut u32, value) };
        }
    }
}

/// A function the kernel may use, with the window it was found through.
#[derive(Clone, Copy)]
pub struct Device {
    pub function: Function,
    pub ecam: Ecam,
}

impl Device {
    /// The requester ID the host bridge attaches to this function's
    /// transactions: `bus << 8 | device << 3 | function` (PCIe Base
    /// §2.2.6.2). The IORT and `msi-map` take it as input.
    pub fn requester_id(&self) -> u32 {
        (self.function.location.bus as u32) << 8 | self.function.location.devfn as u32
    }

    /// The CPU physical address of memory BAR `index`: the BAR holds a PCI
    /// bus address, and the host bridge window it falls in says where the CPU
    /// sees it. Without windows (ACPI keeps them in AML) the two are taken
    /// to be the same (baseline §8). `None` for a BAR that is not memory.
    pub fn bar_cpu_address(&self, index: usize) -> Option<u64> {
        match self.function.bars.get(index)? {
            Bar::Memory { address, size, .. } => translate_bar(self.function.location.segment, *address, *size),
            _ => None,
        }
    }

    /// Where the kernel reads and writes memory BAR `index` (the HHDM
    /// address of its CPU address, mapped Device-nGnRE at boot).
    pub fn bar_virtual_address(&self, index: usize) -> Option<usize> {
        Some((self.bar_cpu_address(index)? + self.ecam.hhdm_offset) as usize)
    }
}

/// The host bridge windows of every segment (empty under ACPI).
static RANGES: SyncCell<Vec<PciRange>> = SyncCell(core::cell::UnsafeCell::new(Vec::new()));

/// PCI bus address `address..address + size` as the CPU physical address
/// the window it lies in maps it to.
fn translate_bar(segment: u16, address: u64, size: u64) -> Option<u64> {
    // SAFETY: written once in `init`, read-only after.
    let ranges = unsafe { &*RANGES.0.get() };
    if ranges.is_empty() {
        return Some(address);
    }
    ranges
        .iter()
        .find(|range| {
            range.segment == segment
                && matches!(range.space, PciSpace::Memory32 | PciSpace::Memory64)
                && address >= range.pci_address
                && address + size <= range.pci_address + range.size
        })
        .map(|range| range.cpu_address + (address - range.pci_address))
}

struct SyncCell<T>(core::cell::UnsafeCell<T>);
// SAFETY: written only during single-threaded boot (`init`), then read.
unsafe impl<T> Sync for SyncCell<T> {}

static DEVICES: SyncCell<Vec<Device>> = SyncCell(core::cell::UnsafeCell::new(Vec::new()));

/// Every function found whose BARs firmware assigned, in bus, device,
/// function order of each window.
pub fn devices() -> &'static [Device] {
    // SAFETY: see `SyncCell`.
    unsafe { &*DEVICES.0.get() }
}

/// Enumerate every ECAM window and log what is there.
///
/// `ranges` are the host bridge windows (empty under ACPI, whose windows
/// are AML, so BARs are then not checked against them).
///
/// # Safety
/// Single-threaded boot, after the heap is up and `memory_init` mapped
/// every window (`for_each_device_region`).
pub unsafe fn init(hhdm_offset: u64, windows: &[EcamWindow], ranges: &[PciRange]) {
    let mut out = uart::UartWriter;
    if windows.is_empty() {
        let _ = write!(out, "PCIe: no ECAM window described: no PCIe devices\r\n");
        return;
    }
    let devices = &mut *DEVICES.0.get();
    (*RANGES.0.get()).extend_from_slice(ranges);
    for window in windows {
        let ecam = Ecam { window: *window, hhdm_offset };
        let _ = write!(out, "PCIe: segment {} buses {}-{}, ECAM {:#x}+{:#x}\r\n", window.segment, window.first_bus,
                       window.last_bus, window.base, window.region().size);
        config::enumerate(&ecam, window, ranges, |function| {
            log_function(&ecam, &function);
            match function.first_unusable_bar() {
                None => {
                    let device = Device { function, ecam };
                    map_bars(&device);
                    devices.push(device);
                }
                Some((index, bar)) => log_refusal(&function, index, bar),
            }
        });
    }
    let _ = write!(out, "PCIe: {} function(s) usable\r\n", devices.len());
}

/// Run the MSI and MSI-X self-tests on the QEMU test devices, if the
/// machine has them (`selftest.rs`).
///
/// # Safety
/// After IRQs are unmasked and `msi::init` ran, single-threaded boot.
pub unsafe fn run_selftests() {
    selftest::run();
}

/// Map every memory BAR of `device` Device-nGnRE at its HHDM address, so a
/// driver (the MSI-X table, virtio-pci's registers) can reach it.
unsafe fn map_bars(device: &Device) {
    for (index, bar) in device.function.bars.iter().enumerate() {
        if let (Bar::Memory { size, .. }, Some(base)) = (bar, device.bar_cpu_address(index)) {
            crate::memory::map_device_region(device.ecam.hhdm_offset, base, *size);
        }
    }
}

/// `ssss:bb:dd.f`, the notation of PCI Firmware Specification 3.3 and
/// `lspci -D`.
pub(crate) struct Address(pub(crate) config::Location);

impl core::fmt::Display for Address {
    fn fmt(&self, formatter: &mut core::fmt::Formatter) -> core::fmt::Result {
        write!(formatter, "{:04x}:{:02x}:{:02x}.{}", self.0.segment, self.0.bus, self.0.device(), self.0.function())
    }
}

fn log_function(ecam: &Ecam, function: &Function) {
    let mut out = uart::UartWriter;
    let _ = write!(out, "  {} {:04x}:{:04x} class {:02x}{:02x}{:02x} ({}) rev {:02x}", Address(function.location),
                   function.vendor_id, function.device_id, function.class_base, function.class_sub,
                   function.class_interface, function.class_name(), function.revision);
    if let Some(buses) = function.bridge {
        let _ = write!(out, " bridge to buses {}-{}", buses.secondary, buses.subordinate);
    }
    let _ = write!(out, " cmd {:#06x}\r\n", function.command);
    for (index, bar) in function.bars.iter().enumerate() {
        match *bar {
            Bar::Absent => {}
            Bar::Io { address, size } => {
                let _ = write!(out, "    BAR{} io {:#x}+{:#x}\r\n", index, address, size);
            }
            Bar::Memory { address, size, prefetchable, is_64bit } => {
                let _ = write!(out, "    BAR{} mem{} {:#x}+{:#x}{}\r\n", index, if is_64bit { 64 } else { 32 }, address, size,
                               if prefetchable { " prefetchable" } else { "" });
            }
            Bar::Unassigned { size } => {
                let _ = write!(out, "    BAR{} unassigned, size {:#x}\r\n", index, size);
            }
            Bar::OutsideWindows { address, size } => {
                let _ = write!(out, "    BAR{} {:#x}+{:#x} outside the host bridge windows\r\n", index, address, size);
            }
        }
    }
    let mut capabilities = function.capabilities(ecam).peekable();
    if capabilities.peek().is_some() {
        let _ = write!(out, "    capabilities:");
        for capability in capabilities {
            let _ = write!(out, " {:#04x}@{:#x}", capability.id, capability.offset);
        }
        let _ = write!(out, "\r\n");
    }
}

/// The baseline §8 refusal for a device whose BAR firmware did not place.
fn log_refusal(function: &Function, index: usize, bar: Bar) {
    let mut out = uart::UartWriter;
    let reason = match bar {
        Bar::OutsideWindows { .. } => "is outside the host bridge windows",
        _ => "not assigned by firmware",
    };
    let _ = write!(out, "[pcie] {}: BAR {} {}: device skipped (BBR DEN0044 §6.3.5)\r\n", Address(function.location), index, reason);
}
