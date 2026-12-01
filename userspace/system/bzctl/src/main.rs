//! bzctl — Bazzulto service manager CLI.
//!
//!   bzctl status [service]        — print the state of all services, or one
//!   bzctl start <service>         — start a stopped or failed service
//!   bzctl stop <service>          — stop it (SIGTERM, then SIGKILL) and keep it down
//!   bzctl restart <service>       — stop it if running, then start it
//!   bzctl logs [-n N] <service>   — print /data/logs/<service>.log, or its last N lines
//!
//! `start`, `stop` and `restart` are requests to bzinit on its control
//! socket (protocol in `../../bzinit/src/protocol.rs`, which this program
//! includes). The socket is root-only, so they need uid 0. `status` uses the
//! socket too, and falls back to the snapshot bzinit writes to
//! `/data/logs/services.state` when the caller may not connect, so every
//! user can see the state. `logs` only reads files.

#![no_std]
#![no_main]
#![feature(alloc_error_handler)]

extern crate alloc;

#[path = "../../bzinit/src/protocol.rs"]
#[allow(dead_code)]
mod protocol;

use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::raw;
use bazzulto_io::file::File;
use bazzulto_io::stream::{stdout, stderr};
use protocol::{reply_is_complete, CONTROL_SOCKET_PATH};

const STATE_PATH: &str = "/data/logs/services.state";
const LOG_DIRECTORY: &str = "/data/logs";
const USAGE: &str = "usage: bzctl status [service] | start <service> | stop <service> | restart <service> | logs [-n N] <service>";

const AF_UNIX: i32 = 1;
const SOCK_STREAM: i32 = 1;
/// `struct sockaddr_un`: 2-byte family, then a 108-byte path (POSIX <sys/un.h>).
const SOCKADDR_UN_SIZE: usize = 110;
const EACCES: i64 = -13;

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments: Vec<&str> = bazzulto_system::args().collect();
    let exit_code = match (arguments.get(1).copied(), &arguments[arguments.len().min(2)..]) {
        (None, _) => cmd_status(None),
        (Some("status"), []) => cmd_status(None),
        (Some("status"), [name]) => cmd_status(Some(name)),
        (Some(command @ ("start" | "stop" | "restart")), [name]) => cmd_control(command, name),
        (Some("logs"), rest) => cmd_logs(rest),
        _ => usage(),
    };
    raw::raw_exit(exit_code)
}

fn usage() -> i32 {
    let _ = stderr().write_line(USAGE);
    2
}

fn complain(message: &str) -> i32 {
    let error_output = stderr();
    let _ = error_output.write_all(b"bzctl: ");
    let _ = error_output.write_line(message);
    1
}

// ---------------------------------------------------------------------------
// Talking to bzinit
// ---------------------------------------------------------------------------

/// Why a request got no reply from bzinit.
enum RequestError {
    /// `connect` was refused for lack of permission: the caller is not root.
    PermissionDenied,
    /// No socket, or nobody listening on it (`ENOENT`, `ECONNREFUSED`, ...).
    Unreachable(i64),
    /// The connection ended before the last line of the reply.
    Incomplete,
}

/// Send one request line and return the whole reply.
fn request(line: &str) -> Result<String, RequestError> {
    let socket = raw::raw_socket(AF_UNIX, SOCK_STREAM, 0);
    if socket < 0 {
        return Err(RequestError::Unreachable(socket));
    }
    let socket = socket as i32;
    let result = exchange(socket, line);
    raw::raw_close(socket);
    result
}

fn exchange(socket: i32, line: &str) -> Result<String, RequestError> {
    let mut address = [0u8; SOCKADDR_UN_SIZE];
    address[0] = AF_UNIX as u8;
    address[2..2 + CONTROL_SOCKET_PATH.len()].copy_from_slice(CONTROL_SOCKET_PATH.as_bytes());
    let connected = raw::raw_connect(socket, address.as_ptr(), address.len());
    if connected == EACCES {
        return Err(RequestError::PermissionDenied);
    }
    if connected < 0 {
        return Err(RequestError::Unreachable(connected));
    }
    let message = alloc::format!("{}\n", line);
    if raw::raw_write(socket, message.as_ptr(), message.len()) != message.len() as i64 {
        return Err(RequestError::Incomplete);
    }
    // Read up to the closing `ok` / `error` line (protocol.rs): the reply is
    // complete there, whatever bzinit does with the connection next.
    let mut reply: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 512];
    loop {
        let count = raw::raw_read(socket, chunk.as_mut_ptr(), chunk.len());
        if count <= 0 {
            return Err(RequestError::Incomplete);
        }
        reply.extend_from_slice(&chunk[..count as usize]);
        if let Ok(text) = core::str::from_utf8(&reply) {
            if reply_is_complete(text) {
                return Ok(String::from(text));
            }
        }
    }
}

