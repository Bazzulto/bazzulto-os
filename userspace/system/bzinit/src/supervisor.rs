//! Service supervisor: spawn services, reap them, restart them with backoff,
//! stop them on request, and record what happened.
//!
//! Every function here works on the service table while the caller holds
//! its lock (`main.rs` owns the `Mutex`). Only the main thread spawns and
//! reaps: the kernel makes a child the child of the *thread* that created
//! it, so a process started by the control thread could not be waited for
//! by the main loop. The control thread only changes states and deadlines
//! (`apply_command`); the main loop acts on them on its next tick.

use alloc::vec::Vec;
use alloc::string::String;
use alloc::format;
use bazzulto_system::raw;
use bazzulto_system::time::{DateTime, clock_gettime, ClockId};
use bazzulto_io::stream::stderr;
use crate::protocol::Command;
use crate::service::{ServiceState, ServiceStatus, RestartStrategy};
use crate::service_policy::{decide_after_exit, ExitDecision};

const SIGKILL: i32 = 9;
const SIGTERM: i32 = 15;
/// `wait4` option: return 0 instead of blocking when no child has exited.
const WNOHANG: i32 = 1;

/// Milliseconds of the monotonic clock (time since boot). Every deadline in
/// the service table is on this clock, so a change of the wall clock never
/// shortens or stretches a backoff.
pub fn now_milliseconds() -> u64 {
    clock_gettime(ClockId::Monotonic)
        .map(|time| time.seconds * 1000 + time.nanoseconds / 1_000_000)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Display pipe
// ---------------------------------------------------------------------------

/// Holds the read and write ends of the display output pipe.
///
/// - `read_fd`  — bzdisplayd's stdin: it reads text from here and renders it.
/// - `write_fd` — other services' stdout/stderr: their output arrives here.
#[derive(Clone, Copy)]
pub struct DisplayPipe {
    pub read_fd:  i32,
    pub write_fd: i32,
}

impl DisplayPipe {
    /// Create the pipe.  Returns `None` if the syscall fails.
    pub fn create() -> Option<DisplayPipe> {
        let mut fd_pair = [0i32; 2];
        let result = raw::raw_pipe(fd_pair.as_mut_ptr());
        if result < 0 {
            return None;
        }
        Some(DisplayPipe {
            read_fd:  fd_pair[0],
            write_fd: fd_pair[1],
        })
    }
}

// ---------------------------------------------------------------------------
// Boot
// ---------------------------------------------------------------------------

/// Spawn services in the dependency-resolved order given by `order`. A
/// service with `autostart = "false"` is left `stopped`.
pub fn boot_services(
    services: &mut [ServiceState],
    order: &[usize],
    display_pipe: Option<DisplayPipe>,
) {
    for &index in order {
        let service_state = &mut services[index];
        if service_state.definition.policy.autostart {
            spawn_service(service_state, display_pipe, now_milliseconds());
        } else {
            service_state.status = ServiceStatus::Stopped;
        }
    }
}

// ---------------------------------------------------------------------------
// One tick of the main loop
// ---------------------------------------------------------------------------

/// Reap every child that has exited, without blocking. Returns true when a
/// service changed state.
pub fn reap_children(services: &mut [ServiceState], display_pipe: Option<DisplayPipe>) -> bool {
    let mut changed = false;
    loop {
        let mut exit_status: i32 = 0;
        let pid = raw::raw_wait(-1, &mut exit_status as *mut i32, WNOHANG);
        // 0: children exist, none has exited; negative: ECHILD, no children.
        if pid <= 0 {
            return changed;
        }
        let now = now_milliseconds();
        // An unknown PID is an orphan that the kernel gave to PID 1: reaping
        // it is all there is to do.
        if let Some(service_state) = services.iter_mut().find(|state| state.pid == pid as i32) {
            handle_child_exit(service_state, exit_status, now, display_pipe);
            changed = true;
        }
    }
}

/// A service's process ended with the POSIX-encoded `exit_status`.
fn handle_child_exit(
    service_state: &mut ServiceState,
    exit_status: i32,
    now: u64,
    display_pipe: Option<DisplayPipe>,
) {
    service_state.pid = 0;
    service_state.kill_at = None;
    log_event(&service_state.definition.name, &format!("exited with status {}", exit_status));

    if service_state.status == ServiceStatus::Stopping {
        if service_state.start_after_stop {
            service_state.start_after_stop = false;
            service_state.quick_exits = 0;
            spawn_service(service_state, display_pipe, now);
        } else {
            service_state.status = ServiceStatus::Stopped;
            log_event(&service_state.definition.name, "stopped");
        }
        return;
    }
    schedule_restart_or_fail(service_state, now);
}

/// Apply the restart policy after an unexpected end of a run (an exit, or a
/// spawn that failed).
fn schedule_restart_or_fail(service_state: &mut ServiceState, now: u64) {
    let name = &service_state.definition.name;
    if service_state.definition.restart_strategy == RestartStrategy::Never {
        service_state.status = ServiceStatus::Failed;
        log_event(name, "will not be restarted (restart = never)");
        return;
    }
    let run_milliseconds = now.saturating_sub(service_state.started_at);
    let (quick_exits, decision) = decide_after_exit(
        &service_state.definition.policy, service_state.quick_exits, run_milliseconds,
    );
    service_state.quick_exits = quick_exits;
    match decision {
        ExitDecision::RestartAfterSeconds(seconds) => {
            service_state.status = ServiceStatus::WaitingToRestart;
            service_state.restart_at = Some(now + seconds * 1000);
            log_event(name, &format!("restarting in {} s", seconds));
        }
        ExitDecision::GiveUp => {
            service_state.status = ServiceStatus::Failed;
            service_state.restart_at = None;
            log_event(name, &format!(
                "failed: {} quick exits in a row; bzctl start or restart brings it back", quick_exits,
            ));
        }
    }
}

/// Start the services whose restart time has come and SIGKILL those that
/// ignored SIGTERM for too long. Returns true when something changed.
pub fn run_due_timers(services: &mut [ServiceState], now: u64, display_pipe: Option<DisplayPipe>) -> bool {
    let mut changed = false;
    for service_state in services.iter_mut() {
        if service_state.status == ServiceStatus::WaitingToRestart
            && service_state.restart_at.is_some_and(|at| at <= now)
        {
            service_state.restart_at = None;
            spawn_service(service_state, display_pipe, now);
            changed = true;
        }
        if service_state.status == ServiceStatus::Stopping
            && service_state.kill_at.is_some_and(|at| at <= now)
        {
            service_state.kill_at = None;
            raw::raw_kill(service_state.pid, SIGKILL);
            log_event(&service_state.definition.name, &format!(
                "did not stop within {} s of SIGTERM, sent SIGKILL",
                service_state.definition.policy.stop_timeout_seconds,
            ));
        }
    }
    changed
}

/// The earliest pending deadline, if any: the main loop sleeps until then.
pub fn next_deadline(services: &[ServiceState]) -> Option<u64> {
    services.iter()
        .flat_map(|state| [state.restart_at, state.kill_at])
        .flatten()
        .min()
}

// ---------------------------------------------------------------------------
// Control commands (called by the control thread)
// ---------------------------------------------------------------------------

/// Carry out `start`, `stop` or `restart` on the named service. Nothing is
/// spawned here (see the module comment): a start sets `restart_at` to now,
/// and the main loop starts it within one tick.
pub fn apply_command(services: &mut [ServiceState], command: Command, name: &str, now: u64) -> Result<(), &'static str> {
    let service_state = services.iter_mut()
        .find(|state| state.definition.name == name)
        .ok_or("unknown service")?;
    log_event(name, &format!("bzctl {}", command.word()));
    match (command, service_state.status) {
        (Command::Status, _) => {}
        (Command::Stop, ServiceStatus::Running) => send_sigterm(service_state, now, false),
        (Command::Stop, ServiceStatus::Stopping) => service_state.start_after_stop = false,
        (Command::Stop, ServiceStatus::Stopped) => {}
        (Command::Stop, _) => {
            service_state.status = ServiceStatus::Stopped;
            service_state.restart_at = None;
        }
        (Command::Restart, ServiceStatus::Running) => send_sigterm(service_state, now, true),
        (Command::Start, ServiceStatus::Running) => {}
        (Command::Start | Command::Restart, ServiceStatus::Stopping) => service_state.start_after_stop = true,
        (Command::Start | Command::Restart, _) => {
            // Stopped, failed, pending or waiting: start now, with a fresh count.
            service_state.quick_exits = 0;
            service_state.status = ServiceStatus::WaitingToRestart;
            service_state.restart_at = Some(now);
        }
    }
    Ok(())
}

