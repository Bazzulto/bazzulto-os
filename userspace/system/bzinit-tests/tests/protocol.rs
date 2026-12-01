// bzinit-tests/tests/protocol.rs — the control socket request and reply
// format shared by bzinit and bzctl (bzinit/src/protocol.rs).

#[path = "../../bzinit/src/protocol.rs"]
#[allow(dead_code)]
mod protocol;

use protocol::*;

#[test]
fn requests_parse() {
    assert_eq!(parse_request("status"), Ok(Request { command: Command::Status, service: None }));
    assert_eq!(parse_request("status shell"), Ok(Request { command: Command::Status, service: Some("shell") }));
    assert_eq!(parse_request("stop  test-sleeper"), Ok(Request { command: Command::Stop, service: Some("test-sleeper") }));
    assert_eq!(parse_request("start a").unwrap().command, Command::Start);
    assert_eq!(parse_request("restart a").unwrap().command, Command::Restart);
}

#[test]
fn bad_requests_are_refused_with_a_reason() {
    assert_eq!(parse_request(""), Err("empty request"));
    assert_eq!(parse_request("reboot"), Err("unknown command"));
    assert_eq!(parse_request("stop"), Err("missing service name"));
    assert_eq!(parse_request("stop a b"), Err("too many arguments"));
}

#[test]
fn a_reply_ends_at_ok_or_error() {
    assert!(reply_is_complete("ok\n"));
    assert!(reply_is_complete("service shell running pid=3 retries=0\nok\n"));
    assert!(reply_is_complete("error unknown service\n"));
    assert!(!reply_is_complete("service shell running pid=3 retries=0\n"));
    assert!(!reply_is_complete("ok"));
    assert!(!reply_is_complete(""));
}
