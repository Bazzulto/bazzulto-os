// sh-tests/tests/vars.rs — unit tests for sh/vars.rs
//
// vars.rs references `crate::ShellState` only in `expand_special`. We provide
// a minimal ShellState here that satisfies the type requirements.

extern crate alloc;

// vars.rs keeps non-UTF-8 bytes in the text form of the BSL.
#[path = "../../../../kernel/src/fs/name_bytes.rs"]
mod name_bytes;
#[allow(unused_imports)]
use name_bytes::{decode_name_bytes, encode_name_text};

// Minimal ShellState that satisfies vars::expand_special's requirements.
pub struct ShellState {
    pub last_exit_status:   i32,
    pub shell_name:         String,
    pub shell_pid:          u32,
    pub last_background_pid: Option<i32>,
    pub positional_params:  Vec<String>,
}

#[path = "../../sh/src/vars.rs"]
mod vars;

use vars::{VarStore, is_valid_name, parse_assignment, format_u32};

// ---------------------------------------------------------------------------
// VarStore — get / set / unset
// ---------------------------------------------------------------------------

#[test]
fn set_and_get_variable() {
    let mut store = VarStore::new();
    store.set("FOO", "bar").unwrap();
    assert_eq!(store.get("FOO"), Some("bar"));
}

#[test]
fn get_unset_variable_returns_none() {
    let store = VarStore::new();
    assert_eq!(store.get("UNSET"), None);
}

#[test]
fn set_overwrites_existing_value() {
    let mut store = VarStore::new();
    store.set("X", "1").unwrap();
    store.set("X", "2").unwrap();
    assert_eq!(store.get("X"), Some("2"));
}

#[test]
fn unset_removes_variable() {
    let mut store = VarStore::new();
    store.set("Y", "hello").unwrap();
    store.unset("Y").unwrap();
    assert_eq!(store.get("Y"), None);
}

#[test]
fn unset_of_nonexistent_is_ok() {
    let mut store = VarStore::new();
    assert!(store.unset("MISSING").is_ok());
}

#[test]
fn is_set_true_when_set() {
    let mut store = VarStore::new();
    store.set("Z", "").unwrap();
    assert!(store.is_set("Z"));
}

#[test]
fn is_set_false_when_not_set() {
    let store = VarStore::new();
    assert!(!store.is_set("Z"));
}

// ---------------------------------------------------------------------------
// Readonly enforcement
// ---------------------------------------------------------------------------

#[test]
fn readonly_variable_cannot_be_overwritten() {
    let mut store = VarStore::new();
    store.set("RO", "value").unwrap();
    store.set_readonly("RO");
    assert!(store.set("RO", "new").is_err());
}

#[test]
fn readonly_variable_cannot_be_unset() {
    let mut store = VarStore::new();
    store.set("RO2", "value").unwrap();
    store.set_readonly("RO2");
    assert!(store.unset("RO2").is_err());
}

#[test]
fn non_readonly_variable_can_be_overwritten() {
    let mut store = VarStore::new();
    store.set("NRO", "old").unwrap();
    store.set("NRO", "new").unwrap();
    assert_eq!(store.get("NRO"), Some("new"));
}

// ---------------------------------------------------------------------------
// Export flag
// ---------------------------------------------------------------------------

#[test]
fn exported_variable_appears_in_for_each_exported() {
    let mut store = VarStore::new();
    store.set("EXPORTED", "yes").unwrap();
    store.export("EXPORTED");

    let mut found = false;
    store.for_each_exported(|name, value| {
        if name == "EXPORTED" && value == "yes" {
            found = true;
        }
    });
    assert!(found, "exported variable not found in for_each_exported");
}

#[test]
fn unexported_variable_not_in_for_each_exported() {
    let mut store = VarStore::new();
    store.set("HIDDEN", "secret").unwrap();

    let mut found = false;
    store.for_each_exported(|name, _| {
        if name == "HIDDEN" {
            found = true;
        }
    });
    assert!(!found, "unexported variable should not appear in for_each_exported");
}

#[test]
fn set_exported_marks_for_export() {
    let mut store = VarStore::new();
    store.set_exported("E", "1");

    let mut seen = false;
    store.for_each_exported(|name, _| {
        if name == "E" { seen = true; }
    });
    assert!(seen);
}

