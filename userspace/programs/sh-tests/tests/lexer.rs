// sh-tests/tests/lexer.rs — unit tests for sh/lexer.rs
//
// The lexer has no crate-level dependencies outside alloc, so it compiles
// cleanly under std by re-using the same source file.

extern crate alloc;

#[path = "../../sh/src/lexer.rs"]
mod lexer;

use lexer::{strip_quote_markers, tokenize, Token};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn tok(input: &str) -> Vec<Token> {
    tokenize(input).expect("tokenize failed")
}

fn words(input: &str) -> Vec<String> {
    tok(input)
        .into_iter()
        .filter_map(|t| if let Token::Word(w) = t { Some(strip_quote_markers(&w)) } else { None })
        .collect()
}

// ---------------------------------------------------------------------------
// §2.3 Basic tokenization
// ---------------------------------------------------------------------------

#[test]
fn empty_input_gives_no_tokens() {
    assert!(tok("").is_empty());
}

#[test]
fn single_word() {
    let t = tok("hello");
    assert_eq!(t, vec![Token::Word("hello".into())]);
}

#[test]
fn multiple_words_separated_by_spaces() {
    assert_eq!(words("foo bar baz"), vec!["foo", "bar", "baz"]);
}

#[test]
fn tabs_are_word_separators() {
    assert_eq!(words("a\tb"), vec!["a", "b"]);
}

#[test]
fn comment_discards_rest_of_line() {
    assert_eq!(words("foo # this is a comment"), vec!["foo"]);
}

#[test]
fn comment_at_start_discards_everything() {
    assert!(words("# full comment line").is_empty());
}

// ---------------------------------------------------------------------------
// §2.2 Quoting
// ---------------------------------------------------------------------------

#[test]
fn single_quoted_string() {
    // Single quotes: everything literal, including spaces and $
    assert_eq!(words("'hello world'"), vec!["hello world"]);
}

#[test]
fn single_quoted_preserves_dollar() {
    assert_eq!(words("'$HOME'"), vec!["$HOME"]);
}

#[test]
fn double_quoted_string() {
    assert_eq!(words("\"hello world\""), vec!["hello world"]);
}

#[test]
fn double_quoted_preserves_dollar_sign() {
    // $ inside double quotes keeps its literal representation for further expansion
    assert_eq!(words("\"$HOME\""), vec!["$HOME"]);
}

#[test]
fn backslash_escapes_space() {
    assert_eq!(words("hello\\ world"), vec!["hello world"]);
}

#[test]
fn backslash_newline_is_line_continuation() {
    // §2.2.1: backslash-newline = line continuation, both removed
    assert_eq!(words("hel\\\nlo"), vec!["hello"]);
}

#[test]
fn adjacent_quotes_concatenate() {
    assert_eq!(words("'foo''bar'"), vec!["foobar"]);
}

#[test]
fn mixed_quoting() {
    assert_eq!(words("'a'\"b\"c"), vec!["abc"]);
}

// ---------------------------------------------------------------------------
// §2.3 Operator tokens
// ---------------------------------------------------------------------------

#[test]
fn pipe_operator() {
    assert!(matches!(tok("a | b")[1], Token::Pipe));
}

#[test]
fn and_and_operator() {
    assert!(matches!(tok("a && b")[1], Token::AmpAmp));
}

#[test]
fn or_or_operator() {
    assert!(matches!(tok("a || b")[1], Token::PipeOr));
}

#[test]
fn semicolon_operator() {
    assert!(matches!(tok("a ; b")[1], Token::Semi));
}

#[test]
fn amp_operator() {
    assert!(matches!(tok("a &")[1], Token::Amp));
}

#[test]
fn double_semicolon_operator() {
    assert!(matches!(tok("a ;; b")[1], Token::SemiSemi));
}

#[test]
fn lparen_rparen() {
    let t = tok("(a)");
    assert!(matches!(t[0], Token::LParen));
    assert!(matches!(t[2], Token::RParen));
}

// ---------------------------------------------------------------------------
// §2.7 Redirect operators
// ---------------------------------------------------------------------------

#[test]
fn redirect_in() {
    let t = tok("< file");
    assert!(matches!(t[0], Token::RedirIn(None)));
}

#[test]
fn redirect_out() {
    let t = tok("> file");
    assert!(matches!(t[0], Token::RedirOut(None)));
}

#[test]
fn redirect_append() {
    let t = tok(">> file");
    assert!(matches!(t[0], Token::RedirAppend(None)));
}

#[test]
fn redirect_noclobber() {
    let t = tok(">| file");
    assert!(matches!(t[0], Token::RedirOutNoclobber(None)));
}

#[test]
fn redirect_dup_out() {
    let t = tok(">&2");
    assert!(matches!(t[0], Token::RedirDupOut(None)));
}

