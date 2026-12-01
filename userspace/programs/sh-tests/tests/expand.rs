// sh-tests/tests/expand.rs — unit tests for sh/expand.rs
//
// expand.rs uses `crate::ShellState`, `crate::vars`, and `crate::write_err`.
// All are provided here before including the source files.

extern crate alloc;

// vars.rs keeps non-UTF-8 bytes in the text form of the BSL.
#[path = "../../../../kernel/src/fs/name_bytes.rs"]
mod name_bytes;
#[allow(unused_imports)]
use name_bytes::{decode_name_bytes, encode_name_text};

// Same rule as sh's main.rs: only a non-interactive shell exits. Its exit
// (`exit_shell`) panics here so that a test can catch it with should_panic.
pub fn expansion_error(state: &mut ShellState) {
    if !state.is_interactive {
        panic!("exit_shell called in test context");
    }
    state.expansion_failed = true;
}

// Minimal ShellState matching the fields that expand.rs and vars.rs use.
pub struct ShellState {
    pub last_exit_status:    i32,
    pub shell_name:          String,
    pub shell_pid:           u32,
    pub last_background_pid: Option<i32>,
    pub positional_params:   Vec<String>,
    pub vars:                vars::VarStore,
    pub is_interactive:      bool,
    pub pipefail:            bool,
    pub option_nounset:      bool,
    pub expansion_failed:    bool,
    pub command_sub_fn:      fn(&str, &mut ShellState) -> String,
}

fn noop_command_sub(_cmd: &str, _state: &mut ShellState) -> String {
    String::new()
}

impl ShellState {
    fn new() -> Self {
        let mut s = ShellState {
            last_exit_status:    0,
            shell_name:          "sh".into(),
            shell_pid:           1,
            last_background_pid: None,
            positional_params:   Vec::new(),
            vars:                vars::VarStore::new(),
            is_interactive:      false,
            pipefail:            false,
            option_nounset:      false,
            expansion_failed:    false,
            command_sub_fn:      noop_command_sub,
        };
        s.vars.set("HOME", "/home/user").unwrap();
        s.vars.set("IFS", " \t\n").unwrap();
        s
    }
}

// Directory shim for pathname expansion: a fixed tree instead of the VFS.
pub fn list_directory(path: &str) -> Option<Vec<String>> {
    let path = if path == "/" { path } else { path.trim_end_matches('/') };
    let names: &[&str] = match path {
        "." => &["b.txt", "a.txt", "c.rs", ".hidden", "dir", "data1", "data2", "dataX"],
        "dir" => &["two.md", "one.txt", "sub"],
        "dir/sub" => &[],
        "/" => &["etc", "bin"],
        "/etc" => &["passwd", "hosts"],
        "/bin" => &["sh"],
        _ => return None,
    };
    Some(names.iter().map(|name| name.to_string()).collect())
}

// write_err shim: discard in tests (${var:?} error output goes nowhere)
pub fn write_err(_s: &str) {}

#[path = "../../sh/src/vars.rs"]
mod vars;
#[path = "../../sh/src/expand.rs"]
mod expand;

use expand::{expand_word, expand_word_nosplit};

// ---------------------------------------------------------------------------
// §2.6.1 Tilde expansion
// ---------------------------------------------------------------------------

#[test]
fn tilde_alone_expands_to_home() {
    let mut state = ShellState::new();
    let fields = expand_word("~", &mut state);
    assert_eq!(fields, vec!["/home/user"]);
}

#[test]
fn tilde_slash_path() {
    let mut state = ShellState::new();
    let fields = expand_word("~/docs", &mut state);
    assert_eq!(fields, vec!["/home/user/docs"]);
}

#[test]
fn no_tilde_unchanged() {
    let mut state = ShellState::new();
    let fields = expand_word("hello", &mut state);
    assert_eq!(fields, vec!["hello"]);
}

// ---------------------------------------------------------------------------
// §2.6.2 Parameter expansion — basic $VAR and ${VAR}
// ---------------------------------------------------------------------------

#[test]
fn expand_set_variable() {
    let mut state = ShellState::new();
    state.vars.set("GREETING", "hello").unwrap();
    assert_eq!(expand_word("$GREETING", &mut state), vec!["hello"]);
}

