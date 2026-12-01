// sh-tests/tests/parser.rs — unit tests for sh/parser.rs
//
// parser.rs uses `crate::lexer` and `crate::vars`. Both are included here
// so that `crate::lexer` and `crate::vars` resolve correctly when parser.rs
// is compiled as part of this test binary.

extern crate alloc;

// vars.rs keeps non-UTF-8 bytes in the text form of the BSL.
#[path = "../../../../kernel/src/fs/name_bytes.rs"]
mod name_bytes;
#[allow(unused_imports)]
use name_bytes::{decode_name_bytes, encode_name_text};

// Minimal ShellState for vars::expand_special (used transitively by vars.rs).
pub struct ShellState {
    pub last_exit_status:    i32,
    pub shell_name:          String,
    pub shell_pid:           u32,
    pub last_background_pid: Option<i32>,
    pub positional_params:   Vec<String>,
}

#[path = "../../sh/src/lexer.rs"]
mod lexer;
#[path = "../../sh/src/vars.rs"]
mod vars;
#[path = "../../sh/src/parser.rs"]
mod parser;

use lexer::tokenize;
use parser::{
    parse_compound_list, CompoundList, AndOrItem, Pipeline, SimpleCommand,
    Redirect, Separator, ParseError,
    TAG_SUBSHELL, TAG_GROUP, TAG_FOR,
    TAG_IF, TAG_THEN, TAG_ELIF, TAG_ELSE, TAG_FI,
    TAG_WHILE, TAG_UNTIL, TAG_BODY,
    TAG_CASE, TAG_CASE_ITEM, TAG_ESAC,
    TAG_FUNCDEF,
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn parse(input: &str) -> CompoundList {
    let tokens = tokenize(input).expect("tokenize failed");
    parse_compound_list(&tokens).expect("parse failed")
}

fn parse_err(input: &str) -> ParseError {
    let tokens = tokenize(input).expect("tokenize failed");
    parse_compound_list(&tokens).unwrap_err()
}

fn single_pipeline(list: &CompoundList) -> &Pipeline {
    assert_eq!(list.len(), 1, "expected exactly one list item");
    &list[0].pipeline
}

fn single_command(list: &CompoundList) -> &SimpleCommand {
    let pipeline = single_pipeline(list);
    assert_eq!(pipeline.commands.len(), 1, "expected single-command pipeline");
    &pipeline.commands[0]
}

// ---------------------------------------------------------------------------
// §2.9.1 Simple commands
// ---------------------------------------------------------------------------

#[test]
fn simple_command_words() {
    let list = parse("echo hello world");
    let cmd = single_command(&list);
    assert_eq!(cmd.words, vec!["echo", "hello", "world"]);
    assert!(cmd.assignments.is_empty());
    assert!(cmd.redirects.is_empty());
}

#[test]
fn assignment_only() {
    let list = parse("FOO=bar");
    let cmd = single_command(&list);
    assert_eq!(cmd.assignments, vec!["FOO=bar"]);
    assert!(cmd.words.is_empty());
}

#[test]
fn assignment_before_command() {
    let list = parse("FOO=bar echo hello");
    let cmd = single_command(&list);
    assert_eq!(cmd.assignments, vec!["FOO=bar"]);
    assert_eq!(cmd.words, vec!["echo", "hello"]);
}

#[test]
fn redirect_stdin() {
    let list = parse("cat < file.txt");
    let cmd = single_command(&list);
    assert_eq!(cmd.words, vec!["cat"]);
    assert!(matches!(cmd.redirects[0], Redirect::StdinFrom(None, ref f) if f == "file.txt"));
}

#[test]
fn redirect_stdout() {
    let list = parse("echo hi > out.txt");
    let cmd = single_command(&list);
    assert!(matches!(cmd.redirects[0], Redirect::StdoutTo(None, ref f) if f == "out.txt"));
}

#[test]
fn redirect_append() {
    let list = parse("echo hi >> out.txt");
    let cmd = single_command(&list);
    assert!(matches!(cmd.redirects[0], Redirect::StdoutAppend(None, ref f) if f == "out.txt"));
}

#[test]
fn explicit_fd_redirect() {
    let list = parse("cmd 2> err.txt");
    let cmd = single_command(&list);
    assert!(matches!(cmd.redirects[0], Redirect::StdoutTo(Some(2), _)));
}

// ---------------------------------------------------------------------------
// §2.9.2 Pipelines
// ---------------------------------------------------------------------------

#[test]
fn two_stage_pipeline() {
    let tokens = tokenize("cat file | wc -l").unwrap();
    let list = parse_compound_list(&tokens).unwrap();
    let pipeline = single_pipeline(&list);
    assert_eq!(pipeline.commands.len(), 2);
    assert_eq!(pipeline.commands[0].words[0], "cat");
    assert_eq!(pipeline.commands[1].words[0], "wc");
}

#[test]
fn pipeline_negate() {
    let tokens = tokenize("! false").unwrap();
    let list = parse_compound_list(&tokens).unwrap();
    let pipeline = single_pipeline(&list);
    assert!(pipeline.negate);
}

#[test]
fn pipeline_no_negate_by_default() {
    let list = parse("true");
    assert!(!single_pipeline(&list).negate);
}

// ---------------------------------------------------------------------------
// §2.9.3 Lists — &&, ||, ;, &
// ---------------------------------------------------------------------------

#[test]
fn and_and_list() {
    let tokens = tokenize("a && b").unwrap();
    let list = parse_compound_list(&tokens).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].separator, Separator::And);
    assert_eq!(list[0].pipeline.commands[0].words[0], "a");
    assert_eq!(list[1].pipeline.commands[0].words[0], "b");
}