#[test]
fn redirect_dup_in() {
    let t = tok("<&0");
    assert!(matches!(t[0], Token::RedirDupIn(None)));
}

#[test]
fn redirect_read_write() {
    let t = tok("<> file");
    assert!(matches!(t[0], Token::RedirReadWrite(None)));
}

#[test]
fn heredoc_operator() {
    let t = tok("<< EOF");
    assert!(matches!(t[0], Token::HereDoc(None, false)));
    // Without a following line the body is empty (and expandable).
    assert_eq!(t[1], Token::Word("\u{2}\u{2}".into()));
}

#[test]
fn heredoc_strip_tabs() {
    let t = tok("<<- EOF");
    assert!(matches!(t[0], Token::HereDoc(None, true)));
}

#[test]
fn explicit_fd_on_redirect() {
    let t = tok("2> err");
    assert!(matches!(t[0], Token::RedirOut(Some(2))));
}

// ---------------------------------------------------------------------------
// §2.4 Reserved words
// ---------------------------------------------------------------------------

#[test]
fn reserved_words_are_plain_word_tokens() {
    // The lexer tokenizes reserved words as Token::Word — the parser elevates them.
    for rw in &["if", "then", "else", "elif", "fi", "for", "in", "do",
                "done", "case", "esac", "while", "until", "{", "}", "!"] {
        let t = tok(rw);
        assert!(
            matches!(&t[0], Token::Word(w) if w.as_str() == *rw),
            "reserved word '{}' should tokenize as Word",
            rw
        );
    }
}

// ---------------------------------------------------------------------------
// §2.4 is_reserved_word
// ---------------------------------------------------------------------------

#[test]
fn is_reserved_word_true_for_keywords() {
    use lexer::is_reserved_word;
    for w in &["if", "fi", "do", "done", "case", "esac", "while", "until",
               "for", "in", "then", "else", "elif", "!", "{", "}"] {
        assert!(is_reserved_word(w), "'{}' should be a reserved word", w);
    }
}

#[test]
fn is_reserved_word_false_for_regular_words() {
    use lexer::is_reserved_word;
    assert!(!is_reserved_word("echo"));
    assert!(!is_reserved_word("foo"));
    assert!(!is_reserved_word(""));
}

#[test]
fn unquoted_substitutions_stay_in_one_word() {
    for input in ["echo $(echo a b)", "echo `echo a b`", "echo $(echo $(echo a) ')')"] {
        let tokens = tokenize(input).unwrap();
        assert_eq!(tokens.len(), 2, "{input}");
        assert_eq!(tokens[1].as_word().unwrap(), &input[5..], "{input}");
    }
}

#[test]
fn quoting_is_kept_as_markers() {
    assert_eq!(tok("'a b'"), vec![Token::Word("\u{1}a b\u{1}".into())]);
    assert_eq!(tok("\"a $X\""), vec![Token::Word("\u{2}a $X\u{2}".into())]);
    assert_eq!(tok("a\\ b"), vec![Token::Word("a\u{3} b".into())]);
    assert_eq!(tok("\"$(echo \"a b\")\""), vec![Token::Word("\u{2}$(echo \"a b\")\u{2}".into())]);
}

// ---------------------------------------------------------------------------
// `((expr))` arithmetic command
// ---------------------------------------------------------------------------

#[test]
fn arithmetic_command_is_one_command_with_literal_expression() {
    let tokens = tokenize("(( i < 10 && (j + 1) > 2 ))").unwrap();
    assert_eq!(tokens, vec![
        Token::Word("((".into()),
        Token::Word("\u{1} i < 10 && (j + 1) > 2 \u{1}".into()),
    ]);
}

#[test]
fn arithmetic_command_after_reserved_word_and_separator() {
    let tokens = tokenize("while ((i<3)); do ((i++)); done").unwrap();
    assert_eq!(tokens[1], Token::Word("((".into()));
    assert_eq!(tokens[2], Token::Word("\u{1}i<3\u{1}".into()));
    assert_eq!(tokens[5], Token::Word("((".into()));
    assert_eq!(tokens[6], Token::Word("\u{1}i++\u{1}".into()));
}

#[test]
fn nested_subshells_are_not_an_arithmetic_command() {
    let tokens = tokenize("((echo a); (echo b))").unwrap();
    assert_eq!(tokens[0], Token::LParen);
    assert_eq!(tokens[1], Token::LParen);
}

#[test]
fn double_paren_in_argument_position_is_not_arithmetic() {
    let tokens = tokenize("echo ((1))").unwrap();
    assert_eq!(tokens[1], Token::LParen);
}

// ---------------------------------------------------------------------------
// §2.7.4 Here-document bodies
// ---------------------------------------------------------------------------

