//! Service supervisor: spawn services, reap them, restart them with backoff,
//! stop them on request, and record what happened.
//!
//! bzinit has one thread: the main loop (`main.rs`) owns the service table
//! and passes it to these functions. A control request only changes states
//! and deadlines (`apply_command`); the loop acts on them in its next round,
//! right after the reply.

use alloc::vec::Vec;
use alloc::string::String;
use alloc::format;
use bazzulto_system::raw;
use bazzulto_system::time::{DateTime, clock_gettime, ClockId};
use bazzulto_io::stream::stderr;
use crate::protocol::Command;
use crate::service::{ServiceState, ServiceStatus, RestartStrategy};
use crate::service_policy::{decide_after_exit, exited_unavailable, ExitDecision};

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

/// The two display pipes: what services write on stdout and on stderr.
///
/// - `read_fd` / `error_read_fd` — bzdisplayd's fd 0 and fd 3
///   (`DISPLAY_ERROR_INPUT_FD`): it reads both and renders them, stderr
///   text in red (bzdisplayd README, "Colors").
/// - `write_fd` / `error_write_fd` — fd 1 and fd 2 of every
///   `display_output` service.
///
/// Two pipes, not one, so bzdisplayd knows which bytes are error output.
/// The kernel numbers every pipe write, so it can still draw the two in the
/// order they were written (ioctl `BZ_PIPE_OLDEST_WRITE`).
#[derive(Clone, Copy)]
pub struct DisplayPipe {
    pub read_fd:  i32,
    pub write_fd: i32,
    pub error_read_fd:  i32,
    pub error_write_fd: i32,
}

/// The descriptor on which the display server finds the stderr pipe.
pub const DISPLAY_ERROR_INPUT_FD: i32 = 3;

