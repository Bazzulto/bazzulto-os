// drivers/nvme/controller.rs - Bringing one NVMe controller up and driving
// its one I/O queue pair.
//
// The numbers of the wire formats are in `format.rs` (pure, host tested);
// this file touches the registers and the memory. The steps, which are the
// controller initialization of NVMe Base 3.5.1, with what each one reads or
// writes:
//
// ```mermaid
// flowchart TD
//     A["interrupts first: MSI-X or MSI vector 0, which also turns<br/>memory decode and bus mastering on (hal::pcie)"] --> B["CAP: NVM command set? page size, queue depth, doorbell stride, timeout"]
//     B --> C["CC.EN = 0, wait CSTS.RDY = 0 (a reset)"]
//     C --> D["one physically contiguous run: admin SQ and CQ, I/O SQ and CQ,<br/>identify page, PRP list page, bounce buffer"]
//     D --> E["AQA, ASQ, ACQ, then CC.EN = 1 with MPS, CSS, IOSQES, IOCQES"]
//     E --> F["wait CSTS.RDY = 1 (at most CAP.TO), CSTS.CFS = 0"]
//     F --> G["Identify Controller: MDTS, entry sizes, volatile write cache"]
//     G --> H["Identify active namespace list, Identify Namespace:<br/>block count, LBA format (512 to 4096, no metadata)"]
//     H --> I["Set Features Number of Queues, Create I/O CQ (vector 0), Create I/O SQ"]
//     I --> J["a LogicalDisk is registered: Btrfs and FAT32 see 512-byte sectors"]
// ```
//
// One read or write, once the disk is up:
//
// ```mermaid
// sequenceDiagram
//     participant T as task (Btrfs, FAT32, partition parser)
//     participant D as driver
//     participant Q as I/O SQ and CQ (RAM)
//     participant C as controller
//     T->>D: read_blocks(lba, count)
//     D->>D: the disk's request slot (a sleeping mutex)
//     D->>Q: SQE: opcode, NSID, LBA, NLB, PRP1, PRP2 (+ PRP list in RAM)
//     D->>C: SQ tail doorbell (after hal::dma maintenance)
//     C->>Q: DMA the data into the bounce buffer, then the CQE with the phase bit flipped
//     C-->>D: MSI-X vector 0: the handler wakes the task
//     D->>Q: CQE phase matches: take it, CQ head doorbell
//     D->>T: copy out of the bounce buffer
// ```
//
// How the caller waits is the rule of `hal::disk::current_wait_mode`: a task
// sleeps until the interrupt, the idle task and code under the scheduler
// lock poll the completion queue. A polled wait gives up after
// `COMMAND_TIMEOUT_MS` and when the controller reports a fatal status
// (CSTS.CFS). A sleeping wait is uninterruptible and has no timeout, like
// the virtio-blk one (docs/DEBT.md).
//
// DMA: a device that is not cache-coherent reads RAM, so everything the
// controller reads (commands, PRP list, the data of a write) is cleaned
// before the doorbell, and what it writes (completions, the data of a read,
// Identify) is invalidated before the CPU looks (`hal::dma`).

use alloc::boxed::Box;
use alloc::string::String;
use core::cell::UnsafeCell;
use core::fmt::Write;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{fence, Ordering};

use super::format::{self, Capabilities, Command, Completion, ControllerIdentity, NamespaceFormat};
use crate::drivers::pcie::{Address, Device};
use crate::drivers::uart::UartWriter;
use crate::hal::disk::{current_wait_mode, WaitMode};
use crate::hal::dma;
use crate::process::Pid;
use crate::sync::Mutex;

/// Entries of the admin queues and of the I/O queues, when the controller's
/// CAP.MQES allows (Base 3.1.3.1: at least two). One request is in flight at
/// a time, so a few entries are plenty.
const QUEUE_DEPTH: u32 = 16;
/// Bytes the bounce buffer holds: the largest transfer of one command.
/// Heap and user buffers are not HHDM addresses, so data goes through this
/// physically contiguous buffer, as with virtio-blk's bounce page.
const BOUNCE_BYTES: usize = 128 * 1024;
/// The I/O queue pair's identifier (Base 5.4, 5.5: 0 is the admin queue).
const IO_QUEUE_ID: u16 = 1;
/// MSI-X table entry (or MSI vector) every queue signals through. The admin
/// queue always uses vector 0 (Base 3.1.3.10).
const INTERRUPT_VECTOR: u16 = 0;
/// How long a polled command may take before it is given up, in
/// milliseconds. NVMe gives no figure for commands (only CAP.TO for
/// enabling and disabling); this is far above any real controller.
const COMMAND_TIMEOUT_MS: u64 = 10_000;
/// How long a normal shutdown may take (Base 3.6: one second when the
/// controller reports no RTD3 entry latency).
const SHUTDOWN_TIMEOUT_MS: u64 = 1_000;
/// A floor for the CAP.TO wait: the field counts 500 ms units and a
/// controller may report 0.
const MIN_READY_TIMEOUT_MS: u64 = 500;