#[test]
fn expand_set_variable_braces() {
    let mut state = ShellState::new();
    state.vars.set("X", "42").unwrap();
    assert_eq!(expand_word("${X}", &mut state), vec!["42"]);
}

#[test]
fn expand_unset_variable_is_empty() {
    let mut state = ShellState::new();
    // IFS is " \t\n" — empty expansion produces no fields
    let fields = expand_word("$UNSET", &mut state);
    // An unset variable expands to empty string; field splitting produces nothing.
    assert!(fields.is_empty() || fields == vec!["".to_string()]);
}

// ---------------------------------------------------------------------------
// §2.6.2 Parameter expansion operators
// ---------------------------------------------------------------------------

#[test]
fn default_value_when_unset() {
    let mut state = ShellState::new();
    assert_eq!(expand_word_nosplit("${UNSET:-default}", &mut state), "default");
}

#[test]
fn default_value_not_used_when_set() {
    let mut state = ShellState::new();
    state.vars.set("VAR", "value").unwrap();
    assert_eq!(expand_word_nosplit("${VAR:-default}", &mut state), "value");
}

#[test]
fn assign_default_when_unset() {
    let mut state = ShellState::new();
    let result = expand_word_nosplit("${NEWVAR:=assigned}", &mut state);
    assert_eq!(result, "assigned");
    // Variable should now be set
    assert_eq!(state.vars.get("NEWVAR"), Some("assigned"));
}

#[test]
fn alternate_value_when_set() {
    let mut state = ShellState::new();
    state.vars.set("FLAG", "1").unwrap();
    assert_eq!(expand_word_nosplit("${FLAG:+yes}", &mut state), "yes");
}

#[test]
fn alternate_value_empty_when_unset() {
    let mut state = ShellState::new();
    assert_eq!(expand_word_nosplit("${UNSET:+yes}", &mut state), "");
}

#[test]
fn string_length_operator() {
    let mut state = ShellState::new();
    state.vars.set("STR", "hello").unwrap();
    assert_eq!(expand_word_nosplit("${#STR}", &mut state), "5");
}

#[test]
fn string_length_of_unset_is_zero() {
    let mut state = ShellState::new();
    assert_eq!(expand_word_nosplit("${#UNSET}", &mut state), "0");
}

// ---------------------------------------------------------------------------
// §2.5.2 Special parameters
// ---------------------------------------------------------------------------

#[test]
fn dollar_question_is_last_exit_status() {
    let mut state = ShellState::new();
    state.last_exit_status = 42;
    assert_eq!(expand_word_nosplit("$?", &mut state), "42");
}

#[test]
fn dollar_dollar_is_shell_pid() {
    let mut state = ShellState::new();
    state.shell_pid = 1234;
    assert_eq!(expand_word_nosplit("$$", &mut state), "1234");
}

#[test]
fn dollar_zero_is_shell_name() {
    let mut state = ShellState::new();
    state.shell_name = "mysh".into();
    assert_eq!(expand_word_nosplit("$0", &mut state), "mysh");
}

#[test]
fn dollar_hash_is_positional_param_count() {
    let mut state = ShellState::new();
    state.positional_params = vec!["a".into(), "b".into(), "c".into()];
    assert_eq!(expand_word_nosplit("$#", &mut state), "3");
}

#[test]
fn dollar_star_joins_positional_params() {
    let mut state = ShellState::new();
    state.positional_params = vec!["x".into(), "y".into()];
    assert_eq!(expand_word_nosplit("$*", &mut state), "x y");
}

// ---------------------------------------------------------------------------
// §2.5.1 Positional parameters $1, $2, ...
// ---------------------------------------------------------------------------

#[test]
fn braced_positional_params_with_operators() {
    let mut state = ShellState::new();
    state.positional_params = vec!["a".into(), "0.25s".into()];
    assert_eq!(expand_word_nosplit("${2}", &mut state), "0.25s");
    assert_eq!(expand_word_nosplit("${2%%.*}", &mut state), "0");
    assert_eq!(expand_word_nosplit("${1:-x}", &mut state), "a");
    assert_eq!(expand_word_nosplit("${3:-unset}", &mut state), "unset");
    assert_eq!(expand_word_nosplit("${#2}", &mut state), "5");
}

