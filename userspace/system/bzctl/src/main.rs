//! bzctl — Bazzulto service manager CLI.
//!
//!   bzctl status            — print all service states
//!   bzctl status <name>     — print state of a single service
//!   bzctl restart <name>    — terminate the service; bzinit starts it again
//!                             when its restart policy says so

#![no_std]
#![no_main]
#![feature(alloc_error_handler)]

extern crate alloc;

use alloc::vec::Vec;
use bazzulto_system::raw;
use bazzulto_io::file::File;
use bazzulto_io::stream::{stdout, stderr};

const STATE_PATH: &str = "/data/logs/services.state";
const SIGTERM: i32 = 15;

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments: Vec<&str> = bazzulto_system::args().collect();
    let exit_code = match (arguments.get(1).copied(), arguments.get(2).copied()) {
        (None, _) | (Some("status"), None) => cmd_status(None),
        (Some("status"), Some(name)) => cmd_status(Some(name)),
        (Some("restart"), Some(name)) => cmd_restart(name),
        _ => {
            let _ = stderr().write_line("usage: bzctl [status [service] | restart <service>]");
            2
        }
    };
    raw::raw_exit(exit_code)
}

// ---------------------------------------------------------------------------
// bzctl status [name]
// ---------------------------------------------------------------------------

fn cmd_status(filter: Option<&str>) -> i32 {
    let standard_output = stdout();
    let error_output = stderr();

    let file = match File::open(STATE_PATH) {
        Ok(file) => file,
        Err(_) => {
            let _ = error_output.write_line("bzctl: cannot read the service state (bzinit not running?)");
            return 1;
        }
    };

    let content = match file.read_to_string() {
        Ok(string_value) => string_value,
        Err(_) => {
            let _ = error_output.write_line("bzctl: state file is not valid UTF-8");
            return 1;
        }
    };

    // Print header.
    let _ = standard_output.write_line("NAME                STATUS     PID     RETRIES");
    let _ = standard_output.write_line("----                ------     ---     -------");

    let mut found_any = false;

    for line in content.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }

        // Line format: "name status pid=PID retries=N"
        let parts: Vec<&str> = line.splitn(4, ' ').collect();
        if parts.len() < 4 {
            continue;
        }

        let service_name   = parts[0];
        let service_status = parts[1];
        let pid_part       = parts[2];  // "pid=PID"
        let retries_part   = parts[3];  // "retries=N"

        if let Some(ref name_filter) = filter {
            if service_name != *name_filter {
                continue;
            }
        }

        found_any = true;

        let pid_value     = pid_part.trim_start_matches("pid=");
        let retries_value = retries_part.trim_start_matches("retries=");

        // Pad columns for readability.
        let _ = standard_output.write_all(pad_right(service_name, 20).as_bytes());
        let _ = standard_output.write_all(pad_right(service_status, 11).as_bytes());
        let _ = standard_output.write_all(pad_right(pid_value, 8).as_bytes());
        let _ = standard_output.write_line(retries_value);
    }

    if !found_any {
        if let Some(name_filter) = filter {
            let _ = error_output.write_all(b"bzctl: service '");
            let _ = error_output.write_all(name_filter.as_bytes());
            let _ = error_output.write_line("' not found");
        } else {
            let _ = standard_output.write_line("(no services)");
        }
        return 1;
    }
    0
}

// ---------------------------------------------------------------------------
// bzctl restart <name>
// ---------------------------------------------------------------------------

fn cmd_restart(name: &str) -> i32 {
    let error_output = stderr();
    let state = File::open(STATE_PATH).ok().and_then(|file| file.read_to_string().ok());
    let pid = state.as_deref().unwrap_or("").lines().find_map(|line| {
        let mut fields = line.split(' ');
        if fields.next() != Some(name) { return None; }
        fields.find_map(|field| field.strip_prefix("pid="))?.parse::<i32>().ok()
    });
    match pid {
        Some(pid) if pid > 0 => {
            if raw::raw_kill(pid, SIGTERM) < 0 {
                let _ = error_output.write_line("bzctl: cannot signal the service (are you uid 0?)");
                return 1;
            }
            0
        }
        _ => {
            let _ = error_output.write_all(b"bzctl: service '");
            let _ = error_output.write_all(name.as_bytes());
            let _ = error_output.write_line("' is not running");
            1
        }
    }
}

// ---------------------------------------------------------------------------
// Formatting helpers
// ---------------------------------------------------------------------------

/// Right-pad `string_value` with spaces to `width`. Returns owned String.
fn pad_right(string_value: &str, width: usize) -> alloc::string::String {
    let mut result = alloc::string::String::from(string_value);
    while result.len() < width {
        result.push(' ');
    }
    result
}

// ---------------------------------------------------------------------------
// Panic handler
// ---------------------------------------------------------------------------

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
