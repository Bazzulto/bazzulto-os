//! Diagnostics (the BSL "Bazzulto.Diagnostics" module): timing, checks and
//! process statistics.
//!
//! Thread safety: every item is safe to use from any thread.

use crate::time::{Duration, Instant};
use crate::{check, raw};

/// Measures elapsed time on the monotonic clock.
///
/// Stability: stable.
#[derive(Clone, Copy, Debug)]
pub struct Stopwatch {
    start: Instant,
}

impl Stopwatch {
    /// A stopwatch started now. Stability: stable.
    pub fn start() -> Stopwatch {
        Stopwatch { start: Instant::now() }
    }

    /// Time since the start (or the last [`Stopwatch::reset`]).
    ///
    /// Stability: stable.
    pub fn elapsed(&self) -> Duration {
        self.start.elapsed()
    }

    /// [`Stopwatch::elapsed`] in whole milliseconds. Stability: stable.
    pub fn elapsed_ms(&self) -> u64 {
        self.elapsed().as_millis()
    }

    /// Restart from now. Stability: stable.
    pub fn reset(&mut self) {
        self.start = Instant::now();
    }
}

/// CPU time used by a process, from `getrusage`.
///
/// Stability: stable.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct CpuTimes {
    /// Time spent running user code.
    pub user: Duration,
    /// Time spent in the kernel (see docs/DEBT.md 1.7 for its accuracy).
    pub system: Duration,
}

/// Diagnostic helpers.
///
/// Stability: stable.
pub struct Diagnostics;

impl Diagnostics {
    /// Panic with `message` when `condition` is false. Stability: stable.
    #[track_caller]
    pub fn assert(condition: bool, message: &str) {
        if !condition {
            panic!("{}", message);
        }
    }

    /// CPU time of the calling process.
    ///
    /// Errors: kernel errors of `getrusage`. Stability: stable.
    pub fn process_times() -> Result<CpuTimes, i32> {
        cpu_times(0)
    }

    /// CPU time of the caller's children that have been waited for.
    ///
    /// Errors: kernel errors of `getrusage`. Stability: stable.
    pub fn children_times() -> Result<CpuTimes, i32> {
        cpu_times(-1)
    }
}

fn cpu_times(who: i32) -> Result<CpuTimes, i32> {
    let mut usage = [0u64; 4];
    check(raw::raw_getrusage(who, usage.as_mut_ptr() as *mut u8))?;
    let duration = |seconds: u64, microseconds: u64| {
        Duration::from_nanos(seconds.saturating_mul(1_000_000_000).saturating_add(microseconds.saturating_mul(1_000)))
    };
    Ok(CpuTimes { user: duration(usage[0], usage[1]), system: duration(usage[2], usage[3]) })
}