#[test]
fn positional_param_one() {
    let mut state = ShellState::new();
    state.positional_params = vec!["first".into(), "second".into()];
    assert_eq!(expand_word_nosplit("$1", &mut state), "first");
}

#[test]
fn positional_param_two() {
    let mut state = ShellState::new();
    state.positional_params = vec!["first".into(), "second".into()];
    assert_eq!(expand_word_nosplit("$2", &mut state), "second");
}

#[test]
fn positional_param_beyond_count_is_empty() {
    let mut state = ShellState::new();
    state.positional_params = vec!["only".into()];
    assert_eq!(expand_word_nosplit("$5", &mut state), "");
}

// ---------------------------------------------------------------------------
// §2.6.5 Field splitting
// ---------------------------------------------------------------------------

#[test]
fn field_split_on_space() {
    let mut state = ShellState::new();
    state.vars.set("MULTI", "a b c").unwrap();
    let fields = expand_word("$MULTI", &mut state);
    assert_eq!(fields, vec!["a", "b", "c"]);
}

#[test]
fn field_split_on_custom_ifs() {
    let mut state = ShellState::new();
    state.vars.set("IFS", ":").unwrap();
    state.vars.set("PATH_VAR", "a:b:c").unwrap();
    let fields = expand_word("$PATH_VAR", &mut state);
    assert_eq!(fields, vec!["a", "b", "c"]);
}

#[test]
fn no_field_split_in_double_quotes() {
    let mut state = ShellState::new();
    state.vars.set("MULTI", "a b c").unwrap();
    // The lexer strips the outer double quotes and marks the content as quoted.
    // After lexing "\"$MULTI\"" → word token `$MULTI` tagged as double-quoted.
    // For nosplit expand, there is no splitting regardless.
    assert_eq!(expand_word_nosplit("$MULTI", &mut state), "a b c");
}

// ---------------------------------------------------------------------------
// Word concatenation
// ---------------------------------------------------------------------------

#[test]
fn literal_concatenation() {
    let mut state = ShellState::new();
    assert_eq!(expand_word_nosplit("hello", &mut state), "hello");
}

#[test]
fn variable_in_the_middle_of_word() {
    let mut state = ShellState::new();
    state.vars.set("EXT", "txt").unwrap();
    assert_eq!(expand_word_nosplit("file.$EXT", &mut state), "file.txt");
}

// ---------------------------------------------------------------------------
// Quote markers (lexer.rs): \u{1} literal, \u{2} double-quote toggle, \u{3} escape
// ---------------------------------------------------------------------------

#[test]
fn double_quoted_text_is_one_field() {
    let mut state = ShellState::new();
    state.vars.set("MULTI", "a b c").unwrap();
    assert_eq!(expand_word("\u{2}x  y $MULTI\u{2}", &mut state), vec!["x  y a b c"]);
    assert_eq!(expand_word("$MULTI", &mut state), vec!["a", "b", "c"]);
}

#[test]
fn single_quoted_text_is_not_expanded() {
    let mut state = ShellState::new();
    assert_eq!(expand_word("\u{1}$HOME  x\u{1}", &mut state), vec!["$HOME  x"]);
    assert_eq!(expand_word("\u{3}$HOME", &mut state), vec!["$HOME"]);
}

#[test]
fn empty_quotes_produce_an_empty_field() {
    let mut state = ShellState::new();
    assert_eq!(expand_word("\u{2}\u{2}", &mut state), vec![""]);
    assert_eq!(expand_word("\u{1}\u{1}", &mut state), vec![""]);
}

#[test]
fn quoted_dollar_at_gives_one_field_per_parameter() {
    let mut state = ShellState::new();
    state.positional_params = vec!["a b".into(), "".into(), "c".into()];
    assert_eq!(expand_word("\u{2}$@\u{2}", &mut state), vec!["a b", "", "c"]);
    assert_eq!(expand_word("\u{2}<$@>\u{2}", &mut state), vec!["<a b", "", "c>"]);
    assert_eq!(expand_word_nosplit("\u{2}$@\u{2}", &mut state), "a b  c");
    assert_eq!(expand_word("\u{2}$*\u{2}", &mut state), vec!["a b  c"]);
    state.vars.set("IFS", "").unwrap();
    assert_eq!(expand_word("\u{2}$@\u{2}", &mut state), vec!["a b", "", "c"]);
    state.positional_params.clear();
    assert_eq!(expand_word("\u{2}$@\u{2}", &mut state), Vec::<String>::new());
}