fn send_sigterm(service_state: &mut ServiceState, now: u64, start_after_stop: bool) {
    raw::raw_kill(service_state.pid, SIGTERM);
    service_state.status = ServiceStatus::Stopping;
    service_state.start_after_stop = start_after_stop;
    service_state.kill_at = Some(now + service_state.definition.policy.stop_timeout_seconds * 1000);
}

// ---------------------------------------------------------------------------
// State snapshot and logs
// ---------------------------------------------------------------------------

pub const LOG_DIRECTORY: &str = "/data/logs";
/// Read by `bzctl status` when the caller may not use the control socket.
const STATE_PATH: &str = "/data/logs/services.state";
/// Boot and exit events of every service.
pub const EVENT_LOG_PATH: &str = "/data/logs/bazzulto.log";

const O_WRONLY_CREATE_APPEND: i32 = 0o1 | 0o100 | 0o2000;
const O_WRONLY_CREATE_TRUNCATE: i32 = 0o1 | 0o100 | 0o1000;
/// Logs and the snapshot are readable by everyone, written only by bzinit
/// (root), like `bazzulto.log` always was: `bzctl status` and `bzctl logs`
/// work for any user.
const LOG_FILE_MODE: u32 = 0o644;

/// One status line per service, `name status pid=PID retries=N`: the state
/// file and the control socket's `status` reply share this format.
pub fn status_line(service_state: &ServiceState) -> String {
    format!(
        "{} {} pid={} retries={}",
        service_state.definition.name,
        service_state.status.as_str(),
        service_state.pid,
        service_state.quick_exits,
    )
}