#[test]
fn or_or_list() {
    let tokens = tokenize("a || b").unwrap();
    let list = parse_compound_list(&tokens).unwrap();
    assert_eq!(list[0].separator, Separator::Or);
}

#[test]
fn semicolon_separates_statements() {
    let tokens = tokenize("a ; b").unwrap();
    let list = parse_compound_list(&tokens).unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].pipeline.commands[0].words[0], "a");
    assert_eq!(list[1].pipeline.commands[0].words[0], "b");
}

#[test]
fn amp_separator_marks_background() {
    let tokens = tokenize("sleep 1 &").unwrap();
    let list = parse_compound_list(&tokens).unwrap();
    assert_eq!(list[0].separator, Separator::Amp);
}

// ---------------------------------------------------------------------------
// §2.9.4.1 Subshell ( )
// ---------------------------------------------------------------------------

#[test]
fn subshell_tag() {
    let list = parse("(echo hi)");
    let cmd = single_command(&list);
    assert_eq!(cmd.words[0], TAG_SUBSHELL);
}

#[test]
fn unclosed_subshell_needs_more() {
    let err = parse_err("(echo hi");
    assert_eq!(err, ParseError::NeedMore);
}

// ---------------------------------------------------------------------------
// §2.9.4.1 Group { }
// ---------------------------------------------------------------------------

#[test]
fn group_tag() {
    let list = parse("{ echo hi; }");
    let cmd = single_command(&list);
    assert_eq!(cmd.words[0], TAG_GROUP);
}

#[test]
fn unclosed_group_needs_more() {
    let err = parse_err("{ echo hi");
    assert_eq!(err, ParseError::NeedMore);
}

// ---------------------------------------------------------------------------
// §2.9.4.2 For loop
// ---------------------------------------------------------------------------

#[test]
fn for_loop_tag() {
    let list = parse("for x in a b c; do echo $x; done");
    let cmd = single_command(&list);
    assert_eq!(cmd.words[0], TAG_FOR);
}

#[test]
fn for_loop_variable_name() {
    let list = parse("for myvar in 1 2; do :; done");
    let cmd = single_command(&list);
    assert_eq!(cmd.words[1], "myvar");
}

#[test]
fn for_loop_word_list() {
    let list = parse("for x in a b c; do :; done");
    let cmd = single_command(&list);
    // words[2] = "some:3", words[3..5] = "a" "b" "c"
    assert!(cmd.words[2].starts_with("some:3"));
    assert_eq!(cmd.words[3], "a");
    assert_eq!(cmd.words[4], "b");
    assert_eq!(cmd.words[5], "c");
}