#[test]
fn non_ascii_text_survives_expansion() {
    let mut state = ShellState::new();
    assert_eq!(expand_word("\u{e9}t\u{e9}", &mut state), vec!["\u{e9}t\u{e9}"]);
    assert_eq!(expand_word("\u{3}\u{e9}x", &mut state), vec!["\u{e9}x"]);
}

// ---------------------------------------------------------------------------
// §2.6.6 Pathname expansion
// ---------------------------------------------------------------------------

#[test]
fn glob_star_matches_sorted_and_skips_hidden() {
    let mut state = ShellState::new();
    assert_eq!(expand_word("*.txt", &mut state), vec!["a.txt", "b.txt"]);
    assert_eq!(expand_word("*", &mut state),
        vec!["a.txt", "b.txt", "c.rs", "data1", "data2", "dataX", "dir"]);
}

#[test]
fn glob_leading_dot_needs_explicit_dot() {
    let mut state = ShellState::new();
    assert_eq!(expand_word(".h*", &mut state), vec![".hidden"]);
}

#[test]
fn glob_question_mark_and_brackets() {
    let mut state = ShellState::new();
    assert_eq!(expand_word("?.txt", &mut state), vec!["a.txt", "b.txt"]);
    assert_eq!(expand_word("[ab].txt", &mut state), vec!["a.txt", "b.txt"]);
    assert_eq!(expand_word("[!a].txt", &mut state), vec!["b.txt"]);
    assert_eq!(expand_word("data[0-9]", &mut state), vec!["data1", "data2"]);
}

#[test]
fn glob_without_match_stays_literal() {
    let mut state = ShellState::new();
    assert_eq!(expand_word("*.zip", &mut state), vec!["*.zip"]);
    assert_eq!(expand_word("[", &mut state), vec!["["]);
    assert_eq!(expand_word("nodir/*", &mut state), vec!["nodir/*"]);
}

#[test]
fn glob_quoted_metacharacters_do_not_expand() {
    let mut state = ShellState::new();
    assert_eq!(expand_word("\u{1}*.txt\u{1}", &mut state), vec!["*.txt"]);
    assert_eq!(expand_word("\u{2}*\u{2}.txt", &mut state), vec!["*.txt"]);
    assert_eq!(expand_word("\u{3}*.txt", &mut state), vec!["*.txt"]);
    // A quoted part next to an unquoted pattern stays literal but the pattern expands.
    assert_eq!(expand_word("\u{1}a\u{1}*", &mut state), vec!["a.txt"]);
}

#[test]
fn glob_in_any_path_component() {
    let mut state = ShellState::new();
    assert_eq!(expand_word("dir/*.txt", &mut state), vec!["dir/one.txt"]);
    assert_eq!(expand_word("d*/o*", &mut state), vec!["dir/one.txt"]);
    assert_eq!(expand_word("*/one.txt", &mut state), vec!["dir/one.txt"]);
    assert_eq!(expand_word("/e*/h*", &mut state), vec!["/etc/hosts"]);
    assert_eq!(expand_word("/*", &mut state), vec!["/bin", "/etc"]);
    assert_eq!(expand_word("*/", &mut state), vec!["dir/"]);
    assert_eq!(expand_word("*/missing", &mut state), vec!["*/missing"]);
}

#[test]
fn glob_applies_to_unquoted_variable_but_not_quoted() {
    let mut state = ShellState::new();
    state.vars.set("PATTERN", "*.rs").unwrap();
    assert_eq!(expand_word("$PATTERN", &mut state), vec!["c.rs"]);
    assert_eq!(expand_word("\u{2}$PATTERN\u{2}", &mut state), vec!["*.rs"]);
}

#[test]
fn nosplit_expansion_does_not_glob() {
    let mut state = ShellState::new();
    assert_eq!(expand_word_nosplit("*.txt", &mut state), "*.txt");
}

#[test]
fn backslash_from_variable_is_kept() {
    let mut state = ShellState::new();
    state.vars.set("V", "a\\b").unwrap();
    assert_eq!(expand_word("$V", &mut state), vec!["a\\b"]);
}

