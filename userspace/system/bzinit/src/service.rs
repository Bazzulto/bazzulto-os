//! Service definition and runtime state types.

use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::capabilities;
use crate::service_policy::ServicePolicy;
use crate::toml_parser::parse;

// ---------------------------------------------------------------------------
// Definition
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RestartStrategy {
    /// `restart = "never"` (or no key): an exit leaves the service `failed`.
    Never,
    /// `restart = "always"`: start it again after the backoff delay of
    /// `service_policy`, until too many quick exits in a row.
    Always,
}

impl RestartStrategy {
    fn from_str(string_value: &str) -> RestartStrategy {
        match string_value {
            "always" => RestartStrategy::Always,
            _        => RestartStrategy::Never,
        }
    }
}

/// Parsed service definition from a `.service` file.
#[derive(Debug, Clone)]
pub struct ServiceDefinition {
    /// Short name (e.g. `"shell"`).
    pub name: String,
    /// Absolute binary path (e.g. `/system/bin/sh`).
    pub binary: String,
    /// `arguments = ["-c", "..."]`: argv[1..] for the binary. A service with
    /// arguments is started with fork + exec, since `spawn` passes none.
    pub arguments: Vec<String>,
    /// Services that must be running before this one starts.
    pub after: Vec<String>,
    pub restart_strategy: RestartStrategy,
    /// Backoff, stop timeout, log size and `autostart` (`service_policy.rs`).
    pub policy: ServicePolicy,
    /// Capability bitmask to grant the spawned process.
    ///
    /// Parsed from the `capabilities` array in the `.service` file.
    /// Example: `capabilities = ["display"]`
    pub capabilities: u64,
    /// If true, bzinit routes this service's stdout and stderr through the
    /// display pipe so bzdisplayd renders its output on screen. Otherwise
    /// they go to `/data/logs/<name>.log`.
    ///
    /// Set `display_output = true` in the `[Service]` section.
    pub display_output: bool,
    /// If true, this service IS the display server.  bzinit passes the read
    /// end of the display pipe as its stdin so it can render incoming text.
    pub is_display_server: bool,
    /// Optional user to run this service as (e.g. `"user"`).
    ///
    /// If set, bzinit uses fork + setuid/setgid + exec instead of spawn,
    /// dropping privileges to the specified UID/GID before executing the binary.
    /// The UID/GID are resolved from `/system/config/passwd` at boot time.
    /// If unset, the service inherits bzinit's identity (uid=0, system).
    pub run_as_uid: Option<u32>,
    pub run_as_gid: Option<u32>,
}

impl ServiceDefinition {
    /// Parse a `.service` file from its raw byte content.
    pub fn from_bytes(content: &[u8]) -> Option<ServiceDefinition> {
        let toml = parse(content);
        let name    = toml.get_string("Service", "name")?;
        let binary  = toml.get_string("Service", "binary")?;

        let after: Vec<String> = toml.get_array("Service", "after").to_vec();
        let arguments: Vec<String> = toml.get_array("Service", "arguments").to_vec();

        let restart_strategy = RestartStrategy::from_str(
            toml.get_string("Service", "restart").unwrap_or("never"),
        );

        let capabilities = parse_capabilities(
            toml.get_array("Service", "capabilities"),
        );

        let display_output = toml
            .get_string("Service", "display_output")
            .map(|value| value == "true")
            .unwrap_or(false);

        let is_display_server = toml
            .get_string("Service", "is_display_server")
            .map(|value| value == "true")
            .unwrap_or(false);

        // Optional `user` field: resolve to uid/gid from /system/config/passwd.
        let (run_as_uid, run_as_gid) = match toml.get_string("Service", "user") {
            Some(username) => resolve_user(username),
            None => (None, None),
        };

        Some(ServiceDefinition {
            name: String::from(name),
            binary: String::from(binary),
            arguments,
            after,
            restart_strategy,
            policy: ServicePolicy::from_toml(&toml),
            capabilities,
            display_output,
            is_display_server,
            run_as_uid,
            run_as_gid,
        })
    }
}

// ---------------------------------------------------------------------------
// Runtime state
// ---------------------------------------------------------------------------

/// Where a service is in its life; the README draws the transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceStatus {
    /// Loaded, not started yet (boot is still in progress).
    Pending,
    /// Its process is alive.
    Running,
    /// It exited; bzinit starts it again at `ServiceState::restart_at`.
    WaitingToRestart,
    /// `bzctl stop`/`restart` sent SIGTERM; waiting for the exit, with
    /// SIGKILL due at `ServiceState::kill_at`.
    Stopping,
    /// Too many quick exits, or `restart = "never"`: down until `bzctl start`.
    Failed,
    /// Stopped by `bzctl stop` or `autostart = "false"`: down until `bzctl start`.
    Stopped,
}

