//! The control socket: how `bzctl` asks bzinit to start, stop or restart a
//! service, or for the state of all of them.
//!
//! bzinit listens on `protocol::CONTROL_SOCKET_PATH`, an `AF_UNIX` stream
//! socket whose file is owned by root with mode 0600. The kernel checks
//! write permission on the socket file in `connect` (`ipc/socket.rs`), so
//! only root gets a connection: that is the whole access check, because the
//! kernel has no `SO_PEERCRED` to tell bzinit who is on the other end.
//!
//! A thread of its own serves the socket. `accept` and `read` block, and the
//! kernel's `poll` reports every descriptor as ready at once, so the main
//! loop could not wait for a connection and a child at the same time.
//! The thread never spawns: it changes states under the service table lock
//! and the main loop acts on them (see `supervisor.rs`).

use alloc::string::String;
use alloc::sync::Arc;
use bazzulto_concurrency::Mutex;
use bazzulto_system::raw;
use bazzulto_system::thread::Thread;
use bazzulto_system::time::Duration;
use bazzulto_io::stream::stderr;
use crate::protocol::{parse_request, Command, CONTROL_SOCKET_PATH, MAXIMUM_REQUEST_BYTES};
use crate::service::ServiceState;
use crate::supervisor::{apply_command, now_milliseconds, status_line, write_state};

const AF_UNIX: i32 = 1;
const SOCK_STREAM: i32 = 1;
/// `struct sockaddr_un`: a 2-byte family, then a 108-byte NUL-terminated path.
/// Reference: POSIX.1-2017 <sys/un.h>, Linux include/uapi/linux/un.h.
const SOCKADDR_UN_SIZE: usize = 110;
const SOCKET_FILE_MODE: u32 = 0o600;
const BACKLOG: i32 = 8;
const RUNTIME_DIRECTORY: &str = "/system/run";

/// Build a `sockaddr_un` for `path`. Shared shape with `bzctl`.
fn socket_address(path: &str) -> [u8; SOCKADDR_UN_SIZE] {
    let mut address = [0u8; SOCKADDR_UN_SIZE];
    address[0] = AF_UNIX as u8;
    let length = path.len().min(SOCKADDR_UN_SIZE - 3);
    address[2..2 + length].copy_from_slice(&path.as_bytes()[..length]);
    address
}

/// Create the socket and start the thread that serves it. A failure is
/// reported and boot goes on without a control socket: the services matter
/// more than the ability to steer them.
pub fn start_control_socket(services: Arc<Mutex<alloc::vec::Vec<ServiceState>>>) {
    let error_output = stderr();
    let _ = bazzulto_io::create_dir_all(RUNTIME_DIRECTORY);
    let Ok(path) = bazzulto_system::c_string(CONTROL_SOCKET_PATH) else { return };
    // The root volume is Btrfs: the name bound at the previous boot is still
    // on disk, a dead socket that would make bind fail with EADDRINUSE.
    raw::raw_unlink(path.as_ptr());

    let listener = raw::raw_socket(AF_UNIX, SOCK_STREAM, 0) as i32;
    let address = socket_address(CONTROL_SOCKET_PATH);
    if listener < 0
        || raw::raw_bind(listener, address.as_ptr(), address.len()) < 0
        || raw::raw_chmod(path.as_ptr(), SOCKET_FILE_MODE) < 0
        || raw::raw_listen(listener, BACKLOG) < 0
    {
        let _ = error_output.write_line("bzinit: warn: no control socket; bzctl start/stop/restart will not work");
        return;
    }
    if Thread::spawn(move || serve(listener, services)).is_err() {
        let _ = error_output.write_line("bzinit: warn: cannot start the control thread");
    }
}

fn serve(listener: i32, services: Arc<Mutex<alloc::vec::Vec<ServiceState>>>) {
    loop {
        let client = raw::raw_accept(listener, core::ptr::null_mut(), core::ptr::null_mut());
        if client < 0 {
            // EINTR or a full descriptor table: wait a little instead of
            // spinning on the error.
            let _ = Thread::sleep(Duration::ms(100));
            continue;
        }
        let client = client as i32;
        let reply = match read_request(client) {
            Some(line) => answer(&line, &services),
            None => String::from("error request too long or not UTF-8\n"),
        };
        write_all(client, reply.as_bytes());
        raw::raw_close(client);
    }
}

/// Read up to the first `\n`, or end of file. `None` for a line longer than
/// `MAXIMUM_REQUEST_BYTES` or not UTF-8.
fn read_request(client: i32) -> Option<String> {
    let mut buffer = [0u8; MAXIMUM_REQUEST_BYTES];
    let mut length = 0;
    loop {
        if let Some(end) = buffer[..length].iter().position(|&byte| byte == b'\n') {
            return core::str::from_utf8(&buffer[..end]).ok().map(String::from);
        }
        if length == buffer.len() {
            return None;
        }
        let count = raw::raw_read(client, buffer[length..].as_mut_ptr(), buffer.len() - length);
        if count <= 0 {
            return core::str::from_utf8(&buffer[..length]).ok().map(String::from);
        }
        length += count as usize;
    }
}

fn answer(line: &str, services: &Mutex<alloc::vec::Vec<ServiceState>>) -> String {
    let request = match parse_request(line) {
        Ok(request) => request,
        Err(message) => return alloc::format!("error {}\n", message),
    };
    let mut table = services.lock();
    if request.command == Command::Status {
        let mut reply = String::new();
        for service_state in table.iter() {
            if request.service.is_none_or(|name| name == service_state.definition.name) {
                reply.push_str("service ");
                reply.push_str(&status_line(service_state));
                reply.push('\n');
            }
        }
        if reply.is_empty() && request.service.is_some() {
            return String::from("error unknown service\n");
        }
        reply.push_str("ok\n");
        return reply;
    }
    let name = request.service.unwrap_or("");
    match apply_command(&mut table, request.command, name, now_milliseconds()) {
        Ok(()) => {
            write_state(&table);
            String::from("ok\n")
        }
        Err(message) => alloc::format!("error {}\n", message),
    }
}

fn write_all(fd: i32, mut bytes: &[u8]) {
    while !bytes.is_empty() {
        let written = raw::raw_write(fd, bytes.as_ptr(), bytes.len());
        if written <= 0 {
            return;
        }
        bytes = &bytes[written as usize..];
    }
}
