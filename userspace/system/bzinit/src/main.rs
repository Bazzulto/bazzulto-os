//! bzinit — Bazzulto PID 1 service manager.
//!
//! Boot sequence:
//!   1. Process /system/config/disk-mounts — mount additional disks, then
//!      set the host name from /system/config/hostname
//!   2. Validate POSIX compat translation targets
//!   3. Load service files from /system/config/services/*.service
//!   4. Topological sort by dependency
//!   5. Spawn services in order, open the control socket (`control.rs`)
//!   6. Main loop: reap children, start services whose backoff has run out,
//!      SIGKILL services that ignored SIGTERM, write state, then `poll` the
//!      child-exit pipe and the control socket until the next deadline

#![no_std]
#![no_main]
#![feature(alloc_error_handler)]

extern crate alloc;

mod compat;
mod control;
mod dependency;
mod protocol;
mod service;
mod service_policy;
mod supervisor;
mod toml_parser;

use alloc::vec::Vec;
use core::sync::atomic::{AtomicI32, Ordering};
use bazzulto_system::raw;
use bazzulto_system::signal::Signal;
use bazzulto_io::directory::Directory;
use bazzulto_io::file::File;
use bazzulto_io::stream::{stdout, stderr};
use service::{ServiceDefinition, ServiceState};
use supervisor::{boot_services, forward_leftover_output, forward_service_output, next_deadline, now_milliseconds, reap_children, run_due_timers, write_state, DisplayPipe};
use dependency::topological_order;

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    main();
    raw::raw_exit(0)
}

fn main() {
    let standard_output = stdout();
    let error_output = stderr();

    let _ = standard_output.write_line("bzinit: starting");

    // Step 1 — mount additional disks listed in /system/config/disk-mounts.
    // The root filesystem is already mounted by the kernel at this point.
    process_disk_mounts("/system/config/disk-mounts");

    // Step 1b — set the host name stored by `hostname NAME`.
    if let Ok(name) = File::open("/system/config/hostname").and_then(|file| file.read_to_string()) {
        let name = name.trim();
        if !name.is_empty() {
            raw::raw_sethostname(name.as_ptr(), name.len());
        }
    }

    // Step 2 — validate POSIX compat translation targets
    compat::validate_compat_targets();

    // Step 3 — load service files
    let mut services = load_service_files();

    if services.is_empty() {
        let _ = error_output.write_line("bzinit: warn: no service files found");
    }

    // Step 4 — topological sort
    let order = topological_order(&services);

    // Step 4b — create the display pipes (one for stdout, one for stderr)
    // so bzdisplayd can receive output from other services.  Failure here is
    // non-fatal: services fall back to the kernel console.
    let display_pipe = DisplayPipe::create();
    if display_pipe.is_none() {
        let _ = error_output.write_line(
            "bzinit: warn: could not create display pipe — output stays on kernel console",
        );
    }

    // Step 4 — spawn services in dependency order
    boot_services(&mut services, &order, display_pipe);
    write_state(&services);

    // Step 5 — the control socket and the child-exit pipe.
    let control_listener = control::open_control_socket();
    let child_exit_pipe = open_child_exit_pipe();

    // Step 6 — main loop. Each round reaps what exited, acts on the
    // deadlines that came (a restart after its backoff, a SIGKILL after the
    // stop timeout), then sleeps in `poll` until one of four things:
    //   - a child exits: the SIGCHLD handler writes a byte to the child-exit
    //     pipe (the "self-pipe trick"), so the exit wakes `poll` even if it
    //     happens between the reap and the `poll`;
    //   - `bzctl` connects to the control socket;
    //   - a service, or a child it left behind, writes to its stdout or
    //     stderr: one chunk goes into its log (supervisor.rs, "Service
    //     output");
    //   - the next deadline comes (the timeout; none: no limit).
    // A request may set a deadline to "now" (`bzctl start`); the next round
    // acts on it at once.
    loop {
        drain(child_exit_pipe);
        let now = now_milliseconds();
        let mut changed = reap_children(&mut services, display_pipe);
        changed |= run_due_timers(&mut services, now, display_pipe);
        if changed {
            write_state(&services);
        }
        let mut timeout_milliseconds = next_deadline(&services)
            .map_or(-1, |deadline| deadline.saturating_sub(now).min(i32::MAX as u64) as i32);
        if child_exit_pipe < 0 && !(0..=FALLBACK_REAP_MILLISECONDS).contains(&timeout_milliseconds) {
            // Without the pipe nothing announces an exit: look once a second.
            timeout_milliseconds = FALLBACK_REAP_MILLISECONDS;
        }

        // struct pollfd { fd: i32, events: i16, revents: i16 }, one per
        // descriptor: the child-exit pipe, the control socket, then every
        // output pipe: of a running service, or left over from a run that
        // exited (`None`, `Some(fd)` below). A negative fd (no pipe, no
        // socket) is skipped by poll.
        let mut watched = Vec::from([child_exit_pipe, control_listener.unwrap_or(-1)]);
        let mut services_with_output: Vec<(usize, Option<i32>)> = Vec::new();
        for (index, service) in services.iter().enumerate() {
            if service.output_pipe >= 0 {
                services_with_output.push((index, None));
                watched.push(service.output_pipe);
            }
            for &(fd, _) in &service.leftover_output {
                services_with_output.push((index, Some(fd)));
                watched.push(fd);
            }
        }
        let mut entries = alloc::vec![0u8; watched.len() * 8];
        for (entry, fd) in entries.chunks_exact_mut(8).zip(&watched) {
            entry[0..4].copy_from_slice(&fd.to_le_bytes());
            entry[4..6].copy_from_slice(&POLLIN.to_le_bytes());
        }
        // EINTR (the SIGCHLD handler ran) needs nothing: the next round reaps.
        if raw::raw_poll(entries.as_mut_ptr(), watched.len(), timeout_milliseconds) > 0 {
            let revents = |slot: usize| i16::from_le_bytes([entries[slot * 8 + 6], entries[slot * 8 + 7]]);
            // Output first: it is cheap, and a service waiting on a full
            // pipe gets going again before a control request is answered.
            // POLLHUP alone (every writer gone) is read too: the read
            // returns end of file and closes the pipe.
            for (slot, &(index, leftover)) in services_with_output.iter().enumerate() {
                if revents(slot + 2) & (POLLIN | POLLHUP | POLLERR) == 0 {
                    continue;
                }
                match leftover {
                    None => forward_service_output(&mut services[index]),
                    Some(fd) => forward_leftover_output(&mut services[index], fd),
                }
            }
            if let Some(listener) = control_listener {
                if revents(1) & POLLIN != 0 {
                    control::serve_one(listener, &mut services);
                }
            }
        }
    }
}

