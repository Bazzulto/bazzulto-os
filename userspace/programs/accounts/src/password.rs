// accounts/src/password.rs — the salted password hash of /system/config/shadow.
//
// This file is the only implementation of the hash. The account tools
// (`passwd`, `useradd`) compile it as a module of the `accounts` library, and
// `su` (coreutils) and the host tests (`accounts-tests`) include it with
// `#[path]`, so every program that writes or checks a password agrees on the
// format. It needs a `sha256` module at the root of the crate that includes
// it (kernel/src/crypto/sha256.rs) and the `alloc` crate.
//
// Format of the second field of a shadow line:
//
//     $5b$<salt>$<hex>
//
//   <salt>  any bytes except '$'; the tools write 16 lowercase hex digits
//           (8 bytes from the getrandom system call).
//   <hex>   64 lowercase hex digits: D(PASSWORD_ROUNDS), where
//               D(1) = SHA-256(salt || password)
//               D(n) = SHA-256(D(n-1) || password)
//
// A field that is "*" or "!" (or anything that is not this format) never
// matches, so it locks the account. `useradd` writes "!": the new account
// has no password until `passwd` gives it one.
//
// Iterating makes each guess cost PASSWORD_ROUNDS hashes, and the salt makes
// equal passwords hash differently, so one precomputed table cannot attack
// every account. It is still not a memory-hard KDF: see
// docs/debt/security-permissions.md, "Password hashes use iterated SHA-256".

use alloc::string::String;

/// The tag that starts every hash this module writes.
pub const HASH_PREFIX: &str = "$5b$";

/// Rounds of SHA-256 per check. Changing it invalidates every stored hash.
pub const PASSWORD_ROUNDS: usize = 5000;

/// D(PASSWORD_ROUNDS) for `salt` and `password`, as 64 lowercase hex digits.
fn iterated_digest_hex(salt: &[u8], password: &[u8]) -> [u8; 64] {
    let mut digest = [0u8; 32];
    for round in 0..PASSWORD_ROUNDS {
        let mut hasher = crate::sha256::Sha256::new();
        hasher.update(if round == 0 { salt } else { &digest });
        hasher.update(password);
        digest = hasher.finalize();
    }
    let mut hex = [0u8; 64];
    crate::sha256::hex_digest(&digest, &mut hex);
    hex
}

/// The shadow field "$5b$<salt>$<hex>" for `password`. `salt` must not
/// contain '$' or ':' (the field and line separators); the tools pass hex.
pub fn hash_password(salt: &str, password: &[u8]) -> String {
    let hex = iterated_digest_hex(salt.as_bytes(), password);
    let mut field = String::from(HASH_PREFIX);
    field.push_str(salt);
    field.push('$');
    // The digest is ASCII hex, so this cannot fail.
    field.push_str(core::str::from_utf8(&hex).unwrap_or(""));
    field
}

/// True when `password` matches the shadow field `field`.
pub fn password_matches(field: &[u8], password: &[u8]) -> bool {
    let Some(salt_and_hex) = field.strip_prefix(HASH_PREFIX.as_bytes()) else { return false };
    // The salt has no '$', so the last '$' separates it from the digest.
    let Some(separator) = salt_and_hex.iter().rposition(|&b| b == b'$') else { return false };
    let (salt, expected_hex) = (&salt_and_hex[..separator], &salt_and_hex[separator + 1..]);
    if expected_hex.len() != 64 {
        return false;
    }
    let actual_hex = iterated_digest_hex(salt, password);
    // Constant time: the comparison does not stop at the first mismatch, so
    // the time taken does not tell how many leading digits were right.
    actual_hex.iter().zip(expected_hex).fold(0u8, |difference, (a, b)| difference | (a ^ b)) == 0
}
