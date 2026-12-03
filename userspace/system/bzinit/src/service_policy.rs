//! Restart backoff, stop timeout and log size: the numbers that decide what
//! bzinit does when a service exits, and the pure arithmetic on them.
//!
//! This module has no system calls, so `bzinit-tests` compiles it on the host
//! (with `toml_parser.rs`) and checks it there.
//!
//! The backoff rule, as the service owner sees it:
//!
//! - A service with `restart = "always"` that exits is started again after
//!   a delay of 1 s, 2 s, 4 s, ... doubling with each exit in a row, never
//!   more than `restart_delay_max_seconds` (default 60).
//! - An exit counts as "quick" when the run lasted at most
//!   `restart_window_seconds` (default 10). A longer run means the service
//!   was healthy: the count starts again from zero.
//! - After `restart_limit` quick exits in a row (default 5) the service is
//!   `failed` and stays down until `bzctl start` or `bzctl restart`.
//! - A service that exits with status `EXIT_UNAVAILABLE` (69) says it cannot
//!   run on this machine at all (bzdisplayd without a framebuffer): it is
//!   `failed` at once, whatever `restart` says, because starting it again
//!   cannot change the hardware.

use crate::toml_parser::ParsedToml;

/// Default for `restart_delay_max_seconds`: the longest wait between restarts.
pub const DEFAULT_RESTART_DELAY_MAX_SECONDS: u64 = 60;
/// Default for `restart_limit`: quick exits in a row before `failed`.
pub const DEFAULT_RESTART_LIMIT: u32 = 5;
/// Default for `restart_window_seconds`: a run this short or shorter is quick.
pub const DEFAULT_RESTART_WINDOW_SECONDS: u64 = 10;
/// Default for `stop_timeout_seconds`: time between SIGTERM and SIGKILL.
pub const DEFAULT_STOP_TIMEOUT_SECONDS: u64 = 5;
/// Default for `log_max_bytes`: a service log larger than this is rotated to
/// `<service>.log.1` the next time the service starts (1 MiB).
pub const DEFAULT_LOG_MAX_BYTES: u64 = 1024 * 1024;

/// The per-service numbers read from the `[Service]` section.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServicePolicy {
    pub restart_delay_max_seconds: u64,
    pub restart_limit: u32,
    pub restart_window_seconds: u64,
    pub stop_timeout_seconds: u64,
    pub log_max_bytes: u64,
    /// `autostart = "false"` leaves the service stopped at boot; it runs
    /// only after `bzctl start`.
    pub autostart: bool,
}

impl ServicePolicy {
    /// Read the keys from `[Service]`; a missing or unparsable value takes
    /// its default, so an old service file keeps working.
    pub fn from_toml(toml: &ParsedToml) -> ServicePolicy {
        let number = |key: &str, default: u64| {
            toml.get_string("Service", key)
                .and_then(|text| text.parse::<u64>().ok())
                .unwrap_or(default)
        };
        ServicePolicy {
            restart_delay_max_seconds: number("restart_delay_max_seconds", DEFAULT_RESTART_DELAY_MAX_SECONDS).max(1),
            // A limit of 0 would fail a service before its first restart.
            restart_limit: (number("restart_limit", DEFAULT_RESTART_LIMIT as u64).clamp(1, u32::MAX as u64)) as u32,
            restart_window_seconds: number("restart_window_seconds", DEFAULT_RESTART_WINDOW_SECONDS),
            stop_timeout_seconds: number("stop_timeout_seconds", DEFAULT_STOP_TIMEOUT_SECONDS),
            log_max_bytes: number("log_max_bytes", DEFAULT_LOG_MAX_BYTES),
            autostart: toml.get_string("Service", "autostart") != Some("false"),
        }
    }
}

/// The exit status a service uses to say "this machine cannot run me; do
/// not restart me": `EX_UNAVAILABLE` from BSD `<sysexits.h>` ("a service is
/// unavailable ... a support program or file does not exist").
pub const EXIT_UNAVAILABLE: i32 = 69;

/// True when the POSIX-encoded wait status `exit_status` is a normal exit
/// (bits 6:0 zero) with exit code `EXIT_UNAVAILABLE` (bits 15:8).
pub fn exited_unavailable(exit_status: i32) -> bool {
    exit_status & 0x7F == 0 && (exit_status >> 8) & 0xFF == EXIT_UNAVAILABLE
}

/// What bzinit does after a `restart = "always"` service exits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitDecision {
    /// Start it again after this many seconds.
    RestartAfterSeconds(u64),
    /// Too many quick exits in a row: mark it `failed`.
    GiveUp,
}

/// Count this exit: `previous_quick_exits` quick exits came before it in a
/// row, and the run that just ended lasted `run_milliseconds`. Returns the
/// new count and the decision.
pub fn decide_after_exit(
    policy: &ServicePolicy,
    previous_quick_exits: u32,
    run_milliseconds: u64,
) -> (u32, ExitDecision) {
    let quick = run_milliseconds <= policy.restart_window_seconds.saturating_mul(1000);
    let quick_exits = if quick { previous_quick_exits.saturating_add(1) } else { 0 };
    if quick_exits >= policy.restart_limit {
        return (quick_exits, ExitDecision::GiveUp);
    }
    (quick_exits, ExitDecision::RestartAfterSeconds(restart_delay_seconds(quick_exits, policy.restart_delay_max_seconds)))
}

/// Delay before the next start: 1 s after the first exit in a row (or an
/// exit after a long run, `quick_exits` 0), doubling with each further quick
/// exit, capped at `maximum_seconds`.
pub fn restart_delay_seconds(quick_exits: u32, maximum_seconds: u64) -> u64 {
    let doublings = quick_exits.saturating_sub(1).min(63);
    (1u64 << doublings).min(maximum_seconds)
}