/// `struct pollfd` event bits (Linux values).
const POLLIN: i16 = 0x1;
const POLLERR: i16 = 0x8;
const POLLHUP: i16 = 0x10;

/// How often the loop reaps when the child-exit pipe could not be made.
const FALLBACK_REAP_MILLISECONDS: i32 = 1000;

// ---------------------------------------------------------------------------
// Child exits: SIGCHLD and the self-pipe
// ---------------------------------------------------------------------------

/// Write end of the child-exit pipe, for the SIGCHLD handler (-1: none).
static CHILD_EXIT_WRITE_FD: AtomicI32 = AtomicI32::new(-1);

/// fcntl commands and flags (Linux values).
const F_SETFD: i32 = 2;
const F_SETFL: i32 = 4;
const FD_CLOEXEC: u64 = 1;
const O_NONBLOCK: u64 = 0x800;

/// The kernel sends SIGCHLD to bzinit whenever a child (a service, or an
/// orphan it adopted) exits. The handler only writes one byte to the pipe,
/// which is async-signal-safe; the main loop reaps.
unsafe extern "C" fn on_child_exit(_signal: i32) {
    let fd = CHILD_EXIT_WRITE_FD.load(Ordering::Relaxed);
    let byte = 1u8;
    // O_NONBLOCK: a pipe already full of unread bytes says enough.
    raw::raw_write(fd, &byte, 1);
}

/// Create the child-exit pipe and install the SIGCHLD handler. Both ends
/// are non-blocking and close-on-exec, so no service inherits them.
/// Returns the read end, or -1 when the pipe cannot be made (the loop then
/// reaps every `FALLBACK_REAP_MILLISECONDS`).
fn open_child_exit_pipe() -> i32 {
    let mut fd_pair = [-1i32; 2];
    if raw::raw_pipe(fd_pair.as_mut_ptr()) < 0 {
        let _ = stderr().write_line("bzinit: warn: no child-exit pipe; exits are noticed late");
        return -1;
    }
    for fd in fd_pair {
        raw::raw_fcntl(fd, F_SETFD, FD_CLOEXEC);
        raw::raw_fcntl(fd, F_SETFL, O_NONBLOCK);
    }
    CHILD_EXIT_WRITE_FD.store(fd_pair[1], Ordering::Relaxed);
    if Signal::handle(Signal::Chld, on_child_exit).is_err() {
        let _ = stderr().write_line("bzinit: warn: cannot catch SIGCHLD; exits are noticed late");
    }
    fd_pair[0]
}

