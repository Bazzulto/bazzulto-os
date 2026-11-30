// coreutils-tests/tests/find_glob.rs — unit tests for find -name matching

#[path = "../../coreutils/src/find_glob.rs"]
mod find_glob;

fn matches(pattern: &str, name: &str) -> bool {
    find_glob::glob_match(pattern.as_bytes(), name.as_bytes())
}

#[test]
fn literals_and_wildcards() {
    assert!(matches("abc", "abc"));
    assert!(!matches("abc", "abcd"));
    assert!(matches("*", ""));
    assert!(matches("*.rs", "main.rs"));
    assert!(!matches("*.rs", "main.rsx"));
    assert!(matches("a*b*c", "aXXbYYc"));
    assert!(!matches("a*b*c", "aXXbYY"));
    assert!(matches("?.c", "x.c"));
    assert!(!matches("?.c", ".c"));
    assert!(matches("**x", "x"));
}

#[test]
fn bracket_expressions() {
    assert!(matches("[abc]x", "bx"));
    assert!(!matches("[abc]x", "dx"));
    assert!(matches("[!abc]x", "dx"));
    assert!(!matches("[!abc]x", "ax"));
    assert!(matches("f[0-9]", "f7"));
    assert!(!matches("f[0-9]", "fa"));
    assert!(matches("[]]", "]"));
    assert!(matches("[a-]", "-"));
}

#[test]
fn unclosed_bracket_is_literal() {
    assert!(matches("[ab", "[ab"));
    assert!(!matches("[ab", "a"));
}

#[test]
fn backslash_escapes() {
    assert!(matches("\\*", "*"));
    assert!(!matches("\\*", "x"));
    assert!(matches("a\\?", "a?"));
}
