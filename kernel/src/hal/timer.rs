// hal/timer.rs - The kernel tick: a counter of timer interrupts since boot.
//
// Everything that measures time in ticks (sleeps, poll timeouts, the
// scheduler, uptime, Btrfs commits) reads it here. The tick comes from the
// Arm Generic Timer (`arch/arm64/timer.rs`), which every Arm BSA system
// has (DEN0094, "Generic Timer"); its frequency is read from CNTFRQ_EL0.

/// Length of one tick in milliseconds (100 Hz).
pub use crate::arch::arm64::timer::TICK_INTERVAL_MS;

/// Ticks counted since the timer was started on the boot CPU.
pub fn current_tick() -> u64 {
    crate::arch::arm64::timer::current_tick()
}
