// smp/mod.rs — Symmetric Multi-Processing support structures.
//
// Per-CPU data is accessed via TPIDR_EL1 (EL1 thread ID register).
// Each CPU core writes its own `PerCpuData` block address into TPIDR_EL1
// during `per_cpu_init()`.  All subsequent accesses use `current_cpu()`.
//
// Reference: ARM ARM DDI 0487 §D13.2.113 (TPIDR_EL1).

use crate::process::Pid;

/// Number of per-CPU slots the kernel's tables have (per-CPU blocks, run
/// queues, emergency stacks). A kernel capacity, not a machine fact: only
/// the boot CPU runs in release 1.1, and the SMP milestone (roadmap v1.3)
/// sizes these from the firmware CPU list.
pub const MAX_CPUS: usize = 4;

/// Cache-line size on ARM Cortex-A series (64 bytes).
///
/// Each `PerCpuData` block is padded to this size so that per-CPU fields
/// from different cores do not share a cache line (false sharing).
///
/// Reference: ARM Cortex-A53/A55/A72/A76 MPCore Technical Reference Manuals,
///            §L1 data cache line size = 64 bytes.
const CACHE_LINE_SIZE: usize = 64;

// ---------------------------------------------------------------------------
// PerCpuData
// ---------------------------------------------------------------------------

/// Per-CPU state block, one instance per logical CPU core.
///
/// Placed at a cache-line boundary so that accesses from one core do not
/// cause false-sharing invalidations on neighbouring cores' copies.
///
/// # Memory layout (repr C, verified by compile-time assert below)
///
/// | Offset | Field        | Size |
/// |--------|------------- |------|
/// | 0      | cpu_id       |  4   |
/// | 4      | current_pid  |  3   |
/// | 7      | (padding)    |  1   |
/// | 8      | kernel_sp    |  8   |
/// | 16     | _padding     | 48   |
/// | 64     | (end)        |      |
#[repr(C)]
pub struct PerCpuData {
    /// Zero-based index of this CPU core.
    pub cpu_id: u32,
    /// PID of the process/thread currently executing on this CPU.
    pub current_pid: Pid,
    /// EL1 stack pointer used when entering the kernel from EL0.
    ///
    /// Set during per-CPU initialisation and restored on each exception entry
    /// (future work: SP_EL1 is set per-process on context switch).
    pub kernel_sp: u64,
    /// Explicit padding to fill the cache line.
    ///
    /// The size must satisfy:
    ///   `size_of::<PerCpuData>() == CACHE_LINE_SIZE`
    /// The compile-time assert below enforces this.
    _padding: [u8; CACHE_LINE_SIZE - 4 - 3 - 1 - 8],
}

// Compile-time check: PerCpuData must be exactly one cache line.
const _: () = {
    if core::mem::size_of::<PerCpuData>() != CACHE_LINE_SIZE {
        panic!("PerCpuData size does not equal CACHE_LINE_SIZE — adjust _padding");
    }
};

impl PerCpuData {
    /// Construct a zeroed `PerCpuData` for CPU `cpu_id`.
    ///
    /// `const fn` so it can be used to initialise the `PER_CPU` static array.
    pub const fn zeroed(cpu_id: u32) -> Self {
        Self {
            cpu_id,
            current_pid: Pid::IDLE,
            kernel_sp: 0,
            _padding: [0u8; CACHE_LINE_SIZE - 4 - 3 - 1 - 8],
        }
    }
}

// ---------------------------------------------------------------------------
// Static per-CPU array
// ---------------------------------------------------------------------------

/// One `PerCpuData` block per potential CPU core.
///
/// Indexed by CPU ID (0-based).  Access must go through `per_cpu_init()` /
/// `current_cpu()` to ensure TPIDR_EL1 is valid before use.
///
/// # Safety
/// Mutable only during `per_cpu_init()` on each CPU's boot path.
/// After initialisation, each CPU accesses only its own slot, so no
/// synchronisation between CPUs is needed for the TPIDR_EL1-accessed fields.
static mut PER_CPU: [PerCpuData; MAX_CPUS] = [
    PerCpuData::zeroed(0),
    PerCpuData::zeroed(1),
    PerCpuData::zeroed(2),
    PerCpuData::zeroed(3),
];

// ---------------------------------------------------------------------------
// Initialisation and access
// ---------------------------------------------------------------------------

/// Initialise per-CPU data for CPU `cpu_id` and install TPIDR_EL1.
///
/// Writes the address of `PER_CPU[cpu_id]` into the TPIDR_EL1 register so
/// that `current_cpu()` can retrieve it without an index lookup.
///
/// # Safety
/// Must be called exactly once per CPU during SMP bring-up, on the CPU being
/// initialised, before any call to `current_cpu()` on that CPU.
/// `cpu_id` must be less than `MAX_CPUS`.
pub unsafe fn per_cpu_init(cpu_id: u32) {
    debug_assert!(
        (cpu_id as usize) < MAX_CPUS,
        "per_cpu_init: cpu_id {} >= MAX_CPUS {}",
        cpu_id,
        MAX_CPUS
    );

    let slot_ptr: *mut PerCpuData = &raw mut PER_CPU[cpu_id as usize];

    // Write the pointer into TPIDR_EL1.
    // TPIDR_EL1 is a 64-bit general-purpose register that EL1 software may
    // use freely.  We repurpose it as a per-CPU base pointer.
    // Reference: ARM ARM DDI 0487 §D13.2.113.
    core::arch::asm!(
        "msr tpidr_el1, {ptr}",
        ptr = in(reg) slot_ptr as u64,
        options(nostack, nomem),
    );
}

/// Return a mutable reference to the current CPU's `PerCpuData`.
///
/// Reads TPIDR_EL1 and casts to `&mut PerCpuData`.
///
/// # Safety
/// `per_cpu_init` must have been called for this CPU before this function is
/// used.  If TPIDR_EL1 is zero or holds a stale value the returned reference
/// will be invalid.
pub unsafe fn current_cpu() -> &'static mut PerCpuData {
    let ptr: u64;
    core::arch::asm!(
        "mrs {ptr}, tpidr_el1",
        ptr = out(reg) ptr,
        options(nostack, nomem),
    );
    debug_assert!(ptr != 0, "current_cpu: TPIDR_EL1 is zero — per_cpu_init not called?");
    &mut *(ptr as *mut PerCpuData)
}