// Where each structure sits in the one allocation, in controller pages.
const ADMIN_SUBMISSION_PAGE: usize = 0;
const ADMIN_COMPLETION_PAGE: usize = 1;
const IO_SUBMISSION_PAGE: usize = 2;
const IO_COMPLETION_PAGE: usize = 3;
const IDENTIFY_PAGE: usize = 4;
const PRP_LIST_PAGE: usize = 5;
const BOUNCE_FIRST_PAGE: usize = 6;

/// A controller's registers: a memory BAR mapped Device-nGnRE.
#[derive(Clone, Copy)]
struct Registers {
    base: usize,
}

impl Registers {
    unsafe fn read32(&self, offset: usize) -> u32 {
        read_volatile((self.base + offset) as *const u32)
    }
    unsafe fn write32(&self, offset: usize, value: u32) {
        write_volatile((self.base + offset) as *mut u32, value)
    }
    /// The 64-bit properties as two 32-bit accesses, low half first: the
    /// conservative form of access, which any controller accepts (the PCIe
    /// transport specification, not available when this was written, is the
    /// authority on the allowed widths).
    unsafe fn read64(&self, offset: usize) -> u64 {
        self.read32(offset) as u64 | (self.read32(offset + 4) as u64) << 32
    }
    unsafe fn write64(&self, offset: usize, value: u64) {
        self.write32(offset, value as u32);
        self.write32(offset + 4, (value >> 32) as u32);
    }
}

/// Order everything written to RAM before the doorbell write that tells the
/// controller to read it. The controller is a bus master that may sit
/// outside the inner shareable domain, so a full-system `DSB ST` is used
/// rather than a `DMB ISH`.
fn before_doorbell() {
    // SAFETY: a barrier has no memory operands.
    unsafe { core::arch::asm!("dsb st", options(nostack, preserves_flags)) };
}

/// One submission queue and its completion queue.
struct QueuePair {
    id: usize,
    depth: u32,
    submission: usize,
    completion: usize,
    submission_tail: u32,
    completion_head: u32,
    /// The Phase Tag the next new completion carries (Base 3.3.3.2.2): 1 on
    /// the first pass over a queue the host zeroed, flipping at each wrap.
    phase: bool,
}

impl QueuePair {
    fn new(id: usize, depth: u32, submission: usize, completion: usize) -> Self {
        Self { id, depth, submission, completion, submission_tail: 0, completion_head: 0, phase: true }
    }

    /// Write `command` into the next submission slot and ring the tail
    /// doorbell (Base 3.3.1.2, "Queue Usage").
    unsafe fn submit(&mut self, registers: &Registers, stride: usize, coherent: bool, command: &Command) {
        let slot = (self.submission + self.submission_tail as usize * format::SUBMISSION_ENTRY_BYTES) as *mut u32;
        for (index, dword) in command.iter().enumerate() {
            write_volatile(slot.add(index), *dword);
        }
        dma::sync_for_device(slot as usize, format::SUBMISSION_ENTRY_BYTES, coherent);
        self.submission_tail = (self.submission_tail + 1) % self.depth;
        before_doorbell();
        registers.write32(format::submission_doorbell(self.id, stride), self.submission_tail);
    }

    /// The next completion, if the controller has posted one: its Phase Tag
    /// is the one expected. Consuming it moves the head and tells the
    /// controller (CQ head doorbell) the slot is free again.
    unsafe fn take_completion(&mut self, registers: &Registers, stride: usize, coherent: bool) -> Option<Completion> {
        let entry = (self.completion + self.completion_head as usize * format::COMPLETION_ENTRY_BYTES) as *const u32;
        // The controller writes this entry: drop the CPU's copy first.
        dma::sync_for_cpu(entry as usize, format::COMPLETION_ENTRY_BYTES, coherent);
        let dword3 = read_volatile(entry.add(3));
        if (dword3 >> 16 & 1 != 0) != self.phase {
            return None;
        }
        fence(Ordering::Acquire);
        let completion = Completion::from_dwords([read_volatile(entry), read_volatile(entry.add(1)), read_volatile(entry.add(2)), dword3]);
        self.completion_head += 1;
        if self.completion_head == self.depth {
            self.completion_head = 0;
            self.phase = !self.phase;
        }
        before_doorbell();
        registers.write32(format::completion_doorbell(self.id, stride), self.completion_head);
        Some(completion)
    }
}

