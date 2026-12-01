// scheduler/mod.rs — Round-robin process scheduler for Bazzulto OS.
//
// Design:
//   - ProcessPool: a Vec<ProcessSlot> that grows up to PID_MAX = 32768 slots.
//     Each slot is either Empty or Occupied(Box<Process>). Slot 0 is the idle
//     process (always occupied, never reused).
//   - RunQueue: a VecDeque<Pid> for O(1) push_back/pop_front.
//   - Scheduling policy: round-robin, non-preemptive within the kernel.
//     The timer IRQ calls `schedule()` to yield to the next ready process.
//   - Single global SCHEDULER protected by interrupt disabling (single-core).
//
// Linux reference:
//   Completely Fair Scheduler (CFS) — vruntime, red-black tree run queue.
//   We implement a simpler O(1) round-robin as a correct baseline.
//
// Locking:
//   Interrupts must be disabled (DAIF.I = 1) before accessing the scheduler.
//   On SMP this becomes a spinlock; for now the invariant is documented and
//   enforced with a debug_assert on the DAIF register.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, Ordering};

use crate::arch::arm64::exceptions::{fork_child_resume, ExceptionFrame, FP_STATE_BYTES};
use crate::process::{
    context_switch, process_entry_trampoline_el0, CpuContext, MmapRegion, Pid,
    JobControlReport, Process, ProcessState, ResourceLimits, SignalAction,
    MMAP_MAX_REGIONS, NICE_DEFAULT, PRIORITY_LEVELS, SIGNAL_COUNT,
    nice_to_priority_level,
};
use crate::smp::{self, MAX_CPUS};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Which children a `waitpid` call accepts (POSIX.1-2017 waitpid(2) `pid`).
#[derive(Clone, Copy)]
pub enum WaitTarget {
    Any,
    Process(Pid),
    Group(u32),
}

impl WaitTarget {
    fn matches(self, process: &Process) -> bool {
        match self {
            WaitTarget::Any => true,
            WaitTarget::Process(pid) => process.pid == pid,
            WaitTarget::Group(pgid) => process.pgid == pgid,
        }
    }
}

/// Maximum number of processes, matching Linux PID_MAX_DEFAULT.
///
/// Reference: Linux kernel/pid.h PID_MAX_DEFAULT = 32768.
/// macOS uses ~99999; Windows ~65536. We match Linux's conservative default.
pub const PID_MAX: usize = 32768;

// ---------------------------------------------------------------------------
// ProcessSlot
// ---------------------------------------------------------------------------

enum ProcessSlot {
    /// This slot in the pool is unoccupied and available for allocation.
    Empty,
    /// The slot holds a live (or zombie) process.
    Occupied(Box<Process>),
}

// ---------------------------------------------------------------------------
// ProcessPool
// ---------------------------------------------------------------------------

/// Sparse pool of all processes indexed by PID slot.
///
/// Grows lazily from 0 to PID_MAX entries. Slot 0 is pre-populated by
/// `ProcessPool::init()` with the idle process and never reused.
///
/// PID allocation strategy:
///   - Linear scan starting from `next_search_index` (wraps at PID_MAX).
///   - This matches the POSIX requirement that PIDs are not immediately
///     reused, and the generation counter in Pid provides ABA safety.
struct ProcessPool {
    slots: Vec<ProcessSlot>,
    /// Next slot index to check during PID allocation (not the next PID).
    next_search_index: usize,
    /// Total processes currently alive (not Zombie or Empty).
    alive_count: usize,
}

impl ProcessPool {
    const fn empty() -> Self {
        Self {
            slots: Vec::new(),
            next_search_index: 1, // skip idle (slot 0)
            alive_count: 0,
        }
    }

    /// Populate slot 0 with the idle process.
    ///
    /// Must be called exactly once during scheduler init.
    fn init_idle(&mut self) -> Option<()> {
        let idle_pid = Pid::IDLE;
        let mut idle = Process::new(idle_pid, None)?;
        idle.state = ProcessState::Running; // idle starts as the running process
        self.slots.push(ProcessSlot::Occupied(Box::new(idle)));
        self.alive_count += 1;
        Some(())
    }

    /// Allocate the next free slot and return a Pid for it.
    ///
    /// Grows `slots` if necessary. Returns `None` if the pool is at PID_MAX.
    fn allocate_slot(&mut self) -> Option<Pid> {
        let pool_len = self.slots.len();

        // Search from next_search_index forward (wrapping).
        for offset in 0..PID_MAX {
            let index = (self.next_search_index + offset) % PID_MAX;

            if index == 0 {
                continue; // slot 0 is the idle process — never reallocated
            }

            if index < pool_len {
                if matches!(self.slots[index], ProcessSlot::Empty) {
                    self.next_search_index = (index + 1) % PID_MAX;
                    // Generation is stored per-slot so that a reused index
                    // gets a different generation. We derive it from the
                    // previous occupant, but since the slot is Empty now we
                    // just use 0 — the caller embeds the generation in the Pid.
                    // For simplicity in Fase 4: generation always starts at 1
                    // (0 is reserved for the idle process).
                    return Some(Pid::new(index as u16, 1));
                }
            } else {
                // Grow the pool (lazy allocation).
                if index >= PID_MAX {
                    return None;
                }
                // Fill any gap between pool_len and index with Empty slots.
                while self.slots.len() <= index {
                    self.slots.push(ProcessSlot::Empty);
                }
                self.next_search_index = (index + 1) % PID_MAX;
                return Some(Pid::new(index as u16, 1));
            }
        }

        None // pool is full
    }

    /// Place `process` into its slot (slot must currently be Empty or growing).
    fn insert(&mut self, process: Box<Process>) {
        let index = process.pid.index as usize;
        while self.slots.len() <= index {
            self.slots.push(ProcessSlot::Empty);
        }
        self.slots[index] = ProcessSlot::Occupied(process);
        self.alive_count += 1;
    }

    /// Get a shared reference to a process by Pid.
    ///
    /// Returns `None` if the slot is empty or the generation does not match.
    fn get(&self, pid: Pid) -> Option<&Process> {
        let index = pid.index as usize;
        match self.slots.get(index)? {
            ProcessSlot::Occupied(process) if process.pid == pid => Some(process),
            _ => None,
        }
    }

    /// Get a mutable reference to a process by Pid.
    fn get_mut(&mut self, pid: Pid) -> Option<&mut Process> {
        let index = pid.index as usize;
        match self.slots.get_mut(index)? {
            ProcessSlot::Occupied(process) if process.pid == pid => Some(process),
            _ => None,
        }
    }

    /// Get a shared reference to a process by slot index (raw u16 index, not Pid).
    ///
    /// Used by `ProcPidDirInode::lookup("comm")` to read process names for /proc.
    pub fn get_by_index(&self, index: usize) -> Option<&Process> {
        match self.slots.get(index)? {
            ProcessSlot::Occupied(process) => Some(process),
            _ => None,
        }
    }

    /// Release the slot occupied by `pid`, freeing all its resources.
    ///
    /// The `Box<Process>` is dropped here, which frees the kernel stack and
    /// page table. Returns the process's exit code.
    fn free_slot(&mut self, pid: Pid) -> Option<i32> {
        let index = pid.index as usize;
        let slot = self.slots.get_mut(index)?;
        if let ProcessSlot::Occupied(process) = slot {
            if process.pid != pid {
                return None;
            }
            let exit_code = process.exit_code;
            *slot = ProcessSlot::Empty;
            self.alive_count = self.alive_count.saturating_sub(1);
            Some(exit_code)
        } else {
            None
        }
    }
}

// ---------------------------------------------------------------------------
// RunQueue — multilevel priority queue
// ---------------------------------------------------------------------------

/// Multilevel round-robin run queue with 40 priority levels.
///
/// Level 0 = nice -20 (highest priority), level 39 = nice 19 (lowest).
/// Within each level, scheduling is FIFO (first-in, first-out) for fairness.
///
/// The scheduler always picks the highest non-empty level (lowest level index).
/// This matches Linux's O(1) scheduler concept before CFS replaced it.
///
/// Reference: Linux kernel/sched/rt.c (multilevel priority bitmap concept).
struct RunQueue {
    /// Per-level FIFO queues.
    levels: [VecDeque<Pid>; PRIORITY_LEVELS],
    /// Bitmap of non-empty levels. Bit N = 1 means level N has ready PIDs.
    ///
    /// Using a u64 — sufficient for 40 levels (bits 0–39).
    non_empty_mask: u64,
}

impl RunQueue {
    fn empty() -> Self {
        // VecDeque is not Copy, so we cannot use array initializer syntax.
        // Initialize with a fixed-size array using Default.
        Self {
            levels: core::array::from_fn(|_| VecDeque::new()),
            non_empty_mask: 0,
        }
    }

    /// Enqueue `pid` at the priority level derived from `nice`.
    fn push_with_nice(&mut self, pid: Pid, nice: i8) {
        let level = nice_to_priority_level(nice);
        self.levels[level].push_back(pid);
        self.non_empty_mask |= 1u64 << level;
    }

    /// Enqueue `pid` at the default priority level (nice 0).
    fn push(&mut self, pid: Pid) {
        self.push_with_nice(pid, NICE_DEFAULT);
    }

    /// Dequeue the highest-priority ready PID (lowest level index).
    fn pop(&mut self) -> Option<Pid> {
        // Find the lowest set bit = highest priority non-empty level.
        if self.non_empty_mask == 0 {
            return None;
        }
        let level = self.non_empty_mask.trailing_zeros() as usize;
        let pid = self.levels[level].pop_front();
        if self.levels[level].is_empty() {
            self.non_empty_mask &= !(1u64 << level);
        }
        pid
    }

