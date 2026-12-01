// process/mod.rs — Process model for Bazzulto OS.
//
// Every schedulable entity is a Process. Kernel-only tasks (idle process)
// have `page_table = None`. User processes have a TTBR0-backed PageTable.
//
// Safety invariants:
//   - `cpu_context` is only valid (and must only be read by the scheduler)
//     when `state != ProcessState::Running`. While running, the CPU holds
//     the actual register state.
//   - `pending_signals` is written with `fetch_or(AcqRel)` from any context,
//     including IRQ handlers. It is read/cleared exclusively in process context.
//   - `signal_handlers` is read and written only from process context, protected
//     by the scheduler lock held around process struct access.
//   - `KernelStack` is accessed exclusively by the process's kernel thread.
//     Never shared.

extern crate alloc;

use alloc::boxed::Box;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::alloc::Layout;
use core::ptr::NonNull;
use core::sync::atomic::{AtomicU64, Ordering};

use crate::memory::virtual_memory::PageTable;
use crate::fs::vfs::FileDescriptorTable;
use crate::sync::SpinLock;

// ---------------------------------------------------------------------------
// Size constants
// ---------------------------------------------------------------------------

/// Kernel stack size per process.
///
/// Reference:
///   Linux aarch64: 16 KiB minimum, 64 KiB with CONFIG_VMAP_STACK.
///   macOS arm64: 64 KiB per thread.
///
/// 64 KiB provides adequate call-chain depth during kernel development.
pub const KERNEL_STACK_SIZE: usize = 64 * 1024;

/// Size of the kernel stack guard page.
///
/// Placed immediately below (lower address than) the kernel stack allocation.
/// Any stack overflow writes into this unmapped page, causing a Data Abort
/// that kills the process rather than silently corrupting heap or other stacks.
///
/// Must match the kernel page size (4 KiB for 4K granule).
/// Reference: Linux arch/arm64/mm/mmu.c, VMAP_STACK guard page.
pub const KERNEL_STACK_GUARD_SIZE: usize = 4096;

/// Maximum number of signals (POSIX 1–31 + Linux real-time 32–64).
///
/// Signal 0 is unused (reserved for kill() "send no signal" semantic).
/// We support 64 signals matching Linux's NSIG.
pub const SIGNAL_COUNT: usize = 64;

/// Upper bound of valid user virtual addresses (exclusive).
///
/// AArch64 with TCR_EL1.T0SZ = 16: TTBR0 covers [0, 2^48).
/// Handlers registered above this limit are rejected to prevent user code
/// from redirecting signal delivery into kernel virtual address space.
///
/// Reference: ARM ARM DDI 0487 D5.2 "Translation regime for EL0".
pub const USER_ADDR_LIMIT: u64 = 0x0001_0000_0000_0000;

/// Base virtual address for anonymous mmap allocations in user space.
///
/// Placed at 8 GiB, well above typical ELF load addresses (400000–800000)
/// and well below the stack (near USER_ADDR_LIMIT).
///
/// TECHNICAL DEBT (Fase 5): Linux derives this dynamically from the binary
/// layout and applies ASLR. We use a fixed base for simplicity in Fase 4.
pub const MMAP_USER_BASE: u64 = 0x0000_0002_0000_0000;

/// Maximum anonymous mmap regions per process.
///
/// With the slab allocator in Bazzulto.System, small allocations (≤ 4096 B)
/// are served from 64 KB arenas — one kernel region per arena.  Ten size
/// classes × a handful of arenas each = well under 100 regions for normal
/// workloads.  Large allocations use one region each; 1024 regions supports
/// thousands of concurrent large objects.
///
/// A proper VMA tree (like Linux `mm_struct`) that merges adjacent same-
/// permission regions would remove the need for this cap entirely.
/// Reference: Linux kernel, mm/mmap.c, `vm_area_struct`.
///
/// TECHNICAL DEBT (Fase 5): Replace flat Vec with a VMA tree.
pub const MMAP_MAX_REGIONS: usize = 4096;

// ---------------------------------------------------------------------------
// Capability constants
// ---------------------------------------------------------------------------

/// Map the boot-time framebuffer into the process's address space.
/// Required by the display server (bzdisplayd).
pub const CAP_DISPLAY: u64 = 1 << 0;

/// Grant capabilities to child processes via sys_spawn.
/// Only bzinit (PID 1) holds this at boot.
pub const CAP_SETCAP:  u64 = 1 << 1;

/// All capabilities combined — granted to bzinit at boot.
pub const CAP_ALL: u64 = CAP_DISPLAY | CAP_SETCAP;

/// Maximum number of open file descriptors per process.
///
/// Reference:
///   Linux default RLIMIT_NOFILE: 1024 soft, 1048576 hard.
///   macOS: 256 soft, 10240 hard.
///   The C kernel used 64 — too small for I/O-heavy programs.
pub const MAX_OPEN_FILE_DESCRIPTORS: usize = 1024;

// ---------------------------------------------------------------------------
// Pid
// ---------------------------------------------------------------------------

/// Process identifier.
///
/// Combines a pool index (u16, up to PID_MAX = 32768) with a generation
/// counter (u8) to prevent the ABA problem: if slot 42 is reused after a
/// process exits, the new occupant has generation = old + 1, making any
/// stale Pid values held by other processes visibly stale to wait() and kill().
///
/// PID_MAX = 32768 matches Linux's default (PID_MAX_DEFAULT).
/// macOS uses ~99999; Windows uses 65536. We start at Linux's default.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Pid {
    /// Pool slot index (0–32767).
    pub index: u16,
    /// Generation counter (wraps at 255).
    pub generation: u8,
}

impl Pid {
    /// PID of the idle process.  Always slot 0, generation 0.
    pub const IDLE: Pid = Pid { index: 0, generation: 0 };

    pub const fn new(index: u16, generation: u8) -> Self {
        Self { index, generation }
    }
}

impl core::fmt::Display for Pid {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(formatter, "{}", self.index)
    }
}

// ---------------------------------------------------------------------------
// ProcessState
// ---------------------------------------------------------------------------