#[test]
fn heredoc_body_is_taken_from_the_following_lines_of_the_input() {
    let t = tok("cat <<EOF; echo after\nline $x\nsecond\nEOF\necho next");
    assert_eq!(t[2], Token::Word("\u{2}line $x\nsecond\n\u{2}".into()));
    assert_eq!(t[3], Token::Semi);
    assert_eq!(t[6], Token::Newline);
    assert_eq!(t[7], Token::Word("echo".into()));
    assert_eq!(t[8], Token::Word("next".into()));
}

#[test]
fn heredoc_body_is_read_from_the_line_reader() {
    let mut lines = vec!["one", "two", "END", "not part of it"].into_iter();
    let mut next_line = || lines.next().map(String::from);
    let t = lexer::tokenize_with_reader("cat <<END", &mut next_line).unwrap();
    assert_eq!(t[2], Token::Word("\u{2}one\ntwo\n\u{2}".into()));
    assert_eq!(next_line(), Some("not part of it".to_string()));
}

#[test]
fn heredoc_with_quoted_delimiter_is_literal() {
    let t = tok("cat <<'EOF'\n$HOME `x`\nEOF");
    assert_eq!(t[2], Token::Word("\u{1}$HOME `x`\n\u{1}".into()));
    let t = tok("cat <<\\EOF\n$HOME\nEOF");
    assert_eq!(t[2], Token::Word("\u{1}$HOME\n\u{1}".into()));
}

#[test]
fn heredoc_unquoted_body_keeps_escapes_and_substitutions() {
    let t = tok("cat <<EOF\ncost \\$5 \"q\" $(echo \"a b\") a\\\nb\nEOF");
    assert_eq!(t[2], Token::Word("\u{2}cost \u{3}$5 \"q\" $(echo \"a b\") ab\n\u{2}".into()));
}

#[test]
fn heredoc_strip_tabs_removes_leading_tabs_also_before_the_delimiter() {
    let t = tok("cat <<-EOF\n\t\tindented\n\tEOF");
    assert_eq!(t[2], Token::Word("\u{2}indented\n\u{2}".into()));
}

#[test]
fn two_heredocs_on_one_line_are_read_in_order() {
    let t = tok("cat <<A <<B\nfirst\nA\nsecond\nB");
    assert_eq!(t[2], Token::Word("\u{2}first\n\u{2}".into()));
    assert_eq!(t[4], Token::Word("\u{2}second\n\u{2}".into()));
}

#[test]
fn comment_ends_at_the_newline() {
    let t = tok("echo a # comment\necho b");
    assert_eq!(t.len(), 5);
    assert_eq!(t[4], Token::Word("b".into()));
}

// ---------------------------------------------------------------------------
// ${...} is one word; incomplete input is reported as "unterminated"
// ---------------------------------------------------------------------------

#[test]
fn blanks_and_operators_inside_braces_stay_in_the_word() {
    assert_eq!(words("r=${r% *}"), vec!["r=${r% *}"]);
    assert_eq!(words("echo ${x:-a b;c|d} z"), vec!["echo", "${x:-a b;c|d}", "z"]);
    assert_eq!(words("echo ${x:-${y% *}} z"), vec!["echo", "${x:-${y% *}}", "z"]);
    assert_eq!(words("echo ${x:-\"a }\"} z"), vec!["echo", "${x:-a }}", "z"]);
    // After the closing brace the usual rules are back.
    assert_eq!(tok("echo ${x}|cat").len(), 4);
    // A `}` outside `${` is still a reserved word.
    assert_eq!(words("{ echo; }"), vec!["{", "echo", "}"]);
}

fn unterminated(input: &str) -> bool {
    matches!(tokenize(input), Err(message) if lexer::is_unterminated(message))
}

#[test]
fn incomplete_input_is_unterminated() {
    assert!(unterminated("echo 'a\n"));
    assert!(unterminated("echo \"a\n"));
    assert!(unterminated("echo ${x\n"));
    assert!(unterminated("echo $(ls\n"));
    assert!(unterminated("echo \"`ls\n"));
    assert!(unterminated("(( 1 +\n"));
    assert!(unterminated("echo a \\\n"));
    // Complete input is not.
    assert!(tokenize("echo a \\\nb\n").is_ok());
    assert!(tokenize("(( 1 +\n 2 ))\n").is_ok());
    assert!(tokenize("((a); (b))").is_ok());
}

#[test]
fn arithmetic_command_spans_lines() {
    let tokens = tok("(( 1 +\n 2 == 3 )) && echo ok\n");
    assert_eq!(tokens[0], Token::Word("((".to_string()));
    assert_eq!(strip_quote_markers(tokens[1].as_word().unwrap()), " 1 +\n 2 == 3 ");
    assert_eq!(tokens[2], Token::AmpAmp);
}