/// Everything that changes after the controller is up, behind the request
/// slot (one request in flight at a time).
struct State {
    initialized: bool,
    page_size: usize,
    capabilities: Option<Capabilities>,
    /// The one allocation (see the `*_PAGE` constants) and how many kernel
    /// pages it has.
    memory_virtual: usize,
    memory_physical: u64,
    memory_kernel_pages: usize,
    admin: Option<QueuePair>,
    io: Option<QueuePair>,
    namespace: u32,
    format: Option<NamespaceFormat>,
    /// Largest transfer of one command: the bounce buffer, cut by MDTS.
    max_transfer: usize,
    volatile_write_cache: bool,
    next_identifier: u16,
    /// The task sleeping until the request in flight completes. Written by
    /// the requester and read by the interrupt handler, both under the
    /// scheduler lock.
    waiter: Option<Pid>,
}

/// One NVMe controller. Boxed and leaked at discovery, so its address stays
/// fixed: the interrupt handler is given it.
pub struct Controller {
    pub(super) name: String,
    registers: Registers,
    coherent: bool,
    request_slot: Mutex<()>,
    state: UnsafeCell<State>,
}

// SAFETY: `state` is touched only under `request_slot` (or, at boot, by the
// single thread that brings the controller up), and `waiter` under the
// scheduler lock.
unsafe impl Sync for Controller {}
unsafe impl Send for Controller {}

fn log(args: core::fmt::Arguments) {
    let _ = UartWriter.write_fmt(args);
}

