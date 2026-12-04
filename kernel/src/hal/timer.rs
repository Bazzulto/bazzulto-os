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

/// Milliseconds on the free-running system counter, which counts whether or
/// not timer interrupts are on. A driver that polls a device with a
/// deadline (an NVMe controller reset, a command that must finish) uses it,
/// because `current_tick` stops while IRQs are masked and has a 10 ms
/// resolution.
pub fn monotonic_milliseconds() -> u64 {
    let frequency = crate::arch::arm64::timer::read_counter_frequency();
    // 128-bit intermediate: the counter times 1000 would overflow a u64
    // after a few hundred days at 24 MHz.
    (crate::arch::arm64::timer::read_counter() as u128 * 1000 / frequency as u128) as u64
}
