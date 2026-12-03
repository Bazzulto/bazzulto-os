// arch/arm64/timer.rs - Arm Generic Timer driver: the kernel tick.
//
// The Generic Timer has one system counter (CNTPCT_EL0, and its offset
// view CNTVCT_EL0) ticking at the frequency firmware wrote in CNTFRQ_EL0,
// and several per-PE timers that compare against it. Which timer the
// kernel uses depends on the exception level Limine entered it at
// (docs/specs/arm-platform-baseline.md §6, owner decision D9):
//
// | Kernel at | Timer | Compares | Registers |
// |---|---|---|---|
// | EL1 | EL1 virtual timer (CNTV) | CNTVCT_EL0 | CNTV_CTL_EL0, CNTV_CVAL_EL0 |
// | EL2 (VHE) | EL2 physical timer (CNTHP) | CNTPCT_EL0 | CNTP_CTL_EL0, CNTP_CVAL_EL0, which reach CNTHP_CTL_EL2 / CNTHP_CVAL_EL2 under HCR_EL2.E2H |
//
// The virtual timer at EL1 because a hypervisor passes it through without
// trapping (Arm VBSA DEN0150 requires the virtual counter); at EL2 the
// EL2 physical timer because it is what EL2 owns. A timer fires when its
// counter reaches CVAL, with CTL.ENABLE = 1 and CTL.IMASK = 0. Its
// interrupt (a PPI) comes from the firmware, never from a constant.
//
// Key corrections vs the C implementation:
//   - Timer frequency is ALWAYS read from CNTFRQ_EL0 at runtime (never
//     hardcoded to 24 MHz).  If the firmware sets an unexpected value, the
//     driver logs it and falls back to a safe assumption.
//   - `ticks_per_ms` is validated: if CNTFRQ_EL0 is 0 the driver panics
//     with an informative message rather than dividing by zero.
//   - Overflow is handled: the compare value is clamped if it would wrap.
//
// Reference: ARM ARM DDI 0487 D11 "The Generic Timer".

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use crate::drivers::uart;

// ---------------------------------------------------------------------------
// Global tick counter — incremented every TICK_INTERVAL_MS by handle_irq().
// ---------------------------------------------------------------------------

