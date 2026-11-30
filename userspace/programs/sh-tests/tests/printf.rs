// sh-tests/tests/printf.rs — unit tests for sh/printf.rs

extern crate alloc;

// vars.rs keeps non-UTF-8 bytes in the text form of the BSL.
#[path = "../../../../kernel/src/fs/name_bytes.rs"]
mod name_bytes;
#[allow(unused_imports)]
use name_bytes::{decode_name_bytes, encode_name_text};

// Minimal ShellState for vars::expand_special (vars.rs is included for parse_integer).
pub struct ShellState {
    pub last_exit_status:    i32,
    pub shell_name:          String,
    pub shell_pid:           u32,
    pub last_background_pid: Option<i32>,
    pub positional_params:   Vec<String>,
}

#[path = "../../sh/src/vars.rs"]
#[allow(dead_code)]
mod vars;
#[path = "../../sh/src/printf.rs"]
mod printf;

fn run(format: &str, arguments: &[&str]) -> String {
    let arguments: Vec<String> = arguments.iter().map(|argument| argument.to_string()).collect();
    let (output, failed) = printf::format_output(format, &arguments);
    assert!(!failed, "unexpected conversion error for {:?}", format);
    String::from_utf8(output).unwrap()
}

#[test]
fn plain_text_and_escapes() {
    assert_eq!(run("hello\\n", &[]), "hello\n");
    assert_eq!(run("a\\tb\\\\c\\r", &[]), "a\tb\\c\r");
    assert_eq!(run("\\0101\\102", &[]), "AB");
    assert_eq!(run("100%%", &[]), "100%");
}

#[test]
fn strings_and_characters() {
    assert_eq!(run("%s-%s", &["a", "b"]), "a-b");
    assert_eq!(run("[%5s][%-5s]", &["ab", "cd"]), "[   ab][cd   ]");
    assert_eq!(run("%.2s", &["abcdef"]), "ab");
    assert_eq!(run("%c%c", &["xyz", "w"]), "xw");
    assert_eq!(run("%s|%s", &["only"]), "only|");
}

#[test]
fn integers() {
    assert_eq!(run("%d %i", &["42", "-7"]), "42 -7");
    assert_eq!(run("%5d|%-5d|%05d", &["42", "42", "-42"]), "   42|42   |-0042");
    assert_eq!(run("%+d % d", &["5", "5"]), "+5  5");
    assert_eq!(run("%u %o %x %X", &["10", "8", "255", "255"]), "10 10 ff FF");
    assert_eq!(run("%#x %#o", &["255", "8"]), "0xff 010");
    assert_eq!(run("%.3d", &["7"]), "007");
    assert_eq!(run("%d", &["0x1f"]), "31");
    assert_eq!(run("%d", &["'A"]), "65");
    assert_eq!(run("%*d|%-*d|", &["4", "7", "3", "9"]), "   7|9  |");
}

#[test]
fn floating_point() {
    assert_eq!(run("%f", &["3.14159"]), "3.141590");
    assert_eq!(run("%.2f", &["2.5"]), "2.50");
    assert_eq!(run("%8.3f|", &["-1.5"]), "  -1.500|");
    assert_eq!(run("%e", &["1234.5"]), "1.234500e+03");
    assert_eq!(run("%.1E", &["0.00012"]), "1.2E-04");
    assert_eq!(run("%g %g %g", &["100000", "1000000", "0.0001"]), "100000 1e+06 0.0001");
    assert_eq!(run("%g", &["3.50"]), "3.5");
}

#[test]
fn format_is_reused_for_remaining_arguments() {
    assert_eq!(run("%s\\n", &["a", "b", "c"]), "a\nb\nc\n");
    assert_eq!(run("%s=%d;", &["x", "1", "y"]), "x=1;y=0;");
}

#[test]
fn invalid_number_is_reported() {
    let (output, failed) = printf::format_output("%d", &["abc".to_string()]);
    assert_eq!(output, b"0");
    assert!(failed);
}