/// Rewrite the state snapshot, one `status_line` per service.
pub fn write_state(services: &[ServiceState]) {
    let mut content = String::new();
    for service_state in services {
        content.push_str(&status_line(service_state));
        content.push('\n');
    }
    let state_fd = open_log_file(STATE_PATH, O_WRONLY_CREATE_TRUNCATE);
    if state_fd < 0 { return; }
    raw::raw_write(state_fd, content.as_ptr(), content.len());
    raw::raw_close(state_fd);
}

/// Append `[time] [bzinit] service 'name' event` to the event log.
pub fn log_event(service_name: &str, event: &str) {
    let log_fd = open_log_file(EVENT_LOG_PATH, O_WRONLY_CREATE_APPEND);
    if log_fd < 0 { return; }
    let line = format!(
        "[{}] [bzinit] service '{}' {}\n",
        DateTime::now().format_iso8601(), service_name, event,
    );
    raw::raw_write(log_fd, line.as_ptr(), line.len());
    raw::raw_close(log_fd);
}

/// Open a file under `/data/logs`, creating the directory first if someone
/// removed it: losing the log directory must not lose the logs after it.
fn open_log_file(path: &str, flags: i32) -> i32 {
    let _ = bazzulto_io::create_dir_all(LOG_DIRECTORY);
    let Ok(path_bytes) = bazzulto_system::c_string(path) else { return -1 };
    raw::raw_open(path_bytes.as_ptr(), flags, LOG_FILE_MODE) as i32
}

/// Open `/data/logs/<service>.log` for appending. If it has grown past
/// `maximum_bytes` it is first renamed to `<service>.log.1` (replacing the
/// previous one), so a service's logs take at most about twice that.
///
/// The check runs only here, when the service starts: the service writes
/// to the file directly, so bzinit cannot cut a file it is writing.
pub fn open_service_log(service_name: &str, maximum_bytes: u64) -> i32 {
    let path = format!("{}/{}.log", LOG_DIRECTORY, service_name);
    let log_fd = open_log_file(&path, O_WRONLY_CREATE_APPEND);
    if log_fd < 0 {
        return log_fd;
    }
    // SEEK_END (2) returns the size.
    let size = raw::raw_seek(log_fd, 0, 2);
    if size > 0 && size as u64 > maximum_bytes {
        raw::raw_close(log_fd);
        let rotated = format!("{}.1", path);
        if let (Ok(from), Ok(to)) = (bazzulto_system::c_string(&path), bazzulto_system::c_string(&rotated)) {
            raw::raw_rename(from.as_ptr(), to.as_ptr());
        }
        log_event(service_name, &format!("log rotated to {}", rotated));
        return open_log_file(&path, O_WRONLY_CREATE_APPEND);
    }
    log_fd
}

// ---------------------------------------------------------------------------
// Spawning
// ---------------------------------------------------------------------------

