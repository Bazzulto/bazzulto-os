// accounts-tests/tests/password.rs — the shadow hash (accounts/src/password.rs)
// against the default accounts in userspace/config/system_config/shadow,
// whose hashes were computed outside it (Python hashlib), and a round trip
// through a new salt.

extern crate alloc;

#[path = "../../../../kernel/src/crypto/sha256.rs"]
#[allow(dead_code)]
mod sha256;
#[path = "../../accounts/src/password.rs"]
mod password;

use password::{hash_password, password_matches};

const SHADOW: &str = include_str!("../../../config/system_config/shadow");

fn field_of(name: &str) -> &'static str {
    SHADOW.lines().find_map(|line| line.strip_prefix(name)?.strip_prefix(':')?.split(':').next()).unwrap()
}

#[test]
fn default_accounts_match_their_passwords() {
    assert!(password_matches(field_of("system").as_bytes(), b"system"));
    assert!(password_matches(field_of("user").as_bytes(), b"bazzulto"));
    assert!(!password_matches(field_of("system").as_bytes(), b"System"));
    assert!(!password_matches(field_of("user").as_bytes(), b""));
}

#[test]
fn a_new_hash_round_trips_and_depends_on_the_salt() {
    let field = hash_password("0011223344556677", b"secret");
    assert!(field.starts_with("$5b$0011223344556677$"));
    assert_eq!(field.len(), 4 + 16 + 1 + 64);
    assert!(password_matches(field.as_bytes(), b"secret"));
    assert!(!password_matches(field.as_bytes(), b"secreT"));
    assert_ne!(field, hash_password("8899aabbccddeeff", b"secret"));
}

#[test]
fn locked_and_malformed_fields_never_match() {
    for field in ["!", "*", "", "$5b$salt", "$5b$salt$abc", "plain"] {
        assert!(!password_matches(field.as_bytes(), b""));
        assert!(!password_matches(field.as_bytes(), b"plain"));
    }
}
