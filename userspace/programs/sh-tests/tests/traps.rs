// sh-tests/tests/traps.rs — unit tests for sh/traps.rs (§2.14 trap, §2.12)

extern crate alloc;

#[path = "../../sh/src/lexer.rs"]
mod lexer;
#[path = "../../sh/src/traps.rs"]
mod traps;

use traps::{is_lone_trap_command, listing, reset_for_subshell, signal_number};

#[test]
fn signal_names_and_numbers() {
    assert_eq!(signal_number("EXIT"), Some(0));
    assert_eq!(signal_number("SIGTERM"), Some(15));
    assert_eq!(signal_number("USR1"), Some(10));
    assert_eq!(signal_number("2"), Some(2));
    assert_eq!(signal_number("64"), None);
    assert_eq!(signal_number("-1"), None);
    assert_eq!(signal_number("NOPE"), None);
}

#[test]
fn listing_quotes_the_action_for_reinput() {
    let traps = vec![(0, String::from("echo 'bye'")), (10, String::new())];
    assert_eq!(listing(&traps), "trap -- 'echo '\\''bye'\\''' EXIT\ntrap -- '' USR1\n");
    assert_eq!(listing(&[(40, String::from("x"))]), "trap -- 'x' 40\n");
}

#[test]
fn subshell_resets_caught_traps_and_keeps_ignored_ones() {
    let mut traps = vec![(0, String::from("echo bye")), (2, String::new()), (15, String::from("cleanup"))];
    assert_eq!(reset_for_subshell(&mut traps), vec![0, 15]);
    assert_eq!(traps, vec![(2, String::new())]);
}

#[test]
fn lone_trap_command_is_recognized_lexically() {
    assert!(is_lone_trap_command("trap"));
    assert!(is_lone_trap_command(" trap -p "));
    assert!(is_lone_trap_command("'trap'"));
    assert!(is_lone_trap_command("\ntrap\n"));
    assert!(!is_lone_trap_command("trap; ls"));
    assert!(!is_lone_trap_command("trap | cat"));
    assert!(!is_lone_trap_command("trap > f"));
    assert!(!is_lone_trap_command("trap\nls"));
    assert!(!is_lone_trap_command("echo trap"));
    assert!(!is_lone_trap_command(""));
}