/// Monotonically increasing counter of timer IRQs fired since boot.
///
/// Each increment represents TICK_INTERVAL_MS (10 ms) of elapsed time.
/// Used by `nanosleep` and other subsystems that need coarse time tracking.
///
/// `Ordering::Relaxed` is safe for reads/writes from the single-core IRQ
/// context: there are no other CPUs that could race here, and IRQs are
/// disabled on entry to the handler.
static TICK_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Return the current value of the kernel tick counter.
///
/// Each tick represents `TICK_INTERVAL_MS` milliseconds.
pub fn current_tick() -> u64 {
    TICK_COUNTER.load(Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// System register helpers
// ---------------------------------------------------------------------------

/// Read the counter frequency from CNTFRQ_EL0 (set by firmware / UEFI).
///
/// This register contains the frequency of the system counter in Hz.
/// It differs between machines and QEMU versions, so it is always read.
///
/// Reference: ARM ARM DDI 0487 D11.2.18 CNTFRQ_EL0.
#[inline]
pub fn read_counter_frequency() -> u64 {
    let frequency: u64;
    unsafe { core::arch::asm!("mrs {}, cntfrq_el0", out(reg) frequency) };
    frequency
}

/// Read the current 64-bit physical counter value.
///
/// CNTPCT_EL0 is a monotonically increasing counter driven at the frequency
/// reported by CNTFRQ_EL0.  It never resets during normal operation.
///
/// Reference: ARM ARM DDI 0487 D11.2.20 CNTPCT_EL0.
#[inline]
pub fn read_counter() -> u64 {
    let count: u64;
    unsafe { core::arch::asm!("mrs {}, cntpct_el0", out(reg) count) };
    count
}

/// Which timer `init` chose: true for the EL2 physical timer (CNTHP),
/// false for the EL1 virtual timer (CNTV). Written once by `init`.
static USES_EL2_PHYSICAL_TIMER: AtomicBool = AtomicBool::new(false);

/// Arm the chosen timer to fire when its counter reaches `deadline`
/// counter ticks from now, and enable its interrupt.
///
/// CVAL holds the compare value; CTL bit 0 ENABLE turns the timer on and
/// bit 1 IMASK, left 0, lets it raise its interrupt (ARM ARM DDI 0487
/// §D24.10 "Generic Timer registers": CNTV_CVAL_EL0, CNTV_CTL_EL0,
/// CNTP_CVAL_EL0, CNTP_CTL_EL0, CNTHP_CVAL_EL2, CNTHP_CTL_EL2).
#[inline]
unsafe fn arm_timer(ticks_from_now: u64) {
    if USES_EL2_PHYSICAL_TIMER.load(Ordering::Relaxed) {
        // At EL2 with HCR_EL2.E2H = 1 the CNTP_*_EL0 names reach CNTHP_*_EL2.
        let deadline = read_counter().saturating_add(ticks_from_now);
        core::arch::asm!("msr cntp_cval_el0, {}", in(reg) deadline);
        core::arch::asm!("msr cntp_ctl_el0, {}", in(reg) CTL_ENABLE);
    } else {
        // CNTV compares against the virtual count, CNTVCT_EL0.
        let now: u64;
        core::arch::asm!("mrs {}, cntvct_el0", out(reg) now);
        core::arch::asm!("msr cntv_cval_el0, {}", in(reg) now.saturating_add(ticks_from_now));
        core::arch::asm!("msr cntv_ctl_el0, {}", in(reg) CTL_ENABLE);
    }
}

// ---------------------------------------------------------------------------
// CNTP_CTL_EL0 bit masks
// ---------------------------------------------------------------------------

/// CNTx_CTL bit [0]: timer enable. Bit [1], IMASK, stays 0 so the
/// interrupt is delivered.
const CTL_ENABLE: u64 = 1 << 0;

// ---------------------------------------------------------------------------
// Timer driver
// ---------------------------------------------------------------------------

/// Minimum sane counter frequency: 1 kHz.  Firmware frequencies below this
/// indicate a misconfiguration.
const MINIMUM_COUNTER_FREQUENCY_HZ: u64 = 1_000;

/// Maximum sane counter frequency: 10 GHz.  Above this the hardware is
/// exotic and our millisecond precision assumptions may break.
const MAXIMUM_COUNTER_FREQUENCY_HZ: u64 = 10_000_000_000;

/// Scheduler tick interval in milliseconds.
///
/// This defines how often the timer fires for scheduler preemption.
/// 10 ms gives 100 Hz, a common kernel tick rate. It is a kernel policy,
/// not a hardware fact: the hardware only gives the counter frequency.
pub const TICK_INTERVAL_MS: u64 = 10;

/// Counter ticks per millisecond, derived from CNTFRQ_EL0 by `init`.
///
/// Written once on the boot CPU before the timer interrupt is enabled at
/// the CPU (IRQs are still masked), then only read, so `Relaxed` is enough.
static COUNTER_TICKS_PER_MILLISECOND: AtomicU64 = AtomicU64::new(0);

/// Validate the counter frequency, let EL0 read the counter, and arm the
/// first tick on the boot CPU with the EL2 physical timer
/// (`use_el2_physical_timer`) or the EL1 virtual timer.
///
/// # Safety
/// Must be called after the interrupt controller is initialised and the
/// timer interrupt is enabled in it. A zero CNTFRQ_EL0 must have been
/// refused before (`platform::init`).
pub unsafe fn init(use_el2_physical_timer: bool) {
    USES_EL2_PHYSICAL_TIMER.store(use_el2_physical_timer, Ordering::Relaxed);
    let frequency = read_counter_frequency();
    if frequency < MINIMUM_COUNTER_FREQUENCY_HZ {
        panic!("CNTFRQ_EL0 too low — firmware reported less than 1 kHz");
    }
    if frequency > MAXIMUM_COUNTER_FREQUENCY_HZ {
        // Surprising but not fatal — log and continue.
        uart::puts("WARN: CNTFRQ_EL0 suspiciously high (> 10 GHz) — check firmware\r\n");
    }

    let ticks_per_ms = frequency / 1_000;

    {
        use core::fmt::Write;
        let _ = write!(uart::UartWriter, "Timer: CNTFRQ_EL0 = {} Hz  ({} ticks/ms)\r\n",
                       frequency, ticks_per_ms);
    }

    // Allow EL0 to read CNTPCT_EL0 (physical counter) and CNTVCT_EL0 (virtual
    // counter) directly without trapping to EL1.
    // CNTKCTL_EL1 bit 0 = EL0PCTEN, bit 1 = EL0VCTEN.
    // Required for the vDSO fast clock_gettime implementation which executes
    // `mrs x2, CNTPCT_EL0` from EL0. At EL2 with HCR_EL2.E2H = 1 the name
    // reaches CNTHCTL_EL2, whose bits 0 and 1 have the same meaning in that
    // format; the other bits written 0 trap no EL0 access the kernel allows.
    // Reference: ARM ARM DDI 0487 D11.2.14 CNTKCTL_EL1, CNTHCTL_EL2.
    core::arch::asm!(
        "msr cntkctl_el1, {v}",
        v = in(reg) 0b11u64,
        options(nostack, nomem)
    );

    COUNTER_TICKS_PER_MILLISECOND.store(ticks_per_ms, Ordering::Relaxed);
    arm_next_tick();
}

/// Handle a timer interrupt: count the tick and re-arm the timer.
///
/// Registered with `hal::irq::set_handler` for the timer INTID; the
/// argument is unused.
pub fn handle_interrupt(_argument: usize) {
    // Increment tick counter before re-arming so that any code reading
    // current_tick() after this IRQ sees the updated value.
    TICK_COUNTER.fetch_add(1, Ordering::Relaxed);
    // SAFETY: called from the EL1 IRQ handler after `init`.
    unsafe { arm_next_tick() };
}

/// Arm the chosen timer to fire `TICK_INTERVAL_MS` from now.
///
/// Overflow is handled with `saturating_add` — if the counter is within
/// `ticks_interval` of wrapping (happens after ~585 years at 1 GHz),
/// we clamp to u64::MAX, which is still in the future.
unsafe fn arm_next_tick() {
    let ticks_per_ms = COUNTER_TICKS_PER_MILLISECOND.load(Ordering::Relaxed);
    arm_timer(ticks_per_ms.saturating_mul(TICK_INTERVAL_MS));
}