#[test]
fn for_loop_no_in_clause() {
    let list = parse("for x; do :; done");
    let cmd = single_command(&list);
    assert_eq!(cmd.words[2], "none");
}

#[test]
fn unclosed_for_loop_needs_more() {
    let err = parse_err("for x in a b; do echo $x");
    assert_eq!(err, ParseError::NeedMore);
}

// ---------------------------------------------------------------------------
// ParseError::NeedMore propagation
// ---------------------------------------------------------------------------

#[test]
fn need_more_for_unclosed_subshell() {
    let tokens = tokenize("(").unwrap();
    let err = parse_compound_list(&tokens).unwrap_err();
    assert_eq!(err, ParseError::NeedMore);
}

#[test]
fn need_more_for_unclosed_group() {
    let tokens = tokenize("{").unwrap();
    let err = parse_compound_list(&tokens).unwrap_err();
    assert_eq!(err, ParseError::NeedMore);
}

// ---------------------------------------------------------------------------
// Multi-token accumulation simulating REPL continuation
// ---------------------------------------------------------------------------

#[test]
fn multi_line_for_loop() {
    // Simulate two lines being accumulated into one token buffer.
    use lexer::Token;
    let line1 = tokenize("for x in a b").unwrap();
    let line2 = tokenize("do echo $x; done").unwrap();

    let mut all_tokens = line1;
    all_tokens.push(Token::Newline);
    all_tokens.extend(line2);
    all_tokens.push(Token::Newline);

    let list = parse_compound_list(&all_tokens).expect("multi-line for loop parse failed");
    let cmd = single_command(&list);
    assert_eq!(cmd.words[0], TAG_FOR);
}

// ---------------------------------------------------------------------------
// §2.9.4.4 if / elif / else / fi
// ---------------------------------------------------------------------------

#[test]
fn if_tag() {
    let list = parse("if true; then echo yes; fi");
    let cmd = single_command(&list);
    assert_eq!(cmd.words[0], TAG_IF);
}

#[test]
fn if_contains_then_tag() {
    let list = parse("if true; then echo yes; fi");
    let cmd = single_command(&list);
    // Serialized form: TAG_IF <cond_list> TAG_THEN <then_list> TAG_FI
    assert!(cmd.words.contains(&TAG_THEN.to_string()),
        "expected TAG_THEN in if words, got: {:?}", cmd.words);
}

#[test]
fn if_contains_fi_tag() {
    let list = parse("if true; then echo yes; fi");
    let cmd = single_command(&list);
    assert!(cmd.words.contains(&TAG_FI.to_string()),
        "expected TAG_FI in if words, got: {:?}", cmd.words);
}

#[test]
fn if_else() {
    let list = parse("if false; then echo no; else echo yes; fi");
    let cmd = single_command(&list);
    assert!(cmd.words.contains(&TAG_ELSE.to_string()),
        "expected TAG_ELSE in if/else words, got: {:?}", cmd.words);
    assert!(cmd.words.contains(&TAG_FI.to_string()));
}

#[test]
fn if_elif() {
    let list = parse("if false; then echo a; elif true; then echo b; fi");
    let cmd = single_command(&list);
    assert!(cmd.words.contains(&TAG_ELIF.to_string()),
        "expected TAG_ELIF in words, got: {:?}", cmd.words);
}

#[test]
fn if_elif_else() {
    let list = parse("if false; then echo a; elif false; then echo b; else echo c; fi");
    let cmd = single_command(&list);
    let words = &cmd.words;
    assert!(words.contains(&TAG_ELIF.to_string()));
    assert!(words.contains(&TAG_ELSE.to_string()));
    assert!(words.contains(&TAG_FI.to_string()));
}

#[test]
fn unclosed_if_needs_more() {
    let err = parse_err("if true; then echo yes");
    assert_eq!(err, ParseError::NeedMore);
}

#[test]
fn if_without_then_needs_more() {
    let err = parse_err("if true");
    assert_eq!(err, ParseError::NeedMore);
}