impl ServiceStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            ServiceStatus::Pending          => "pending",
            ServiceStatus::Running          => "running",
            ServiceStatus::WaitingToRestart => "waiting",
            ServiceStatus::Stopping         => "stopping",
            ServiceStatus::Failed           => "failed",
            ServiceStatus::Stopped          => "stopped",
        }
    }
}

/// Runtime state for a single service managed by bzinit. Times are
/// milliseconds of the monotonic clock (`supervisor::now_milliseconds`).
pub struct ServiceState {
    pub definition: ServiceDefinition,
    pub status: ServiceStatus,
    /// PID of the running process, or 0 if not running.
    pub pid: i32,
    /// Quick exits in a row (`service_policy::decide_after_exit`); shown by
    /// `bzctl status` as RETRIES.
    pub quick_exits: u32,
    /// When the current (or last) run started.
    pub started_at: u64,
    /// While `WaitingToRestart`: when to start it.
    pub restart_at: Option<u64>,
    /// While `Stopping`: when to send SIGKILL.
    pub kill_at: Option<u64>,
    /// While `Stopping`: start it again once it has exited (`bzctl restart`).
    pub start_after_stop: bool,
    /// Read end of the pipe that carries the service's stdout and stderr to
    /// bzinit, which appends it to the service's log
    /// (`supervisor::forward_service_output`); -1 when there is none (a
    /// display service, or the service is not running).
    pub output_pipe: i32,
    /// Output pipes of runs that have exited, still open because a child
    /// of the service may hold a write end: (read end, when to close it
    /// anyway, in `now_milliseconds`). See supervisor.rs "Service output".
    pub leftover_output: Vec<(i32, u64)>,
}

impl ServiceState {
    pub fn new(definition: ServiceDefinition) -> ServiceState {
        ServiceState {
            definition,
            status: ServiceStatus::Pending,
            pid: 0,
            quick_exits: 0,
            started_at: 0,
            restart_at: None,
            kill_at: None,
            start_after_stop: false,
            output_pipe: -1,
            leftover_output: Vec::new(),
        }
    }
}

// ---------------------------------------------------------------------------
// Capability parsing
// ---------------------------------------------------------------------------

/// Translate the `capabilities` string array from a `.service` file into a
/// bitmask using the constants from `bazzulto_system::capabilities`.
///
/// Unknown capability names are silently ignored — forward compatibility.
fn parse_capabilities(names: &[String]) -> u64 {
    let mut mask: u64 = 0;
    for name in names {
        match name.as_str() {
            "display" => mask |= capabilities::CAP_DISPLAY,
            "setcap"  => mask |= capabilities::CAP_SETCAP,
            _         => {} // unknown capability — ignore
        }
    }
    mask
}

/// Resolve a username to (uid, gid) by parsing `/system/config/passwd`.
///
/// Returns `(Some(uid), Some(gid))` on success, `(None, None)` if the user
/// is not found or the file cannot be read.
fn resolve_user(username: &str) -> (Option<u32>, Option<u32>) {
    use bazzulto_system::raw;
    // Read /system/config/passwd
    let mut path_buf = [0u8; 32];
    let path = b"/system/config/passwd\0";
    path_buf[..path.len()].copy_from_slice(path);
    let fd = raw::raw_open(path_buf.as_ptr(), 0, 0);
    if fd < 0 { return (None, None); }
    let mut buf = [0u8; 1024];
    let n = raw::raw_read(fd as i32, buf.as_mut_ptr(), buf.len());
    raw::raw_close(fd as i32);
    if n <= 0 { return (None, None); }

    // Parse line by line: name:x:uid:gid:...
    let content = match core::str::from_utf8(&buf[..n as usize]) {
        Ok(s) => s,
        Err(_) => return (None, None),
    };
    for line in content.lines() {
        let mut fields = line.splitn(5, ':');
        let name = match fields.next() { Some(n) => n, None => continue };
        if name != username { continue; }
        let _pass = fields.next(); // "x"
        let uid_str = match fields.next() { Some(s) => s, None => continue };
        let gid_str = match fields.next() { Some(s) => s, None => continue };
        let uid: u32 = match uid_str.parse() { Ok(v) => v, Err(_) => continue };
        let gid: u32 = match gid_str.parse() { Ok(v) => v, Err(_) => continue };
        return (Some(uid), Some(gid));
    }
    (None, None)
}