/// Start the service's process with the right descriptors 0, 1 and 2.
///
/// The child inherits bzinit's descriptors, so bzinit points its own 0, 1
/// and 2 where the child's must go, starts the child, then puts its own
/// back (from copies made with `dup`):
///
/// - the display server reads the display pipe on fd 0;
/// - a `display_output` service writes to the display pipe on 1 and 2;
/// - any other service writes to `/data/logs/<name>.log` on 1 and 2.
fn spawn_service(service_state: &mut ServiceState, display_pipe: Option<DisplayPipe>, now: u64) {
    let definition = &service_state.definition;
    let input_fd = match display_pipe {
        Some(pipe) if definition.is_display_server => Some(pipe.read_fd),
        _ => None,
    };
    let mut log_fd = -1;
    let output_fd = match display_pipe {
        Some(pipe) if definition.display_output => Some(pipe.write_fd),
        _ => {
            log_fd = open_service_log(&definition.name, definition.policy.log_max_bytes);
            if log_fd >= 0 { Some(log_fd) } else { None }
        }
    };

    let saved_stdin = input_fd.map(|fd| { let saved = raw::raw_dup(0); raw::raw_dup2(fd, 0); saved });
    let saved_output = output_fd.map(|fd| {
        let saved = (raw::raw_dup(1), raw::raw_dup(2));
        raw::raw_dup2(fd, 1);
        raw::raw_dup2(fd, 2);
        saved
    });

    spawn_process(service_state);

    if let Some(saved) = saved_stdin {
        restore_descriptor(saved, 0);
    }
    if let Some((saved_stdout, saved_stderr)) = saved_output {
        restore_descriptor(saved_stdout, 1);
        restore_descriptor(saved_stderr, 2);
    }
    if log_fd >= 0 {
        raw::raw_close(log_fd);
    }

    service_state.started_at = now;
    if service_state.pid > 0 {
        service_state.status = ServiceStatus::Running;
        log_event(&service_state.definition.name, &format!("started as pid {}", service_state.pid));
    } else {
        log_event(&service_state.definition.name, "failed to start");
        // A failed spawn counts as a run of length zero: it backs off like
        // a crash instead of retrying in a tight loop.
        schedule_restart_or_fail(service_state, now);
    }
}

fn restore_descriptor(saved: i64, target: i32) {
    if saved >= 0 {
        raw::raw_dup2(saved as i32, target);
        raw::raw_close(saved as i32);
    }
}

/// Create the process and store its PID (0 when it could not be created).
///
/// A service with a `user` or with `arguments` is started with fork +
/// setgid/setuid + exec, the standard Unix pattern; otherwise with the
/// `spawn` call, which inherits bzinit's uid 0 and can grant capabilities.
fn spawn_process(service_state: &mut ServiceState) {
    let definition = &service_state.definition;
    service_state.pid = 0;
    let run_as = match (definition.run_as_uid, definition.run_as_gid) {
        (Some(uid), Some(gid)) => Some((uid, gid)),
        _ => None,
    };

    if run_as.is_none() && definition.arguments.is_empty() {
        let Ok(binary) = bazzulto_system::c_string(&definition.binary) else { return };
        let result = raw::raw_spawn_with_capabilities(binary.as_ptr(), definition.capabilities);
        if result < 0 {
            let _ = stderr().write_all(format!("bzinit: failed to spawn '{}'\n", definition.binary).as_bytes());
        } else {
            service_state.pid = result as i32;
        }
        return;
    }

    // Everything the child needs is built before fork: after it, the child
    // only makes system calls.
    let mut argument_strings: Vec<Vec<u8>> = Vec::new();
    for text in core::iter::once(&definition.binary).chain(definition.arguments.iter()) {
        match bazzulto_system::c_string(text) {
            Ok(bytes) => argument_strings.push(bytes),
            Err(_) => return,
        }
    }
    // argv[0] must be the program path: POSIX exec convention. musl ldso
    // dereferences argv[0] very early, so argv = [NULL] crashes dynamic
    // binaries during init.
    let mut argv: Vec<*const u8> = argument_strings.iter().map(|bytes| bytes.as_ptr()).collect();
    argv.push(core::ptr::null());
    let env_ld   = b"LD_LIBRARY_PATH=/system/lib\0";
    let env_path = b"PATH=/system/bin\0";
    let env_home = b"HOME=/home/user\0";
    let envp: [*const u8; 4] = [env_ld.as_ptr(), env_path.as_ptr(), env_home.as_ptr(), core::ptr::null()];

    let pid = raw::raw_fork();
    if pid < 0 {
        return;
    }
    if pid == 0 {
        // Child: close inherited fds (3..64) so the service gets neither the
        // control socket nor bzinit's copies of the display pipe. Without
        // this, when a grandchild closed its copy, the pipe's writer count
        // could drop to zero and bzdisplayd would see end of file.
        let mut fd = 3i32;
        while fd < 64 { raw::raw_close(fd); fd += 1; }
        if let Some((uid, gid)) = run_as {
            raw::raw_setgid(gid);
            raw::raw_setuid(uid);
        }
        raw::raw_exec(argument_strings[0].as_ptr(), argv.as_ptr(), envp.as_ptr());
        // exec failed.
        raw::raw_exit(127);
    }
    service_state.pid = pid as i32;
}
