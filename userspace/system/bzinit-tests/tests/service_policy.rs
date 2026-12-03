// bzinit-tests/tests/service_policy.rs — restart backoff and the service
// file keys behind it (bzinit/src/service_policy.rs, toml_parser.rs).

extern crate alloc;

#[path = "../../bzinit/src/toml_parser.rs"]
#[allow(dead_code)]
mod toml_parser;
#[path = "../../bzinit/src/service_policy.rs"]
mod service_policy;

use service_policy::*;

fn policy(text: &str) -> ServicePolicy {
    ServicePolicy::from_toml(&toml_parser::parse(text.as_bytes()))
}

#[test]
fn missing_keys_take_the_documented_defaults() {
    let defaults = policy("[Service]\nname = \"x\"\n");
    assert_eq!(defaults, ServicePolicy {
        restart_delay_max_seconds: 60,
        restart_limit: 5,
        restart_window_seconds: 10,
        stop_timeout_seconds: 5,
        log_max_bytes: 1024 * 1024,
        autostart: true,
    });
}

#[test]
fn every_key_is_read() {
    let custom = policy(concat!(
        "[Service]\n",
        "restart_delay_max_seconds = \"4\"\n",
        "restart_limit = 3\n",
        "restart_window_seconds = \"2\"\n",
        "stop_timeout_seconds = \"1\"\n",
        "log_max_bytes = \"40\"\n",
        "autostart = \"false\"\n",
    ));
    assert_eq!(custom, ServicePolicy {
        restart_delay_max_seconds: 4,
        restart_limit: 3,
        restart_window_seconds: 2,
        stop_timeout_seconds: 1,
        log_max_bytes: 40,
        autostart: false,
    });
}

#[test]
fn bad_values_fall_back_and_zero_limits_are_raised() {
    let odd = policy("[Service]\nrestart_limit = \"0\"\nrestart_delay_max_seconds = \"0\"\nstop_timeout_seconds = \"soon\"\nautostart = \"no\"\n");
    assert_eq!(odd.restart_limit, 1);
    assert_eq!(odd.restart_delay_max_seconds, 1);
    assert_eq!(odd.stop_timeout_seconds, 5);
    // Only the word "false" turns autostart off.
    assert!(odd.autostart);
    // Keys of another section are not ours.
    assert_eq!(policy("[Other]\nrestart_limit = \"9\"\n").restart_limit, 5);
}

#[test]
fn delays_double_up_to_the_cap() {
    let delays: Vec<u64> = (0..9).map(|exits| restart_delay_seconds(exits, 60)).collect();
    assert_eq!(delays, [1, 1, 2, 4, 8, 16, 32, 60, 60]);
    assert_eq!(restart_delay_seconds(3, 4), 4);
    assert_eq!(restart_delay_seconds(u32::MAX, 60), 60);
}

#[test]
fn five_quick_exits_fail_the_service() {
    let defaults = policy("[Service]\n");
    let mut quick_exits = 0;
    let mut decisions = Vec::new();
    for _ in 0..5 {
        let (count, decision) = decide_after_exit(&defaults, quick_exits, 500);
        quick_exits = count;
        decisions.push(decision);
    }
    assert_eq!(decisions, [
        ExitDecision::RestartAfterSeconds(1),
        ExitDecision::RestartAfterSeconds(2),
        ExitDecision::RestartAfterSeconds(4),
        ExitDecision::RestartAfterSeconds(8),
        ExitDecision::GiveUp,
    ]);
}

#[test]
fn a_run_longer_than_the_window_resets_the_count() {
    let defaults = policy("[Service]\n");
    // Four quick exits, then a run of 10.001 s.
    assert_eq!(decide_after_exit(&defaults, 4, 10_001), (0, ExitDecision::RestartAfterSeconds(1)));
    // Exactly the window still counts as quick.
    assert_eq!(decide_after_exit(&defaults, 0, 10_000), (1, ExitDecision::RestartAfterSeconds(1)));
}

#[test]
fn only_a_normal_exit_with_status_69_is_unavailable() {
    // POSIX wait status: exit code in bits 15:8, a signal in bits 6:0.
    assert!(exited_unavailable(69 << 8));
    assert!(!exited_unavailable(1 << 8));
    assert!(!exited_unavailable(0));
    // Killed by signal 69 & 0x7F is not an exit with code 69.
    assert!(!exited_unavailable((69 << 8) | 9));
}
