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
//!      SIGKILL services that ignored SIGTERM, write state, then sleep until
//!      the next deadline (at most `MAXIMUM_SLEEP_MILLISECONDS`)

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

use alloc::sync::Arc;
use alloc::vec::Vec;
use bazzulto_concurrency::Mutex;
use bazzulto_system::time::{Duration, Time};
use bazzulto_system::raw;
use bazzulto_io::directory::Directory;
use bazzulto_io::file::File;
use bazzulto_io::stream::{stdout, stderr};
use service::{ServiceDefinition, ServiceState};
use supervisor::{boot_services, next_deadline, now_milliseconds, reap_children, run_due_timers, write_state, DisplayPipe};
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

    // Step 4b — create the display pipe so bzdisplayd can receive output from
    // other services.  Failure here is non-fatal: services fall back to the
    // kernel console.
    let display_pipe = DisplayPipe::create();
    if display_pipe.is_none() {
        let _ = error_output.write_line(
            "bzinit: warn: could not create display pipe — output stays on kernel console",
        );
    }

    // Step 4 — spawn services in dependency order
    boot_services(&mut services, &order, display_pipe);
    write_state(&services);

    // Step 5 — the control socket, served by a thread of its own.
    let services = Arc::new(Mutex::new(services));
    control::start_control_socket(Arc::clone(&services));

    // Step 6 — main loop. It never blocks in `wait`: a restart or a SIGKILL
    // may be due while no child exits, and `bzctl start` only sets a
    // deadline for this loop to act on. It sleeps until the earliest
    // deadline instead, but at most MAXIMUM_SLEEP_MILLISECONDS, so an exit
    // is noticed (and the zombie reaped) within that time.
    loop {
        let sleep_milliseconds = {
            let mut table = services.lock();
            let mut changed = reap_children(&mut table, display_pipe);
            let now = now_milliseconds();
            changed |= run_due_timers(&mut table, now, display_pipe);
            if changed {
                write_state(&table);
            }
            next_deadline(&table)
                .map_or(MAXIMUM_SLEEP_MILLISECONDS, |deadline| deadline.saturating_sub(now))
                .clamp(1, MAXIMUM_SLEEP_MILLISECONDS)
        };
        let _ = Time::sleep(Duration::ms(sleep_milliseconds));
    }
}

/// Longest sleep of the main loop: the worst-case delay between a service's
/// exit and bzinit noticing it. The kernel has no blocking wait for "a child
/// exited or a socket is readable or a time came", so bzinit polls at this
/// rate when nothing else is due.
const MAXIMUM_SLEEP_MILLISECONDS: u64 = 100;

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
