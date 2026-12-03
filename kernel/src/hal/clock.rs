// hal/clock.rs - Wall-clock time (CLOCK_REALTIME and file timestamps).
//
// The wall clock is the time read once at boot plus the time the Generic
// Timer's counter has run since. `set_boot_time` records the boot time,
// which `platform::init` takes from the bootloader (Limine "Date at Boot",
// read by the firmware from the RTC), else from a PL031 the devicetree
// describes, else the UNIX epoch with a message: the baseline
// (docs/specs/arm-platform-baseline.md §10) assumes no RTC device at all.

use crate::arch::arm64::timer::{read_counter, read_counter_frequency};

/// Seconds since the Unix epoch at the boot snapshot.
///
/// SAFETY: written once by `set_boot_time` during single-threaded boot,
/// before any reader runs; then only read.
static mut BOOT_SECONDS: u64 = 0;

/// Record the wall-clock time at boot, here and in the vDSO data page, so
/// the fast `clock_gettime` in EL0 computes the same time as the kernel.
///
/// # Safety
/// Must be called once, from the single-threaded boot path, before IRQs
/// are unmasked.
pub unsafe fn set_boot_time(seconds_since_epoch: u64) {
    BOOT_SECONDS = seconds_since_epoch;
    crate::vdso::vdso_set_boot_rtc_seconds(seconds_since_epoch);
}

/// Return the current real-time clock value as `(seconds_since_epoch, subsecond_ns)`:
/// the boot-time snapshot plus CNTPCT_EL0, the same sum the vDSO
/// clock_gettime computes, so kernel file times and user clocks agree.
/// Timer ticks are not used because they are lost while IRQs are masked.
pub fn wall_clock_now() -> (u64, u64) {
    let counter = read_counter();
    let frequency = read_counter_frequency();
    // SAFETY: BOOT_SECONDS is written once during boot, before any caller.
    let boot_seconds = unsafe { BOOT_SECONDS };
    (boot_seconds + counter / frequency, (counter % frequency) * 1_000_000_000 / frequency)
}
