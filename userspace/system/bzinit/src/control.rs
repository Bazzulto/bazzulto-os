//! The control socket: how `bzctl` asks bzinit to start, stop or restart a
//! service, or for the state of all of them.
//!
//! bzinit listens on `protocol::CONTROL_SOCKET_PATH`, an `AF_UNIX` stream
//! socket in `/run`, the kernel's RAM file system for runtime state (empty
//! at every boot), whose file is owned by root with mode 0600. The kernel
//! checks write permission on the socket file in `connect`
//! (`ipc/socket.rs`), so only root gets a connection: that is the whole
//! access check, because the kernel has no `SO_PEERCRED` to tell bzinit who
//! is on the other end.
//!
//! The main loop (`main.rs`) polls the listening socket together with the
//! child-exit pipe and calls `serve_one` when a connection waits. One
//! request is answered at a time, on the main thread, which is also the
//! only one that spawns and reaps.

use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::raw;
use bazzulto_io::stream::stderr;
use crate::protocol::{parse_request, Command, CONTROL_SOCKET_PATH, MAXIMUM_REQUEST_BYTES};
use crate::service::ServiceState;
use crate::supervisor::{apply_command, now_milliseconds, status_line, write_state};

const AF_UNIX: i32 = 1;
const SOCK_STREAM: i32 = 1;
/// Close the listening socket in every service bzinit starts (Linux value).
const SOCK_CLOEXEC: i32 = 0x80000;
/// `struct sockaddr_un`: a 2-byte family, then a 108-byte NUL-terminated path.
/// Reference: POSIX.1-2017 <sys/un.h>, Linux include/uapi/linux/un.h.
const SOCKADDR_UN_SIZE: usize = 110;
const SOCKET_FILE_MODE: u32 = 0o600;
const BACKLOG: i32 = 8;
/// How long a client may take to send its request line. bzinit answers on
/// its main thread, so a client that connects and says nothing must not
/// hold back the restarts and reaping that thread does.
const REQUEST_TIMEOUT_MILLISECONDS: i32 = 1000;
/// `struct pollfd` events bit (Linux value).
const POLLIN: i16 = 0x1;

/// Build a `sockaddr_un` for `path`. Shared shape with `bzctl`.
fn socket_address(path: &str) -> [u8; SOCKADDR_UN_SIZE] {
    let mut address = [0u8; SOCKADDR_UN_SIZE];
    address[0] = AF_UNIX as u8;
    let length = path.len().min(SOCKADDR_UN_SIZE - 3);
    address[2..2 + length].copy_from_slice(&path.as_bytes()[..length]);
    address
}

/// Create the listening socket. A failure is reported and boot goes on
/// without one: the services matter more than the ability to steer them.
pub fn open_control_socket() -> Option<i32> {
    let Ok(path) = bazzulto_system::c_string(CONTROL_SOCKET_PATH) else { return None };
    let listener = raw::raw_socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0) as i32;
    let address = socket_address(CONTROL_SOCKET_PATH);
    if listener < 0
        || raw::raw_bind(listener, address.as_ptr(), address.len()) < 0
        || raw::raw_chmod(path.as_ptr(), SOCKET_FILE_MODE) < 0
        || raw::raw_listen(listener, BACKLOG) < 0
    {
        let _ = stderr().write_line("bzinit: warn: no control socket; bzctl start/stop/restart will not work");
        return None;
    }
    Some(listener)
}

/// Accept the waiting connection on `listener`, answer its one request and
/// close it. The main loop calls this only when `poll` reported the
/// listener readable, so `accept` does not block.
pub fn serve_one(listener: i32, services: &mut Vec<ServiceState>) {
    let client = raw::raw_accept(listener, core::ptr::null_mut(), core::ptr::null_mut());
    if client < 0 {
        return;
    }
    let client = client as i32;
    let reply = match read_request(client) {
        Some(line) => answer(&line, services),
        None => String::from("error request too long, too slow or not UTF-8\n"),
    };
    write_all(client, reply.as_bytes());
    raw::raw_close(client);
}

/// True when `fd` has something to read within the request timeout.
fn readable_soon(fd: i32) -> bool {
    /// A SIGCHLD (a service exited) interrupts the wait; the main loop
    /// reaps after this request.
    const EINTR: i64 = -4;
    // struct pollfd { fd: i32, events: i16, revents: i16 }
    let mut entry = [0u8; 8];
    entry[0..4].copy_from_slice(&fd.to_le_bytes());
    entry[4..6].copy_from_slice(&POLLIN.to_le_bytes());
    loop {
        match raw::raw_poll(entry.as_mut_ptr(), 1, REQUEST_TIMEOUT_MILLISECONDS) {
            EINTR => continue,
            ready => return ready > 0,
        }
    }
}

/// Read up to the first `\n`, or end of file. `None` for a line longer than
/// `MAXIMUM_REQUEST_BYTES`, not UTF-8, or not complete within the timeout.
fn read_request(client: i32) -> Option<String> {
    let mut buffer = [0u8; MAXIMUM_REQUEST_BYTES];
    let mut length = 0;
    loop {
        if let Some(end) = buffer[..length].iter().position(|&byte| byte == b'\n') {
            return core::str::from_utf8(&buffer[..end]).ok().map(String::from);
        }
        if length == buffer.len() || !readable_soon(client) {
            return None;
        }
        let count = raw::raw_read(client, buffer[length..].as_mut_ptr(), buffer.len() - length);
        if count <= 0 {
            return core::str::from_utf8(&buffer[..length]).ok().map(String::from);
        }
        length += count as usize;
    }
}

fn answer(line: &str, table: &mut Vec<ServiceState>) -> String {
    let request = match parse_request(line) {
        Ok(request) => request,
        Err(message) => return alloc::format!("error {}\n", message),
    };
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
    match apply_command(table, request.command, name, now_milliseconds()) {
        Ok(()) => {
            write_state(table);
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