// ---------------------------------------------------------------------------
// §2.6.4 Arithmetic
// ---------------------------------------------------------------------------

fn arithmetic(expression: &str, state: &mut ShellState) -> i64 {
    expand::arithmetic_evaluate(expression, state).unwrap()
}

#[test]
fn arithmetic_precedence_and_operators() {
    let mut state = ShellState::new();
    assert_eq!(arithmetic("1 + 2 * 3", &mut state), 7);
    assert_eq!(arithmetic("(1 + 2) * 3", &mut state), 9);
    assert_eq!(arithmetic("2 ** 3 ** 2", &mut state), 512);
    assert_eq!(arithmetic("7 / 2 + 7 % 2", &mut state), 4);
    assert_eq!(arithmetic("1 << 4 | 3", &mut state), 19);
    assert_eq!(arithmetic("6 & 3 ^ 1", &mut state), 3);
    assert_eq!(arithmetic("~0", &mut state), -1);
    assert_eq!(arithmetic("-3 + +5", &mut state), 2);
    assert_eq!(arithmetic("0x10 + 010", &mut state), 24);
}

#[test]
fn arithmetic_comparisons_logic_and_ternary() {
    let mut state = ShellState::new();
    assert_eq!(arithmetic("3 < 5", &mut state), 1);
    assert_eq!(arithmetic("3 >= 5", &mut state), 0);
    assert_eq!(arithmetic("3 == 3 && 2 != 2", &mut state), 0);
    assert_eq!(arithmetic("0 || 7", &mut state), 1);
    assert_eq!(arithmetic("!5", &mut state), 0);
    assert_eq!(arithmetic("1 ? 10 : 20", &mut state), 10);
    assert_eq!(arithmetic("0 ? 10 : 20", &mut state), 20);
}

#[test]
fn arithmetic_variables_and_assignment() {
    let mut state = ShellState::new();
    state.vars.set("count", "4").unwrap();
    assert_eq!(arithmetic("count + 1", &mut state), 5);
    assert_eq!(arithmetic("$count * 2", &mut state), 8);
    assert_eq!(arithmetic("unset_name + 1", &mut state), 1);
    assert_eq!(arithmetic("count += 3", &mut state), 7);
    assert_eq!(state.vars.get("count"), Some("7"));
    assert_eq!(arithmetic("count++", &mut state), 7);
    assert_eq!(arithmetic("--count", &mut state), 7);
    assert_eq!(arithmetic("total = count * 2", &mut state), 14);
    assert_eq!(state.vars.get("total"), Some("14"));
}

#[test]
fn arithmetic_short_circuit_has_no_side_effect() {
    let mut state = ShellState::new();
    state.vars.set("n", "1").unwrap();
    assert_eq!(arithmetic("0 && n++", &mut state), 0);
    assert_eq!(arithmetic("1 || (n = 9)", &mut state), 1);
    assert_eq!(arithmetic("1 ? 5 : n++", &mut state), 5);
    assert_eq!(arithmetic("0 && 1 / 0", &mut state), 0);
    assert_eq!(state.vars.get("n"), Some("1"));
}

#[test]
fn arithmetic_errors() {
    let mut state = ShellState::new();
    assert_eq!(expand::arithmetic_evaluate("1 / 0", &mut state), Err("division by zero"));
    assert!(expand::arithmetic_evaluate("1 +", &mut state).is_err());
    assert!(expand::arithmetic_evaluate("1 2", &mut state).is_err());
    assert_eq!(expand::arithmetic_evaluate("", &mut state), Ok(0));
}

#[test]
fn arithmetic_expansion_in_word() {
    let mut state = ShellState::new();
    state.vars.set("x", "5").unwrap();
    assert_eq!(expand_word("$((x * 2 + 1))", &mut state), vec!["11"]);
    assert_eq!(expand_word("$((x > 3))", &mut state), vec!["1"]);
}

fn echo_command_sub(command: &str, _state: &mut ShellState) -> String {
    format!("<{}>", command)
}

