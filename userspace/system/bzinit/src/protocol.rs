//! The bzinit control protocol: what `bzctl` sends on the control socket and
//! what bzinit answers. `bzctl` includes this same file (`#[path]`), so both
//! ends agree on the path and the words; `bzinit-tests` checks it on the host.
//!
//! One connection carries one request:
//!
//! ```text
//! client: <command> [<service>]\n        command: status | start | stop | restart
//! server: service <name> <status> pid=<pid> retries=<n>\n   (status only, one per service)
//! server: ok\n                    or      error <message>\n
//! ```
//!
//! The last line, `ok` or `error ...`, ends the reply. The client stops
//! reading there; bzinit closes the connection right after it.
//! The full description is in `userspace/system/bzinit/README.md`.

/// Where bzinit listens: `/run`, the kernel's RAM file system for runtime
/// state, so no dead name is left from an earlier boot. A file mode of 0600
/// owned by root makes it a root-only door: the kernel refuses `connect`
/// without write permission.
pub const CONTROL_SOCKET_PATH: &str = "/run/bzinit.sock";

/// Longest request line bzinit reads; a longer one is refused.
pub const MAXIMUM_REQUEST_BYTES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Status,
    Start,
    Stop,
    Restart,
}

impl Command {
    pub fn word(self) -> &'static str {
        match self {
            Command::Status => "status",
            Command::Start => "start",
            Command::Stop => "stop",
            Command::Restart => "restart",
        }
    }
}

/// A parsed request line. `service` is `None` only for `status` (all services).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request<'a> {
    pub command: Command,
    pub service: Option<&'a str>,
}

/// Parse one request line (without its `\n`). Returns the error message
/// bzinit sends back in `error <message>`.
pub fn parse_request(line: &str) -> Result<Request<'_>, &'static str> {
    let mut words = line.split(' ').filter(|word| !word.is_empty());
    let command = match words.next() {
        Some("status") => Command::Status,
        Some("start") => Command::Start,
        Some("stop") => Command::Stop,
        Some("restart") => Command::Restart,
        Some(_) => return Err("unknown command"),
        None => return Err("empty request"),
    };
    let service = words.next();
    if words.next().is_some() {
        return Err("too many arguments");
    }
    if service.is_none() && command != Command::Status {
        return Err("missing service name");
    }
    Ok(Request { command, service })
}

/// True when `reply` holds a whole reply: its last complete line is `ok` or
/// starts with `error `. Used by `bzctl`; bzinit only writes replies.
#[allow(dead_code)]
pub fn reply_is_complete(reply: &str) -> bool {
    if !reply.ends_with('\n') {
        return false;
    }
    let last_line = reply[..reply.len() - 1].rsplit('\n').next().unwrap_or("");
    last_line == "ok" || last_line.starts_with("error ")
}