impl Controller {
    /// Bring up the controller of `device`. On a refusal or failure the
    /// reason is logged, the controller is left disabled and its memory is
    /// returned; the interrupt vector stays registered (the interrupt layer
    /// has no way to give one back), and its handler does nothing for a
    /// controller that is not initialized.
    ///
    /// # Safety
    /// Boot context after the heap, the scheduler and the interrupt
    /// controller are up; once per function.
    pub unsafe fn bring_up(device: &Device, hhdm_offset: u64) -> Option<&'static Controller> {
        let name = alloc::format!("{}", Address(device.function.location));
        let fail = |reason: &str| -> Option<&'static Controller> {
            log(format_args!("[nvme] {}: {}: device refused\r\n", name, reason));
            None
        };
        // BAR0 holds the registers (NVMe over PCIe transport; section not
        // verified): a 64-bit memory BAR the PCIe layer mapped.
        let Some(base) = device.bar_virtual_address(0) else {
            return fail("BAR0 is not a memory BAR the kernel mapped");
        };
        let window = match device.function.bars[0] {
            crate::drivers::pcie::config::Bar::Memory { size, .. } => size,
            _ => 0,
        };
        let controller: &'static Controller = Box::leak(Box::new(Controller {
            name: name.clone(),
            registers: Registers { base },
            coherent: crate::hal::platform::pci_dma_coherent(device.function.location.segment),
            request_slot: Mutex::new(()),
            state: UnsafeCell::new(State {
                initialized: false,
                page_size: 0,
                capabilities: None,
                memory_virtual: 0,
                memory_physical: 0,
                memory_kernel_pages: 0,
                admin: None,
                io: None,
                namespace: 0,
                format: None,
                max_transfer: 0,
                volatile_write_cache: false,
                next_identifier: 1,
                waiter: None,
            }),
        }));

        // The interrupt first: it also switches on memory decode and bus
        // mastering (`msi::prepare_function`), which the registers and the
        // DMA below need. One vector serves both queue pairs. MSI-X or MSI
        // are both fine here (NVMe assigns vectors to queues in the Create
        // I/O queue commands); a function with neither is refused by
        // `enable_interrupts`, which logs why.
        let interrupts = match crate::hal::pcie::enable_interrupts(device, &[(nvme_interrupt, controller as *const Controller as usize)]) {
            Ok(interrupts) => interrupts,
            Err(reason) => return fail(reason),
        };

        let state = &mut *controller.state.get();
        match controller.start(state, window, hhdm_offset) {
            Ok(()) => {}
            Err(reason) => {
                controller.shut_down(state);
                return fail(reason);
            }
        }
        let format = state.format.unwrap();
        log(format_args!(
            "[nvme] {}: namespace {}: {} blocks of {} bytes, page size {}, queue depth {}, max transfer {} bytes, {} vector INTID {} via {}, DMA {}{}\r\n",
            name,
            state.namespace,
            format.blocks,
            format.block_size(),
            state.page_size,
            QUEUE_DEPTH.min(state.capabilities.unwrap().max_queue_entries),
            state.max_transfer,
            interrupts.kind(),
            interrupts.intid(0),
            interrupts.controller_name(),
            if controller.coherent { "coherent" } else { "non-coherent" },
            if state.volatile_write_cache { ", write cache (flush)" } else { "" },
        ));
        Some(controller)
    }

    /// The initialization sequence of the module comment, up to a created
    /// I/O queue pair.
    unsafe fn start(&self, state: &mut State, window: u64, hhdm_offset: u64) -> Result<(), &'static str> {
        let registers = self.registers;
        let capabilities = Capabilities::from_register(registers.read64(format::REGISTER_CAP));
        state.capabilities = Some(capabilities);
        if !capabilities.supports_nvm_command_set() {
            return Err(format::Refusal::NoNvmCommandSet.describe());
        }
        let (page_field, page_size) = format::choose_page_size(&capabilities).map_err(|refusal| refusal.describe())?;
        state.page_size = page_size;
        let depth = QUEUE_DEPTH.min(capabilities.max_queue_entries);
        if depth < 2 {
            // MQES is 0's based with a minimum of 1 (Base 3.1.3.1), so this
            // cannot happen; a controller that does it is broken.
            return Err("CAP.MQES allows fewer than two queue entries");
        }
        // The doorbells of the admin and the I/O queue pair must lie in the
        // BAR (the window size, PCIe BAR sizing).
        let doorbells_end = format::completion_doorbell(IO_QUEUE_ID as usize, capabilities.doorbell_stride) as u64 + 4;
        if doorbells_end > window {
            return Err("the doorbell registers lie outside BAR0");
        }

        // Base 3.5.1 step 1: wait for any previous reset; a controller that
        // firmware (or a previous kernel) left enabled is reset here.
        let ready_timeout = (capabilities.ready_timeout_ms).max(MIN_READY_TIMEOUT_MS);
        registers.write32(format::REGISTER_CC, 0);
        wait_ready(&registers, false, ready_timeout)?;

        // One physically contiguous run, aligned to the controller page.
        let kernel_page = crate::memory::physical::read_page_size() as usize;
        let bounce_pages = BOUNCE_BYTES.div_ceil(page_size);
        let total_bytes = (BOUNCE_FIRST_PAGE + bounce_pages) * page_size;
        let kernel_pages = total_bytes.div_ceil(kernel_page);
        let alignment = (page_size / kernel_page).max(1);
        let physical = crate::memory::with_physical_allocator(|allocator| allocator.alloc_contiguous(kernel_pages, alignment))
            .ok_or("no memory for the queues and the bounce buffer")?
            .as_u64();
        state.memory_physical = physical;
        state.memory_virtual = (physical + hhdm_offset) as usize;
        state.memory_kernel_pages = kernel_pages;
        core::ptr::write_bytes(state.memory_virtual as *mut u8, 0, kernel_pages * kernel_page);
        // The controller reads these zeros as empty queues: make them
        // visible (an empty completion queue has every phase bit 0, Base
        // 3.3.3.2.2).
        dma::sync_for_device(state.memory_virtual, kernel_pages * kernel_page, self.coherent);

        let page = |index: usize| state.memory_virtual + index * page_size;
        let admin = QueuePair::new(0, depth, page(ADMIN_SUBMISSION_PAGE), page(ADMIN_COMPLETION_PAGE));
        state.admin = Some(admin);
        state.io = Some(QueuePair::new(IO_QUEUE_ID as usize, depth, page(IO_SUBMISSION_PAGE), page(IO_COMPLETION_PAGE)));

        // Base 3.5.1 steps 2 to 6: admin queues, then enable with the page
        // size, command set, arbitration and queue entry sizes.
        registers.write32(format::REGISTER_AQA, format::admin_queue_attributes(depth));
        registers.write64(format::REGISTER_ASQ, physical + (ADMIN_SUBMISSION_PAGE * page_size) as u64);
        registers.write64(format::REGISTER_ACQ, physical + (ADMIN_COMPLETION_PAGE * page_size) as u64);
        registers.write32(format::REGISTER_CC, format::enable_value(page_field));
        wait_ready(&registers, true, ready_timeout)?;

        // Step 7: Identify Controller.
        let identify = state.memory_virtual + IDENTIFY_PAGE * page_size;
        let identify_physical = state.physical(IDENTIFY_PAGE);
        self.admin_command(state, |id| format::identify(id, format::CNS_CONTROLLER, 0, identify_physical), true)?;
        let identity = ControllerIdentity::parse(core::slice::from_raw_parts(identify as *const u8, format::IDENTIFY_BYTES));
        identity.check_entry_sizes().map_err(|refusal| refusal.describe())?;
        state.volatile_write_cache = identity.volatile_write_cache;
        let limit = format::max_transfer_bytes(identity.mdts, &capabilities).unwrap_or(usize::MAX);
        state.max_transfer = (bounce_pages * page_size).min(limit);

        // The first active namespace (Base 5.17.2.2: IDs greater than the
        // NSID of the command, so 0 lists from the first).
        self.admin_command(state, |id| format::identify(id, format::CNS_ACTIVE_NAMESPACES, 0, identify_physical), true)?;
        let list = core::slice::from_raw_parts(identify as *const u8, format::IDENTIFY_BYTES);
        let Some(namespace) = format::first_active_namespace(list) else {
            return Err(format::Refusal::NoNamespace.describe());
        };
        state.namespace = namespace;
        self.admin_command(state, |id| format::identify(id, format::CNS_NAMESPACE, namespace, identify_physical), true)?;
        let data = core::slice::from_raw_parts(identify as *const u8, format::IDENTIFY_BYTES);
        let namespace_format = format::select_format(data).map_err(|refusal| refusal.describe())?;
        // A transfer is a whole number of blocks and the bounce buffer and
        // MDTS are multiples of 4096, so this holds; checked rather than
        // assumed.
        if state.max_transfer < namespace_format.block_size() as usize {
            return Err("the largest transfer is smaller than one logical block");
        }
        state.max_transfer -= state.max_transfer % namespace_format.block_size() as usize;
        state.format = Some(namespace_format);

        // Base 5.27.1.5: ask for one I/O queue pair before creating any.
        self.admin_command(state, |id| format::set_one_io_queue_pair(id), false)?;
        // The completion queue before the submission queue that reports to it
        // (Base 5.5, Figure 163: "Completion Queue Invalid").
        let completion_address = state.physical(IO_COMPLETION_PAGE);
        let submission_address = state.physical(IO_SUBMISSION_PAGE);
        self.admin_command(state, |id| format::create_io_completion_queue(id, IO_QUEUE_ID, depth, INTERRUPT_VECTOR, completion_address), false)?;
        self.admin_command(state, |id| format::create_io_submission_queue(id, IO_QUEUE_ID, depth, IO_QUEUE_ID, submission_address), false)?;

        state.initialized = true;
        Ok(())
    }

    /// Run one admin command to completion, polling. `reads_identify`: the
    /// controller writes the Identify page, so the CPU's copy is dropped
    /// before and after.
    unsafe fn admin_command(&self, state: &mut State, build: impl FnOnce(u16) -> Command, reads_identify: bool) -> Result<(), &'static str> {
        let identifier = state.next_identifier();
        let command = build(identifier);
        let identify = state.memory_virtual + IDENTIFY_PAGE * state.page_size;
        if reads_identify {
            dma::sync_for_cpu(identify, format::IDENTIFY_BYTES, self.coherent);
        }
        let stride = state.capabilities.unwrap().doorbell_stride;
        let admin = state.admin.as_mut().unwrap();
        admin.submit(&self.registers, stride, self.coherent, &command);
        let completion = self.poll_for(admin, stride, COMMAND_TIMEOUT_MS)?;
        if completion.identifier != identifier {
            return Err("an admin command completed with another command's identifier");
        }
        if !completion.succeeded() {
            let (type_, code) = completion.code();
            log(format_args!("[nvme] {}: admin opcode {:#x} failed: status code type {} code {:#x}\r\n", self.name, command[0] & 0xFF, type_, code));
            return Err("an admin command failed");
        }
        if reads_identify {
            dma::sync_for_cpu(identify, format::IDENTIFY_BYTES, self.coherent);
        }
        Ok(())
    }

    /// Spin on `queue` until a completion arrives, the controller reports a
    /// fatal status, or `timeout_ms` passes.
    unsafe fn poll_for(&self, queue: &mut QueuePair, stride: usize, timeout_ms: u64) -> Result<Completion, &'static str> {
        let deadline = crate::hal::timer::monotonic_milliseconds() + timeout_ms;
        loop {
            if let Some(completion) = queue.take_completion(&self.registers, stride, self.coherent) {
                return Ok(completion);
            }
            if self.registers.read32(format::REGISTER_CSTS) & format::CSTS_FATAL != 0 {
                return Err("the controller reported a fatal status (CSTS.CFS)");
            }
            if crate::hal::timer::monotonic_milliseconds() >= deadline {
                return Err("the controller did not answer a command in time");
            }
            core::hint::spin_loop();
        }
    }

    /// Reset the controller and give back its memory (a failed bring-up).
    unsafe fn shut_down(&self, state: &mut State) {
        let timeout = state.capabilities.map_or(MIN_READY_TIMEOUT_MS, |caps| caps.ready_timeout_ms.max(MIN_READY_TIMEOUT_MS));
        self.registers.write32(format::REGISTER_CC, 0);
        let reset = wait_ready(&self.registers, false, timeout);
        if reset.is_ok() && state.memory_kernel_pages != 0 {
            // Only free the memory once the controller can no longer write it.
            let first = state.memory_physical;
            let page = crate::memory::physical::read_page_size();
            crate::memory::with_physical_allocator(|allocator| {
                for index in 0..state.memory_kernel_pages as u64 {
                    allocator.free_page(crate::memory::PhysicalAddress::new(first + index * page));
                }
            });
        }
        // A controller that would not reset keeps its memory: leaking a few
        // pages is safer than handing them to the next owner while a bus
        // master may still write them.
        state.initialized = false;
        state.memory_kernel_pages = 0;
        state.memory_virtual = 0;
    }

    /// Tell the controller power is about to go (Base 3.6, "Shutdown
    /// Processing"): CC.SHN = 01b, then wait for CSTS.SHST to read 10b. The
    /// controller flushes its volatile caches and records a clean shutdown;
    /// without it a real drive counts an unsafe power loss. The caller has
    /// already written back every file system (`vfs_sync_all`). The wait is
    /// one second at most, the figure the specification recommends when the
    /// controller reports no RTD3 entry latency (Base 3.6), and ends early on
    /// a fatal status. The controller takes no more requests afterwards (the
    /// state is left alone if a request holds the slot: the machine is going
    /// down anyway).
    pub fn shutdown(&self) {
        let slot = self.request_slot.try_lock();
        // SAFETY: registers only; `state` is written only with the slot held.
        unsafe {
            let registers = self.registers;
            let control = registers.read32(format::REGISTER_CC);
            registers.write32(format::REGISTER_CC, control & !format::CC_SHN_MASK | format::CC_SHN_NORMAL);
            let deadline = crate::hal::timer::monotonic_milliseconds() + SHUTDOWN_TIMEOUT_MS;
            loop {
                let status = registers.read32(format::REGISTER_CSTS);
                if status & format::CSTS_SHST_MASK == format::CSTS_SHST_COMPLETE {
                    break;
                }
                if status & format::CSTS_FATAL != 0 || crate::hal::timer::monotonic_milliseconds() >= deadline {
                    log(format_args!("[nvme] {}: the controller did not report shutdown complete (CSTS.SHST)\r\n", self.name));
                    break;
                }
                core::hint::spin_loop();
            }
            if slot.is_some() {
                (*self.state.get()).initialized = false;
            }
        }
    }

    // -----------------------------------------------------------------------
    // I/O
    // -----------------------------------------------------------------------

    /// Run `request` with the request slot held, or fail when the slot is
    /// busy and the caller cannot sleep.
    fn with_state<R>(&self, failure: R, request: impl FnOnce(&mut State, WaitMode) -> R) -> R {
        let mode = current_wait_mode();
        let _slot = match mode {
            WaitMode::Sleep => self.request_slot.lock(),
            WaitMode::Poll => match self.request_slot.try_lock() {
                Some(guard) => guard,
                None => return failure,
            },
        };
        // SAFETY: the request slot is held.
        let state = unsafe { &mut *self.state.get() };
        if !state.initialized {
            return failure;
        }
        request(state, mode)
    }

    pub fn block_size(&self) -> usize {
        // SAFETY: written once during bring-up, before the disk exists.
        unsafe { (*self.state.get()).format.map_or(512, |format| format.block_size() as usize) }
    }

    pub fn block_count(&self) -> u64 {
        // SAFETY: as `block_size`.
        unsafe { (*self.state.get()).format.map_or(0, |format| format.blocks) }
    }

    /// Read or write `count` blocks from `first`, in pieces of at most one
    /// bounce buffer (and MDTS).
    pub fn transfer(&self, write: bool, first: u64, count: u32, buffer: *mut u8) -> bool {
        let blocks = self.block_count();
        if count == 0 || first.checked_add(count as u64).map_or(true, |end| end > blocks) {
            return false;
        }
        self.with_state(false, |state, mode| unsafe {
            let block_size = state.format.unwrap().block_size() as usize;
            let per_command = (state.max_transfer / block_size) as u32;
            let bounce = state.memory_virtual + BOUNCE_FIRST_PAGE * state.page_size;
            let mut done = 0u32;
            while done < count {
                let blocks = (count - done).min(per_command);
                let bytes = blocks as usize * block_size;
                let piece = buffer.add(done as usize * block_size);
                if write {
                    core::ptr::copy_nonoverlapping(piece as *const u8, bounce as *mut u8, bytes);
                    // The controller reads the bounce buffer.
                    dma::sync_for_device(bounce, bytes, self.coherent);
                } else {
                    // The controller will write it: drop stale lines now, so
                    // none is evicted over the data later.
                    dma::sync_for_cpu(bounce, bytes, self.coherent);
                }
                let opcode = if write { format::IO_WRITE } else { format::IO_READ };
                if !self.io_command(state, mode, |state, id| {
                    let mut list = [0u64; 64];
                    let list_page = state.memory_virtual + PRP_LIST_PAGE * state.page_size;
                    let list_physical = state.physical(PRP_LIST_PAGE);
                    let prps = format::build_prps(state.physical(BOUNCE_FIRST_PAGE), bytes, state.page_size, list_physical, &mut list).ok()?;
                    for (index, entry) in list.iter().take(prps.list_entries).enumerate() {
                        write_volatile((list_page as *mut u64).add(index), *entry);
                    }
                    dma::sync_for_device(list_page, prps.list_entries * 8, self.coherent);
                    Some(format::read_write(opcode, id, state.namespace, first + done as u64, blocks, prps.prp1, prps.prp2))
                }) {
                    return false;
                }
                if !write {
                    dma::sync_for_cpu(bounce, bytes, self.coherent);
                    core::ptr::copy_nonoverlapping(bounce as *const u8, piece, bytes);
                }
                done += blocks;
            }
            true
        })
    }

    /// Make every completed write durable. A controller without a volatile
    /// write cache (Identify Controller VWC bit 0 clear) has nothing to do.
    pub fn flush(&self) -> bool {
        self.with_state(false, |state, mode| unsafe {
            if !state.volatile_write_cache {
                return true;
            }
            let namespace = state.namespace;
            self.io_command(state, mode, |_, id| Some(format::flush(id, namespace)))
        })
    }

    /// Submit the command `build` makes on the I/O queue and wait for it.
    unsafe fn io_command(&self, state: &mut State, mode: WaitMode, build: impl FnOnce(&State, u16) -> Option<Command>) -> bool {
        let identifier = state.next_identifier();
        let Some(command) = build(&*state, identifier) else { return false };
        let stride = state.capabilities.unwrap().doorbell_stride;
        state.io.as_mut().unwrap().submit(&self.registers, stride, self.coherent, &command);
        let completion = match mode {
            WaitMode::Sleep => loop {
                // The check and the block happen under the scheduler lock,
                // and `nvme_interrupt` wakes `waiter` under the same lock:
                // a completion that arrives before we block is seen by the
                // check, one that arrives after finds us in `waiter`.
                let taken = crate::scheduler::with_scheduler(|scheduler| {
                    if let Some(completion) = state.io.as_mut().unwrap().take_completion(&self.registers, stride, self.coherent) {
                        state.waiter = None;
                        scheduler.end_uninterruptible_wait();
                        return Some(completion);
                    }
                    state.waiter = Some(scheduler.current_pid());
                    // Uninterruptible: the bounce buffer and the queue slot
                    // belong to this command until the controller returns
                    // it, so the wait cannot be abandoned on a signal.
                    scheduler.block_current_uninterruptible();
                    None
                });
                if let Some(completion) = taken {
                    break completion;
                }
            },
            WaitMode::Poll => match self.poll_for(state.io.as_mut().unwrap(), stride, COMMAND_TIMEOUT_MS) {
                Ok(completion) => completion,
                Err(reason) => {
                    log(format_args!("[nvme] {}: {}\r\n", self.name, reason));
                    return false;
                }
            },
        };
        if completion.identifier != identifier {
            log(format_args!("[nvme] {}: a command completed with another command's identifier\r\n", self.name));
            return false;
        }
        if !completion.succeeded() {
            let (type_, code) = completion.code();
            log(format_args!("[nvme] {}: command opcode {:#x} failed: status code type {} code {:#x}\r\n", self.name, command[0] & 0xFF, type_, code));
            return false;
        }
        true
    }
}

