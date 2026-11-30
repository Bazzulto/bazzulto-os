// Unit tests for coreutils/src/regex.rs.

extern crate alloc;

#[path = "../../coreutils/src/regex.rs"]
mod regex;

use regex::{Options, Regex};

fn basic(pattern: &str, text: &str) -> Option<(usize, usize)> {
    Regex::compile(pattern.as_bytes(), false).unwrap().find_at(text.as_bytes(), 0).map(|captures| captures[0].unwrap())
}

fn extended(pattern: &str, text: &str) -> Option<(usize, usize)> {
    let options = Options { extended: true, ..Options::default() };
    Regex::compile_with(&[pattern.as_bytes()], options).unwrap().find_at(text.as_bytes(), 0).map(|captures| captures[0].unwrap())
}

#[test]
fn basic_literals_and_anchors() {
    assert_eq!(basic("b", "abc"), Some((1, 2)));
    assert_eq!(basic("^a", "ba"), None);
    assert_eq!(basic("c$", "abc"), Some((2, 3)));
    assert_eq!(basic("a^b$c", "xa^b$c"), Some((1, 6)));
    assert_eq!(basic("", "abc"), Some((0, 0)));
    assert_eq!(basic("^*", "*x"), Some((0, 1)));
    assert_eq!(basic("*a", "x*a"), Some((1, 3)));
}

#[test]
fn basic_repetition_is_greedy() {
    assert_eq!(basic("a*", "aaab"), Some((0, 3)));
    assert_eq!(basic("ba*", "xbaa"), Some((1, 4)));
    assert_eq!(basic("a\\{2,3\\}", "aaaa"), Some((0, 3)));
    assert_eq!(basic("a\\{2\\}", "a"), None);
    assert_eq!(basic("a\\{2,\\}b", "aaaab"), Some((0, 5)));
    assert_eq!(basic("x.*y", "x1y2y3"), Some((0, 5)));
    assert_eq!(basic("a\\+", "baa"), Some((1, 3)));
    assert_eq!(basic("ab\\?c", "ac"), Some((0, 2)));
}

#[test]
fn basic_operators_are_literal_in_basic_syntax() {
    assert_eq!(basic("a+", "aa+"), Some((1, 3)));
    assert_eq!(basic("(a)", "(a)"), Some((0, 3)));
    assert_eq!(basic("a|b", "a|b"), Some((0, 3)));
    assert_eq!(basic("a\\|b", "xb"), Some((1, 2)));
}

#[test]
fn bracket_expressions() {
    assert_eq!(basic("[0-9][0-9]*", "ab123c"), Some((2, 5)));
    assert_eq!(basic("[^a-c]", "abcd"), Some((3, 4)));
    assert_eq!(basic("[]x]", "a]"), Some((1, 2)));
    assert_eq!(basic("[[:upper:]][[:digit:]]", "aB7"), Some((1, 3)));
    assert!(Regex::compile(b"[a", false).is_err());
    assert!(Regex::compile(b"[[:nope:]]", false).is_err());
}

#[test]
fn groups_and_back_references() {
    let regex = Regex::compile(b"\\(a*\\)b\\1", false).unwrap();
    let captures = regex.find_at(b"xaabaa", 0).unwrap();
    assert_eq!(captures[0], Some((1, 6)));
    assert_eq!(captures[1], Some((1, 3)));
    assert_eq!(basic("\\(ab\\)*c", "ababc"), Some((0, 5)));
    assert_eq!(basic("\\(.\\)\\1", "abccd"), Some((2, 4)));
    assert!(Regex::compile(b"\\(a", false).is_err());
    assert!(Regex::compile(b"a\\)", false).is_err());
    assert!(Regex::compile(b"\\1", false).is_err());
}

#[test]
fn extended_syntax() {
    assert_eq!(extended("a+", "baa"), Some((1, 3)));
    assert_eq!(extended("colou?r", "color"), Some((0, 5)));
    assert_eq!(extended("cat|dog", "hotdog"), Some((3, 6)));
    assert_eq!(extended("(ab){2}", "abababx"), Some((0, 4)));
    assert_eq!(extended("x(a|bc)+y", "xabcay"), Some((0, 6)));
    assert_eq!(extended("^(a|b)*$", "abba"), Some((0, 4)));
    assert_eq!(extended("^(a|b)*$", "abca"), None);
    assert_eq!(extended("a{", "a{"), Some((0, 2)));
    assert_eq!(extended("\\(", "x("), Some((1, 2)));
    assert_eq!(extended("a)", "a)"), Some((0, 2)));
    assert!(Regex::compile_with(&[b"(a"], Options { extended: true, ..Options::default() }).is_err());
}

#[test]
fn options() {
    let find = |patterns: &[&str], options: Options, text: &str| {
        let patterns: Vec<&[u8]> = patterns.iter().map(|pattern| pattern.as_bytes()).collect();
        Regex::compile_with(&patterns, options).unwrap().find_at(text.as_bytes(), 0).map(|captures| captures[0].unwrap())
    };
    let fixed = Options { fixed: true, ..Options::default() };
    assert_eq!(find(&["a.*"], fixed, "xa.*"), Some((1, 4)));
    assert_eq!(find(&["a.*"], fixed, "abc"), None);
    let word = Options { whole_word: true, ..Options::default() };
    assert_eq!(find(&["foo"], word, "foobar foo"), Some((7, 10)));
    assert_eq!(find(&["foo"], word, "foo_"), None);
    let line = Options { whole_line: true, ..Options::default() };
    assert_eq!(find(&["ab"], line, "abc"), None);
    assert_eq!(find(&["ab", "abc"], line, "abc"), Some((0, 3)));
    let case = Options { ignore_case: true, ..Options::default() };
    assert_eq!(find(&["[a-c]X"], case, "zBx"), Some((1, 3)));
    assert_eq!(find(&["[^a]"], case, "Ab"), Some((1, 2)));
}

#[test]
fn find_at_honours_the_start() {
    let regex = Regex::compile(b"a", false).unwrap();
    assert_eq!(regex.find_at(b"aba", 1).unwrap()[0], Some((2, 3)));
    assert!(regex.find_at(b"ab", 1).is_none());
    assert_eq!(Regex::compile(b"^a", false).unwrap().find_at(b"aa", 1), None);
}

#[test]
fn empty_loops_terminate() {
    assert_eq!(basic("\\(a*\\)*b", "aab"), Some((0, 3)));
    assert_eq!(extended("(a|)*b", "xb"), Some((1, 2)));
    // A back-reference disables memoization: the progress check must stop the loop.
    assert_eq!(basic("\\(\\)\\(\\1\\)*x", "x"), Some((0, 1)));
}

#[test]
fn long_lines_do_not_recurse() {
    let line = "x".repeat(100_000);
    let regex = Regex::compile(b"\\(x\\)*", false).unwrap();
    assert_eq!(regex.find_at(line.as_bytes(), 0).unwrap()[0], Some((0, 100_000)));
    let regex = Regex::compile(b"\\(x\\)*\\1y", false).unwrap();
    assert!(regex.find_at(&line.as_bytes()[..2000], 0).is_none());
    assert_eq!(extended("(x|y)*$", &line), Some((0, 100_000)));
}

#[test]
fn interval_limits() {
    assert!(Regex::compile(b"a\\{256\\}", false).is_err());
    assert!(Regex::compile(b"a\\{3,2\\}", false).is_err());
    assert!(Regex::compile(b"\\{1\\}", false).is_err());
}