fn explain(error: RequestError) -> i32 {
    match error {
        RequestError::PermissionDenied => complain("permission denied: only root may control services"),
        RequestError::Unreachable(errno) => complain(&alloc::format!(
            "cannot reach bzinit at {} (errno {})", CONTROL_SOCKET_PATH, -errno,
        )),
        RequestError::Incomplete => complain("bzinit closed the connection before replying"),
    }
}

/// Print the `error <message>` line of a reply, if any; returns the exit code.
fn check_reply(reply: &str) -> i32 {
    match reply.lines().last().and_then(|line| line.strip_prefix("error ")) {
        Some(message) => complain(message),
        None => 0,
    }
}

// ---------------------------------------------------------------------------
// bzctl start | stop | restart <name>
// ---------------------------------------------------------------------------

fn cmd_control(command: &str, name: &str) -> i32 {
    match request(&alloc::format!("{} {}", command, name)) {
        Ok(reply) => check_reply(&reply),
        Err(error) => explain(error),
    }
}

// ---------------------------------------------------------------------------
// bzctl status [name]
// ---------------------------------------------------------------------------

fn cmd_status(filter: Option<&str>) -> i32 {
    let line = match filter {
        Some(name) => alloc::format!("status {}", name),
        None => String::from("status"),
    };
    // Lines `name status pid=PID retries=N`, from bzinit or from its snapshot.
    let content = match request(&line) {
        Ok(reply) => {
            if check_reply(&reply) != 0 {
                return 1;
            }
            reply.lines().filter_map(|line| line.strip_prefix("service ")).fold(String::new(), |mut text, line| {
                text.push_str(line);
                text.push('\n');
                text
            })
        }
        // Not root (or bzinit unreachable): read the snapshot instead.
        Err(_) => match File::open(STATE_PATH).and_then(|file| file.read_to_string()) {
            Ok(text) => text,
            Err(_) => return complain("cannot read the service state (bzinit not running?)"),
        },
    };
    print_status(&content, filter)
}

fn print_status(content: &str, filter: Option<&str>) -> i32 {
    let standard_output = stdout();
    let _ = standard_output.write_line("NAME                STATUS     PID     RETRIES");
    let _ = standard_output.write_line("----                ------     ---     -------");

    let mut found_any = false;
    for line in content.lines() {
        let fields: Vec<&str> = line.trim().splitn(4, ' ').collect();
        let [name, status, pid, retries] = fields[..] else { continue };
        if filter.is_some_and(|wanted| wanted != name) {
            continue;
        }
        found_any = true;
        let _ = standard_output.write_all(pad_right(name, 20).as_bytes());
        let _ = standard_output.write_all(pad_right(status, 11).as_bytes());
        let _ = standard_output.write_all(pad_right(pid.trim_start_matches("pid="), 8).as_bytes());
        let _ = standard_output.write_line(retries.trim_start_matches("retries="));
    }

    if !found_any {
        return match filter {
            Some(name) => complain(&alloc::format!("service '{}' not found", name)),
            None => {
                let _ = standard_output.write_line("(no services)");
                1
            }
        };
    }
    0
}

// ---------------------------------------------------------------------------
// bzctl logs [-n N] <name>
// ---------------------------------------------------------------------------

fn cmd_logs(arguments: &[&str]) -> i32 {
    let (line_count, name) = match arguments {
        [name] => (None, *name),
        ["-n", count, name] | [name, "-n", count] => match count.parse::<usize>() {
            Ok(count) => (Some(count), *name),
            Err(_) => return complain(&alloc::format!("invalid line count '{}'", count)),
        },
        _ => return usage(),
    };
    // A service name never contains '/': refuse one that would read elsewhere.
    if name.is_empty() || name.contains('/') {
        return complain("invalid service name");
    }
    let path = alloc::format!("{}/{}.log", LOG_DIRECTORY, name);
    let content = match File::open(&path).and_then(|file| file.read_to_end()) {
        Ok(bytes) => bytes,
        Err(_) => return complain(&alloc::format!("no log for service '{}' ({})", name, path)),
    };
    let start = match line_count {
        Some(count) => start_of_last_lines(&content, count),
        None => 0,
    };
    let _ = stdout().write_all(&content[start..]);
    0
}

/// Offset where the last `count` lines of `content` begin. A final line
/// without its `\n` still counts as a line.
fn start_of_last_lines(content: &[u8], count: usize) -> usize {
    if count == 0 {
        return content.len();
    }
    let mut end = content.len();
    if content.last() == Some(&b'\n') {
        end -= 1;
    }
    let mut seen = 0;
    while end > 0 {
        if content[end - 1] == b'\n' {
            seen += 1;
            if seen == count {
                return end;
            }
        }
        end -= 1;
    }
    0
}

// ---------------------------------------------------------------------------
// Formatting helpers
// ---------------------------------------------------------------------------

/// Right-pad `string_value` with spaces to `width`.
fn pad_right(string_value: &str, width: usize) -> String {
    let mut result = String::from(string_value);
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