impl State {
    fn physical(&self, page: usize) -> u64 {
        self.memory_physical + (page * self.page_size) as u64
    }

    /// Command identifiers count up from 1 and skip 0xFFFF, which the Error
    /// Information log page uses for "no command" (Base Figure 86).
    fn next_identifier(&mut self) -> u16 {
        let identifier = self.next_identifier;
        self.next_identifier = if identifier >= 0xFFFE { 1 } else { identifier + 1 };
        identifier
    }
}

/// Wait for CSTS.RDY to read `ready`, at most `timeout_ms` (CAP.TO), and give
/// up early on CSTS.CFS when waiting for ready (Base 3.5.1 steps 1 and 6).
unsafe fn wait_ready(registers: &Registers, ready: bool, timeout_ms: u64) -> Result<(), &'static str> {
    let deadline = crate::hal::timer::monotonic_milliseconds() + timeout_ms;
    loop {
        let status = registers.read32(format::REGISTER_CSTS);
        if (status & format::CSTS_READY != 0) == ready {
            return Ok(());
        }
        if ready && status & format::CSTS_FATAL != 0 {
            return Err("the controller reported a fatal status while becoming ready (CSTS.CFS)");
        }
        if crate::hal::timer::monotonic_milliseconds() >= deadline {
            return Err(if ready {
                "the controller did not become ready within CAP.TO (CSTS.RDY stayed 0)"
            } else {
                "the controller did not finish its reset within CAP.TO (CSTS.RDY stayed 1)"
            });
        }
        core::hint::spin_loop();
    }
}

