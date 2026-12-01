// accounts-tests/tests/records.rs — parsing and editing the account files
// (accounts/src/records.rs).

extern crate alloc;

#[path = "../../accounts/src/records.rs"]
mod records;

use records::*;

const PASSWD: &str = "system:x:0:0:Bazzulto System:/home/system:/system/bin/sh\nuser:x:1000:1000:user:/home/user:/system/bin/sh\n";
const GROUP: &str = "system:x:0:system\nuser:x:1000:user\nwheel:x:10:\nstaff:x:50:ann,user\n";
const SHADOW: &str = "system:$5b$aa$00:0:0:99999:7:::\nuser:!:0:0:99999:7:::\n";

#[test]
fn passwd_and_group_lines_parse() {
    let user = find_user(PASSWD, "user").unwrap();
    assert_eq!((user.user_id, user.group_id, user.home, user.shell), (1000, 1000, "/home/user", "/system/bin/sh"));
    assert_eq!(find_user_by_id(PASSWD, 0).unwrap().name, "system");
    assert!(find_user(PASSWD, "nobody").is_none());
    assert!(parse_passwd_line("short:x:1").is_none());
    assert!(parse_passwd_line("bad:x:one:0:::").is_none());
    assert_eq!(find_group(GROUP, "staff").unwrap().group_id, 50);
    assert_eq!(find_group(GROUP, "10").unwrap().name, "wheel");
    assert!(find_group(GROUP, "staff").unwrap().has_member("user"));
    assert!(!find_group(GROUP, "wheel").unwrap().has_member(""));
}

#[test]
fn shadow_field_is_replaced_and_nothing_else() {
    assert_eq!(shadow_field(SHADOW, "user"), Some("!"));
    let edited = replace_shadow_field(SHADOW, "user", "$5b$bb$11").unwrap();
    assert_eq!(edited, "system:$5b$aa$00:0:0:99999:7:::\nuser:$5b$bb$11:0:0:99999:7:::\n");
    assert!(replace_shadow_field(SHADOW, "nobody", "x").is_none());
    // A file without its final newline gets one back.
    assert_eq!(replace_shadow_field("a:old:0", "a", "new").unwrap(), "a:new:0\n");
}

#[test]
fn members_are_added_once() {
    let edited = add_group_member(GROUP, "wheel", "bob").unwrap();
    assert!(edited.contains("\nwheel:x:10:bob\n"));
    let edited = add_group_member(&edited, "staff", "bob").unwrap();
    assert!(edited.contains("\nstaff:x:50:ann,user,bob\n"));
    assert_eq!(add_group_member(GROUP, "staff", "ann").unwrap(), GROUP);
    assert!(add_group_member(GROUP, "nogroup", "bob").is_none());
}

#[test]
fn group_names_list_the_primary_group_first() {
    assert_eq!(group_names_of(GROUP, "user", 1000), ["user", "staff"]);
    assert_eq!(group_names_of(GROUP, "system", 0), ["system"]);
    assert_eq!(group_names_of(GROUP, "ann", 50), ["staff"]);
    assert_eq!(group_names_of(GROUP, "ghost", 4242), ["4242"]);
}

#[test]
fn next_id_skips_used_uids_and_gids() {
    assert_eq!(next_free_id(PASSWD, GROUP), 1001);
    let group = append_line(GROUP, "taken:x:1001:");
    assert_eq!(next_free_id(PASSWD, &group), 1002);
    assert_eq!(next_free_id("", ""), FIRST_REGULAR_ID);
}

#[test]
fn names_and_fields_are_validated() {
    for good in ["bob", "_svc", "a1-b_c", "x"] {
        assert!(valid_user_name(good), "{}", good);
    }
    for bad in ["", "Bob", "1bob", "-bob", "a:b", "a b", "a\nb", &"a".repeat(33)] {
        assert!(!valid_user_name(bad), "{:?}", bad);
    }
    assert!(valid_field("/home/bob"));
    assert!(!valid_field("/home/a:b"));
    assert!(!valid_field("/home/a\nb"));
}

#[test]
fn append_line_adds_a_missing_newline() {
    assert_eq!(append_line("a", "b"), "a\nb\n");
    assert_eq!(append_line("a\n", "b"), "a\nb\n");
    assert_eq!(append_line("", "b"), "b\n");
}
