// hal/irq.rs - Interrupts: one handler per INTID, and the dispatch loop.
//
// A driver that owns an interrupt registers a handler for its INTID with
// `set_handler` and then enables the INTID with `enable`. Every IRQ
// exception calls `dispatch`, which asks the interrupt controller which
// INTID fired, calls that INTID's handler and signals the end of the
// interrupt. Nothing here knows which device sits on which INTID: the
// driver that found the device (from the firmware description) says so
// when it registers.
//
// ```mermaid
// sequenceDiagram
//     participant E as exception_handler_irq_el0/el1
//     participant D as hal::irq::dispatch
//     participant G as arch::arm64::gic
//     participant H as registered handler
//     E->>D: dispatch()
//     D->>G: acknowledge() -> INTID
//     D->>H: HANDLERS[INTID](argument)
//     D->>G: end_of_interrupt(INTID)
// ```
//
// The table is indexed by INTID, so the timer tick costs one load and one
// indirect call, no search. LPIs (message-signalled interrupts through an
// ITS) have INTIDs from 8192, far past the SGI/PPI/SPI range, so they have
// a second, small table of their own indexed by `INTID - 8192`.

use core::cell::UnsafeCell;

use crate::arch::arm64::gic::{self, InterruptPriority, INTID_SPURIOUS, LPI_COUNT, LPI_FIRST};
use crate::drivers::uart;
pub use crate::firmware::description::Interrupt;

/// A handler takes the `argument` given at registration, so one function
/// can serve several devices (virtio-blk passes its disk index).
pub type InterruptHandler = fn(argument: usize);

#[derive(Clone, Copy)]
struct RegisteredHandler {
    handler: InterruptHandler,
    argument: usize,
}

/// INTIDs 0 to 1019 are SGIs, PPIs and SPIs; 1020 to 1023 are special
/// values the controller returns, never real interrupts (GIC IHI 0048B
/// §3.2, IHI 0069 §2.2.1). LPIs are INTIDs `LPI_FIRST` and up.
const HANDLED_INTID_COUNT: usize = 1020;

struct HandlerTable(UnsafeCell<[Option<RegisteredHandler>; HANDLED_INTID_COUNT]>);
// SAFETY: one CPU runs the kernel. A slot is written by `set_handler`
// before its INTID is enabled, so `dispatch` never reads a slot that is
// being written.
unsafe impl Sync for HandlerTable {}

static HANDLERS: HandlerTable = HandlerTable(UnsafeCell::new([None; HANDLED_INTID_COUNT]));

struct LpiHandlerTable(UnsafeCell<[Option<RegisteredHandler>; LPI_COUNT as usize]>);
// SAFETY: as `HandlerTable`.
unsafe impl Sync for LpiHandlerTable {}

static LPI_HANDLERS: LpiHandlerTable = LpiHandlerTable(UnsafeCell::new([None; LPI_COUNT as usize]));

/// The table slot of `intid`, or `None` for an INTID with no handler table
/// (1020 to 8191, and LPIs past the kernel's `LPI_COUNT`).
fn slot(intid: u32) -> Option<*mut Option<RegisteredHandler>> {
    // SAFETY: the indexes are checked against the table sizes.
    unsafe {
        if (intid as usize) < HANDLED_INTID_COUNT {
            Some((*HANDLERS.0.get()).as_mut_ptr().add(intid as usize))
        } else if intid >= LPI_FIRST && intid - LPI_FIRST < LPI_COUNT {
            Some((*LPI_HANDLERS.0.get()).as_mut_ptr().add((intid - LPI_FIRST) as usize))
        } else {
            None
        }
    }
}

/// Register `handler` for `intid`; it is called with `argument` each time
/// that interrupt fires. Call it before `enable(intid)`.
///
/// # Panics
/// If `intid` is neither an SGI, PPI or SPI (below 1020) nor one of the
/// first `LPI_COUNT` LPIs.
pub fn set_handler(intid: u32, handler: InterruptHandler, argument: usize) {
    let slot = slot(intid).expect("hal::irq::set_handler: INTID out of range");
    // SAFETY: see `HandlerTable`; the INTID is not enabled yet.
    unsafe { *slot = Some(RegisteredHandler { handler, argument }) };
}

/// Enable a device interrupt in the interrupt controller, at the priority
/// every peripheral shares, edge- or level-triggered as the firmware
/// described it.
///
/// # Safety
/// Must be called after `hal::platform::init` brought up the controller.
pub unsafe fn enable(interrupt: Interrupt) {
    gic::enable_interrupt(interrupt.intid, InterruptPriority::Peripheral, interrupt.trigger);
}

/// Handle one pending interrupt: acknowledge, call its handler, end it.
///
/// Called from `exception_handler_irq_el1` and `exception_handler_irq_el0`.
pub fn dispatch() {
    // SAFETY: we are in the EL1 IRQ handler, after platform init.
    let intid = unsafe { gic::acknowledge() };
    if intid == INTID_SPURIOUS {
        // No interrupt was pending: no end of interrupt for it
        // (IHI 0048B §3.3, IHI 0069 §2.2.1).
        return;
    }
    // SAFETY: see `HandlerTable`.
    let registered = slot(intid).and_then(|slot| unsafe { *slot });
    match registered {
        Some(entry) => (entry.handler)(entry.argument),
        None => {
            uart::puts("IRQ: unexpected INTID ");
            uart::put_hex(intid as u64);
            uart::puts("\r\n");
        }
    }
    // SAFETY: the same handler context acknowledged `intid`.
    unsafe { gic::end_of_interrupt(intid) };
}