/// Lifecycle state of a process.
///
/// State transitions:
///   Ready    ↔ Running          (normal scheduling round-trip)
///   Running  →  Blocked  → Ready (I/O wait → IRQ/event wakeup)
///   Running  →  Waiting  → Ready (waitpid → child exits, signals wake-up)
///   Running  →  Zombie          (exit() called; slot held for parent wait())
///   Zombie   →  (slot freed)    (parent called wait(); slot returned to pool)
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ProcessState {
    /// Eligible to run; present in the run queue.
    Ready,

    /// Currently executing on the CPU.
    ///
    /// Invariant: exactly one process is in Running state at any time
    /// on a single-core system.
    Running,

    /// Waiting for an I/O event (pipe data, device ready, sleep timeout).
    ///
    /// Not in the run queue. The event source is responsible for
    /// transitioning this process back to Ready when the event fires.
    Blocked,

    /// Blocked in a wait()/waitpid() syscall.
    ///
    /// `for_pid` is None for wait() (any child) or Some(pid) for waitpid().
    Waiting { for_pid: Option<Pid> },

    /// Sleeping until the kernel tick counter reaches `wake_at_tick`.
    ///
    /// Transitioned to Ready by the scheduler when
    /// `current_tick() >= wake_at_tick`.
    Sleeping { wake_at_tick: u64 },

    /// Stopped by SIGSTOP, SIGTSTP, SIGTTIN or SIGTTOU (default action).
    ///
    /// The process remains in this state until SIGCONT or SIGKILL arrives.
    /// `waitpid(WUNTRACED)` returns for a newly stopped child.
    Stopped,

    /// Process has called exit(); holding exit code for parent's wait().
    ///
    /// The process slot and all resources except the exit code are freed.
    /// The slot is reclaimed when the parent calls wait() or when the
    /// parent itself exits (children reparented to PID 1).
    Zombie { exit_code: i32 },
}

/// A job-control state change waiting for the parent's `waitpid`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobControlReport {
    Stopped { signal: u8 },
    Continued,
}

/// Signals whose default action is to stop: SIGSTOP, SIGTSTP, SIGTTIN, SIGTTOU.
pub const STOP_SIGNALS_MASK: u64 = (1 << 19) | (1 << 20) | (1 << 21) | (1 << 22);

/// Signals discarded under the default action: SIGCHLD, SIGCONT, SIGURG.
pub const DEFAULT_IGNORED_SIGNALS_MASK: u64 = (1 << 17) | (1 << 18) | (1 << 23);

// ---------------------------------------------------------------------------
// SignalAction
// ---------------------------------------------------------------------------

/// Disposition of a signal for a specific process.
#[derive(Clone, Copy, Debug)]
pub enum SignalAction {
    /// Perform the default OS action for this signal.
    ///
    /// Default actions vary by signal:
    ///   - Most signals: terminate the process.
    ///   - SIGCHLD, SIGURG, SIGCONT: ignore (SIGCONT resumes when it is sent).
    ///   - SIGSTOP, SIGTSTP, SIGTTIN, SIGTTOU: stop the process.
    Default,

    /// Explicitly ignored.  Signal is discarded on delivery.
    Ignore,

    /// Call user-space function at this virtual address.
    ///
    /// Invariant: `va < USER_ADDR_LIMIT`.
    /// Enforced at registration time by `sys_sigaction()`.
    ///
    /// `on_stack` is true when the caller passed `SA_ONSTACK` in `sa_flags`.
    /// When true and `process.signal_stack` is set and the process is not
    /// already executing on the alternate stack, the kernel switches the user
    /// stack pointer to the alternate stack before delivering the signal.
    ///
    /// `restart` is true when the caller passed `SA_RESTART`: a restartable
    /// system call this handler interrupted runs again after it returns
    /// instead of failing with EINTR (`systemcalls::dispatch`).
    Handler { va: u64, on_stack: bool, restart: bool },
}

// SAFETY: All variants are plain data (no heap pointers).
unsafe impl Send for SignalAction {}

// ---------------------------------------------------------------------------
// SignalStack — alternate signal delivery stack
// ---------------------------------------------------------------------------

/// Per-process alternate signal stack.
///
/// When a signal is delivered to a handler registered with `SA_ONSTACK` and
/// this struct is populated (flags does not include `SS_DISABLE`), the kernel
/// switches the user stack pointer to `base + size` before calling the handler.
///
/// Reference: POSIX.1-2017 `sigaltstack(2)`.
#[derive(Clone, Copy, Debug)]
pub struct SignalStack {
    /// Base (lowest) virtual address of the alternate stack region.
    pub base: u64,
    /// Size of the alternate stack region in bytes.
    pub size: usize,
    /// Status flags: `SS_DISABLE` (4) = stack is disabled.
    pub flags: u32,
}

/// `ss_flags` value: the alternate stack is disabled (not set).
pub const SS_DISABLE: u32 = 4;
/// `ss_flags` value returned while executing on the alternate stack.
pub const SS_ONSTACK: u32 = 1;

/// `sa_flags` bit: deliver signal on the alternate stack.
///
/// Reference: POSIX.1-2017 `sigaction(2)`.
pub const SA_ONSTACK: u32 = 0x08000000;

/// `sa_flags` bit: restart a system call the handler interrupted (Linux
/// include/uapi/asm-generic/signal-defs.h).
///
/// Reference: POSIX.1-2017 `sigaction(2)` SA_RESTART.
pub const SA_RESTART: u32 = 0x10000000;

impl Default for SignalAction {
    fn default() -> Self {
        SignalAction::Default
    }
}

// ---------------------------------------------------------------------------
// ResourceLimits
// ---------------------------------------------------------------------------

/// Per-process resource limits (subset of POSIX RLIMIT_*).
///
/// Each field is a soft limit in its natural unit.  `u64::MAX` means unlimited.
///
/// Reference: POSIX.1-2017 `getrlimit(2)`, Linux `kernel/sys.c`.
#[derive(Clone, Copy, Debug)]
pub struct ResourceLimits {
    /// RLIMIT_AS — maximum virtual address space in bytes.
    ///
    /// Enforced in `sys_mmap()` when the total mapped size would exceed this.
    /// Linux default: unlimited.  macOS default: unlimited.
    pub address_space_bytes: u64,

    /// RLIMIT_STACK — maximum stack size in bytes.
    ///
    /// Enforced at stack allocation time. Linux default: 8 MiB.
    pub stack_bytes: u64,

    /// RLIMIT_NOFILE — maximum number of open file descriptors.
    ///
    /// Enforced in `sys_open()` / `sys_pipe()`. Linux default: 1024.
    pub open_files: u64,
}

impl ResourceLimits {
    /// Conservative defaults matching Linux's soft limits.
    pub const fn default_limits() -> Self {
        Self {
            address_space_bytes: u64::MAX,
            stack_bytes: 8 * 1024 * 1024, // 8 MiB
            open_files: 1024,
        }
    }
}