impl DisplayPipe {
    /// Create both pipes.  Returns `None` if either syscall fails.
    pub fn create() -> Option<DisplayPipe> {
        let mut output_pair = [0i32; 2];
        let mut error_pair = [0i32; 2];
        if raw::raw_pipe(output_pair.as_mut_ptr()) < 0 {
            return None;
        }
        if raw::raw_pipe(error_pair.as_mut_ptr()) < 0 {
            raw::raw_close(output_pair[0]);
            raw::raw_close(output_pair[1]);
            return None;
        }
        Some(DisplayPipe {
            read_fd:  output_pair[0],
            write_fd: output_pair[1],
            error_read_fd:  error_pair[0],
            error_write_fd: error_pair[1],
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
    // Children of the service may still write to its pipe: keep reading
    // it until they are done (see "Service output").
    keep_reading_after_exit(service_state, now);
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
    if exited_unavailable(exit_status) {
        // The service says this machine cannot run it (see
        // `service_policy::EXIT_UNAVAILABLE`): a restart would fail the
        // same way, so it is down until `bzctl start`.
        service_state.status = ServiceStatus::Failed;
        service_state.restart_at = None;
        log_event(&service_state.definition.name, "failed: unavailable on this machine (exit 69); not restarted");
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

/// Start the services whose restart time has come, SIGKILL those that
/// ignored SIGTERM for too long and close the leftover output pipes whose
/// time is up. Returns true when a service changed state.
pub fn run_due_timers(services: &mut [ServiceState], now: u64, display_pipe: Option<DisplayPipe>) -> bool {
    let mut changed = false;
    for service_state in services.iter_mut() {
        close_expired_leftovers(service_state, now);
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
        .flat_map(|state| {
            [state.restart_at, state.kill_at].into_iter().flatten()
                .chain(state.leftover_output.iter().map(|&(_, close_at)| close_at))
        })
        .min()
}

// ---------------------------------------------------------------------------
// Control commands (called from `control::serve_one`)
// ---------------------------------------------------------------------------

/// Carry out `start`, `stop` or `restart` on the named service. Nothing is
/// spawned here (see the module comment): a start sets `restart_at` to now,
/// and the main loop starts it in its next round.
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

// ---------------------------------------------------------------------------
// Service output: a pipe per service, read by the main loop
// ---------------------------------------------------------------------------
//
// A service that is not `display_output` writes its stdout and stderr into
// a pipe whose read end only bzinit holds (`ServiceState::output_pipe`).
// The main loop polls every such read end with the child-exit pipe and the
// control socket; when one is readable, `forward_service_output` reads one
// chunk and `append_service_log` appends it to `/data/logs/<name>.log`.
// bzinit is the only writer of the file, so it can rotate it at any moment,
// not just when the service starts:
//
//   - before a write would make the file larger than `log_max_bytes`, the
//     whole lines that still fit are written, the file is renamed to
//     `<name>.log.1` (replacing the previous one) and the rest goes to a
//     new `<name>.log`. A service's logs take at most about twice the
//     limit, and the cut falls between two lines (a line longer than the
//     limit is cut);
//   - the file is opened for each chunk (`open_log_file`), so a removed
//     `/data/logs` is created again and a log someone deleted starts anew.
//
// Not blocking the loop: the read ends are non-blocking, and one round
// reads at most LOG_CHUNK_BYTES from each readable pipe, so a chatty
// service cannot starve the others, the reaping or `bzctl`. The disk write
// itself is synchronous (there is no asynchronous I/O); while bzinit is
// writing, a service that fills its pipe (PIPE_BUFFER_CAPACITY in
// kernel/src/fs/pipe.rs) waits in `write`: back-pressure instead of an
// unbounded buffer in PID 1.
//
// When the service exits, its pipe is not closed: a child it started may
// still hold a write end (`sh -c "slow_job &"`, a daemon that forked) and
// write after its parent is gone. `keep_reading_after_exit` moves the read
// end to `ServiceState::leftover_output`, which the main loop polls and
// reads like a running service's pipe, into the same log. It is closed
// when every writer has closed it (end of file: `poll` reports POLLHUP and
// `read` returns 0), which for a service without such children is the
// very next round.
//
// A child that detached and never closes its descriptors would keep that
// pipe, and a descriptor in PID 1, open forever, and one more for every
// restart of a crash-looping service. So the wait is bounded: after
// LEFTOVER_OUTPUT_MILLISECONDS bzinit reads what is still in the pipe (at
// most DRAIN_LIMIT_BYTES) and closes it; the child's later writes get EPIPE
// (and SIGPIPE), as on a closed terminal. Thirty seconds covers what such a
// child usually does after its parent exits (finish a job, flush, report)
// and keeps the descriptors bzinit can accumulate small: with the restart
// backoff (service_policy.rs) a crash-looping service starts at most a
// handful of runs in that time.
//
// ```mermaid
// stateDiagram-v2
//     [*] --> Running: spawn_service (output_pipe)
//     Running --> Leftover: service exits (keep_reading_after_exit)
//     Leftover --> [*]: every writer closed it (end of file)
//     Leftover --> [*]: 30 s passed (drain, close)
// ```

/// Bytes read from one service pipe per round of the main loop.
pub const LOG_CHUNK_BYTES: usize = 4096;
/// Most bytes read from a leftover pipe when its time is up.
const DRAIN_LIMIT_BYTES: usize = 64 * 1024;
/// How long a pipe stays open after its service exited, for the output of
/// children that outlive it (see above).
const LEFTOVER_OUTPUT_MILLISECONDS: u64 = 30_000;

/// A pipe for the service's output: (read end, write end). The read end is
/// non-blocking; both are close-on-exec, so neither leaks into a service
/// (the child gets the write end as fd 1 and 2, copies made with `dup2`,
/// which do not carry the flag).
fn create_output_pipe() -> Option<(i32, i32)> {
    const F_SETFD: i32 = 2;
    const F_SETFL: i32 = 4;
    const FD_CLOEXEC: u64 = 1;
    const O_NONBLOCK: u64 = 0x800;
    let mut fd_pair = [-1i32; 2];
    if raw::raw_pipe(fd_pair.as_mut_ptr()) < 0 {
        return None;
    }
    for fd in fd_pair {
        raw::raw_fcntl(fd, F_SETFD, FD_CLOEXEC);
    }
    raw::raw_fcntl(fd_pair[0], F_SETFL, O_NONBLOCK);
    Some((fd_pair[0], fd_pair[1]))
}

/// Read one chunk from the service's output pipe into its log. At end of
/// file (every writer closed it) the pipe is closed.
pub fn forward_service_output(service_state: &mut ServiceState) {
    let fd = service_state.output_pipe;
    if fd >= 0 && !forward_chunk(service_state, fd) {
        raw::raw_close(fd);
        service_state.output_pipe = -1;
    }
}

/// Read one chunk from the leftover pipe `fd` of an exited run into the
/// service's log; at end of file close it and forget it.
pub fn forward_leftover_output(service_state: &mut ServiceState, fd: i32) {
    if !forward_chunk(service_state, fd) {
        raw::raw_close(fd);
        service_state.leftover_output.retain(|&(leftover, _)| leftover != fd);
    }
}

/// Read one chunk from the non-blocking pipe `fd` into the service's log.
/// False at end of file; EAGAIN (nothing yet) and EINTR count as open.
fn forward_chunk(service_state: &ServiceState, fd: i32) -> bool {
    let mut buffer = [0u8; LOG_CHUNK_BYTES];
    let count = raw::raw_read(fd, buffer.as_mut_ptr(), buffer.len());
    if count > 0 {
        let definition = &service_state.definition;
        append_service_log(&definition.name, definition.policy.log_max_bytes, &buffer[..count as usize]);
    }
    count != 0
}

/// The service's process exited: its output pipe becomes a leftover, read
/// until its writers are done or `LEFTOVER_OUTPUT_MILLISECONDS` pass.
fn keep_reading_after_exit(service_state: &mut ServiceState, now: u64) {
    if service_state.output_pipe >= 0 {
        service_state.leftover_output.push((service_state.output_pipe, now + LEFTOVER_OUTPUT_MILLISECONDS));
        service_state.output_pipe = -1;
    }
}

/// Close the leftover pipes whose time is up, saving what is still in them.
fn close_expired_leftovers(service_state: &mut ServiceState, now: u64) {
    let expired: Vec<i32> = service_state.leftover_output.iter()
        .filter(|&&(_, close_at)| close_at <= now)
        .map(|&(fd, _)| fd)
        .collect();
    for fd in expired {
        let mut buffer = [0u8; LOG_CHUNK_BYTES];
        let mut drained = 0;
        while drained < DRAIN_LIMIT_BYTES {
            let count = raw::raw_read(fd, buffer.as_mut_ptr(), buffer.len());
            if count <= 0 {
                break;
            }
            let definition = &service_state.definition;
            append_service_log(&definition.name, definition.policy.log_max_bytes, &buffer[..count as usize]);
            drained += count as usize;
        }
        raw::raw_close(fd);
        service_state.leftover_output.retain(|&(leftover, _)| leftover != fd);
        log_event(&service_state.definition.name, &format!(
            "closed the output of its children after {} s", LEFTOVER_OUTPUT_MILLISECONDS / 1000,
        ));
    }
}

/// Append `bytes` to `/data/logs/<service>.log`, rotating it to
/// `<service>.log.1` first when it would pass `maximum_bytes` (see above).
/// Without a log file to write to, the bytes are dropped.
pub fn append_service_log(service_name: &str, maximum_bytes: u64, mut bytes: &[u8]) {
    let path = format!("{}/{}.log", LOG_DIRECTORY, service_name);
    let maximum = maximum_bytes.max(1);
    while !bytes.is_empty() {
        let log_fd = open_log_file(&path, O_WRONLY_CREATE_APPEND);
        if log_fd < 0 {
            return;
        }
        // SEEK_END (2) returns the size.
        let size = raw::raw_seek(log_fd, 0, 2).max(0) as u64;
        let room = maximum.saturating_sub(size).min(bytes.len() as u64) as usize;
        if size + bytes.len() as u64 <= maximum {
            write_fully(log_fd, bytes);
            raw::raw_close(log_fd);
            return;
        }
        // It would pass the limit: the whole lines that still fit stay in
        // this file. An empty file takes `room` bytes even without a
        // newline, so a line longer than the limit is cut, not looped on.
        let mut fit = bytes[..room].iter().rposition(|&byte| byte == b'\n').map_or(0, |index| index + 1);
        if fit == 0 && size == 0 {
            fit = room;
        }
        write_fully(log_fd, &bytes[..fit]);
        raw::raw_close(log_fd);
        rotate_log(service_name, &path);
        bytes = &bytes[fit..];
    }
}

/// Rename `path` to `path.1`, replacing the previous generation.
fn rotate_log(service_name: &str, path: &str) {
    let rotated = format!("{}.1", path);
    if let (Ok(from), Ok(to)) = (bazzulto_system::c_string(path), bazzulto_system::c_string(&rotated)) {
        raw::raw_rename(from.as_ptr(), to.as_ptr());
    }
    log_event(service_name, &format!("log rotated to {}", rotated));
}

/// Write all of `bytes`, retrying after a short write or EINTR.
fn write_fully(fd: i32, mut bytes: &[u8]) {
    const EINTR: i64 = -4;
    while !bytes.is_empty() {
        let written = raw::raw_write(fd, bytes.as_ptr(), bytes.len());
        if written == EINTR {
            continue;
        }
        if written <= 0 {
            return;
        }
        bytes = &bytes[written as usize..];
    }
}

/// Open `/data/logs/<service>.log` for appending, for a service whose
/// output pipe could not be made: the service then writes the file itself,
/// so it can only be rotated now, when the service starts.
fn open_service_log(service_name: &str, maximum_bytes: u64) -> i32 {
    let path = format!("{}/{}.log", LOG_DIRECTORY, service_name);
    let log_fd = open_log_file(&path, O_WRONLY_CREATE_APPEND);
    if log_fd < 0 {
        return log_fd;
    }
    let size = raw::raw_seek(log_fd, 0, 2);
    if size > 0 && size as u64 > maximum_bytes {
        raw::raw_close(log_fd);
        rotate_log(service_name, &path);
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
/// - the display server reads the stdout display pipe on fd 0 and the
///   stderr one on fd 3;
/// - a `display_output` service writes the stdout display pipe on 1 and
///   the stderr one on 2;
/// - any other service writes on 1 and 2 to a pipe of its own, which bzinit
///   reads into `/data/logs/<name>.log` (see "Service output"). If no pipe
///   can be made, it writes to that file directly.
fn spawn_service(service_state: &mut ServiceState, display_pipe: Option<DisplayPipe>, now: u64) {
    let definition = &service_state.definition;
    let input_fds = match display_pipe {
        Some(pipe) if definition.is_display_server => Some((pipe.read_fd, pipe.error_read_fd)),
        _ => None,
    };
    // Descriptors made for this child alone, closed once it has its copies.
    let mut child_only_fd = -1;
    let mut output_pipe_read = -1;
    let output_fds = match display_pipe {
        Some(pipe) if definition.display_output => Some((pipe.write_fd, pipe.error_write_fd)),
        _ => {
            if let Some((read_fd, write_fd)) = create_output_pipe() {
                output_pipe_read = read_fd;
                child_only_fd = write_fd;
            } else {
                child_only_fd = open_service_log(&definition.name, definition.policy.log_max_bytes);
            }
            if child_only_fd >= 0 { Some((child_only_fd, child_only_fd)) } else { None }
        }
    };

    let saved_input = input_fds.map(|(output_read, error_read)| {
        let saved = (raw::raw_dup(0), raw::raw_dup(DISPLAY_ERROR_INPUT_FD));
        raw::raw_dup2(output_read, 0);
        raw::raw_dup2(error_read, DISPLAY_ERROR_INPUT_FD);
        saved
    });
    let saved_output = output_fds.map(|(stdout_fd, stderr_fd)| {
        let saved = (raw::raw_dup(1), raw::raw_dup(2));
        raw::raw_dup2(stdout_fd, 1);
        raw::raw_dup2(stderr_fd, 2);
        saved
    });

    spawn_process(service_state);

    if let Some((saved_stdin, saved_error_input)) = saved_input {
        restore_descriptor(saved_stdin, 0);
        // fd 3 may have been closed in bzinit before: then close it again.
        if saved_error_input >= 0 {
            restore_descriptor(saved_error_input, DISPLAY_ERROR_INPUT_FD);
        } else {
            raw::raw_close(DISPLAY_ERROR_INPUT_FD);
        }
    }
    if let Some((saved_stdout, saved_stderr)) = saved_output {
        restore_descriptor(saved_stdout, 1);
        restore_descriptor(saved_stderr, 2);
    }
    // bzinit keeps no write end: the pipe reaches end of file once the
    // service (and any child it handed fd 1 or 2 to) has closed it.
    if child_only_fd >= 0 {
        raw::raw_close(child_only_fd);
    }
    if output_pipe_read >= 0 {
        if service_state.pid > 0 {
            service_state.output_pipe = output_pipe_read;
        } else {
            raw::raw_close(output_pipe_read);
        }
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
        // Child: close inherited fds (3..64) so the service gets none of
        // bzinit's descriptors: the display pipe's ends and the saved
        // copies of 0-2 (the control socket and the child-exit pipe are
        // close-on-exec anyway).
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