// ---------------------------------------------------------------------------
// is_valid_name
// ---------------------------------------------------------------------------

#[test]
fn valid_names() {
    for name in &["a", "A", "_", "abc", "ABC", "a1", "_1", "A_B_C", "x123"] {
        assert!(is_valid_name(name), "'{}' should be a valid name", name);
    }
}

#[test]
fn invalid_names() {
    for name in &["", "1", "1abc", "-foo", "a-b", "a.b", "a b"] {
        assert!(!is_valid_name(name), "'{}' should be invalid", name);
    }
}

// ---------------------------------------------------------------------------
// parse_assignment
// ---------------------------------------------------------------------------

#[test]
fn parse_valid_assignment() {
    assert_eq!(parse_assignment("FOO=bar"), Some(("FOO", "bar")));
    assert_eq!(parse_assignment("x="), Some(("x", "")));
    assert_eq!(parse_assignment("PATH=/usr/bin:/bin"), Some(("PATH", "/usr/bin:/bin")));
}

#[test]
fn parse_invalid_assignment_no_eq() {
    assert_eq!(parse_assignment("foo"), None);
}

#[test]
fn parse_invalid_assignment_bad_name() {
    assert_eq!(parse_assignment("1foo=bar"), None);
    assert_eq!(parse_assignment("-foo=bar"), None);
}

// ---------------------------------------------------------------------------
// format_u32
// ---------------------------------------------------------------------------

#[test]
fn format_u32_zero() {
    assert_eq!(format_u32(0), "0");
}

#[test]
fn format_u32_values() {
    assert_eq!(format_u32(1), "1");
    assert_eq!(format_u32(42), "42");
    assert_eq!(format_u32(1000000), "1000000");
    assert_eq!(format_u32(u32::MAX), "4294967295");
}

// ---------------------------------------------------------------------------
// `local` scopes
// ---------------------------------------------------------------------------

#[test]
fn local_shadows_and_is_dropped_on_return() {
    let mut store = VarStore::new();
    store.set("x", "global").unwrap();
    store.declare_local("x", Some("inner"), 1).unwrap();
    assert_eq!(store.get("x"), Some("inner"));
    store.set("x", "changed").unwrap();
    assert_eq!(store.get("x"), Some("changed"));
    store.leave_scope(1);
    assert_eq!(store.get("x"), Some("global"));
}

#[test]
fn local_of_unset_name_disappears_on_return() {
    let mut store = VarStore::new();
    store.declare_local("temporary", Some("1"), 1).unwrap();
    store.set("created_inside", "kept").unwrap();
    store.leave_scope(1);
    assert_eq!(store.get("temporary"), None);
    assert_eq!(store.get("created_inside"), Some("kept"));
}

#[test]
fn nested_locals_are_independent() {
    let mut store = VarStore::new();
    store.declare_local("x", Some("outer"), 1).unwrap();
    store.declare_local("x", Some("inner"), 2).unwrap();
    assert_eq!(store.get("x"), Some("inner"));
    store.leave_scope(2);
    assert_eq!(store.get("x"), Some("outer"));
    // Declaring twice in the same call reuses the entry.
    store.declare_local("x", Some("again"), 1).unwrap();
    store.leave_scope(1);
    assert_eq!(store.get("x"), None);
}

#[test]
fn local_without_value_inherits_and_shadowed_export_appears_once() {
    let mut store = VarStore::new();
    store.set_exported("PATH", "/system/bin");
    store.declare_local("PATH", None, 1).unwrap();
    assert_eq!(store.get("PATH"), Some("/system/bin"));
    store.set("PATH", "/tmp").unwrap();
    let (flat, offsets) = store.build_envp();
    assert_eq!(offsets.len(), 1);
    assert_eq!(&flat[..], b"PATH=/tmp\0");
}

#[test]
fn parse_integer_bases() {
    assert_eq!(vars::parse_integer("42"), Some(42));
    assert_eq!(vars::parse_integer("-7"), Some(-7));
    assert_eq!(vars::parse_integer("0x1f"), Some(31));
    assert_eq!(vars::parse_integer("017"), Some(15));
    assert_eq!(vars::parse_integer("abc"), None);
    assert_eq!(vars::parse_integer(""), None);
}