// ---------------------------------------------------------------------------
// RLIMIT resource IDs (matching Linux values for ABI compatibility)
// ---------------------------------------------------------------------------

/// `RLIMIT_NOFILE` — maximum open file descriptors.
pub const RLIMIT_NOFILE: u32 = 7;
/// `RLIMIT_AS` — maximum virtual address space.
pub const RLIMIT_AS: u32 = 9;
/// `RLIMIT_STACK` — maximum stack size.
pub const RLIMIT_STACK: u32 = 3;

// ---------------------------------------------------------------------------
// Nice / priority constants
// ---------------------------------------------------------------------------

/// Range of nice values: [NICE_MIN, NICE_MAX].
///
/// Matches Linux: nice ranges from -20 (highest priority) to 19 (lowest).
pub const NICE_MIN: i8 = -20;
pub const NICE_MAX: i8 = 19;

/// Default nice value for new processes.
pub const NICE_DEFAULT: i8 = 0;

/// Number of priority levels in the multilevel run queue.
///
/// Maps nice -20 → level 0 (highest), nice 19 → level 39 (lowest).
/// `priority_level = nice - NICE_MIN` = `nice + 20`.
pub const PRIORITY_LEVELS: usize = 40;

/// Convert a nice value to a run-queue priority level.
///
/// Level 0 = highest priority (nice -20), level 39 = lowest (nice 19).
#[inline]
pub fn nice_to_priority_level(nice: i8) -> usize {
    (nice.wrapping_sub(NICE_MIN)) as usize
}

// ---------------------------------------------------------------------------
// MmapRegion
// ---------------------------------------------------------------------------

/// One mmap region owned by a process.
///
/// Used to validate `munmap()` addresses, drive demand paging, and clean up
/// the address space on process exit.
///
/// Demand regions (`demand == true`) are registered in the process's region
/// list but are NOT backed by physical pages at creation time.  A translation
/// fault within `[base, base + length)` causes the page fault handler to
/// allocate pages on the fly according to `backing`:
///   - `Anonymous` → zeroed page.
///   - `File(..)` → page read from the backing inode (MAP_PRIVATE CoW).
///
/// `MmapRegion` is `Clone` but not `Copy` because it may hold an
/// `Arc<dyn Inode>` reference for file-backed mappings.
#[derive(Clone)]
pub struct MmapRegion {
    /// Starting virtual address of the region (page-aligned).
    pub base: u64,
    /// Length in bytes (page-aligned).
    pub length: u64,
    /// If `true`, pages within this region are demand-allocated on first access
    /// (translation fault) rather than pre-mapped at region creation.
    pub demand: bool,
    /// If `true`, this region was created with MAP_SHARED. Shared regions are
    /// not CoW'd on fork(), and writes to file-backed shared regions are
    /// flushed back to the inode.
    pub shared: bool,
    /// PROT_READ | PROT_WRITE | PROT_EXEC as last set by `mmap` or `mprotect`.
    /// Pages of the region are mapped with exactly these permissions.
    pub protection: u32,
    /// Backing store for demand pages in this region.
    pub backing: MmapBacking,
}

pub const PROT_READ: u32 = 1;
pub const PROT_WRITE: u32 = 2;
pub const PROT_EXEC: u32 = 4;

impl MmapRegion {
    /// The part of this region that covers `[start, end)`, which must lie
    /// inside it.
    pub fn slice(&self, start: u64, end: u64) -> MmapRegion {
        let backing = match &self.backing {
            MmapBacking::Anonymous => MmapBacking::Anonymous,
            MmapBacking::File { inode, file_offset } => MmapBacking::File {
                inode: Arc::clone(inode),
                file_offset: file_offset + (start - self.base),
            },
        };
        MmapRegion {
            base: start,
            length: end - start,
            demand: self.demand,
            shared: self.shared,
            protection: self.protection,
            backing,
        }
    }
}

/// Backing store kind for an mmap region.
#[derive(Clone)]
pub enum MmapBacking {
    /// Anonymous mapping — demand pages are zeroed.
    Anonymous,
    /// File-backed MAP_PRIVATE mapping.
    ///
    /// On a translation fault, the kernel reads a page from `inode` at byte
    /// offset `file_offset + (fault_va - region_base)` and maps it CoW.
    ///
    /// `file_offset` is the byte offset within the file corresponding to
    /// `base` of the region (the `offset` argument to `mmap()`).
    ///
    /// Reference: POSIX.1-2017 `mmap(2)`, MAP_PRIVATE.
    File {
        inode: Arc<dyn crate::fs::Inode>,
        /// Byte offset in the file corresponding to `MmapRegion::base`.
        file_offset: u64,
    },
}

// ---------------------------------------------------------------------------
// CpuContext
// ---------------------------------------------------------------------------

/// Saved CPU register state for kernel-mode context switching.
///
/// Layout matches `context_switch` in `process/context_switch.S` exactly.
/// A compile-time size assertion below verifies that neither drifts.
///
/// Only callee-saved registers are preserved across a context switch,
/// consistent with the AAPCS64 calling convention.
///
/// `link_register` (x30) serves as the "return address" after context_switch:
/// when a process is switched to for the first time, `link_register` must
/// point to the appropriate entry trampoline.
#[repr(C)]
pub struct CpuContext {
    /// x19–x28: callee-saved general-purpose registers.
    /// Layout: gp_regs[0] = x19, gp_regs[1] = x20, …, gp_regs[9] = x28.
    pub gp_regs: [u64; 10],
    /// x29: frame pointer (callee-saved per AAPCS64).
    pub frame_pointer: u64,
    /// x30: link register.
    ///
    /// For a process that has run before: the return address into the
    /// scheduler's `context_switch` call site.
    /// For a new process: the address of the appropriate entry trampoline
    /// (`process_entry_trampoline_el0` for user processes).
    pub link_register: u64,
    /// SP: stack pointer at the moment of context switch.
    ///
    /// For a new user process: points to the ExceptionFrame placed at the
    /// top of the kernel stack by fork()/exec(), which the entry trampoline
    /// will restore and eret from.
    pub stack_pointer: u64,
}

// Compile-time check: CpuContext must be exactly 104 bytes.
// The assembly in context_switch.S uses hard-coded offsets (0, 16, 32, …, 96).
// If a field is added or removed, update both this struct and the assembly.
const _: () = {
    if core::mem::size_of::<CpuContext>() != 104 {
        panic!("CpuContext size mismatch — update context_switch.S offsets");
    }
};

impl CpuContext {
    /// Zero-initialised context. Not valid for scheduling until configured.
    pub const fn zero() -> Self {
        Self {
            gp_regs: [0; 10],
            frame_pointer: 0,
            link_register: 0,
            stack_pointer: 0,
        }
    }
}