/// Read everything waiting in the (non-blocking) child-exit pipe.
fn drain(read_fd: i32) {
    let mut buffer = [0u8; 64];
    while read_fd >= 0 && raw::raw_read(read_fd, buffer.as_mut_ptr(), buffer.len()) > 0 {}
}

// ---------------------------------------------------------------------------
// Service file loading
// ---------------------------------------------------------------------------

/// Enumerate /system/config/services/*.service via getdents64 and parse each.
fn load_service_files() -> Vec<ServiceState> {
    let error_output = stderr();
    let mut states = Vec::new();

    let service_entries = Directory::list_with_suffix_in("/system/config/services/", ".service")
        .unwrap_or_else(|_| {
            let _ = error_output.write_line("bzinit: warn: cannot read /system/config/services");
            Vec::new()
        });
    for entry_name in service_entries {
        match File::open(&entry_name) {
            Ok(file) => {
                match file.read_to_end() {
                    Ok(content) => {
                        if let Some(definition) = ServiceDefinition::from_bytes(&content) {
                            let _ = error_output.write_all(b"bzinit: loaded service: ");
                            let _ = error_output.write_all(definition.name.as_bytes());
                            let _ = error_output.write_all(b"\n");
                            states.push(ServiceState::new(definition));
                        } else {
                            let _ = error_output.write_all(b"bzinit: warn: failed to parse service file: ");
                            let _ = error_output.write_all(entry_name.as_bytes());
                            let _ = error_output.write_all(b"\n");
                        }
                    }
                    Err(_) => {
                        let _ = error_output.write_all(b"bzinit: warn: failed to read service file: ");
                        let _ = error_output.write_all(entry_name.as_bytes());
                        let _ = error_output.write_all(b"\n");
                    }
                }
            }
            Err(_) => {
                let _ = error_output.write_all(b"bzinit: warn: failed to open service file: ");
                let _ = error_output.write_all(entry_name.as_bytes());
                let _ = error_output.write_all(b"\n");
            }
        }
    }

    states
}

// ---------------------------------------------------------------------------
// process_disk_mounts — read /system/config/disk-mounts and mount each entry
// ---------------------------------------------------------------------------

/// Read the disk-mounts configuration file and mount each listed filesystem.
///
/// File format:
///   # comment lines are ignored
///   //dev:diskb:1/    //home:user/    fat32
///
/// Columns (whitespace-separated):
///   1. device     — Bazzulto Path Model device path
///   2. mountpoint — Bazzulto Path Model or POSIX path
///   3. filesystem — "fat32", "bafs", or "tmpfs"
///
/// Failures to mount individual entries are logged to stderr but do not
/// stop processing of remaining entries.
fn process_disk_mounts(path: &str) {
    let error_output = stderr();
    let file = match File::open(path) {
        Ok(f)  => f,
        Err(_) => return, // file absent — no additional disks to mount
    };
    let content = match file.read_to_string() {
        Ok(c)  => c,
        Err(_) => return,
    };
    for line in content.split('\n') {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut fields = line.split_ascii_whitespace();
        let (device, mountpoint, fstype) = match (fields.next(), fields.next(), fields.next()) {
            (Some(d), Some(m), Some(f)) => (d, m, f),
            _ => continue,
        };
        // Create the mountpoint directory if it does not exist.
        let _ = bazzulto_io::create_dir_all(mountpoint);
        // Mount the filesystem.
        match bazzulto_io::mount(device, mountpoint, fstype) {
            Ok(_)  => {
                let _ = error_output.write_all(b"bzinit: mounted ");
                let _ = error_output.write_all(device.as_bytes());
                let _ = error_output.write_all(b" -> ");
                let _ = error_output.write_all(mountpoint.as_bytes());
                let _ = error_output.write_all(b"\n");
            }
            Err(e) => {
                let _ = error_output.write_all(b"bzinit: disk-mounts: failed to mount ");
                let _ = error_output.write_all(device.as_bytes());
                let _ = error_output.write_all(b" at ");
                let _ = error_output.write_all(mountpoint.as_bytes());
                let _ = error_output.write_all(b" errno=");
                // Simple u32 → decimal conversion without alloc.
                let mut digits = [0u8; 10];
                let mut n = e as u32;
                let mut pos = 10usize;
                if n == 0 { pos -= 1; digits[pos] = b'0'; }
                while n > 0 { pos -= 1; digits[pos] = b'0' + (n % 10) as u8; n /= 10; }
                let _ = error_output.write_all(&digits[pos..]);
                let _ = error_output.write_all(b"\n");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Panic handler
// ---------------------------------------------------------------------------

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    let error_output = stderr();
    let _ = error_output.write_all(b"bzinit: panic\n");
    raw::raw_exit(1)
}