#[test]
fn multi_line_if() {
    use lexer::Token;
    let line1 = tokenize("if true").unwrap();
    let line2 = tokenize("then echo yes").unwrap();
    let line3 = tokenize("fi").unwrap();
    let mut all = line1;
    all.push(Token::Newline);
    all.extend(line2);
    all.push(Token::Newline);
    all.extend(line3);
    all.push(Token::Newline);
    let list = parse_compound_list(&all).expect("multi-line if parse failed");
    let cmd = single_command(&list);
    assert_eq!(cmd.words[0], TAG_IF);
}

// ---------------------------------------------------------------------------
// §2.9.4.5/.6 while / until
// ---------------------------------------------------------------------------

#[test]
fn while_tag() {
    let list = parse("while true; do echo loop; done");
    let cmd = single_command(&list);
    assert_eq!(cmd.words[0], TAG_WHILE);
}

#[test]
fn until_tag() {
    let list = parse("until false; do echo loop; done");
    let cmd = single_command(&list);
    assert_eq!(cmd.words[0], TAG_UNTIL);
}

#[test]
fn while_contains_body_tag() {
    let list = parse("while true; do echo loop; done");
    let cmd = single_command(&list);
    assert!(cmd.words.contains(&TAG_BODY.to_string()),
        "expected TAG_BODY in while words, got: {:?}", cmd.words);
}

#[test]
fn unclosed_while_needs_more() {
    let err = parse_err("while true; do echo loop");
    assert_eq!(err, ParseError::NeedMore);
}

#[test]
fn unclosed_until_needs_more() {
    let err = parse_err("until false; do echo loop");
    assert_eq!(err, ParseError::NeedMore);
}

#[test]
fn multi_line_while() {
    use lexer::Token;
    let line1 = tokenize("while true").unwrap();
    let line2 = tokenize("do echo loop").unwrap();
    let line3 = tokenize("done").unwrap();
    let mut all = line1;
    all.push(Token::Newline);
    all.extend(line2);
    all.push(Token::Newline);
    all.extend(line3);
    all.push(Token::Newline);
    let list = parse_compound_list(&all).expect("multi-line while parse failed");
    let cmd = single_command(&list);
    assert_eq!(cmd.words[0], TAG_WHILE);
}

// ---------------------------------------------------------------------------
// §2.9.4.3 case...esac
// ---------------------------------------------------------------------------

#[test]
fn case_tag() {
    let list = parse("case foo in bar) echo no;; foo) echo yes;; esac");
    let cmd = single_command(&list);
    assert_eq!(cmd.words[0], TAG_CASE);
}

#[test]
fn case_subject_word() {
    let list = parse("case myvar in x) :;; esac");
    let cmd = single_command(&list);
    // words[1] is the subject word
    assert_eq!(cmd.words[1], "myvar");
}

#[test]
fn case_contains_esac_tag() {
    let list = parse("case x in a) echo a;; esac");
    let cmd = single_command(&list);
    assert!(cmd.words.contains(&TAG_ESAC.to_string()),
        "expected TAG_ESAC in case words, got: {:?}", cmd.words);
}

#[test]
fn case_contains_case_item_tag() {
    let list = parse("case x in a) echo a;; esac");
    let cmd = single_command(&list);
    assert!(cmd.words.contains(&TAG_CASE_ITEM.to_string()),
        "expected TAG_CASE_ITEM in case words, got: {:?}", cmd.words);
}

#[test]
fn case_multiple_patterns() {
    let list = parse("case x in a|b) echo ab;; esac");
    let cmd = single_command(&list);
    // TAG_CASE_ITEM then N=2 then "a" "b"
    let case_item_pos = cmd.words.iter().position(|w| w == TAG_CASE_ITEM)
        .expect("TAG_CASE_ITEM not found");
    let n: usize = cmd.words[case_item_pos + 1].parse().expect("pattern count should be integer");
    assert_eq!(n, 2, "expected 2 patterns for 'a|b'");
    assert_eq!(cmd.words[case_item_pos + 2], "a");
    assert_eq!(cmd.words[case_item_pos + 3], "b");
}

#[test]
fn case_empty_body_esac() {
    // A case with no patterns (empty body) must parse to TAG_CASE + subject + TAG_ESAC
    let list = parse("case x in esac");
    let cmd = single_command(&list);
    assert_eq!(cmd.words[0], TAG_CASE);
    assert_eq!(cmd.words[1], "x");
    assert!(cmd.words.contains(&TAG_ESAC.to_string()));
}