// ---------------------------------------------------------------------------
// KernelStack
// ---------------------------------------------------------------------------

/// Per-process kernel-mode execution stack.
///
/// Allocated from the kernel heap. The stack grows downward on AArch64;
/// `top` is the highest address (initial SP value for a new process).
///
/// Layout in virtual memory (addresses increasing upward):
///
///   allocation_ptr → [guard page — unmapped, 4 KiB]
///                    [stack — 64 KiB, grows downward]  ← top
///
/// The guard page causes a Data Abort on stack overflow rather than silently
/// corrupting adjacent heap memory.
///
/// Reference: Linux CONFIG_VMAP_STACK guard page behaviour.
/// Word written over every kernel stack before use; start.S paints the boot
/// stack with the same value. The lowest overwritten word marks the deepest use.
pub const KERNEL_STACK_PAINT: u64 = 0x5AFE_5AFE_5AFE_5AFE;

/// Deepest use of any kernel stack already freed, in bytes (`/proc/kstack`).
pub static FREED_KERNEL_STACK_HIGH_WATER: AtomicU64 = AtomicU64::new(0);

fn paint_kernel_stack(bottom: u64, top: u64) {
    let mut address = bottom;
    while address < top {
        // SAFETY: [bottom, top) is the freshly allocated, mapped stack.
        unsafe { core::ptr::write_volatile(address as *mut u64, KERNEL_STACK_PAINT) };
        address += 8;
    }
}

/// Bytes between `top` and the lowest word of [bottom, top) that is no longer
/// the paint value.
pub fn kernel_stack_used_bytes(bottom: u64, top: u64) -> u64 {
    let mut address = bottom;
    // SAFETY: callers pass a mapped kernel stack.
    while address < top && unsafe { core::ptr::read_volatile(address as *const u64) } == KERNEL_STACK_PAINT {
        address += 8;
    }
    top - address
}

pub struct KernelStack {
    /// Raw pointer to the heap allocation (base of guard page + stack).
    allocation_ptr: NonNull<u8>,
    /// Layout of the full allocation (guard page + stack).
    allocation_layout: Layout,
    /// Physical address of the guard page.
    ///
    /// Saved so we can remap it before handing the allocation back to the heap
    /// on `Drop` (the heap needs to write free-list metadata into the guard page).
    guard_page_phys: crate::memory::PhysicalAddress,
    /// Virtual address of the top of the stack (highest address).
    ///
    /// On AArch64, SP starts here and grows downward.
    /// Guaranteed to be 16-byte aligned (AAPCS64 requirement at EL1 entry).
    pub top: u64,
}

// SAFETY: KernelStack is owned by exactly one Process and never shared.
unsafe impl Send for KernelStack {}

impl KernelStack {
    /// Allocate a new kernel stack from the global heap, with a guard page.
    ///
    /// The heap returns 16-byte aligned memory (not necessarily page-aligned).
    /// We allocate `2 × PAGE_SIZE + KERNEL_STACK_SIZE` bytes to guarantee at
    /// least one fully page-aligned PAGE_SIZE region within the allocation,
    /// which we unmap to act as the guard page.
    ///
    /// Memory layout (addresses increasing upward):
    ///
    ///   allocation_ptr → [0–n bytes — unused alignment padding]
    ///   guard_page_va  → [PAGE_SIZE — unmapped guard page]
    ///   stack_bottom   → [KERNEL_STACK_SIZE — stack, grows downward]
    ///                  ← top (initial SP)
    ///
    /// Returns `None` if the heap or the kernel page table operation fails.
    ///
    /// # Safety
    /// Must be called with IRQs disabled (scheduler invariant).
    pub fn allocate() -> Option<Self> {
        // Allocate 2 extra pages to ensure a full page-aligned PAGE_SIZE window
        // exists within the heap block for the guard page.
        // The heap supports up to 16-byte alignment; we handle page alignment
        // ourselves within the oversized allocation.
        let total_size = 2 * KERNEL_STACK_GUARD_SIZE + KERNEL_STACK_SIZE;
        let layout = Layout::from_size_align(total_size, 16).ok()?;
        let ptr = unsafe { alloc::alloc::alloc(layout) };
        let allocation_ptr = NonNull::new(ptr)?;

        // Find the first page-aligned address within the allocation.
        // This is the guard page.  Since the allocation is at least 2 pages
        // larger than KERNEL_STACK_SIZE, there is always room.
        let alloc_va = ptr as u64;
        let guard_va_raw = (alloc_va + KERNEL_STACK_GUARD_SIZE as u64 - 1)
            & !(KERNEL_STACK_GUARD_SIZE as u64 - 1);
        let guard_va = crate::memory::VirtualAddress::new(guard_va_raw);

        // Unmap the guard page from the kernel page table.
        // The physical page remains owned by the heap allocation.
        let guard_page_phys = unsafe {
            crate::memory::with_kernel_page_table(|page_table, _phys| {
                page_table.unmap_no_free(guard_va)
            })
        };

        let guard_page_phys = match guard_page_phys {
            Some(phys) => phys,
            None => {
                // Guard page was not mapped (unexpected).  Dealloc and fail.
                unsafe { alloc::alloc::dealloc(ptr, layout) };
                return None;
            }
        };

        // Stack occupies [guard_va + PAGE_SIZE, guard_va + PAGE_SIZE + STACK_SIZE).
        // Top (initial SP) is at the highest address, growing downward.
        let top = guard_va_raw + KERNEL_STACK_GUARD_SIZE as u64 + KERNEL_STACK_SIZE as u64;
        paint_kernel_stack(top - KERNEL_STACK_SIZE as u64, top);

        Some(Self {
            allocation_ptr,
            allocation_layout: layout,
            guard_page_phys,
            top,
        })
    }

    /// Virtual address of the lowest byte of the stack (above the guard page).
    pub fn bottom(&self) -> u64 {
        let alloc_va = self.allocation_ptr.as_ptr() as u64;
        let guard_va = (alloc_va + KERNEL_STACK_GUARD_SIZE as u64 - 1)
            & !(KERNEL_STACK_GUARD_SIZE as u64 - 1);
        guard_va + KERNEL_STACK_GUARD_SIZE as u64
    }

    /// Deepest use of this stack so far, in bytes.
    pub fn used_bytes(&self) -> u64 {
        kernel_stack_used_bytes(self.bottom(), self.top)
    }