/// The interrupt handler: a completion is waiting in the completion queue.
/// The argument is the address of the `Controller`. Nothing is acknowledged
/// in the device: a message-signalled interrupt is an edge, and the head
/// doorbell is rung when the requester takes the entry.
fn nvme_interrupt(controller_address: usize) {
    // SAFETY: the `Controller` is leaked and lives forever. The state is read
    // through a raw pointer: the sleeping requester holds a reference to it
    // across its wait.
    unsafe {
        let controller = &*(controller_address as *const Controller);
        let state = controller.state.get();
        if !(*state).initialized {
            return;
        }
        // The unlocked peek keeps the scheduler lock out of this handler when
        // nobody sleeps (boot, polled requests). Reached at EL1 only from the
        // idle loop's or a polled request's interrupt window, neither of
        // which holds the scheduler lock.
        let waiter_field = core::ptr::addr_of!((*state).waiter);
        if read_volatile(waiter_field).is_none() {
            return;
        }
        let woken = crate::scheduler::with_scheduler(|scheduler| {
            let waiter = read_volatile(waiter_field);
            if let Some(pid) = waiter {
                scheduler.unblock(pid);
            }
            waiter.is_some()
        });
        if woken {
            crate::scheduler::request_reschedule();
        }
    }
}

/// A namespace of a controller as the registry's storage driver.
pub struct NvmeDisk {
    pub(super) controller: &'static Controller,
}

impl crate::hal::block_translate::NativeBlocks for NvmeDisk {
    fn block_size(&self) -> usize {
        self.controller.block_size()
    }

    fn read_blocks(&self, first: u64, count: u32, buffer: &mut [u8]) -> bool {
        buffer.len() >= count as usize * self.block_size() && self.controller.transfer(false, first, count, buffer.as_mut_ptr())
    }

    fn write_blocks(&self, first: u64, count: u32, buffer: &[u8]) -> bool {
        buffer.len() >= count as usize * self.block_size() && self.controller.transfer(true, first, count, buffer.as_ptr() as *mut u8)
    }
}

impl crate::hal::disk::StorageDriver for NvmeDisk {
    fn block_count(&self) -> u64 {
        self.controller.block_count()
    }

    fn flush(&self) -> bool {
        self.controller.flush()
    }
}