#[test]
fn unclosed_case_needs_more() {
    let err = parse_err("case x in a) echo a");
    assert_eq!(err, ParseError::NeedMore);
}

// ---------------------------------------------------------------------------
// §2.9.5 Function definitions
// ---------------------------------------------------------------------------

#[test]
fn funcdef_tag() {
    let list = parse("f() { echo hello; }");
    let cmd = single_command(&list);
    assert_eq!(cmd.words[0], TAG_FUNCDEF);
}

#[test]
fn funcdef_name() {
    let list = parse("my_func() { echo hello; }");
    let cmd = single_command(&list);
    assert_eq!(cmd.words[1], "my_func");
}

#[test]
fn funcdef_body_is_group() {
    // The body (TAG_GROUP + serialized content) starts at words[2].
    let list = parse("f() { echo hello; }");
    let cmd = single_command(&list);
    assert!(cmd.words.len() >= 3, "expected body words after name");
    assert_eq!(cmd.words[2], TAG_GROUP);
}

#[test]
fn funcdef_body_is_subshell() {
    // A subshell ( ) is also a valid function body per POSIX.
    let list = parse("f() (echo hello)");
    let cmd = single_command(&list);
    assert_eq!(cmd.words[0], TAG_FUNCDEF);
    assert_eq!(cmd.words[1], "f");
    assert_eq!(cmd.words[2], TAG_SUBSHELL);
}

#[test]
fn funcdef_missing_body_needs_more() {
    let err = parse_err("f()");
    assert_eq!(err, ParseError::NeedMore);
}

#[test]
fn funcdef_unclosed_body_needs_more() {
    let err = parse_err("f() { echo hello");
    assert_eq!(err, ParseError::NeedMore);
}

#[test]
fn funcdef_multiline() {
    use lexer::Token;
    let line1 = tokenize("greet()").unwrap();
    let line2 = tokenize("{ echo hi; }").unwrap();
    let mut all = line1;
    all.push(Token::Newline);
    all.extend(line2);
    all.push(Token::Newline);
    let list = parse_compound_list(&all).expect("multi-line funcdef failed");
    let cmd = single_command(&list);
    assert_eq!(cmd.words[0], TAG_FUNCDEF);
    assert_eq!(cmd.words[1], "greet");
}

// ---------------------------------------------------------------------------
// §2.9.4 Redirections after a compound command
// ---------------------------------------------------------------------------

fn redirect_summary(command: &SimpleCommand) -> Vec<String> {
    command.redirects.iter().map(|redirect| format!("{:?}", redirect)).collect()
}