    /// Virtual address of the guard page (one page below `bottom()`).
    pub fn guard_page_va(&self) -> u64 {
        let alloc_va = self.allocation_ptr.as_ptr() as u64;
        (alloc_va + KERNEL_STACK_GUARD_SIZE as u64 - 1) & !(KERNEL_STACK_GUARD_SIZE as u64 - 1)
    }
}

impl Drop for KernelStack {
    fn drop(&mut self) {
        FREED_KERNEL_STACK_HIGH_WATER.fetch_max(self.used_bytes(), Ordering::Relaxed);
        // Remap the guard page before handing the allocation back to the heap.
        // The heap writes free-list metadata starting at `allocation_ptr`;
        // the guard page lies within the allocation and must be accessible.
        let guard_va = crate::memory::VirtualAddress::new(self.guard_page_va());
        let guard_phys = self.guard_page_phys;
        unsafe {
            crate::memory::with_kernel_page_table(|page_table, phys| {
                let _ = page_table.map(
                    guard_va,
                    guard_phys,
                    crate::memory::virtual_memory::PAGE_FLAGS_KERNEL_DATA,
                    phys,
                );
            });
            alloc::alloc::dealloc(
                self.allocation_ptr.as_ptr(),
                self.allocation_layout,
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Process
// ---------------------------------------------------------------------------

/// A schedulable entity (kernel task or user process).
///
/// Created by `ProcessPool::allocate()` in the scheduler. Stored as
/// `Box<Process>` inside the pool so the scheduler can hold raw pointers
/// to the current process without violating borrow rules.
pub struct Process {
    // --- Identity ---
    /// This process's PID (index + generation).
    pub pid: Pid,
    /// PID of the creating process; `None` for the idle process (PID 0).
    pub parent_pid: Option<Pid>,

    // --- Scheduling ---
    pub state: ProcessState,

    /// Scheduling priority as a nice value: -20 (highest) to 19 (lowest).
    ///
    /// New processes inherit the parent's nice value.
    /// The multilevel run queue in the scheduler maps this to a priority level.
    ///
    /// Reference: POSIX.1-2017 `nice(2)`, Linux `fs/exec.c`.
    pub nice: i8,

    // --- Process group / session ---
    /// Process group ID.
    ///
    /// Set to the process's own PID on creation (each process is initially
    /// the leader of its own group).  Changed by `setpgrp()` / `setpgid()`.
    ///
    /// Reference: POSIX.1-2017 "process group" definitions.
    pub pgid: u32,

    /// Session ID.
    ///
    /// Set to the process's own PID when `setsid()` is called.
    /// Inherited from parent on creation.
    pub sid: u32,

    // --- Resource limits ---
    /// Per-process resource limits (subset of RLIMIT_*).
    pub resource_limits: ResourceLimits,

    // --- File creation mask ---
    /// POSIX umask — bits to clear from the mode argument of `open(O_CREAT)`
    /// and `mkdir()`.  Default 0o022 (group/other write bits cleared).
    ///
    /// Inherited across `fork()` and `exec()`.  Changed by the `umask()` syscall.
    /// Reference: POSIX.1-2017 §4.9 (File Creation Mask).
    pub umask: u32,

    // --- Environment variables ---
    /// Process environment — list of `KEY=VALUE` strings.
    ///
    /// Inherited from the parent on `fork()`.  Replaced by `exec()` with the
    /// envp argument passed to `execve()`.  Written onto the initial stack by
    /// the ELF loader so that userspace `getenv()` / `environ` work correctly
    /// without any additional syscalls.
    ///
    /// Reference: POSIX.1-2017 §8.1 (Environment Variables).
    pub environ: alloc::vec::Vec<alloc::string::String>,

    /// Kernel-mode register context.
    ///
    /// Valid only when `state != ProcessState::Running`.
    /// When the process is running, the CPU holds the actual state.
    pub cpu_context: CpuContext,

    // --- Address space ---
    /// User-space page table (TTBR0). `None` for the idle process.
    pub page_table: Option<Box<PageTable>>,

    // --- Stacks ---
    pub kernel_stack: KernelStack,

    // --- Signals ---
    /// Pending signal bitmask. Bit N = signal N pending (N in 1..=63).
    ///
    /// Written atomically with `fetch_or(AcqRel)` from any context
    /// (including IRQ handlers). Read with `load(Acquire)` in process context.
    pub pending_signals: AtomicU64,

    /// Signal mask — blocked signals bitmask. Bit N = signal N blocked.
    ///
    /// Signals whose bit is set here are not delivered to the process.
    /// SIGKILL (9) and SIGSTOP (19) cannot be blocked (bits are ignored).
    ///
    /// Modified only from process context via `sigprocmask()`.
    pub signal_mask: u64,
    /// Mask to reinstate after the handler of a signal that ended sigsuspend()
    /// (or ppoll / pselect, which run with a temporary mask the same way).
    pub sigsuspend_saved_mask: Option<u64>,
    /// While this task sleeps in `fs::poll::wait_for_change` (poll, select,
    /// epoll_wait, a terminal read): the readiness sequence it saw before
    /// its last scan. `Some` marks the task as a sleeping poller.
    pub poll_sequence: Option<u64>,
    /// The readiness keys (`fs::poll::Readiness::key`) of the files that
    /// sleeping poller watches. Only an announcement on one of them wakes
    /// it (`Scheduler::wake_pollers`); `fs::poll::ANY_KEY` means "any".
    pub poll_keys: alloc::vec::Vec<usize>,
    /// How many times this task has come back from a sleep in
    /// `wait_for_change`, for whatever reason (an announcement, the
    /// deadline, a signal). Shown as `PollWakeups` in /proc/<pid>/status,
    /// so a test can see that an idle poller really stays asleep.
    pub poll_wakeups: u64,

    /// Per-signal disposition. Protected by the scheduler lock.
    ///
    /// signal_handlers[0] is unused (signal 0 has no meaning).
    /// signal_handlers[N] = disposition for signal N (N in 1..=63).
    pub signal_handlers: [SignalAction; SIGNAL_COUNT],

    /// Alternate signal stack (set via `sigaltstack(2)`).
    ///
    /// `None` when no alternate stack has been registered or the registered
    /// stack has been disabled with `SS_DISABLE`.
    pub signal_stack: Option<SignalStack>,

    /// True while the process is executing a signal handler on the alternate stack.
    ///
    /// Used to guard against recursive alternate-stack use: if a second signal
    /// arrives while this is true, the handler is delivered on the current
    /// (already alternate) stack rather than re-initialising the stack pointer.
    pub on_signal_stack: bool,

    // --- CPU usage tracking (for getrusage) ---
    /// Timer ticks that fired while this process ran at EL0.
    pub user_ticks: u64,
    /// User and system ticks of the children this process has reaped.
    pub children_user_ticks: u64,
    pub children_sys_ticks: u64,

    // --- Exit / wait ---
    /// Exit code set by `sys_exit()`. Stored here for parent's `wait()`.
    pub exit_code: i32,

    // --- Memory ---
    /// Next available virtual address for anonymous `mmap()` allocations.
    pub mmap_next_va: u64,

    /// Tracked mmap regions keyed by start address (for `munmap()` and
    /// address-space cleanup).  BTreeMap gives O(log n) lookup by address
    /// instead of O(n) linear scan from the previous Vec.
    pub mmap_regions: alloc::collections::BTreeMap<u64, MmapRegion>,

    // --- Current working directory ---
    /// Canonical absolute path of the current working directory: no `.`,
    /// `..` or symbolic links, as the path walk produced it. Starts as
    /// `"/"`; changed by `chdir` and `fchdir`, returned by `getcwd`, and
    /// rewritten by `rename` when the directory or one above it moves.
    ///
    /// It is the only working-directory state: every system call turns a
    /// relative path into an absolute one with it
    /// (`systemcalls::vfs::resolve_to_absolute`) and resolves that through
    /// the mount table. There is deliberately no working-directory inode: an
    /// inode does not know which mount it was reached through, so walking a
    /// relative path from it never enters a volume mounted below it (it
    /// lands in the directory the mount covers) and cannot climb `..` out
    /// of its own volume. Two representations also drift apart, which is
    /// how `mkdir a` (path) and `cd a` (inode) once disagreed under
    /// `/home/user`.
    pub cwd_path: alloc::string::String,

    // --- Job control ---
    /// Stop or continue that the parent has not collected with
    /// `waitpid(WUNTRACED / WCONTINUED)` yet.
    pub job_control_report: Option<JobControlReport>,

    // --- Process name (for prctl PR_SET_NAME and /proc/<pid>/status) ---
    /// Null-terminated process name (up to 15 characters + NUL).
    ///
    /// Set by `prctl(PR_SET_NAME, ...)`. Defaults to the empty string.
    /// Reference: Linux `prctl(2)` PR_SET_NAME.
    pub name: [u8; 16],

    // --- Thread identity ---
    /// Thread group ID — same as the PID of the thread group leader.
    ///
    /// For the main thread (and non-threaded processes): `tgid == pid.index`.
    /// For threads created by `clone(CLONE_THREAD)`: `tgid` equals the leader's
    /// `pid.index`, shared across the entire thread group.
    ///
    /// `getpid()` returns this value; `gettid()` returns `pid.index`.
    /// Reference: Linux kernel/fork.c, copy_process(), CLONE_THREAD handling.
    pub tgid: u32,

    /// TLS base address stored in `TPIDR_EL0`.
    ///
    /// Set by `clone(CLONE_SETTLS)` or `set_tls()` syscall.
    /// Written into the hardware register on each context switch in.
    /// Zero for processes that have not called set_tls (no TLS configured).
    pub tls_base: u64,

    /// True if this schedulable entity is a thread (shares TTBR0 with its
    /// thread group leader rather than owning the page table exclusively).
    ///
    /// A thread owns no page table (`address_space_owner` names the leader
    /// that does), so its `exit()` frees no user memory. The leader's table,
    /// and with it the frames it maps, goes only in `exit_group`, after every
    /// thread of the group has been retired.
    pub is_thread: bool,
    /// For a thread: the thread-group leader, whose page table and memory map
    /// it runs on. `None` for a process that owns its address space.
    pub address_space_owner: Option<Pid>,
    /// True while the task sleeps in an uninterruptible kernel wait: for a
    /// `sync::Mutex` or for a disk request (`virtio_blk`). Like Linux's
    /// D state, signals do not end such a wait; the task only leaves it
    /// once it owns what it waited for. `exit_group` does not retire a
    /// thread in this state, because it may hold a sleeping lock or have a
    /// disk request in flight that nobody else could finish.
    pub in_uninterruptible_wait: bool,

    // --- Capabilities ---
    /// Process capability bitmask.
    ///
    /// Each bit grants access to a privileged kernel resource.  A process may
    /// only grant capabilities it already holds to children via `sys_spawn`.
    /// bzinit (PID 1) is granted `CAP_ALL` at boot and distributes individual
    /// bits to services via the `capabilities` field in `.service` files.
    ///
    /// See `capability` constants below.
    pub capabilities: u64,

    // --- Syscall time accounting ---
    /// Timer ticks that fired while this process was current at EL1.
    pub sys_time_ticks: u64,

    // --- Binary Permission Model ---
    /// Access permission set (path patterns).
    ///
    /// Each entry is a canonical path glob (`//user:/**`, `//net:**`, …).
    /// `sys_open()` checks this list before resolving the inode to prevent
    /// path enumeration by unprivileged processes.
    ///
    /// Empty → Tier-4 transitional mode (bypass check, inherit from parent).
    /// `[PathPattern::wildcard()]` → full access (Tier-1 system binaries).
    ///
    /// Reference: docs/features/Binary Permission Model.md §Access Permissions.
    pub granted_permissions: Vec<crate::permission::PathPattern>,

    /// Action permission set (capability tokens).
    ///
    /// Each entry gates a privileged kernel operation (`MountFilesystem`,
    /// `LoadKernelDriver`, …).  Checked in the corresponding syscall handler.
    ///
    /// `GrantPermissions` is never present — the kernel hard-rejects it
    /// regardless of this list.
    ///
    /// Reference: docs/features/Binary Permission Model.md §Action Permissions.
    pub granted_actions: Vec<crate::permission::ActionPermission>,

    // --- POSIX UID/GID ---
    /// Real user ID.  Default 1000 for user processes; 0 for kernel/bzinit.
    pub uid: u32,
    /// Real group ID.
    pub gid: u32,
    /// Effective user ID.  Used for DAC permission checks.
    pub euid: u32,
    /// Effective group ID.
    pub egid: u32,
    /// Saved user ID.  Set on exec of setuid binary; used by setuid()/setreuid().
    /// Reference: POSIX.1-2017 §4.12 "Process Identity".
    pub suid: u32,
    /// Saved group ID.  Set on exec of setgid binary.
    pub sgid: u32,
    /// Supplementary group IDs.  POSIX NGROUPS_MAX = 16 for Bazzulto.
    pub supplemental_groups: [u32; 16],
    /// Number of valid entries in `supplemental_groups`.
    pub ngroups: usize,

    // --- POSIX alarm ---
    /// Scheduler-tick deadline for SIGALRM delivery.
    ///
    /// 0 = no alarm set.  Set by `alarm(seconds)` to
    /// `current_tick() + seconds * TICKS_PER_SECOND`.  The CPU-0 scheduler
    /// tick handler scans this field and delivers SIGALRM when the deadline
    /// passes, then resets it to 0.
    ///
    /// Reference: POSIX.1-2017 `alarm(2)`.
    pub alarm_deadline_tick: u64,

    // --- File descriptors ---
    /// Shared file descriptor table.
    ///
    /// Wrapped in `Arc<SpinLock<...>>` so all threads in a thread group share
    /// the same table (POSIX requirement).  `fork()` creates a new Arc with a
    /// deep copy; `clone(CLONE_THREAD)` clones the Arc pointer.
    ///
    /// Slot 0 = stdin (TTY), 1 = stdout (TTY), 2 = stderr (TTY) by convention.
    pub file_descriptor_table: Arc<SpinLock<FileDescriptorTable>>,

    // --- musl/Linux ABI compatibility fields ---

    /// Address of the thread-ID storage word for `set_tid_address(2)`.
    ///
    /// The kernel writes 0 to this address when the thread exits, then wakes
    /// futex waiters on it.  Used by musl's pthread_join implementation.
    ///
    /// Reference: Linux kernel set_tid_address(2).
    pub clear_child_tid: u64,

    /// Head of the robust futex list for this thread.
    ///
    /// Stored by `set_robust_list(2)`.  On thread exit the kernel walks this
    /// list and unlocks any futexes the thread held, preventing deadlock.
    ///
    /// Reference: Linux robust_list(7).
    pub robust_list_head: u64,

    /// Base of the program heap (brk base).
    ///
    /// Set once when the first `brk()` call extends the heap beyond the initial
    /// ELF BSS end.  Never moves downward; used to anchor the heap MmapRegion.
    ///
    /// Reference: Linux brk(2).
    pub brk_base: u64,

    /// Current program break (heap end).
    ///
    /// Tracks the current top of the heap as set by `brk()`.  A zero value
    /// means brk has never been called for this process.
    ///
    /// Reference: Linux brk(2).
    pub brk_current: u64,
}

impl Process {
    /// Allocate and initialise a new process struct.
    ///
    /// The process is created in `ProcessState::Ready` with:
    ///   - All signals pending = 0 (no pending signals).
    ///   - All signal handlers = `SignalAction::Default`.
    ///   - `cpu_context` zeroed — the caller must configure it before scheduling.
    ///   - No user page table — the caller must install one for EL0 processes.
    ///
    /// Returns `None` if the kernel stack allocation fails (OOM).
    pub fn new(pid: Pid, parent_pid: Option<Pid>) -> Option<Self> {
        let kernel_stack = KernelStack::allocate()?;
        let pid_u32 = pid.index as u32;

        // Apply a small random offset to the mmap base so that each process
        // gets a distinct mmap region layout.  We use CNTPCT_EL0 (physical
        // counter) XOR'd with the PID, then mask to page-aligned multiples of
        // up to 256 MiB (65536 pages of 4 KiB = 0x10000 * 0x1000 = 256 MiB).
        //
        // This is the same entropy source the stack ASLR uses; good enough for
        // a probabilistic mitigation.
        //
        // Reference: ARM ARM DDI 0487 §D14.8.22 (CNTPCT_EL0).
        let mmap_aslr_offset = {
            let cntpct: u64;
            unsafe { core::arch::asm!("mrs {}, cntpct_el0", out(reg) cntpct, options(nostack, nomem)) };
            // Mix in the PID so two processes created in rapid succession differ.
            let mixed = cntpct ^ (pid_u32 as u64).wrapping_mul(0x9e3779b97f4a7c15);
            // Keep bits [27:12] (pages 0–65535) → page-aligned offset 0–255 MiB.
            (mixed & 0xFFFF) << 12
        };

        Some(Self {
            pid,
            parent_pid,
            state: ProcessState::Ready,
            nice: NICE_DEFAULT,
            pgid: pid_u32,
            sid: pid_u32,
            resource_limits: ResourceLimits::default_limits(),
            umask: 0o022,
            environ: alloc::vec::Vec::new(),
            cpu_context: CpuContext::zero(),
            page_table: None,
            kernel_stack,
            pending_signals: AtomicU64::new(0),
            signal_mask: 0,
            sigsuspend_saved_mask: None,
            poll_sequence: None,
            poll_keys: alloc::vec::Vec::new(),
            poll_wakeups: 0,
            signal_handlers: [SignalAction::Default; SIGNAL_COUNT],
            signal_stack: None,
            on_signal_stack: false,
            user_ticks: 0,
            children_user_ticks: 0,
            children_sys_ticks: 0,
            exit_code: 0,
            mmap_next_va: MMAP_USER_BASE + mmap_aslr_offset,
            mmap_regions: alloc::collections::BTreeMap::new(),
            cwd_path: alloc::string::String::from("/"),
            job_control_report: None,
            name: [0u8; 16],
            tgid: pid_u32,
            tls_base: 0,
            is_thread: false,
            address_space_owner: None,
            in_uninterruptible_wait: false,
            capabilities: 0,
            sys_time_ticks: 0,
            // bzinit (PID 1) boots with full trust — it distributes narrower
            // permission sets to its children.  All other processes start with
            // empty sets (Tier-4 transitional mode) until exec() resolves their tier.
            granted_permissions: if pid.index == 1 {
                alloc::vec![crate::permission::PathPattern::wildcard()]
            } else {
                Vec::new()
            },
            granted_actions: if pid.index == 1 {
                alloc::vec![
                    crate::permission::ActionPermission::MountFilesystem,
                    crate::permission::ActionPermission::LoadKernelDriver,
                    crate::permission::ActionPermission::ModifyNetworkConfig,
                    crate::permission::ActionPermission::InstallPackage,
                    crate::permission::ActionPermission::ModifyKernelParams,
                ]
            } else {
                Vec::new()
            },
            uid: 1000,
            gid: 1000,
            euid: 1000,
            egid: 1000,
            suid: 1000,
            sgid: 1000,
            supplemental_groups: [0u32; 16],
            ngroups: 0,
            alarm_deadline_tick: 0,
            file_descriptor_table: Arc::new(SpinLock::new(FileDescriptorTable::new_with_tty())),
            clear_child_tid: 0,
            robust_list_head: 0,
            brk_base: 0,
            brk_current: 0,
        })
    }

    // -----------------------------------------------------------------------
    // Signal helpers
    // -----------------------------------------------------------------------

    /// Deliver signal `signum` to this process.
    ///
    /// May be called from IRQ context. Sets bit `signum` in `pending_signals`
    /// atomically. The signal is delivered (handler called) the next time this
    /// process returns from a syscall or exception.
    ///
    /// Returns `false` if `signum` is out of range [1, SIGNAL_COUNT).
    pub fn send_signal(&self, signum: u8) -> bool {
        if signum == 0 || signum as usize >= SIGNAL_COUNT {
            return false;
        }
        self.pending_signals.fetch_or(1u64 << signum, Ordering::AcqRel);
        true
    }

    /// Pop the lowest-numbered pending, unblocked signal, clearing its pending bit.
    ///
    /// Returns `None` if no signals are pending.
    ///
    /// Must be called from process context only (not from IRQ handlers).
    /// The load+clear is not a single atomic step; this is safe only when
    /// no other code can concurrently call `take_pending_signal` for the
    /// same process (enforced by the scheduler: only the running process
    /// calls this method).
    pub fn take_pending_signal(&self) -> Option<u8> {
        let pending = self.pending_signals.load(Ordering::Acquire) & !self.signal_mask;
        if pending == 0 {
            return None;
        }
        let signum = pending.trailing_zeros() as u8;
        self.pending_signals
            .fetch_and(!(1u64 << signum), Ordering::AcqRel);
        Some(signum)
    }

    /// True when a pending, unblocked signal would run a handler, stop or end
    /// the process. A blocking system call must return EINTR in that case;
    /// `dispatch` restarts it when the process was only stopped.
    pub fn has_actionable_signal(&self) -> bool {
        let mut pending = self.pending_signals.load(Ordering::Acquire) & !self.signal_mask;
        while pending != 0 {
            let signal_number = pending.trailing_zeros() as usize;
            pending &= pending - 1;
            match self.signal_handlers[signal_number] {
                SignalAction::Ignore => {}
                SignalAction::Default if DEFAULT_IGNORED_SIGNALS_MASK & (1 << signal_number) != 0 => {}
                _ => return true,
            }
        }
        false
    }

    /// Set the short process name (procfs `comm`) from an executable path.
    /// Remove `[start, end)` from this address space: regions are trimmed or
    /// split, and every page mapped there is unmapped, dropping this
    /// address space's reference to its frame (a frame still shared with
    /// another process after `fork` stays allocated for it). Pages mapped by
    /// the ELF loader, which have no region, are unmapped too.
    ///
    /// `munmap` and `mmap(MAP_FIXED)` use it. Call it on the address-space
    /// owner (`Scheduler::current_address_space_mut`), never on a thread.
    pub fn unmap_range(&mut self, start: u64, end: u64, allocator: &mut crate::memory::PhysicalAllocator) {
        let overlapping: alloc::vec::Vec<u64> = self.mmap_regions.values()
            .filter(|region| region.base < end && region.base + region.length > start)
            .map(|region| region.base)
            .collect();
        for base in overlapping {
            let Some(region) = self.mmap_regions.remove(&base) else { continue };
            let region_end = region.base + region.length;
            if region.base < start {
                self.mmap_regions.insert(region.base, region.slice(region.base, start));
            }
            if region_end > end {
                self.mmap_regions.insert(end, region.slice(end, region_end));
            }
        }
        if let Some(page_table) = self.page_table.as_mut() {
            let page_size = crate::memory::physical::read_page_size();
            let pages = ((end - start) / page_size) as usize;
            page_table.unmap_range(crate::memory::VirtualAddress::new(start), pages, page_size, allocator);
        }
    }

    pub fn set_name_from_path(&mut self, path: &str) {
        let base = path.rsplit('/').next().unwrap_or(path).as_bytes();
        let len = base.len().min(self.name.len() - 1);
        self.name = [0; 16];
        self.name[..len].copy_from_slice(&base[..len]);
    }

    /// Register a signal disposition.
    ///
    /// Validates that `signum` is in range [1, SIGNAL_COUNT) and that any
    /// handler VA is below `USER_ADDR_LIMIT`.
    pub fn set_signal_handler(
        &mut self,
        signum: u8,
        action: SignalAction,
    ) -> Result<(), SignalError> {
        if signum == 0 || signum as usize >= SIGNAL_COUNT {
            return Err(SignalError::InvalidSignalNumber);
        }
        if let SignalAction::Handler { va: virtual_address, .. } = action {
            if virtual_address >= USER_ADDR_LIMIT {
                return Err(SignalError::HandlerInKernelSpace);
            }
        }
        self.signal_handlers[signum as usize] = action;
        Ok(())
    }
}

// ---------------------------------------------------------------------------
// Error types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalError {
    /// Signal number is 0 or >= SIGNAL_COUNT.
    InvalidSignalNumber,
    /// Handler virtual address is in kernel space (>= USER_ADDR_LIMIT).
    HandlerInKernelSpace,
}

// ---------------------------------------------------------------------------
// Context switch — extern "C" symbols from process/context_switch.S
// ---------------------------------------------------------------------------

extern "C" {
    /// Switch CPU context from `from` to `to`.
    ///
    /// Saves the callee-saved registers (x19–x30) and SP of the process
    /// whose context is at `*from`, then restores them from `*to`, and
    /// returns into the saved link register (x30) of `to`.
    ///
    /// # Safety
    /// - Both pointers must be valid, 8-byte-aligned `CpuContext` structs.
    /// - Must be called with IRQs disabled (DAIF.I = 1).
    /// - `from` must be the currently running process's `cpu_context`.
    /// - `to` must have a valid `stack_pointer` and `link_register`.
    /// - The caller must not assume any caller-saved registers survive
    ///   across this call (the CPU will be running `to`'s code after `ret`).
    pub fn context_switch(from: *mut CpuContext, to: *const CpuContext);

    /// Entry trampoline for new EL0 processes.
    ///
    /// Called as the first "return address" from `context_switch` for a
    /// freshly created user process. SP must point to an `ExceptionFrame`
    /// placed at the top of the kernel stack by `fork()` or `exec()`.
    ///
    /// Restores all GPRs, ELR_EL1, SPSR_EL1, and SP_EL0 from the frame,
    /// then executes `eret` to enter EL0.
    ///
    /// Never returns to the kernel (it erets to user space).
    pub fn process_entry_trampoline_el0();
}
