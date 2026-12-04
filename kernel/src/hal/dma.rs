// hal/dma.rs - Cache maintenance for memory a device reads or writes.
//
// A device that does DMA sees RAM, not the CPU's caches. Whether the two
// agree is a property of the machine, and the standards leave it open
// (baseline section 4): the firmware says a device is "I/O coherent" (ACPI
// IORT memory access properties, DEN0049 Table 6; devicetree `dma-coherent`,
// DTSpec §2.3), or it says nothing and the OS must assume it is not
// (decision D14).
//
// For a non-coherent device the CPU has two duties around every transfer:
//
//   - before the device READS memory the CPU wrote, push the CPU's copy out
//     to the point of coherency (`DC CVAC`, clean by VA to PoC), or the
//     device reads stale RAM;
//   - before the CPU reads memory the device WROTE, discard the CPU's copy
//     (`DC CIVAC`, clean and invalidate by VA to PoC), or the CPU reads
//     stale cache lines. Clean-and-invalidate rather than invalidate alone
//     because a dirty line that happens to share the range would otherwise
//     be lost, and a line the CPU never wrote cleans as a no-op.
//
// The kernel maps RAM Normal Write-Back cacheable, so these are the right
// instructions (ARM ARM DDI 0487, "Data cache maintenance instructions").
// The line size is read from `CTR_EL0.DminLine` (bits [19:16], log2 of the
// number of 4-byte words in the smallest data cache line), never assumed. A
// `DSB SY` after the loop makes the maintenance complete before the next
// instruction, which is the doorbell write that starts the device.
//
// With `coherent` true these functions do nothing: the hardware snoops.
// Callers pass the answer the firmware gave for their device
// (`hal::platform::pci_dma_coherent`, a devicetree node's `dma-coherent`).
//
// Ranges are the caller's problem to keep apart: two buffers must not share
// a cache line when the CPU writes one and the device the other, or a clean
// of the first writes back stale bytes of the second. The virtio queues
// align their device-written areas to a line for that reason
// (`drivers/virtio/queue.rs`).

use core::arch::asm;

/// `CTR_EL0.DminLine` is bits [19:16] (ARM ARM DDI 0487, CTR_EL0).
const CTR_DMIN_LINE_SHIFT: u64 = 16;
const CTR_DMIN_LINE_MASK: u64 = 0xF;
/// A cache line is `2^DminLine` words of 4 bytes.
const WORD_BYTES: usize = 4;

/// Bytes in the smallest data cache line, the granule `DC xVAC` works on.
pub fn cache_line_bytes() -> usize {
    let ctr: u64;
    // SAFETY: reading CTR_EL0 has no side effect; EL1 may always read it.
    unsafe { asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack, preserves_flags)) };
    WORD_BYTES << ((ctr >> CTR_DMIN_LINE_SHIFT) & CTR_DMIN_LINE_MASK)
}

/// Make the CPU's writes to `address..address + length` visible to a
/// device that is about to read them.
///
/// # Safety
/// `address..address + length` must be mapped cacheable RAM.
pub unsafe fn sync_for_device(address: usize, length: usize, coherent: bool) {
    if coherent || length == 0 {
        return;
    }
    let line = cache_line_bytes();
    let mut at = address & !(line - 1);
    while at < address + length {
        asm!("dc cvac, {}", in(reg) at, options(nostack, preserves_flags));
        at += line;
    }
    asm!("dsb sy", options(nostack, preserves_flags));
}

/// Make what a device wrote to `address..address + length` visible to the
/// CPU, which is about to read it (or to hand the memory to a device that
/// will write it: stale lines would otherwise be evicted over its data).
///
/// # Safety
/// `address..address + length` must be mapped cacheable RAM.
pub unsafe fn sync_for_cpu(address: usize, length: usize, coherent: bool) {
    if coherent || length == 0 {
        return;
    }
    let line = cache_line_bytes();
    let mut at = address & !(line - 1);
    while at < address + length {
        asm!("dc civac, {}", in(reg) at, options(nostack, preserves_flags));
        at += line;
    }
    asm!("dsb sy", options(nostack, preserves_flags));
}