#[test]
fn text_after_a_substitution_stays_in_the_word() {
    let mut state = ShellState::new();
    state.command_sub_fn = echo_command_sub;
    assert_eq!(expand_word("a$(echo (x) y)b", &mut state), vec!["a<echo", "(x)", "y>b"]);
    assert_eq!(expand_word("\u{2}[$(cat file)]\u{2}", &mut state), vec!["[<cat file>]"]);
    assert_eq!(expand_word("$((1 + 2))x$(((2)*3))", &mut state), vec!["3x6"]);
}

#[test]
fn heredoc_body_word_expands_or_stays_literal() {
    let mut state = ShellState::new();
    state.vars.set("NAME", "world").unwrap();
    assert_eq!(expand_word_nosplit("\u{2}hello $NAME  $((2*3)) \u{3}$NAME \"q\" *\n\u{2}", &mut state),
        "hello world  6 $NAME \"q\" *\n");
    assert_eq!(expand_word_nosplit("\u{1}hello $NAME\n\u{1}", &mut state), "hello $NAME\n");
}

#[test]
fn interactive_expansion_error_fails_the_command_but_keeps_the_shell() {
    let mut state = ShellState::new();
    state.is_interactive = true;
    expand_word("${NOPE:?missing}", &mut state);
    assert!(core::mem::take(&mut state.expansion_failed));
    expand_word("$((1 / 0))", &mut state);
    assert!(state.expansion_failed);
}

#[test]
#[should_panic(expected = "exit_shell")]
fn non_interactive_division_by_zero_exits() {
    let mut state = ShellState::new();
    expand_word("$((1 / 0))", &mut state);
}

#[test]
fn pattern_with_a_space_inside_braces() {
    // The lexer keeps `${r% *}` as one word (lexer.rs tests); the pattern is ` *`.
    let mut state = ShellState::new();
    state.vars.set("r", "37 99").unwrap();
    assert_eq!(expand_word("${r% *}", &mut state), vec!["37"]);
    assert_eq!(expand_word("${r#* }", &mut state), vec!["99"]);
    assert_eq!(expand_word("${NOPE:-a b}", &mut state), vec!["a", "b"]);
}

#[test]
fn braced_values_split_and_words_expand() {
    let mut state = ShellState::new();
    state.vars.set("r", "37 99").unwrap();
    // §2.6.5: an unquoted ${x} is field-split like $x; quoted it is not.
    assert_eq!(expand_word("${r}", &mut state), vec!["37", "99"]);
    assert_eq!(expand_word("\u{2}${r}\u{2}", &mut state), vec!["37 99"]);
    assert_eq!(expand_word("${NOPE}", &mut state), Vec::<String>::new());
    // §2.6.2: the word is expanded, and keeps its own quoting.
    assert_eq!(expand_word("${NOPE:-$r}", &mut state), vec!["37", "99"]);
    assert_eq!(expand_word("${NOPE:-\u{2}x  y\u{2}}", &mut state), vec!["x  y"]);
    assert_eq!(expand_word("${NOPE:-\u{1}}\u{1}}", &mut state), vec!["}"]);
    assert_eq!(expand_word("${r:+<$r>}", &mut state), vec!["<37", "99>"]);
    // A quoted pattern character matches itself.
    state.vars.set("s", "a*b").unwrap();
    assert_eq!(expand_word("${s#\u{1}a*\u{1}}", &mut state), vec!["b"]);
    assert_eq!(expand_word("${s#a*}", &mut state), vec!["*b"]);
    assert_eq!(expand_word("${s##a*}", &mut state), Vec::<String>::new());
    assert_eq!(expand_word("${r%\u{2} 99\u{2}}", &mut state), vec!["37"]);
    // := assigns the expanded word.
    assert_eq!(expand_word("${new:=$r}", &mut state), vec!["37", "99"]);
    assert_eq!(state.vars.get("new"), Some("37 99"));
}

#[test]
fn nounset_is_an_expansion_error() {
    let mut state = ShellState::new();
    state.is_interactive = true;
    state.option_nounset = true;
    expand_word("$NOPE", &mut state);
    assert!(core::mem::take(&mut state.expansion_failed));
    expand_word("${NOPE}", &mut state);
    assert!(core::mem::take(&mut state.expansion_failed));
    state.vars.set("SET", "").unwrap();
    expand_word("$SET ${SET}", &mut state);
    assert!(!state.expansion_failed);
}