#[test]
fn redirect_after_while_loop() {
    let list = parse("while read line; do echo $line; done < input.txt");
    let command = single_command(&list);
    assert_eq!(command.words[0], parser::TAG_WHILE);
    assert_eq!(redirect_summary(command), vec![r#"StdinFrom(None, "input.txt")"#]);
}

#[test]
fn redirects_after_each_kind_of_compound_command() {
    for (input, tag) in [
        ("for i in 1 2; do echo $i; done > out", parser::TAG_FOR),
        ("if true; then echo a; fi > out", parser::TAG_IF),
        ("until true; do :; done > out", parser::TAG_UNTIL),
        ("case x in x) echo a;; esac > out", parser::TAG_CASE),
        ("{ echo a; echo b; } > out", parser::TAG_GROUP),
        ("( echo a; echo b ) > out", parser::TAG_SUBSHELL),
    ] {
        let list = parse(input);
        let command = single_command(&list);
        assert_eq!(command.words[0], tag, "{}", input);
        assert_eq!(redirect_summary(command), vec![r#"StdoutTo(None, "out")"#], "{}", input);
    }
}

#[test]
fn several_redirects_after_compound_keep_their_order_and_fds() {
    let list = parse("{ echo a; } > out 2>&1 3< in");
    assert_eq!(redirect_summary(single_command(&list)), vec![
        r#"StdoutTo(None, "out")"#, r#"DupOut(Some(2), "1")"#, r#"StdinFrom(Some(3), "in")"#,
    ]);
}

#[test]
fn redirected_compound_command_in_pipeline_and_list() {
    let list = parse("{ echo a; } 2> err | cat; echo next");
    assert_eq!(list.len(), 2);
    assert_eq!(list[0].pipeline.commands.len(), 2);
    assert_eq!(redirect_summary(&list[0].pipeline.commands[0]), vec![r#"StdoutTo(Some(2), "err")"#]);
    assert_eq!(list[1].pipeline.commands[0].words, vec!["echo", "next"]);
}

#[test]
fn redirect_survives_serialization_of_a_nested_compound() {
    let list = parse("if true; then while read l; do :; done < file; fi");
    let (then_body, _) = {
        let words = &single_command(&list).words;
        let (_condition, consumed) = parser::deserialize_list(words, 1);
        parser::deserialize_list(words, 1 + consumed + 1)
    };
    assert_eq!(redirect_summary(&then_body[0].pipeline.commands[0]), vec![r#"StdinFrom(None, "file")"#]);
}

#[test]
fn redirect_after_function_body_is_kept_with_the_function() {
    let list = parse("f() { echo a; } > out");
    let command = single_command(&list);
    assert_eq!(command.words[0], parser::TAG_FUNCDEF);
    assert!(command.redirects.is_empty());
    // The stored body is a group around the redirected body.
    assert_eq!(command.words[2], parser::TAG_GROUP);
    let (wrapper, _) = parser::deserialize_list(&command.words, 3);
    assert_eq!(redirect_summary(&wrapper[0].pipeline.commands[0]), vec![r#"StdoutTo(None, "out")"#]);
}

#[test]
fn heredoc_body_reaches_a_nested_command() {
    let list = parse("while true; do cat <<EOF\nbody\nEOF\ndone");
    let words = &single_command(&list).words;
    let (_condition, consumed) = parser::deserialize_list(words, 1);
    let (body, _) = parser::deserialize_list(words, 1 + consumed + 1);
    assert_eq!(redirect_summary(&body[0].pipeline.commands[0]),
        vec![format!("{:?}", parser::Redirect::HereDoc(None, false, "\u{2}body\n\u{2}".into()))]);
}

// ---------------------------------------------------------------------------
// read_complete_list: reading a command that spans lines
// ---------------------------------------------------------------------------

/// Feed `lines` to `read_complete_list`; return the result and the
/// continuation flag of every line it asked for.
fn read_lines(lines: &[&str]) -> (Result<Option<CompoundList>, &'static str>, Vec<bool>) {
    let mut remaining = lines.iter();
    let mut asked = Vec::new();
    let mut read = |continuation: bool| {
        asked.push(continuation);
        remaining.next().map(|line| line.to_string())
    };
    let result = parser::read_complete_list(&mut read);
    (result, asked)
}

fn first_words(list: &CompoundList) -> Vec<String> {
    single_command(list).words.iter().map(|word| lexer::strip_quote_markers(word)).collect()
}

#[test]
fn quoted_string_spans_lines() {
    let (result, asked) = read_lines(&["echo \"a", "b\""]);
    assert_eq!(first_words(&result.unwrap().unwrap()), vec!["echo", "a\nb"]);
    assert_eq!(asked, vec![false, true]);
}

#[test]
fn compound_command_and_heredoc_span_lines() {
    let (result, asked) = read_lines(&["if true; then cat <<E", "body", "E", "fi"]);
    assert!(result.unwrap().is_some());
    assert_eq!(asked, vec![false, true, true, true]);
}

#[test]
fn backslash_newline_and_trailing_and_continue() {
    let (result, _) = read_lines(&["echo a \\", "b"]);
    assert_eq!(first_words(&result.unwrap().unwrap()), vec!["echo", "a", "b"]);
    let (result, asked) = read_lines(&["true &&", "echo x"]);
    assert_eq!(result.unwrap().unwrap().len(), 2);
    assert_eq!(asked, vec![false, true]);
    let (result, _) = read_lines(&["echo a |", "", "wc -c"]);
    assert_eq!(single_pipeline(&result.unwrap().unwrap()).commands.len(), 2);
}

#[test]
fn end_of_input_inside_a_command_is_an_error() {
    assert!(matches!(read_lines(&[]).0, Ok(None)));
    assert_eq!(read_lines(&["echo 'a"]).0.unwrap_err(), "unterminated single-quote");
    assert_eq!(read_lines(&["if true; then"]).0.unwrap_err(), "unexpected end of input");
    assert!(read_lines(&["fi"]).0.is_err());
}

/// The reader before it became incremental: lex and parse everything read
/// so far after each line. `read_complete_list` must behave exactly so.
fn read_lines_by_relexing(lines: &[&str]) -> (Result<Option<CompoundList>, &'static str>, Vec<bool>) {
    let mut remaining = lines.iter();
    let mut asked = Vec::new();
    let mut read_line = |continuation: bool| {
        asked.push(continuation);
        remaining.next().map(|line| line.to_string())
    };
    let mut text = String::new();
    let mut incomplete = "";
    let result = loop {
        let line = match read_line(!text.is_empty()) {
            Some(line) => line,
            None if text.is_empty() => break Ok(None),
            None => break Err(incomplete),
        };
        text.push_str(&line);
        text.push('\n');
        let mut bodies = String::new();
        let tokens = {
            let mut next_line = || {
                let line = read_line(true)?;
                bodies.push_str(&line);
                bodies.push('\n');
                Some(line)
            };
            lexer::tokenize_with_reader(&text, &mut next_line)
        };
        text.push_str(&bodies);
        let tokens = match tokens {
            Ok(tokens) => tokens,
            Err(message) if lexer::is_unterminated(message) => { incomplete = message; continue; }
            Err(message) => break Err(message),
        };
        match parse_compound_list(&tokens) {
            Ok(list) => break Ok(Some(list)),
            Err(ParseError::NeedMore) => incomplete = ParseError::NeedMore.message(),
            Err(error) => break Err(error.message()),
        }
    };
    (result, asked)
}

#[test]
fn incremental_reader_matches_relexing_everything() {
    let inputs: &[&[&str]] = &[
        &["{", "echo a", "echo b | wc -c > /dev/null", "}"],
        &["{", "echo a", "then", "}"],
        &["case x in", "echo hi", "echo there", "esac"],
        &["case x in", "a) echo 1", "echo 2", ";;", "esac"],
        &["for x", "a b", "do echo $x; done"],
        &["while true", "echo a", "do break", "done"],
        &["if true; then", "echo 'a", "b'", "echo \\", "c", "fi"],
        &["f() {", "echo a &&", "echo b", "cat <<E", "if body", "E", "}"],
        &["{", "echo a", "(echo b)", "}"],
        &["{", "echo >", "}"],
        &["{", "echo a |", "wc", "}"],
        &["{", "((i++))", "echo $((1 + 2))", "}"],
        &["{", "echo a", ")"],
        &["{", "echo a; ; echo b", "}"],
        &["{", "echo a"],
        &["echo a &&"],
        &["echo \"a", "b\""],
    ];
    for lines in inputs {
        let (result, asked) = read_lines(lines);
        let (expected, expected_asked) = read_lines_by_relexing(lines);
        assert_eq!(format!("{:?}", result), format!("{:?}", expected), "{:?}", lines);
        assert_eq!(asked, expected_asked, "{:?}", lines);
    }
}

/// Each line is lexed once and the parser skipped while only simple
/// commands come: 20 000 lines take milliseconds. Lexing or parsing
/// everything again after each line takes minutes; the bound is generous.
#[test]
fn long_compound_command_is_read_in_linear_time() {
    let mut lines: Vec<String> = vec!["f() {".into()];
    for index in 0..20_000 {
        lines.push(format!("echo line {} \"$x\" | wc -c > /dev/null", index));
    }
    lines.push("}".into());
    let lines: Vec<&str> = lines.iter().map(|line| line.as_str()).collect();
    let start = std::time::Instant::now();
    let (result, asked) = read_lines(&lines);
    assert!(result.unwrap().is_some());
    assert_eq!(asked.len(), lines.len());
    assert!(start.elapsed() < std::time::Duration::from_secs(5), "took {:?}", start.elapsed());
}
