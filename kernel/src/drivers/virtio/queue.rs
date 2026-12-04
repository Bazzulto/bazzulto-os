// drivers/virtio/queue.rs - The split virtqueue every virtio driver shares.
//
// A split virtqueue (virtio spec 1.2 §2.7; §2.6 in the 1.1 numbering) is
// three arrays in memory the driver allocates and the device reads and
// writes:
//
//   - the descriptor table: where each buffer is (`VirtqDescriptor`);
//   - the available ring: the chains the driver offers (`VirtqAvailableRing`);
//   - the used ring: the chains the device finished (`VirtqUsedRing`).
//
// Every driver here uses one 4 KiB page per queue with 16 entries, laid out
// the way the legacy interface demands (§2.7.2: the available ring right
// after the descriptors, the used ring at the next 256-byte boundary) so
// that the same page serves both transports: the legacy virtio-mmio
// interface is told only the page, the virtio 1.x PCI interface is told the
// three physical addresses separately and gets `DESCRIPTORS_OFFSET`,
// `AVAILABLE_OFFSET` and `USED_OFFSET` added to the page.
//
// Alignment the spec requires (§2.7): descriptors 16, available ring 2,
// used ring 4. The device-written areas (the used ring, input events, the
// request status) also start on a cache line, and nothing the CPU writes
// shares a line with them, so that `hal::dma` can invalidate them without
// writing back stale bytes over what the device wrote (`DEVICE_AREA_ALIGN`).

/// Entries per queue. A power of two, at most what the device offers
/// (`QueueNumMax` / `queue_size`, checked by the transport).
pub const QUEUE_SIZE: usize = 16;

pub const DESCRIPTORS_OFFSET: usize = 0;
/// After the descriptor table: `QUEUE_SIZE * 16` bytes.
pub const AVAILABLE_OFFSET: usize = QUEUE_SIZE * core::mem::size_of::<VirtqDescriptor>();
/// The next 256-byte boundary after the available ring (§2.7.2, legacy).
pub const USED_OFFSET: usize = 512;
/// Bytes between the end of the available ring (`2 + 2 + 2 * n + 2`) and
/// `USED_OFFSET`.
pub const PADDING_BYTES: usize = USED_OFFSET - AVAILABLE_OFFSET - (2 + 2 + 2 * QUEUE_SIZE + 2);

/// Start alignment of the areas the device writes after the used ring. A
/// multiple of any real data cache line (64 or 128 bytes); the kernel reads
/// the actual size at run time (`hal::dma::cache_line_bytes`).
pub const DEVICE_AREA_ALIGN: usize = 128;

pub const DESCRIPTOR_FLAG_NEXT: u16 = 1 << 0;
pub const DESCRIPTOR_FLAG_WRITE: u16 = 1 << 1;

#[repr(C)]
pub struct VirtqDescriptor {
    pub address: u64,
    pub length: u32,
    pub flags: u16,
    pub next: u16,
}

#[repr(C)]
pub struct VirtqAvailableRing {
    pub flags: u16,
    pub idx: u16,
    pub ring: [u16; QUEUE_SIZE],
    pub used_event: u16,
}

#[repr(C)]
pub struct VirtqUsedElement {
    pub identifier: u32,
    pub length: u32,
}

#[repr(C)]
pub struct VirtqUsedRing {
    pub flags: u16,
    pub idx: u16,
    pub ring: [VirtqUsedElement; QUEUE_SIZE],
    pub avail_event: u16,
}