    /// Total number of PIDs across all priority levels.
    fn total_len(&self) -> usize {
        self.levels.iter().map(|level_queue| level_queue.len()).sum()
    }

    /// Pop from the lowest-priority non-empty level (highest level index).
    ///
    /// Used by work stealing to take work that is least likely to be
    /// cache-hot on the victim CPU.
    fn pop_lowest_priority(&mut self) -> Option<Pid> {
        // Scan from the highest level index downward.
        for level_index in (0..PRIORITY_LEVELS).rev() {
            if !self.levels[level_index].is_empty() {
                let pid = self.levels[level_index].pop_front();
                if self.levels[level_index].is_empty() {
                    self.non_empty_mask &= !(1u64 << level_index);
                }
                return pid;
            }
        }
        None
    }

    /// Remove `pid` from whichever level it is in (O(n) scan, used rarely).
    fn remove(&mut self, pid: Pid) {
        for (level_index, level_queue) in self.levels.iter_mut().enumerate() {
            let before = level_queue.len();
            level_queue.retain(|entry| *entry != pid);
            if level_queue.len() < before && level_queue.is_empty() {
                self.non_empty_mask &= !(1u64 << level_index);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Scheduler
// ---------------------------------------------------------------------------

pub struct Scheduler {
    pool: ProcessPool,
    /// Per-CPU run queues.
    ///
    /// Each CPU core dequeues from its own slot and, when empty, steals from
    /// the busiest other core's queue (work stealing).
    run_queues: [RunQueue; MAX_CPUS],
    /// PID currently executing on each CPU core.
    ///
    /// Indexed by cpu_id. Invariant: the named process has state Running.
    current_pids: [Pid; MAX_CPUS],
    /// PID of the system init process (bzinit, PID 1).
    ///
    /// Orphaned processes are reparented to this process so their zombie
    /// slots are reaped when bzinit calls wait(-1) in its supervisor loop.
    /// Set by `set_init_pid()` after bzinit is spawned.
    init_pid: Option<Pid>,
}

impl Scheduler {
    fn new() -> Self {
        Self {
            pool: ProcessPool::empty(),
            run_queues: core::array::from_fn(|_| RunQueue::empty()),
            current_pids: [Pid::IDLE; MAX_CPUS],
            init_pid: None,
        }
    }

    /// Return the cpu_id of the calling core, clamped to [0, MAX_CPUS).
    ///
    /// If TPIDR_EL1 has not been set yet (early boot, before per_cpu_init),
    /// `current_cpu()` may return a zeroed struct — cpu_id 0. The `.min` clamp
    /// ensures we never index out of bounds regardless.
    fn current_cpu_id() -> usize {
        // SAFETY: We only read cpu_id from the PerCpuData; even if TPIDR_EL1
        // is zero early in boot, the worst case is cpu_id 0, which is valid.
        let raw_cpu_id = unsafe { smp::current_cpu() }.cpu_id as usize;
        raw_cpu_id.min(MAX_CPUS - 1)
    }

    /// Register `pid` as the system init process (bzinit).
    ///
    /// Must be called once, immediately after bzinit is spawned at boot.
    /// After this call, orphaned processes are reparented to `pid` rather
    /// than being freed immediately.
    pub fn set_init_pid(&mut self, pid: Pid) {
        self.init_pid = Some(pid);
    }

    /// Initialise the scheduler with the idle process.
    ///
    /// Must be called before any other scheduler function.
    /// The idle process is a minimal kernel task (no user address space)
    /// that runs when no other process is ready.  It executes `wfe` in a loop.
    ///
    /// Returns `None` if the kernel heap cannot satisfy the idle process allocation.
    fn init(&mut self) -> Option<()> {
        self.pool.init_idle()?;
        // All CPUs start on the idle process.
        self.current_pids = [Pid::IDLE; MAX_CPUS];
        Some(())
    }

    // -----------------------------------------------------------------------
    // Process creation
    // -----------------------------------------------------------------------

    /// Allocate a new process slot and create a process struct.
    ///
    /// The process is not yet ready to run — the caller must:
    ///   1. Install a user page table (`process.page_table = Some(pt)`).
    ///   2. Set up the kernel stack (place ExceptionFrame, configure CpuContext).
    ///   3. Call `make_ready(pid)` to enqueue the process.
    ///
    /// Returns `None` if PID_MAX is reached or the heap is out of memory.
    pub fn create_process(&mut self, parent_pid: Option<Pid>) -> Option<Pid> {
        let pid = self.pool.allocate_slot()?;
        let process = Box::new(Process::new(pid, parent_pid)?);
        let pid = process.pid;
        self.pool.insert(process);
        Some(pid)
    }

    /// Move a process from Ready (not enqueued) to Ready (enqueued in run queue).
    ///
    /// Uses load-balanced placement: the process goes to the CPU whose run
    /// queue is currently shortest.
    pub fn make_ready(&mut self, pid: Pid) {
        if let Some(process) = self.pool.get_mut(pid) {
            let nice = process.nice;
            process.state = ProcessState::Ready;
            self.enqueue_load_balanced_with_nice(pid, nice);
        }
    }

    /// Enqueue `pid` on the current CPU's run queue.
    ///
    /// In single-core mode (the only mode currently supported), this always
    /// targets CPU 0.  The previous load-balanced implementation distributed
    /// PIDs across `MAX_CPUS` queues, but only CPU 0 is active — processes
    /// placed on other queues were never dequeued (work stealing only triggers
    /// when the local queue is empty, which rarely happens when other processes
    /// are already running on CPU 0).
    fn enqueue_load_balanced_with_nice(&mut self, pid: Pid, nice: i8) {
        let target_cpu = Self::current_cpu_id();
        self.run_queues[target_cpu].push_with_nice(pid, nice);
    }

    // -----------------------------------------------------------------------
    // Scheduling
    // -----------------------------------------------------------------------

    /// Schedule on the current CPU.
    ///
    /// Convenience wrapper for call sites that do not need to specify the
    /// CPU explicitly (syscall handlers, IRQ handlers).
    ///
    /// # Safety
    /// Must be called with IRQs disabled.
    pub unsafe fn schedule(&mut self) {
        let cpu_id = Self::current_cpu_id();
        self.schedule_on_core(cpu_id);
    }

    /// Select the next process on `cpu_id` and switch to it.
    ///
    /// Called from the timer IRQ handler (with IRQs disabled) and from
    /// blocking syscalls (yield, wait, read on empty pipe).
    ///
    /// Behaviour:
    ///   1. Re-enqueue the current process for this core if still Running.
    ///   2. CPU 0 wakes sleeping processes (one designated waker avoids races).
    ///   3. Pop from this CPU's local run queue.
    ///   4. If empty, attempt work stealing from the busiest other queue.
    ///   5. Fall back to the idle process if nothing is available.
    ///   6. Perform a context switch into the selected process.
    ///
    /// # Safety
    /// Must be called with IRQs disabled. The caller is responsible for
    /// re-enabling IRQs after this returns (which may be in the context of
    /// a different process).
    pub unsafe fn schedule_on_core(&mut self, cpu_id: usize) {
        let from_pid = self.current_pids[cpu_id];

        // CPU 0 is responsible for waking sleeping processes.
        //
        // Having a single designated waker avoids a race where multiple cores
        // simultaneously scan the pool and each enqueue the same PID.
        if cpu_id == 0 {
            let now_tick = crate::platform::qemu_virt::timer::current_tick();
            let mut wakeup_pids: alloc::vec::Vec<Pid> = alloc::vec::Vec::new();
            for slot in &self.pool.slots {
                if let ProcessSlot::Occupied(process) = slot {
                    if let ProcessState::Sleeping { wake_at_tick } = process.state {
                        if now_tick >= wake_at_tick {
                            wakeup_pids.push(process.pid);
                        }
                    }
                }
            }
            for pid in wakeup_pids {
                if let Some(process) = self.pool.get_mut(pid) {
                    let nice = process.nice;
                    process.state = ProcessState::Ready;
                    self.enqueue_load_balanced_with_nice(pid, nice);
                }
            }
            // A readiness change whose producer could not take this lock
            // (it ran inside it) reaches its pollers here, on the next tick.
            crate::fs::poll::take_deferred_keys(|key| self.wake_pollers(key));

            // Deliver SIGALRM to any process whose alarm deadline has passed.
            //
            // CPU 0 is the designated SIGALRM dispatcher — same reasoning as the
            // sleep-wake logic above: a single scanner avoids duplicate delivery.
            //
            // Reference: POSIX.1-2017 `alarm(2)`.
            let mut alarm_pids: alloc::vec::Vec<Pid> = alloc::vec::Vec::new();
            for slot in &self.pool.slots {
                if let ProcessSlot::Occupied(process) = slot {
                    if process.alarm_deadline_tick != 0
                        && now_tick >= process.alarm_deadline_tick
                    {
                        alarm_pids.push(process.pid);
                    }
                }
            }
            for pid in alarm_pids {
                if let Some(process) = self.pool.get_mut(pid) {
                    process.alarm_deadline_tick = 0;
                }
                // Wakes a process blocked in pause(), sigsuspend() or a sleep.
                self.send_signal_to(pid, 14); // SIGALRM
            }
        }

        // Re-enqueue the current process on its local queue if still runnable.
        if let Some(current) = self.pool.get_mut(from_pid) {
            if current.state == ProcessState::Running {
                let nice = current.nice;
                current.state = ProcessState::Ready;
                if from_pid != Pid::IDLE {
                    self.run_queues[cpu_id].push_with_nice(from_pid, nice);
                }
            }
            // Blocked / Waiting / Sleeping / Stopped / Zombie: do not re-enqueue.
        }

        // Pick the next process: local queue → steal → idle.
        let to_pid = self.run_queues[cpu_id]
            .pop()
            .or_else(|| self.steal_work(cpu_id))
            .unwrap_or(Pid::IDLE);

        if to_pid == from_pid {
            // Only one runnable process: restore state and return without switching.
            if let Some(process) = self.pool.get_mut(from_pid) {
                process.state = ProcessState::Running;
            }
            return;
        }

        self.save_outgoing_tls(from_pid);

        // Activate the incoming task's address space (TTBR0) and fetch its TLS.
        let next_tls_base = self.activate_incoming(to_pid);

        self.current_pids[cpu_id] = to_pid;

        // Restore TLS base for the incoming process/thread.
        //
        // Writing TPIDR_EL0 here ensures the correct TLS pointer is visible in
        // user space from the very first instruction after eret.
        //
        // Reference: ARM ARM DDI 0487 D13.2.116 "TPIDR_EL0".
        // SAFETY: TPIDR_EL0 is a user-opaque register; writing it from EL1 is
        // always safe. IRQs are disabled at this point.
        core::arch::asm!(
            "msr tpidr_el0, {tls}",
            tls = in(reg) next_tls_base,
            options(nostack, nomem),
        );

        // Perform the actual context switch.
        //
        // We obtain raw pointers to CpuContext inside the pool.  The pool Vec
        // does not move during context_switch (no allocation can happen while
        // IRQs are off and we hold the scheduler state).  The from/to pointers
        // are into two distinct elements.
        let from_ctx: *mut CpuContext = {
            match self.pool.get_mut(from_pid) {
                Some(process) => &mut process.cpu_context as *mut CpuContext,
                None => {
                    crate::drivers::uart::puts("[sched] schedule_on_core: from_pid not in pool idx=");
                    crate::drivers::uart::put_hex(from_pid.index as u64);
                    crate::drivers::uart::puts("\r\n");
                    panic!("schedule_on_core: from_pid not in pool");
                }
            }
        };
        let to_ctx: *const CpuContext = {
            match self.pool.get(to_pid) {
                Some(process) => &process.cpu_context as *const CpuContext,
                None => {
                    crate::drivers::uart::puts("[sched] schedule_on_core: to_pid not in pool idx=");
                    crate::drivers::uart::put_hex(to_pid.index as u64);
                    crate::drivers::uart::puts("\r\n");
                    panic!("schedule_on_core: to_pid not in pool");
                }
            }
        };

        // Release the scheduler spinlock BEFORE the context switch.
        //
        // context_switch() does not return immediately on this stack — it
        // returns later when another core (or a timer IRQ) switches back to
        // the current process.  If we kept the lock across the switch, the
        // lock would remain held from this core's perspective until the
        // process resumes, blocking all other cores from scheduling.
        scheduler_raw_lock_release();

        context_switch(from_ctx, to_ctx);

        // Reacquire the lock after returning from context_switch.
        //
        // Execution resumes here when this process is scheduled back in by
        // any core.  We re-take the lock so that the invariant "lock is held
        // while inside with_scheduler" holds when with_scheduler's epilogue
        // runs after we return.
        scheduler_raw_lock_acquire();

        // After context_switch returns we are running in a (potentially
        // different) process.  Do not access local variables below this line
        // that were live before the switch — the stack may have changed.
    }

    /// Attempt to steal work from the busiest other CPU's run queue.
    ///
    /// Finds the CPU with the most ready processes and, if it has more than
    /// one, steals the lowest-priority task from it (least cache-hot work).
    /// Returns `None` if no work is available to steal.
    fn steal_work(&mut self, thief_cpu_id: usize) -> Option<Pid> {
        let mut best_cpu: Option<usize> = None;
        let mut best_len: usize = 0;

        for other_cpu in 0..MAX_CPUS {
            if other_cpu == thief_cpu_id {
                continue;
            }
            let queue_len = self.run_queues[other_cpu].total_len();
            if queue_len > best_len {
                best_len = queue_len;
                best_cpu = Some(other_cpu);
            }
        }

        if let Some(source_cpu) = best_cpu {
            // Steal if the victim has any task.  The caller already checked
            // that the local queue is empty (pop() returned None), so migration
            // is necessary to avoid starvation on single-core or when CPUs are
            // idle.  The "> 1" threshold from classic work-stealing literature
            // only applies when the local queue is non-empty; here it is empty.
            if best_len > 0 {
                return self.run_queues[source_cpu].pop_lowest_priority();
            }
        }

        None
    }

    // -----------------------------------------------------------------------
    // fork()
    // -----------------------------------------------------------------------

    /// Clone the current process into a new child.
    ///
    /// Called from `sys_fork()`. The child receives a deep copy of the parent's
    /// user address space. Both parent and child return from fork():
    ///   - Parent returns the child's PID (> 0).
    ///   - Child returns 0 (set in the ExceptionFrame copy on the kernel stack).
    ///
    /// The child's kernel-stack frame is a copy of the parent's ExceptionFrame
    /// at the moment of the syscall, with x0 (return value) set to 0.
    ///
    /// Returns the child Pid on success, or a `ForkError` on failure.
    ///
    /// # Safety
    /// Must be called from process context with IRQs disabled.
    pub unsafe fn fork(&mut self, parent_frame: *const ExceptionFrame) -> Result<Pid, ForkError> {
        let cpu_id = Self::current_cpu_id();
        let parent_pid = self.current_pids[cpu_id];

        // Allocate the child slot.
        let child_pid = self.create_process(Some(parent_pid)).ok_or(ForkError::OutOfPids)?;

        // CoW fork: create child page table sharing physical pages with parent.
        //
        // `cow_copy_user` adds the child as an owner of every frame the parent
        // maps, and marks the parent's private writable pages read-only with
        // the PAGE_COW software bit in both tables. On the first write by
        // either process, the page fault handler gives the writer its own
        // frame. MAP_SHARED anonymous regions stay writable and shared.
        let child_page_table = {
            let parent = self.pool.get_mut(parent_pid).ok_or(ForkError::InternalError)?;
            // Built before entering the allocator: no heap use inside it.
            let shared_ranges: alloc::vec::Vec<(u64, u64)> = parent.mmap_regions.values()
                .filter(|region| region.shared && matches!(region.backing, crate::process::MmapBacking::Anonymous))
                .map(|region| (region.base, region.base + region.length))
                .collect();
            match parent.page_table.as_mut() {
                Some(parent_table) => {
                    let child_table = crate::memory::with_physical_allocator(|phys| {
                        PageTable::cow_copy_user(parent_table, &shared_ranges, phys)
                    })
                    .map_err(|_| ForkError::OutOfMemory)?;
                    Some(Box::new(child_table))
                }
                None => None,
            }
        };

        // Copy mmap state, signal handlers, FD table, cwd, environ, umask,
        // signal stack, identity, and Binary Permission Model sets from parent.
        //
        // POSIX.1-2017 fork(2): "The child process shall have [...] the same
        // real user ID, real group ID, effective user ID, effective group ID,
        // [...] supplementary group IDs [...]".
        let (
            child_mmap_next_va,
            child_mmap_regions,
            child_signal_handlers,
            child_fd_table_arc,
            child_cwd_path,
            child_environ,
            child_umask,
            child_signal_stack,
            child_granted_permissions,
            child_granted_actions,
            child_uid, child_gid, child_euid, child_egid,
            child_suid, child_sgid,
            child_supplemental_groups, child_ngroups,
            child_capabilities,
        ) = {
            let parent = self.pool.get(parent_pid).ok_or(ForkError::InternalError)?;
            let regions = parent.mmap_regions.clone();
            // fork(): deep-clone into an independent FD table (POSIX fork semantics).
            let fd_table_clone = {
                let guard = parent.file_descriptor_table.lock();
                guard.clone_for_fork()
            };
            let child_fd_table_arc = alloc::sync::Arc::new(crate::sync::SpinLock::new(fd_table_clone));
            let cwd_path = parent.cwd_path.clone();
            // POSIX: environ and umask are inherited across fork().
            let environ = parent.environ.clone();
            let umask = parent.umask;
            // signal_stack is inherited; on_signal_stack is NOT (child starts fresh).
            let signal_stack = parent.signal_stack;
            // Binary Permission Model: permissions are inherited across fork().
            let granted_permissions = parent.granted_permissions.clone();
            let granted_actions = parent.granted_actions.clone();
            // POSIX identity: all UID/GID fields inherited.
            let uid = parent.uid;
            let gid = parent.gid;
            let euid = parent.euid;
            let egid = parent.egid;
            let suid = parent.suid;
            let sgid = parent.sgid;
            let supplemental_groups = parent.supplemental_groups;
            let ngroups = parent.ngroups;
            let capabilities = parent.capabilities;
            (parent.mmap_next_va, regions, parent.signal_handlers, child_fd_table_arc,
             cwd_path, environ, umask, signal_stack, granted_permissions, granted_actions,
             uid, gid, euid, egid, suid, sgid, supplemental_groups, ngroups, capabilities)
        };

        let parent_name = self.pool.get(parent_pid).map(|p| p.name).unwrap_or([0; 16]);

        // Build the child's initial kernel stack frame (copy of parent's ExceptionFrame
        // with x0 = 0 for the child's return value from fork).
        // POSIX fork(2): the child stays in the parent's process group and session.
        let (parent_pgid, parent_sid) = {
            let parent = self.pool.get(parent_pid).ok_or(ForkError::InternalError)?;
            (parent.pgid, parent.sid)
        };
        let child = self.pool.get_mut(child_pid).ok_or(ForkError::InternalError)?;

        child.page_table = child_page_table;
        child.pgid = parent_pgid;
        child.sid = parent_sid;
        child.mmap_next_va = child_mmap_next_va;
        child.mmap_regions = child_mmap_regions;
        child.signal_handlers = child_signal_handlers;
        child.file_descriptor_table = child_fd_table_arc;
        child.cwd_path = child_cwd_path;
        child.environ = child_environ;
        child.umask = child_umask;
        child.name = parent_name;
        child.signal_stack = child_signal_stack;
        child.on_signal_stack = false; // child starts outside the alt stack
        // Binary Permission Model: child inherits parent's permission sets.
        child.granted_permissions = child_granted_permissions;
        child.granted_actions = child_granted_actions;
        child.capabilities = child_capabilities;
        // POSIX identity: child inherits all UID/GID fields.
        child.uid = child_uid;
        child.gid = child_gid;
        child.euid = child_euid;
        child.egid = child_egid;
        child.suid = child_suid;
        child.sgid = child_sgid;
        child.supplemental_groups = child_supplemental_groups;
        child.ngroups = child_ngroups;
        // POSIX: pending alarm is not inherited — child starts with no alarm.
        child.alarm_deadline_tick = 0;
        // The child continues in a copy of the parent's thread, so it inherits
        // the live thread pointer (the parent's saved tls_base may be stale).
        core::arch::asm!("mrs {tls}, tpidr_el0", tls = out(reg) child.tls_base, options(nostack, nomem));

        // Place the ExceptionFrame on the child's kernel stack.
        // The frame is a copy of the parent's syscall entry frame, with x0 = 0.
        let frame_dst = (child.kernel_stack.top as usize
            - core::mem::size_of::<ExceptionFrame>()) as *mut ExceptionFrame;
        core::ptr::copy_nonoverlapping(parent_frame, frame_dst, 1);
        // Child's fork() returns 0.
        (*frame_dst).x[0] = 0;

        // The parent's FP/SIMD registers were parked below its frame on entry
        // to the system call; the child gets the same layout and resumes
        // through the same exit path.
        let fp_state_dst = (frame_dst as *mut u8).sub(FP_STATE_BYTES);
        core::ptr::copy_nonoverlapping(
            (parent_frame as *const u8).sub(FP_STATE_BYTES), fp_state_dst, FP_STATE_BYTES,
        );
        child.cpu_context.stack_pointer = fp_state_dst as u64;
        child.cpu_context.link_register = fork_child_resume as u64;

        // Enqueue the child on the least-loaded CPU.
        let child_pid = child.pid;
        let child_nice = child.nice;
        child.state = ProcessState::Ready;
        self.enqueue_load_balanced_with_nice(child_pid, child_nice);

        Ok(child_pid)
    }

    /// Point the user SP of a child that `fork` just built at `user_stack`.
    pub fn set_fork_child_stack(&mut self, child_pid: Pid, user_stack: u64) {
        if let Some(child) = self.pool.get_mut(child_pid) {
            let frame = (child.kernel_stack.top as usize - core::mem::size_of::<ExceptionFrame>())
                as *mut ExceptionFrame;
            // SAFETY: fork placed the child's frame at the top of its kernel stack.
            unsafe { (*frame).sp = user_stack };
        }
    }

    // -----------------------------------------------------------------------
    // clone_thread() — POSIX thread creation (CLONE_VM | CLONE_THREAD)
    // -----------------------------------------------------------------------

    /// Create a new thread that shares the current process's address space.
    ///
    /// Unlike `fork()`, no copy of the page table is made. Both parent and child
    /// point to the same physical TTBR0 root. The child gets:
    ///   - Its own `KernelStack` and `ExceptionFrame`.
    ///   - SP_EL0 = `child_stack` (user-space stack provided by the caller).
    ///   - `tls_base` = `tls` (written into `TPIDR_EL0` on first context switch).
    ///   - `x0 = 0` in the exception frame (thread-create return convention).
    ///   - `is_thread = true` so that `exit()` will not free the page table.
    ///   - `tgid` = parent's `tgid`.
    ///
    /// The parent returns the child's TID.
    ///
    /// # Safety
    /// Must be called from process context with IRQs disabled.
    pub unsafe fn clone_thread(
        &mut self,
        parent_frame: *const ExceptionFrame,
        child_stack: u64,
        tls: u64,
    ) -> Result<Pid, ForkError> {
        let cpu_id = Self::current_cpu_id();
        let parent_pid = self.current_pids[cpu_id];

        // Collect parent data we need before borrowing `child`.
        let (parent_tgid, parent_nice, parent_signal_handlers, parent_fd_table_arc,
             parent_cwd_path, parent_name, parent_signal_mask,
             parent_uid, parent_gid, parent_euid, parent_egid,
             parent_suid, parent_sgid, parent_supplemental_groups, parent_ngroups,
        ) = {
            let parent = self.pool.get(parent_pid).ok_or(ForkError::InternalError)?;
            // clone_thread(): share the SAME FD table (POSIX thread semantics).
            let fd_table_arc = alloc::sync::Arc::clone(&parent.file_descriptor_table);
            let cwd_path = parent.cwd_path.clone();
            (
                parent.tgid,
                parent.nice,
                parent.signal_handlers,
                fd_table_arc,
                cwd_path,
                parent.name,
                parent.signal_mask,
                parent.uid, parent.gid, parent.euid, parent.egid,
                parent.suid, parent.sgid, parent.supplemental_groups, parent.ngroups,
            )
        };

        // Allocate a new process slot for the child thread.
        let address_space_owner = self.address_space_owner(parent_pid);
        let child_pid = self.create_process(Some(parent_pid)).ok_or(ForkError::OutOfPids)?;

        // Configure the child thread.
        let child = self.pool.get_mut(child_pid).ok_or(ForkError::InternalError)?;

        // Threads own no page table: they run on the leader's (see activate_incoming).
        child.address_space_owner = Some(address_space_owner);
        child.is_thread = true;
        child.tgid = parent_tgid;
        child.nice = parent_nice;
        child.tls_base = tls;
        child.signal_handlers = parent_signal_handlers;
        // Threads share the parent's FD table (POSIX requirement).
        child.file_descriptor_table = parent_fd_table_arc;
        child.cwd_path = parent_cwd_path;
        child.name = parent_name;
        child.signal_mask = parent_signal_mask;
        // POSIX threads share the process identity.
        child.uid = parent_uid;
        child.gid = parent_gid;
        child.euid = parent_euid;
        child.egid = parent_egid;
        child.suid = parent_suid;
        child.sgid = parent_sgid;
        child.supplemental_groups = parent_supplemental_groups;
        child.ngroups = parent_ngroups;

        // Place the ExceptionFrame on the child's kernel stack.
        // Copy from parent's frame, then patch child-specific fields.
        let frame_destination = (child.kernel_stack.top as usize
            - core::mem::size_of::<ExceptionFrame>()) as *mut ExceptionFrame;
        core::ptr::copy_nonoverlapping(parent_frame, frame_destination, 1);

        // Child's clone() returns 0 (thread-create convention).
        (*frame_destination).x[0] = 0;

        // Set the child's user-space stack pointer to the caller-provided stack.
        (*frame_destination).sp = child_stack;

        // Configure the child's kernel-mode context.
        child.cpu_context.stack_pointer = frame_destination as u64;
        child.cpu_context.link_register = process_entry_trampoline_el0 as u64;

        // Enqueue the child on the least-loaded CPU.
        let child_pid = child.pid;
        let child_nice = child.nice;
        child.state = ProcessState::Ready;
        self.enqueue_load_balanced_with_nice(child_pid, child_nice);

        Ok(child_pid)
    }

    // -----------------------------------------------------------------------
    // exit() and wait()
    // -----------------------------------------------------------------------

    /// Mark the current process as a zombie and schedule away.
    ///
    /// Called from `sys_exit()` and from the exception handler for fatal
    /// signals (SIGSEGV, etc.).  The process releases its address space
    /// immediately; the slot is reclaimed when the parent calls `wait()`.
    ///
    /// # Safety
    /// Must be called with IRQs disabled. Does not return.
    pub unsafe fn exit(&mut self, exit_code: i32) -> ! {
        let pid = self.current_pid();
        if !self.pool.get(pid).map_or(false, |process| process.is_thread) {
            self.exit_group(exit_code);
        }
        self.retire_thread(pid, exit_code);
        self.schedule_no_requeue();
        loop {
            core::arch::asm!("wfe");
        }
    }

    /// Turn a thread into a zombie that init reaps. Its address space belongs
    /// to the leader, so nothing else is released here.
    fn retire_thread(&mut self, pid: Pid, exit_code: i32) {
        for queue in self.run_queues.iter_mut() {
            queue.remove(pid);
        }
        let init_pid = self.init_pid;
        if let Some(process) = self.pool.get_mut(pid) {
            process.state = ProcessState::Zombie { exit_code };
            process.exit_code = exit_code;
            process.parent_pid = init_pid;
        }
        self.wake_waiting_parent(pid);
    }

    /// Terminate the whole thread group of the current task (its leader and
    /// every thread). Called for exit_group(), a leader's exit() and fatal signals.
    ///
    /// # Safety
    /// Must be called with IRQs disabled. Does not return.
    // ponytail: assumes no other member of the group is running on another
    // CPU; add an IPI-driven kill before enabling SMP.
    pub unsafe fn exit_group(&mut self, exit_code: i32) -> ! {
        let pid = self.address_space_owner(self.current_pid());

        // A thread of the group sleeping in an uninterruptible wait may own
        // a sleeping lock (a Btrfs volume) or have a disk request in flight;
        // retiring it now would leave that lock taken forever. Wait, one
        // tick at a time, until no such thread remains: each wait ends
        // within one disk operation. Linux likewise lets a thread in D state
        // finish before the group exit completes.
        let me = self.current_pid();
        while self.pool.slots.iter().any(|slot| matches!(slot,
            ProcessSlot::Occupied(process)
                if process.pid != me
                    && process.address_space_owner.unwrap_or(process.pid) == pid
                    && process.in_uninterruptible_wait))
        {
            let wake_at_tick = crate::platform::qemu_virt::timer::current_tick() + 1;
            if let Some(process) = self.pool.get_mut(me) {
                process.state = ProcessState::Sleeping { wake_at_tick };
            }
            self.schedule();
        }

        // Clean up BPM permissiond registration if this is the permissiond process.
        crate::permission::ipc_channel::unregister_permissiond(pid);

        let threads: alloc::vec::Vec<Pid> = self.pool.slots.iter()
            .filter_map(|slot| match slot {
                ProcessSlot::Occupied(process) if process.address_space_owner == Some(pid) => Some(process.pid),
                _ => None,
            })
            .collect();
        for thread in threads {
            self.retire_thread(thread, exit_code);
        }
        for queue in self.run_queues.iter_mut() {
            queue.remove(pid);
        }

        // Free the address space but keep the slot alive (zombie state).
        // Every thread of the group is retired above, so no task runs on this
        // page table any more; it is the last owner of the frames it maps.
        // Leave the table before dropping it: a dropped table is freed at the
        // next allocator entry and must not be live in TTBR0 by then.
        clear_ttbr0();
        if let Some(process) = self.pool.get_mut(pid) {
            process.state = ProcessState::Zombie { exit_code };
            process.exit_code = exit_code;
            process.page_table = None;
            // Drop mmap regions (VAs are in the now-freed page table).
            process.mmap_regions.clear();
        }

        // Reparent this process's children to init (bzinit) so their zombie
        // slots are reaped when bzinit calls wait(-1) in its supervisor loop.
        // Without this, orphans become permanently unreapable zombies.
        if let Some(init_pid) = self.init_pid {
            // Collect children first to avoid borrow conflict during mutation.
            let children: alloc::vec::Vec<Pid> = self.pool.slots.iter()
                .filter_map(|slot| {
                    if let ProcessSlot::Occupied(p) = slot {
                        if p.parent_pid == Some(pid) {
                            return Some(p.pid);
                        }
                    }
                    None
                })
                .collect();

            for child_pid in children {
                if let Some(child) = self.pool.get_mut(child_pid) {
                    child.parent_pid = Some(init_pid);
                }
                // If the child is already a zombie, wake init so it can reap it.
                if let Some(child) = self.pool.get(child_pid) {
                    if matches!(child.state, ProcessState::Zombie { .. }) {
                        self.wake_waiting_parent(child_pid);
                    }
                }
            }
        }

        // Wake any parent waiting on this PID.
        self.wake_waiting_parent(pid);

        // Switch to the next runnable process (never returns here).
        self.schedule_no_requeue();

        // If schedule_no_requeue returns (e.g., only idle is left), halt.
        loop {
            core::arch::asm!("wfe");
        }
    }

    /// Mark `to_pid` running and load the page table it runs on (its own, or
    /// the thread-group leader's for a thread). Returns its TLS base.
    unsafe fn activate_incoming(&mut self, to_pid: Pid) -> u64 {
        let tls = match self.pool.get_mut(to_pid) {
            Some(next) => {
                next.state = ProcessState::Running;
                next.tls_base
            }
            None => return 0,
        };
        let owner = self.address_space_owner(to_pid);
        match self.pool.get(owner).and_then(|process| process.page_table.as_ref()) {
            Some(page_table) => page_table.activate_el0(),
            // Kernel-only task (idle): no user mappings.
            None => clear_ttbr0(),
        }
        tls
    }

    /// PID whose page table and memory map `pid` runs on.
    pub fn address_space_owner(&self, pid: Pid) -> Pid {
        self.pool.get(pid).and_then(|process| process.address_space_owner).unwrap_or(pid)
    }

    /// The process that owns the current task's address space.
    pub fn current_address_space(&self) -> Option<&Process> {
        self.pool.get(self.address_space_owner(self.current_pid()))
    }

    /// Mutable variant of `current_address_space`.
    pub fn current_address_space_mut(&mut self) -> Option<&mut Process> {
        let owner = self.address_space_owner(self.current_pid());
        self.pool.get_mut(owner)
    }

    /// Record the outgoing process's TPIDR_EL0 before another process runs.
    ///
    /// AArch64 userspace sets the thread pointer with a plain `msr tpidr_el0`
    /// (musl's `__set_thread_area`), with no syscall, so the register is the
    /// only source of truth and must be read back on every switch-out.
    unsafe fn save_outgoing_tls(&mut self, from_pid: Pid) {
        let tls: u64;
        core::arch::asm!("mrs {tls}, tpidr_el0", tls = out(reg) tls, options(nostack, nomem));
        if let Some(process) = self.pool.get_mut(from_pid) {
            process.tls_base = tls;
        }
    }

    /// Like `schedule()` but does NOT re-enqueue the current process.
    ///
    /// Used by `exit()` (zombie — must not re-enter the run queue) and by
    /// blocking syscalls (wait, read on empty pipe — caller set state to Blocked).
    ///
    /// # Safety
    /// Must be called with IRQs disabled.
    pub unsafe fn schedule_no_requeue(&mut self) {
        let cpu_id = Self::current_cpu_id();
        let from_pid = self.current_pids[cpu_id];

        let to_pid = self.run_queues[cpu_id]
            .pop()
            .or_else(|| self.steal_work(cpu_id))
            .unwrap_or(Pid::IDLE);

        if to_pid == from_pid {
            // Only idle is running. The idle process itself calls this when
            // it has nothing to do — it will re-enter via the timer IRQ.
            return;
        }

        self.save_outgoing_tls(from_pid);

        // Activate the incoming task's address space (TTBR0) and fetch its TLS.
        let next_tls_base = self.activate_incoming(to_pid);

        self.current_pids[cpu_id] = to_pid;

        // Restore TLS for the incoming process/thread.
        // SAFETY: TPIDR_EL0 is a user-opaque register; EL1 write is always safe.
        core::arch::asm!(
            "msr tpidr_el0, {tls}",
            tls = in(reg) next_tls_base,
            options(nostack, nomem),
        );

        let from_ctx: *mut CpuContext = {
            match self.pool.get_mut(from_pid) {
                Some(process) => &mut process.cpu_context as *mut CpuContext,
                None => {
                    crate::drivers::uart::puts("[sched] schedule_no_requeue: from_pid not in pool idx=");
                    crate::drivers::uart::put_hex(from_pid.index as u64);
                    crate::drivers::uart::puts(" gen=");
                    crate::drivers::uart::put_hex(from_pid.generation as u64);
                    crate::drivers::uart::puts("\r\n");
                    panic!("schedule_no_requeue: from_pid not in pool");
                }
            }
        };
        let to_ctx: *const CpuContext = {
            match self.pool.get(to_pid) {
                Some(process) => &process.cpu_context as *const CpuContext,
                None => {
                    crate::drivers::uart::puts("[sched] schedule_no_requeue: to_pid not in pool idx=");
                    crate::drivers::uart::put_hex(to_pid.index as u64);
                    crate::drivers::uart::puts(" gen=");
                    crate::drivers::uart::put_hex(to_pid.generation as u64);
                    crate::drivers::uart::puts("\r\n");
                    panic!("schedule_no_requeue: to_pid not in pool");
                }
            }
        };

        scheduler_raw_lock_release();
        context_switch(from_ctx, to_ctx);
        scheduler_raw_lock_acquire();
    }

    /// Reap a zombie child of `parent_pid` that `target` accepts and return
    /// its exit code. Returns `None` if there is no such zombie.
    pub fn reap(&mut self, parent_pid: Pid, target: WaitTarget) -> Option<(Pid, i32)> {
        let zombie_pid = self.pool.slots.iter().find_map(|slot| match slot {
            ProcessSlot::Occupied(process)
                if process.parent_pid == Some(parent_pid)
                    && target.matches(process)
                    && matches!(process.state, ProcessState::Zombie { .. }) => Some(process.pid),
            _ => None,
        })?;

        let (user, system) = self.pool.get(zombie_pid).map_or((0, 0), |child| (
            child.user_ticks + child.children_user_ticks,
            child.sys_time_ticks + child.children_sys_ticks,
        ));
        if let Some(parent) = self.pool.get_mut(parent_pid) {
            parent.children_user_ticks += user;
            parent.children_sys_ticks += system;
        }
        let exit_code = self.pool.free_slot(zombie_pid)?;
        Some((zombie_pid, exit_code))
    }

    /// Take a stop or continue report from a child of `parent_pid` that
    /// `target` accepts, when `wanted` lets that kind through.
    pub fn take_job_control_report(
        &mut self,
        parent_pid: Pid,
        target: WaitTarget,
        wanted: impl Fn(JobControlReport) -> bool,
    ) -> Option<(Pid, JobControlReport)> {
        self.pool.slots.iter_mut().find_map(|slot| match slot {
            ProcessSlot::Occupied(process)
                if process.parent_pid == Some(parent_pid) && target.matches(process) =>
            {
                let report = process.job_control_report.filter(|report| wanted(*report))?;
                process.job_control_report = None;
                Some((process.pid, report))
            }
            _ => None,
        })
    }

    /// Return true if `parent_pid` has at least one child process (in any
    /// state, including zombie) that `target` accepts.  Used by `sys_wait` to
    /// distinguish "no such children" (ECHILD) from "not changed yet" (block).
    ///
    /// Reference: POSIX.1-2017 wait(2) — ECHILD if no unwaited children.
    pub fn has_children(&self, parent_pid: Pid, target: WaitTarget) -> bool {
        self.pool.slots.iter().any(|slot| matches!(slot,
            ProcessSlot::Occupied(process)
                if process.parent_pid == Some(parent_pid) && target.matches(process)))
    }

    // -----------------------------------------------------------------------
    // Blocking
    // -----------------------------------------------------------------------

    /// Block the current process and schedule away.
    ///
    /// Sets the current process state to `Blocked` so `schedule_no_requeue`
    /// will not re-enqueue it.  The caller is responsible for calling
    /// `unblock(pid)` when the waited event fires (e.g., from an IRQ handler
    /// or another process writing to a pipe).
    ///
    /// # Safety
    /// Must be called with IRQs disabled.
    pub unsafe fn block_current(&mut self) {
        let cpu_id = Self::current_cpu_id();
        let current_pid = self.current_pids[cpu_id];
        if let Some(process) = self.pool.get_mut(current_pid) {
            process.state = ProcessState::Blocked;
        }
        self.schedule_no_requeue();
    }

    /// Block the current task in an uninterruptible wait (a `sync::Mutex`
    /// or a disk request) and schedule away.
    ///
    /// The state is the ordinary `Blocked`, so a signal still wakes the task;
    /// the caller re-checks its condition and blocks again, which is what
    /// makes the wait uninterruptible. The difference is
    /// `in_uninterruptible_wait`, which keeps `exit_group` from retiring the
    /// task while it may own a lock or a disk request. The caller clears it
    /// with `end_uninterruptible_wait` once its condition holds.
    ///
    /// # Safety
    /// Must be called with IRQs disabled.
    pub unsafe fn block_current_uninterruptible(&mut self) {
        if let Some(process) = self.current_process_mut() {
            process.in_uninterruptible_wait = true;
        }
        self.block_current();
    }

    /// The current task left its uninterruptible wait (see above).
    pub fn end_uninterruptible_wait(&mut self) {
        if let Some(process) = self.current_process_mut() {
            process.in_uninterruptible_wait = false;
        }
    }

    /// True if `pid` names a task that exists and has not exited.
    pub fn is_live_task(&self, pid: Pid) -> bool {
        self.pool.get(pid).is_some_and(|process| !matches!(process.state, ProcessState::Zombie { .. }))
    }

    /// Unblock a process that was previously blocked.
    ///
    /// Adds it back to the run queue.  Safe to call from IRQ context
    /// (no heap allocation, just a push onto the VecDeque).
    pub fn unblock(&mut self, pid: Pid) {
        if let Some(process) = self.pool.get_mut(pid) {
            let is_unblockable = matches!(
                process.state,
                ProcessState::Blocked | ProcessState::Waiting { .. }
            );
            if is_unblockable {
                let nice = process.nice;
                process.state = ProcessState::Ready;
                self.enqueue_load_balanced_with_nice(pid, nice);
            }
        }
    }

    /// Wake every task sleeping in `fs::poll::wait_for_change` that watches
    /// `key` (or watches `ANY_KEY`; `key == ANY_KEY` wakes them all). It
    /// rescans its descriptors and sleeps again if none of them is ready:
    /// an announcement is only a hint that one might be.
    pub fn wake_pollers(&mut self, key: usize) {
        use crate::fs::poll::ANY_KEY;
        if !crate::fs::poll::pollers_waiting() {
            return;
        }
        let woken: alloc::vec::Vec<Pid> = self.pool.slots.iter()
            .filter_map(|slot| match slot {
                ProcessSlot::Occupied(process)
                    if process.poll_sequence.is_some()
                        && matches!(process.state, ProcessState::Blocked | ProcessState::Sleeping { .. })
                        && (key == ANY_KEY || process.poll_keys.iter().any(|&watched| watched == key || watched == ANY_KEY)) =>
                {
                    Some(process.pid)
                }
                _ => None,
            })
            .collect();
        for pid in woken {
            if let Some(process) = self.pool.get_mut(pid) {
                let nice = process.nice;
                process.state = ProcessState::Ready;
                self.enqueue_load_balanced_with_nice(pid, nice);
            }
        }
    }

    /// Transition a process from `Sleeping` (or any non-Running state) to
    /// `Ready` and push it onto the run queue.
    ///
    /// Used by `sys_futex(FUTEX_WAKE)` to wake processes sleeping on a futex
    /// address without requiring them to be in `ProcessState::Blocked`.
    /// Unlike `unblock()`, this works for `Sleeping` state as well.
    pub fn futex_make_ready(&mut self, pid: Pid) {
        if let Some(process) = self.pool.get_mut(pid) {
            match process.state {
                ProcessState::Running | ProcessState::Zombie { .. } => {}
                _ => {
                    let nice = process.nice;
                    process.state = ProcessState::Ready;
                    self.enqueue_load_balanced_with_nice(pid, nice);
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Signal delivery
    // -----------------------------------------------------------------------

    /// Send signal `signum` to the process identified by `pid`.
    ///
    /// Stops take effect when the target next returns to user space
    /// (`stop_current`). Here:
    ///   - a stop signal discards a pending SIGCONT, and SIGCONT discards
    ///     pending stop signals;
    ///   - SIGCONT resumes a `Stopped` process, SIGKILL resumes it to die;
    ///   - a blocked, sleeping or waiting target is woken so that its system
    ///     call can return EINTR.
    ///
    /// Returns `false` if the pid is not found or signum is invalid.
    ///
    /// Reference: POSIX.1-2017 "Signal Generation and Delivery".
    pub fn send_signal_to(&mut self, pid: Pid, signum: u8) -> bool {
        const SIGKILL: u8 = 9;
        const SIGCONT: u8 = 18;

        let process = match self.pool.get_mut(pid) {
            Some(process) if signum != 0 && (signum as usize) < SIGNAL_COUNT => process,
            _ => return false,
        };
        let discarded = if signum == SIGCONT {
            crate::process::STOP_SIGNALS_MASK
        } else if crate::process::STOP_SIGNALS_MASK & (1 << signum) != 0 {
            1 << SIGCONT
        } else {
            0
        };
        process.pending_signals.fetch_and(!discarded, Ordering::AcqRel);
        process.send_signal(signum);

        let resumes_stopped = process.state == ProcessState::Stopped
            && (signum == SIGCONT || signum == SIGKILL);
        if signum == SIGCONT && process.state == ProcessState::Stopped {
            process.job_control_report = Some(JobControlReport::Continued);
        }
        if resumes_stopped || matches!(process.state,
            ProcessState::Blocked | ProcessState::Sleeping { .. } | ProcessState::Waiting { .. })
        {
            let nice = process.nice;
            process.state = ProcessState::Ready;
            self.enqueue_load_balanced_with_nice(pid, nice);
        }
        if resumes_stopped && signum == SIGCONT {
            self.notify_parent_of_job_control(pid);
        }
        true
    }

    /// Stop the current process for `signal` until SIGCONT or SIGKILL, and
    /// tell its parent. Returns once the process runs again.
    ///
    /// # Safety
    /// Must be called with IRQs disabled.
    pub unsafe fn stop_current(&mut self, signal: u8) {
        let pid = self.current_pid();
        if let Some(process) = self.pool.get_mut(pid) {
            process.state = ProcessState::Stopped;
            process.job_control_report = Some(JobControlReport::Stopped { signal });
        }
        self.notify_parent_of_job_control(pid);
        self.schedule_no_requeue();
    }

    /// SIGCHLD to the parent of `pid` and wake it if it waits for `pid`.
    fn notify_parent_of_job_control(&mut self, pid: Pid) {
        const SIGCHLD: u8 = 17;
        if let Some(parent_pid) = self.pool.get(pid).and_then(|process| process.parent_pid) {
            self.send_signal_to(parent_pid, SIGCHLD);
        }
        self.wake_waiting_parent(pid);
    }

    /// Send `signum` to every process in process group `pgid`.
    ///
    /// Used by `kill(-pgid, sig)` and terminal signal delivery (Ctrl+C → SIGINT).
    /// Returns the count of processes that received the signal.
    pub fn send_signal_to_group(&mut self, pgid: u32, signum: u8) -> usize {
        // Collect PIDs first to avoid borrowing issues.
        let mut targets: alloc::vec::Vec<Pid> = alloc::vec::Vec::new();
        for slot in &self.pool.slots {
            if let ProcessSlot::Occupied(process) = slot {
                if process.pgid == pgid {
                    targets.push(process.pid);
                }
            }
        }
        let mut count = 0;
        for pid in targets {
            if self.send_signal_to(pid, signum) {
                count += 1;
            }
        }
        count
    }

    // -----------------------------------------------------------------------
    // mmap helpers — need both scheduler state and physical allocator
    // -----------------------------------------------------------------------

    /// Allocate `pages` anonymous pages and map them into the current process.
    ///
    /// Returns the base virtual address on success or `None` on failure.
    ///
    /// # Safety
    /// Must be called with IRQs disabled.
    pub unsafe fn mmap_anonymous_for_current(
        &mut self,
        pages: usize,
        page_size: u64,
        phys: &mut crate::memory::PhysicalAllocator,
    ) -> Option<u64> {
        use crate::memory::VirtualAddress;
        use crate::memory::virtual_memory::PAGE_FLAGS_USER_DATA;

        let cpu_id = Self::current_cpu_id();
        let current_pid = self.current_pids[cpu_id];
        let process = self.pool.get_mut(current_pid)?;

        if process.mmap_regions.len() >= crate::process::MMAP_MAX_REGIONS {
            return None;
        }

        let base_va = process.mmap_next_va;
        let hhdm = phys.hhdm_offset();

        let page_table = process.page_table.as_mut()?;

        for page_index in 0..pages {
            let phys_page = phys.alloc()?;
            let phys_virt = phys_page.to_virtual(hhdm).as_ptr::<u8>();
            core::ptr::write_bytes(phys_virt, 0, page_size as usize);
            let va = VirtualAddress::new(base_va + page_index as u64 * page_size);
            page_table.map(va, phys_page, PAGE_FLAGS_USER_DATA, phys).ok()?;
        }

        let next_va = base_va + pages as u64 * page_size;
        let process = self.pool.get_mut(current_pid)?;
        process.mmap_next_va = next_va;
        let region = crate::process::MmapRegion {
            base: base_va,
            length: pages as u64 * page_size,
            demand: false,
            shared: false,
            protection: crate::process::PROT_READ | crate::process::PROT_WRITE,
            backing: crate::process::MmapBacking::Anonymous,
        };
        process.mmap_regions.insert(base_va, region);

        Some(base_va)
    }

    /// Map a range of pre-existing physical pages (e.g. the framebuffer) into
    /// the current process's address space.
    ///
    /// Unlike `mmap_anonymous_for_current`, this does NOT allocate physical
    /// memory — it maps pages that already exist (device memory allocated by
    /// the UEFI firmware).  The region is recorded in `mmap_regions` so that
    /// `munmap` can unmap it later without freeing the underlying pages.
    ///
    /// Returns the user virtual address of the first mapped page, or None on
    /// error.
    ///
    /// # Safety
    /// Must be called with IRQs disabled.  `phys_base` must be a valid
    /// physical address range of at least `pages × page_size` bytes.
    pub unsafe fn map_physical_pages_for_current(
        &mut self,
        phys_base: u64,
        pages:     usize,
        page_size: u64,
        phys:      &mut crate::memory::PhysicalAllocator,
    ) -> Option<u64> {
        use crate::memory::{VirtualAddress, PhysicalAddress};
        use crate::memory::virtual_memory::PAGE_FLAGS_USER_DATA;

        let cpu_id = Self::current_cpu_id();
        let current_pid = self.current_pids[cpu_id];
        let process = self.pool.get_mut(current_pid)?;

        if process.mmap_regions.len() >= crate::process::MMAP_MAX_REGIONS {
            return None;
        }

        let base_va = process.mmap_next_va;
        let page_table = process.page_table.as_mut()?;

        for page_index in 0..pages {
            let phys_page = PhysicalAddress::new(phys_base + page_index as u64 * page_size);
            let va = VirtualAddress::new(base_va + page_index as u64 * page_size);
            page_table.map(va, phys_page, PAGE_FLAGS_USER_DATA, phys).ok()?;
        }

        let region_length = pages as u64 * page_size;
        let process = self.pool.get_mut(current_pid)?;
        process.mmap_next_va += region_length;
        // Shared: device memory is the same for every mapper, and `fork`
        // must not turn it copy-on-write.
        let region = crate::process::MmapRegion {
            base:   base_va,
            length: region_length,
            demand: false,
            shared: true,
            protection: crate::process::PROT_READ | crate::process::PROT_WRITE,
            backing: crate::process::MmapBacking::Anonymous,
        };
        process.mmap_regions.insert(base_va, region);

        Some(base_va)
    }

    /// Unmap `[addr, addr + pages * page_size)` from the current task's
    /// address space: the thread-group leader's for a thread (threads have
    /// no page table of their own).
    ///
    /// # Safety
    /// Must be called with IRQs disabled.
    pub unsafe fn munmap_for_current(
        &mut self,
        addr: u64,
        pages: usize,
        page_size: u64,
        phys: &mut crate::memory::PhysicalAllocator,
    ) -> bool {
        match self.current_address_space_mut() {
            Some(process) => {
                process.unmap_range(addr, addr + pages as u64 * page_size, phys);
                true
            }
            None => false,
        }
    }

    // -----------------------------------------------------------------------
    // Accessors
    // -----------------------------------------------------------------------

    /// PID of the currently executing process on the calling CPU.
    pub fn current_pid(&self) -> Pid {
        let cpu_id = Self::current_cpu_id();
        self.current_pids[cpu_id]
    }

    /// Return the PID indices of all living (non-idle) processes.
    ///
    /// Used by `ProcfsRootInode::readdir()` to enumerate `/proc` entries.
    /// Get a process by PID index (used by procfs).
    pub fn pool_get_by_index(&self, pid_index: usize) -> Option<&Process> {
        for slot in &self.pool.slots {
            if let ProcessSlot::Occupied(process) = slot {
                if process.pid.index as usize == pid_index {
                    return Some(process);
                }
            }
        }
        None
    }

    /// Every live process and thread, without the idle task.
    pub fn processes(&self) -> impl Iterator<Item = &Process> {
        self.pool.slots.iter().filter_map(|slot| match slot {
            ProcessSlot::Occupied(process) if process.pid != Pid::IDLE => Some(process.as_ref()),
            _ => None,
        })
    }

    /// `processes`, mutable (rename rewrites every working directory).
    pub fn processes_mut(&mut self) -> impl Iterator<Item = &mut Process> {
        self.pool.slots.iter_mut().filter_map(|slot| match slot {
            ProcessSlot::Occupied(process) if process.pid != Pid::IDLE => Some(process.as_mut()),
            _ => None,
        })
    }

    pub fn init_pid(&self) -> Option<Pid> {
        self.init_pid
    }

    pub fn list_pids(&self) -> alloc::vec::Vec<u16> {
        let mut result = alloc::vec::Vec::new();
        for slot in &self.pool.slots {
            if let ProcessSlot::Occupied(process) = slot {
                if process.pid != Pid::IDLE {
                    result.push(process.pid.index);
                }
            }
        }
        result
    }

    /// Get a shared reference to the current process.
    pub fn current_process(&self) -> Option<&Process> {
        let cpu_id = Self::current_cpu_id();
        self.pool.get(self.current_pids[cpu_id])
    }

    /// Get a mutable reference to the current process.
    pub fn current_process_mut(&mut self) -> Option<&mut Process> {
        let cpu_id = Self::current_cpu_id();
        let current_pid = self.current_pids[cpu_id];
        self.pool.get_mut(current_pid)
    }

    /// Get a shared reference to any process by Pid.
    pub fn process(&self, pid: Pid) -> Option<&Process> {
        self.pool.get(pid)
    }

    /// Get a mutable reference to any process by Pid.
    pub fn process_mut(&mut self, pid: Pid) -> Option<&mut Process> {
        self.pool.get_mut(pid)
    }

    /// Number of alive (non-empty) processes in the pool.
    pub fn alive_process_count(&self) -> usize {
        self.pool.alive_count
    }

    // -----------------------------------------------------------------------
    // Internals
    // -----------------------------------------------------------------------

    /// Wake a parent that is blocked in wait() waiting for `child_pid`.
    fn wake_waiting_parent(&mut self, child_pid: Pid) {
        // Find the child's parent PID first.
        let parent_pid = match self.pool.get(child_pid) {
            Some(process) => process.parent_pid,
            None => return,
        };
        let parent_pid = match parent_pid {
            Some(pid) => pid,
            None => return,
        };

        // A zombie the parent may now reap: send it SIGCHLD (POSIX.1-2017
        // _exit(): "a SIGCHLD shall be sent to the parent process"). Its
        // default action is to ignore it; a parent that catches it learns
        // of the exit while blocked elsewhere (bzinit wakes from poll that
        // way). This covers every way a zombie appears: a process exits, a
        // thread retires (its zombie goes to init, which must reap it), and
        // a zombie is handed to init when its parent exits.
        const SIGCHLD: u8 = 17;
        self.send_signal_to(parent_pid, SIGCHLD);

        // Check if the parent is Waiting and interested in this child.
        let should_unblock = match self.pool.get(parent_pid) {
            Some(parent) => match parent.state {
                ProcessState::Waiting { for_pid: None } => true,
                ProcessState::Waiting { for_pid: Some(pid) } => pid == child_pid,
                _ => false,
            },
            None => false,
        };

        if should_unblock {
            self.unblock(parent_pid);
        }
    }
}

// ---------------------------------------------------------------------------
// PageTable helpers — activate user address space
// ---------------------------------------------------------------------------

use crate::memory::virtual_memory::PageTable;

impl PageTable {
    /// Activate this page table as the current user address space (TTBR0_EL1).
    ///
    /// # Safety
    /// Must be called with IRQs disabled. The page table must be fully mapped.
    pub fn activate_el0(&self) {
        unsafe {
            let ttbr0 = self.root_physical().as_u64();
            core::arch::asm!(
                "msr ttbr0_el1, {ttbr0}",
                "isb",
                "dsb sy",
                "tlbi vmalle1",
                "dsb sy",
                "isb",
                ttbr0 = in(reg) ttbr0,
                options(nostack),
            );
        }
    }
}

/// Clear TTBR0_EL1 (switch to no user address space — kernel-only process).
fn clear_ttbr0() {
    unsafe {
        core::arch::asm!(
            "msr ttbr0_el1, xzr",
            "isb",
            "dsb sy",
            "tlbi vmalle1",
            "dsb sy",
            "isb",
            options(nostack),
        );
    }
}

// ---------------------------------------------------------------------------
// Error types
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ForkError {
    /// No free PID slot (PID_MAX reached).
    OutOfPids,
    /// Kernel heap could not satisfy the allocation.
    OutOfMemory,
    /// Internal scheduler inconsistency (should not happen in correct code).
    InternalError,
}

// ---------------------------------------------------------------------------
// Global scheduler instance
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Scheduler spinlock
//
// We use a raw AtomicBool spinlock rather than the SpinLock<T> wrapper because
// schedule() must release the lock *before* context_switch() and reacquire it
// after — a pattern that RAII guards cannot express without unsafe mem::forget.
//
// Protocol:
//   1. `with_scheduler` acquires the lock, calls the closure, releases it.
//   2. Inside `schedule()`, the lock is released before context_switch() and
//      reacquired after, so that other cores may schedule while this process
//      is suspended.
// ---------------------------------------------------------------------------

/// Global scheduler raw spinlock.
///
/// `false` = unlocked, `true` = locked.
/// Acquire/Release ordering on compare_exchange and store ensures correct
/// memory visibility on the weakly-ordered AArch64 memory model.
static SCHEDULER_RAW_LOCK: AtomicBool = AtomicBool::new(false);

/// Acquire the scheduler spinlock, spinning until it is available.
///
/// Uses `compare_exchange(false, true, Acquire, Relaxed)` which maps to a
/// load-acquire CAS on AArch64 (LDAXR/STXR or CASAL on ARMv8.1+).
/// Reference: ARM ARM DDI 0487 §B2.9 (acquire semantics).
pub(crate) fn scheduler_raw_lock_acquire() {
    while SCHEDULER_RAW_LOCK
        .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
        .is_err()
    {
        // Spin with a yield hint to reduce cache-line contention.
        core::hint::spin_loop();
    }
}

/// True while any CPU holds the scheduler spinlock.
pub(crate) fn scheduler_lock_is_held() -> bool {
    SCHEDULER_RAW_LOCK.load(Ordering::Acquire)
}

/// Set by an interrupt handler that made a task ready (the virtio-blk
/// completion), so the IRQ return path to EL0 switches at once instead of
/// waiting up to one tick: a task waiting for the disk then issues its next
/// request while the interrupted process keeps the rest of its time.
static RESCHEDULE_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Ask the EL0 IRQ return path to call `schedule` (see `RESCHEDULE_REQUESTED`).
pub fn request_reschedule() {
    RESCHEDULE_REQUESTED.store(true, Ordering::Relaxed);
}

/// Consume a pending `request_reschedule`.
pub fn take_reschedule_request() -> bool {
    RESCHEDULE_REQUESTED.swap(false, Ordering::Relaxed)
}

/// Release the scheduler spinlock.
///
/// `store(false, Release)` maps to a store-release (STLR) on AArch64,
/// ensuring all stores inside the critical section are visible to the next
/// lock holder before they observe the lock as free.
/// Reference: ARM ARM DDI 0487 §B2.9 (release semantics).
pub(crate) fn scheduler_raw_lock_release() {
    SCHEDULER_RAW_LOCK.store(false, Ordering::Release);
}

// We cannot use `const fn` to construct a `Scheduler` that contains
// `VecDeque` (which requires heap allocation and is therefore not const).
// Instead we use `MaybeUninit` and initialize the scheduler explicitly in
// `scheduler_init()` before any other scheduler function is called.
//
// SAFETY invariant: `SCHEDULER_CELL` is fully initialized by `scheduler_init()`
// before any call to `with_scheduler()`.  Calling `with_scheduler()` before
// `scheduler_init()` is undefined behaviour.
struct SyncSchedulerCell(UnsafeCell<core::mem::MaybeUninit<Scheduler>>);
unsafe impl Sync for SyncSchedulerCell {}

static SCHEDULER_CELL: SyncSchedulerCell =
    SyncSchedulerCell(UnsafeCell::new(core::mem::MaybeUninit::uninit()));

/// Initialise the global scheduler.
///
/// Must be called exactly once from `kernel_main()` before any use of the
/// scheduler.  Creates the idle process and readies the pool.
///
/// # Safety
/// Must be called from a single-threaded context with IRQs disabled.
pub unsafe fn scheduler_init() -> bool {
    // Write a freshly constructed Scheduler into the MaybeUninit slot.
    let scheduler = Scheduler::new();
    (*SCHEDULER_CELL.0.get()).write(scheduler);
    // Now run the idle-process initialization.
    (*SCHEDULER_CELL.0.get()).assume_init_mut().init().is_some()
}

/// Access the global scheduler while holding the scheduler spinlock.
///
/// The closure receives a `&mut Scheduler`.  The spinlock is acquired before
/// calling the closure and released after it returns.
///
/// # Safety
/// Must be called after `scheduler_init()`.
/// IRQs should be disabled by the caller if called from a context where a
/// timer IRQ could re-enter the scheduler (e.g. the idle loop).
#[inline(always)]
pub unsafe fn with_scheduler<F, R>(function: F) -> R
where
    F: FnOnce(&mut Scheduler) -> R,
{
    scheduler_raw_lock_acquire();
    // SAFETY: SCHEDULER_CELL is initialized by scheduler_init() before any
    // call to with_scheduler().
    let result = function((*SCHEDULER_CELL.0.get()).assume_init_mut());
    scheduler_raw_lock_release();
    result
}

/// `with_scheduler` if the scheduler lock is free, else `None` without
/// waiting. On this single CPU a taken lock means the caller itself is
/// inside `with_scheduler` (IRQs are masked while it is held), where
/// waiting would never end; `fs::poll::readiness_changed` uses it and
/// leaves the work to the next tick in that case.
///
/// # Safety
/// Must be called after `scheduler_init()`.
pub unsafe fn try_with_scheduler<F, R>(function: F) -> Option<R>
where
    F: FnOnce(&mut Scheduler) -> R,
{
    if SCHEDULER_RAW_LOCK.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_err() {
        return None;
    }
    // SAFETY: SCHEDULER_CELL is initialized by scheduler_init(); lock held.
    let result = function((*SCHEDULER_CELL.0.get()).assume_init_mut());
    scheduler_raw_lock_release();
    Some(result)
}

/// Schedule the next process from the idle loop (BSP or AP).
///
/// Acquires the scheduler lock, runs `schedule()` (which may context-switch
/// to another process), and releases the lock.  Safe to call from any core.
///
/// # Safety
/// Must be called after `scheduler_init()`.
pub unsafe fn schedule_next() {
    scheduler_raw_lock_acquire();
    // SAFETY: SCHEDULER_CELL is initialized; lock is held.
    let cpu_id = {
        // TPIDR_EL1 may be zero very early in boot (before per_cpu_init).
        // current_cpu_id() defensively clamps to [0, MAX_CPUS).
        let raw_id = smp::current_cpu().cpu_id as usize;
        raw_id.min(MAX_CPUS - 1)
    };
    (*SCHEDULER_CELL.0.get())
        .assume_init_mut()
        .schedule_on_core(cpu_id);
    // schedule_on_core() releases and reacquires the lock around context_switch().
    // On return here the lock is held again; release it now.
    scheduler_raw_lock_release();
}

/// The idle loop's wait: sleep until an interrupt, then take it.
///
/// `context_switch` does not save PSTATE, so the idle loop resumes with
/// whatever DAIF.I the task that switched to it had: masked, when that task
/// blocked in a system call. The idle loop must still take interrupts, or a
/// task blocked on the disk is never woken by the completion interrupt. So:
///
///   1. `WFI` with IRQs masked. A pending interrupt wakes WFI even when
///      PSTATE.I masks it (ARM DDI 0487, "Wait for Interrupt", WFI wake-up
///      events; Linux's arm64 `cpu_do_idle` relies on the same rule), so an
///      interrupt that arrived before this point is not slept through.
///   2. Unmask, `ISB` so the pending interrupt is taken here, at a known
///      point (the handler may make a task ready), then mask again for the
///      next `schedule_next`, which runs with IRQs masked.
///
/// # Safety
/// Must be called from the idle loop, without the scheduler lock held.
pub unsafe fn idle_wait_for_interrupt() {
    core::arch::asm!(
        "msr daifset, #2",
        "wfi",
        "msr daifclr, #2",
        "isb",
        "msr daifset, #2",
        // Not `nomem`: the interrupt handler writes memory the loop reads.
        options(nostack),
    );
}
