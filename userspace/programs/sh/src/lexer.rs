// sh/lexer.rs — POSIX §2.3 Token Recognition + §2.2 Quoting + §2.4 Reserved Words
//
// Spec: https://pubs.opengroup.org/onlinepubs/9799919799.2024edition/utilities/sh.html
//
// §2.2 Quoting (implemented):
//   §2.2.1  Backslash: preserves literal value of next char.
//           \<newline> = line continuation (both removed, not a token separator).
//   §2.2.2  Single-quotes: all characters literal, no escapes inside.
//   §2.2.3  Double-quotes: $, `, \ retain special meaning; rest is literal.
//           \ is special only before: $ ` \ <newline> "
//   §2.2.4  Dollar-single-quotes $'...': backslash-escape sequences processed.
//           Supported: \' \" \\ \a \b \e \f \n \r \t \v \xXX \ddd
//
// §2.3 Token Recognition (implemented):
//   - Operator tokens: | || & && ; ;; < > >> >| >& <& <> <<  ( )
//     (|| && ;; ( ) recognized but compound-command use deferred to future spec)
//     (<< here-document deferred to parser / REPL continuation-line logic)
//   - Word tokens: anything not an operator or blank.
//   - # starts a comment only when not inside a word (rule 10).
//   - $ and ` outside quoting introduce expansions (§2.6, future spec) —
//     currently tokenized as part of words.
//   - [n]redir-op: optional decimal fd number immediately before a redir op.
//   - `${...}` is one word up to its matching `}`, blanks included (rule 5).
//   - Input that stops inside a quote, `${`, `$(`, `((` or after a final
//     backslash-newline is an "unterminated" error (`is_unterminated`): the
//     reader (parser.rs `read_complete_list`) then reads one more line.
//
// §2.4 Reserved Words (implemented):
//   Reserved words are recognized as Token::Word by the lexer.
//   The parser elevates them to reserved-word context when appropriate.
//   List: ! { } case do done elif else esac fi for if in then until while
//
// §2.7 Redirection operators (implemented):
//   [n]<word     stdin redirect        (default fd 0)
//   [n]>word     stdout redirect       (default fd 1)
//   [n]>>word    stdout append         (default fd 1)
//   [n]>|word    stdout noclobber      (default fd 1, same as > for now)
//   [n]>&word    dup output fd         (default fd 1)
//   [n]<&word    dup input fd          (default fd 0)
//   [n]<>word    open read/write       (default fd 0)
//   <<word       here-document         (the word token is replaced by the body)
//   <<-word      here-document (strip tabs)

extern crate alloc;

use alloc::string::{String, ToString};
use alloc::vec::Vec;

// ---------------------------------------------------------------------------
// Token
// ---------------------------------------------------------------------------

/// POSIX shell token types.
///
/// Redirect tokens carry an optional explicit fd number (§2.7: `[n]redir-op`).
/// `None` means "use the default fd for this operator".
#[derive(Debug, Clone, PartialEq)]
pub enum Token {
    /// A word: command name, argument, assignment, or filename.
    Word(String),

    // --- List / pipeline operators ---

    /// `|` — pipeline connector (§2.9.2).
    Pipe,
    /// `||` — OR list operator (§2.9.3, future).
    PipeOr,
    /// `&` — background execution (§2.9.3, future).
    Amp,
    /// `&&` — AND list operator (§2.9.3, future).
    AmpAmp,
    /// `;` — sequential command separator (§2.9.3).
    Semi,
    /// `;;` — case clause terminator (§2.9.4, future).
    SemiSemi,

    // --- Redirection operators (§2.7) ---

    /// `[n]<` — redirect stdin (default fd 0).
    RedirIn(Option<u32>),
    /// `[n]>` — redirect stdout, truncate (default fd 1).
    RedirOut(Option<u32>),
    /// `[n]>>` — redirect stdout, append (default fd 1).
    RedirAppend(Option<u32>),
    /// `[n]>|` — redirect stdout, no-clobber override (default fd 1).
    RedirOutNoclobber(Option<u32>),
    /// `[n]>&` — duplicate output fd (default fd 1).
    RedirDupOut(Option<u32>),
    /// `[n]<&` — duplicate input fd (default fd 0).
    RedirDupIn(Option<u32>),
    /// `[n]<>` — open read/write (default fd 0).
    RedirReadWrite(Option<u32>),
    /// `[n]<<word` — here-document (default fd 0). Bool = strip_tabs (<<-).
    HereDoc(Option<u32>, bool),

    // --- Compound command delimiters ---

    /// `(` — subshell start (§2.9.4, future).
    LParen,
    /// `)` — subshell end / case pattern end (§2.9.4, future).
    RParen,
    /// `\n` — newline; acts as command terminator in compound commands.
    Newline,
}

impl Token {
    pub fn as_word(&self) -> Option<&str> {
        if let Token::Word(s) = self { Some(s) } else { None }
    }

    /// Returns true if this token is any redirect operator.
    pub fn is_redirect_op(&self) -> bool {
        matches!(self,
            Token::RedirIn(_) | Token::RedirOut(_) | Token::RedirAppend(_) |
            Token::RedirOutNoclobber(_) | Token::RedirDupOut(_) | Token::RedirDupIn(_) |
            Token::RedirReadWrite(_) | Token::HereDoc(_, _)
        )
    }
}

// ---------------------------------------------------------------------------
// §2.4 Reserved Words
// ---------------------------------------------------------------------------

pub const RESERVED_WORDS: &[&str] = &[
    "!", "{", "}", "case", "do", "done", "elif", "else",
    "esac", "fi", "for", "if", "in", "then", "until", "while",
];

pub fn is_reserved_word(word: &str) -> bool {
    RESERVED_WORDS.contains(&word)
}

// ---------------------------------------------------------------------------
// Quote markers
// ---------------------------------------------------------------------------
//
// Quoting decides field splitting and whether `$` expands (§2.2, §2.6.5), so
// it must survive until expansion. A `Token::Word` therefore carries these
// control characters instead of the original quote characters; expand.rs
// consumes them and `strip_quote_markers` removes them.

/// Encloses text that came from single quotes or `$'...'`: fully literal.
pub const QUOTE_LITERAL: char = '\u{1}';
/// Toggles a double-quoted region: `$` and backquotes still expand, but the
/// result is not field-split.
pub const QUOTE_DOUBLE: char = '\u{2}';
/// Precedes one backslash-escaped character: literal.
pub const QUOTE_ESCAPE: char = '\u{3}';

/// The word as the user typed it, minus quoting.
pub fn strip_quote_markers(word: &str) -> String {
    word.chars().filter(|c| !matches!(*c, QUOTE_LITERAL | QUOTE_DOUBLE | QUOTE_ESCAPE)).collect()
}

// ---------------------------------------------------------------------------
// Lexer state machine
// ---------------------------------------------------------------------------

#[derive(PartialEq)]
enum QuoteState {
    Unquoted,
    SingleQuoted,
    DoubleQuoted,
    DollarSingleQuoted,
}

// Errors for text that is incomplete rather than wrong: a later line may
// finish it (§2.10.1, the shell reads a complete command before it runs
// anything). `is_unterminated` recognizes them, and the reader in
// parser.rs `read_complete_list` then asks for another line with PS2.
const UNTERMINATED_LINE: &str = "unterminated line (backslash-newline at the end)";
const UNTERMINATED_SUBSTITUTION: &str = "unterminated command substitution";
const UNTERMINATED_ARITHMETIC: &str = "unterminated ((";

/// True for a tokenizer error that only says the text stops too early:
/// an open quote, `${`, `$(`, backquote or `((`, or a backslash-newline
/// at the very end.
pub fn is_unterminated(error: &str) -> bool {
    error.starts_with("unterminated")
}

/// Gives the input lines that follow the text being tokenized.
pub type LineReader<'a> = &'a mut dyn FnMut() -> Option<String>;

/// Tokenize text that carries its own here-document bodies, if any.
pub fn tokenize(input: &str) -> Result<Vec<Token>, &'static str> {
    tokenize_with_reader(input, &mut || None)
}

/// Tokenize `input` according to POSIX §2.3 + §2.7.
///
/// §2.7.4: the body of a here-document starts after the next newline. It is
/// taken from the rest of `input`, then from `next_line`, and replaces the
/// delimiter word that follows the `Token::HereDoc` (see `heredoc_body_word`).
pub fn tokenize_with_reader(input: &str, next_line: LineReader) -> Result<Vec<Token>, &'static str> {
    let mut tokens: Vec<Token> = Vec::new();
    // Tokens before this index already have their here-document bodies.
    let mut heredocs_read = 0usize;
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut index = 0usize;

    let mut current_word: Option<String> = None;
    let mut quote_state = QuoteState::Unquoted;
    // Number of `${` opened outside quotes and not closed yet. Inside them a
    // blank or an operator character is part of the word (§2.3 rule 5: the
    // word extends to the matching `}`), so `${r% *}` stays one word.
    let mut parameter_depth = 0usize;

    macro_rules! begin_word {
        () => { if current_word.is_none() { current_word = Some(String::new()); } };
    }
    macro_rules! push_char {
        ($c:expr) => {{ begin_word!(); current_word.as_mut().unwrap().push($c); }};
    }
    macro_rules! flush_word {
        () => {
            if let Some(word) = current_word.take() {
                tokens.push(Token::Word(word));
            }
        };
    }

    while index < len {
        let byte = bytes[index];

        match quote_state {
            // ---------------------------------------------------------------
            // Unquoted context
            // ---------------------------------------------------------------
            QuoteState::Unquoted => {
                match byte {
                    b'$' if bytes.get(index + 1) == Some(&b'{') => {
                        begin_word!();
                        current_word.as_mut().unwrap().push_str("${");
                        parameter_depth += 1;
                        index += 2;
                    }
                    b'}' if parameter_depth > 0 => {
                        push_char!('}');
                        parameter_depth -= 1;
                        index += 1;
                    }
                    b' ' | b'\t' | b'\n' | b'|' | b'&' | b';' | b'<' | b'>' | b'(' | b')'
                        if parameter_depth > 0 =>
                    {
                        push_char!(byte as char);
                        index += 1;
                    }

                    b' ' | b'\t' => { flush_word!(); index += 1; }

                    b'#' if current_word.is_none() => {
                        while index < len && bytes[index] != b'\n' { index += 1; }
                    }

                    b'\\' => {
                        index += 1;
                        if index >= len {
                            push_char!('\\');
                        } else if bytes[index] == b'\n' && index + 1 == len {
                            // §2.2.1: the command goes on in the next line,
                            // which the caller has not read yet.
                            return Err(UNTERMINATED_LINE);
                        } else if bytes[index] == b'\n' {
                            index += 1; // line continuation
                        } else {
                            push_char!(QUOTE_ESCAPE);
                            push_byte_as_char(&mut current_word, bytes[index]);
                            index += 1;
                        }
                    }

                    b'\'' => { push_char!(QUOTE_LITERAL); quote_state = QuoteState::SingleQuoted; index += 1; }

                    b'$' if index + 1 < len && bytes[index + 1] == b'\'' => {
                        push_char!(QUOTE_LITERAL);
                        quote_state = QuoteState::DollarSingleQuoted;
                        index += 2;
                    }

                    b'"' => { push_char!(QUOTE_DOUBLE); quote_state = QuoteState::DoubleQuoted; index += 1; }

                    // §2.6.3: `$(...)` and `` `...` `` belong to the word verbatim,
                    // including spaces, quotes and operators inside.
                    b'$' | b'`' if substitution_end(bytes, index).is_some() => {
                        let end = substitution_end(bytes, index).unwrap();
                        begin_word!();
                        current_word.as_mut().unwrap().push_str(&input[index..end]);
                        index = end;
                    }

                    b'$' | b'`' if opens_substitution(bytes, index) => return Err(UNTERMINATED_SUBSTITUTION),

                    b'$' | b'`' => {
                        begin_word!();
                        push_byte_as_char(&mut current_word, byte);
                        index += 1;
                    }

                    // -------------------------------------------------------
                    // Digits: may be `[n]redir-op` (§2.7).
                    // Only treat as fd prefix if immediately followed by a
                    // redirect operator with no intervening whitespace.
                    // -------------------------------------------------------
                    b'0'..=b'9' => {
                        // Peek ahead: read all consecutive digits, then check
                        // if next char is a redirect operator start.
                        let digit_start = index;
                        let mut digit_end = index;
                        while digit_end < len && bytes[digit_end].is_ascii_digit() {
                            digit_end += 1;
                        }
                        let next_after_digits = if digit_end < len { bytes[digit_end] } else { 0 };
                        let is_redir_start = matches!(next_after_digits, b'<' | b'>');

                        if is_redir_start && current_word.is_none() {
                            // Parse the fd number and emit a redirect token.
                            let fd_str = core::str::from_utf8(&bytes[digit_start..digit_end])
                                .unwrap_or("0");
                            let fd: u32 = parse_u32(fd_str).unwrap_or(0);
                            flush_word!();
                            index = digit_end; // point at '<' or '>'
                            let (tok, consumed) = parse_redir_op(bytes, index, Some(fd));
                            tokens.push(tok);
                            index += consumed;
                        } else {
                            // Regular digit character — part of a word.
                            begin_word!();
                            push_byte_as_char(&mut current_word, byte);
                            index += 1;
                        }
                    }

                    // -------------------------------------------------------
                    // Redirect operators (no preceding fd digit)
                    // -------------------------------------------------------
                    b'<' | b'>' => {
                        flush_word!();
                        let (tok, consumed) = parse_redir_op(bytes, index, None);
                        tokens.push(tok);
                        index += consumed;
                    }

                    b'|' => {
                        flush_word!();
                        if index + 1 < len && bytes[index + 1] == b'|' {
                            tokens.push(Token::PipeOr);
                            index += 2;
                        } else {
                            tokens.push(Token::Pipe);
                            index += 1;
                        }
                    }

                    b'&' => {
                        flush_word!();
                        if index + 1 < len && bytes[index + 1] == b'&' {
                            tokens.push(Token::AmpAmp);
                            index += 2;
                        } else {
                            tokens.push(Token::Amp);
                            index += 1;
                        }
                    }

                    b';' => {
                        flush_word!();
                        if index + 1 < len && bytes[index + 1] == b';' {
                            tokens.push(Token::SemiSemi);
                            index += 2;
                        } else {
                            tokens.push(Token::Semi);
                            index += 1;
                        }
                    }

                    // `((expr))` in command position becomes the command `((`
                    // with the expression as one literal argument.
                    b'(' if current_word.is_none()
                        && at_command_start(&tokens)
                        && arithmetic_command_end(bytes, index) != ArithmeticEnd::NotArithmetic =>
                    {
                        let end = match arithmetic_command_end(bytes, index) {
                            ArithmeticEnd::Closed(end) => end,
                            _ => return Err(UNTERMINATED_ARITHMETIC),
                        };
                        let mut expression = String::new();
                        expression.push(QUOTE_LITERAL);
                        expression.push_str(&input[index + 2..end - 2]);
                        expression.push(QUOTE_LITERAL);
                        tokens.push(Token::Word(ARITHMETIC_COMMAND.to_string()));
                        tokens.push(Token::Word(expression));
                        index = end;
                    }

                    b'(' => { flush_word!(); tokens.push(Token::LParen);  index += 1; }
                    b')' => { flush_word!(); tokens.push(Token::RParen);  index += 1; }
                    b'\n' => {
                        flush_word!();
                        index = read_heredoc_bodies(&mut tokens, &mut heredocs_read, input, index + 1, next_line);
                        tokens.push(Token::Newline);
                    }

                    _ => {
                        begin_word!();
                        push_byte_as_char(&mut current_word, byte);
                        index += 1;
                    }
                }
            }

            // ---------------------------------------------------------------
            // Single-quoted (§2.2.2)
            // ---------------------------------------------------------------
            QuoteState::SingleQuoted => {
                if byte == b'\'' { push_char!(QUOTE_LITERAL); quote_state = QuoteState::Unquoted; index += 1; }
                else             { push_byte_as_char(&mut current_word, byte); index += 1; }
            }

            // ---------------------------------------------------------------
            // Double-quoted (§2.2.3)
            // ---------------------------------------------------------------
            QuoteState::DoubleQuoted => {
                match byte {
                    b'"' => { push_char!(QUOTE_DOUBLE); quote_state = QuoteState::Unquoted; index += 1; }
                    // A substitution keeps its own quoting: `"$(echo "a b")"`.
                    b'$' | b'`' if substitution_end(bytes, index).is_some() => {
                        let end = substitution_end(bytes, index).unwrap();
                        current_word.as_mut().unwrap().push_str(&input[index..end]);
                        index = end;
                    }
                    b'$' | b'`' if opens_substitution(bytes, index) => return Err(UNTERMINATED_SUBSTITUTION),
                    b'\\' => {
                        index += 1;
                        if index < len {
                            let next = bytes[index];
                            if matches!(next, b'$' | b'`' | b'\\' | b'\n' | b'"') {
                                if next == b'\n' { index += 1; }
                                else {
                                    push_char!(QUOTE_ESCAPE);
                                    push_byte_as_char(&mut current_word, next);
                                    index += 1;
                                }
                            } else {
                                push_char!('\\');
                                push_byte_as_char(&mut current_word, next);
                                index += 1;
                            }
                        } else { push_char!('\\'); }
                    }
                    _ => { push_byte_as_char(&mut current_word, byte); index += 1; }
                }
            }

            // ---------------------------------------------------------------
            // Dollar-single-quoted (§2.2.4)
            // ---------------------------------------------------------------
            QuoteState::DollarSingleQuoted => {
                if byte == b'\'' {
                    push_char!(QUOTE_LITERAL);
                    quote_state = QuoteState::Unquoted;
                    index += 1;
                } else if byte == b'\\' {
                    index += 1;
                    if index >= len {
                        push_char!('\\');
                    } else {
                        let (ch, consumed) = parse_dollar_single_escape(bytes, index);
                        if let Some(c) = ch {
                            begin_word!();
                            current_word.as_mut().unwrap().push(c);
                        }
                        index += consumed;
                    }
                } else {
                    push_byte_as_char(&mut current_word, byte);
                    index += 1;
                }
            }
        }
    }

    match quote_state {
        QuoteState::SingleQuoted       => return Err("unterminated single-quote"),
        QuoteState::DoubleQuoted       => return Err("unterminated double-quote"),
        QuoteState::DollarSingleQuoted => return Err("unterminated $'...' quote"),
        QuoteState::Unquoted if parameter_depth > 0 => return Err("unterminated ${"),
        QuoteState::Unquoted           => {}
    }
    flush_word!();
    read_heredoc_bodies(&mut tokens, &mut heredocs_read, input, len, next_line);
    Ok(tokens)
}

/// If `bytes[start]` opens a `$(` or backquote command substitution that is
/// closed on this line, return the index just past its closing delimiter.
fn substitution_end(bytes: &[u8], start: usize) -> Option<usize> {
    let len = bytes.len();
    if bytes[start] == b'`' {
        let mut index = start + 1;
        while index < len {
            match bytes[index] {
                b'\\' => index += 1,
                b'`' => return Some(index + 1),
                _ => {}
            }
            index += 1;
        }
        return None;
    }
    if bytes.get(start + 1) != Some(&b'(') {
        return None;
    }
    let (open, close) = (b'(', b')');
    let mut depth = 0usize;
    let mut quote = 0u8;
    let mut index = start + 1;
    while index < len {
        let byte = bytes[index];
        if byte == b'\\' && quote != b'\'' {
            index += 1;
        } else if quote != 0 {
            if byte == quote { quote = 0; }
        } else if byte == b'\'' || byte == b'"' {
            quote = byte;
        } else if byte == open {
            depth += 1;
        } else if byte == close {
            depth -= 1;
            if depth == 0 { return Some(index + 1); }
        }
        index += 1;
    }
    None
}

/// Command name the lexer gives to an arithmetic command `((expr))`.
pub const ARITHMETIC_COMMAND: &str = "((";

/// True if the next token would be a command name.
fn at_command_start(tokens: &[Token]) -> bool {
    match tokens.last() {
        Some(Token::Word(word)) => {
            matches!(word.as_str(), "then" | "do" | "else" | "elif" | "if" | "while" | "until" | "!" | "{")
        }
        Some(token) => !token.is_redirect_op(),
        None => true,
    }
}

/// What follows a `(` in command position.
#[derive(PartialEq)]
enum ArithmeticEnd {
    /// `((expr))`: the index just past the closing `))`.
    Closed(usize),
    /// `((` whose `))` is not in the text yet: it may come in a later line.
    Unterminated,
    /// A subshell: one `(`, or `((a); (b))`, whose first `)` is single.
    NotArithmetic,
}

/// Classify the `(` at `bytes[start]`. The expression may span lines
/// (bash allows it; POSIX leaves `((` unspecified), so the scan does not
/// stop at a newline.
fn arithmetic_command_end(bytes: &[u8], start: usize) -> ArithmeticEnd {
    if bytes.get(start + 1) != Some(&b'(') { return ArithmeticEnd::NotArithmetic; }
    let mut depth = 0usize;
    let mut index = start + 2;
    while index < bytes.len() {
        match bytes[index] {
            b'(' => depth += 1,
            b')' if depth == 0 => {
                return if bytes.get(index + 1) == Some(&b')') {
                    ArithmeticEnd::Closed(index + 2)
                } else {
                    ArithmeticEnd::NotArithmetic
                };
            }
            b')' => depth -= 1,
            _ => {}
        }
        index += 1;
    }
    ArithmeticEnd::Unterminated
}

/// True if `bytes[start]` opens a `$(` or backquote command substitution
/// that is not closed in the text (`substitution_end` found no end).
fn opens_substitution(bytes: &[u8], start: usize) -> bool {
    (bytes[start] == b'`' || bytes.get(start + 1) == Some(&b'('))
        && substitution_end(bytes, start).is_none()
}

// ---------------------------------------------------------------------------
// §2.7 Redirect operator parser
// ---------------------------------------------------------------------------

/// Parse a redirect operator starting at `bytes[index]`.
/// `fd` is the explicit fd number if one was parsed (e.g. `2` in `2>`).
/// Returns `(Token, bytes_consumed)`.
fn parse_redir_op(bytes: &[u8], index: usize, fd: Option<u32>) -> (Token, usize) {
    let len = bytes.len();
    let b0 = bytes[index];
    let b1 = if index + 1 < len { bytes[index + 1] } else { 0 };
    let b2 = if index + 2 < len { bytes[index + 2] } else { 0 };

    match (b0, b1, b2) {
        // <<- strip-tabs here-document
        (b'<', b'<', b'-') => (Token::HereDoc(fd, true),  3),
        // << here-document
        (b'<', b'<', _)    => (Token::HereDoc(fd, false), 2),
        // <& dup input
        (b'<', b'&', _)    => (Token::RedirDupIn(fd),     2),
        // <> read/write
        (b'<', b'>', _)    => (Token::RedirReadWrite(fd),  2),
        // < input
        (b'<', _, _)       => (Token::RedirIn(fd),         1),
        // >| no-clobber
        (b'>', b'|', _)    => (Token::RedirOutNoclobber(fd), 2),
        // >> append
        (b'>', b'>', _)    => (Token::RedirAppend(fd),     2),
        // >& dup output
        (b'>', b'&', _)    => (Token::RedirDupOut(fd),     2),
        // > output
        (b'>', _, _)       => (Token::RedirOut(fd),        1),
        _                  => (Token::RedirOut(fd),        1), // unreachable
    }
}

// ---------------------------------------------------------------------------
// §2.7.4 Here-document body reading
// ---------------------------------------------------------------------------

/// Read the body of every here-document in `tokens[*heredocs_read..]`, from
/// `input[index..]` and then from `next_line`. Returns the index in `input`
/// just past the bodies.
fn read_heredoc_bodies(
    tokens: &mut [Token],
    heredocs_read: &mut usize,
    input: &str,
    mut index: usize,
    next_line: LineReader,
) -> usize {
    for position in *heredocs_read..tokens.len().saturating_sub(1) {
        let strip_tabs = match tokens[position] {
            Token::HereDoc(_, strip_tabs) => strip_tabs,
            _ => continue,
        };
        let delimiter_word = match &tokens[position + 1] {
            Token::Word(word) => word.clone(),
            _ => continue,
        };
        let delimiter = strip_quote_markers(&delimiter_word);

        let mut body = String::new();
        loop {
            let line = if index < input.len() {
                let end = input[index..].find('\n').map_or(input.len(), |offset| index + offset);
                let line = input[index..end].to_string();
                index = (end + 1).min(input.len());
                line
            } else {
                match next_line() {
                    Some(line) => line,
                    None => break,
                }
            };
            let line = if strip_tabs { line.trim_start_matches('\t') } else { line.as_str() };
            if line == delimiter { break; }
            body.push_str(line);
            body.push('\n');
        }
        // §2.7.4: any quoting in the delimiter makes the body literal.
        let literal = delimiter_word != delimiter;
        tokens[position + 1] = Token::Word(heredoc_body_word(&body, literal));
    }
    *heredocs_read = tokens.len();
    index
}

/// A here-document body as a word for expand.rs: fully literal, or like the
/// inside of double quotes, where `$` and backquotes expand and a backslash
/// only escapes `$`, a backquote, a backslash or a newline.
fn heredoc_body_word(body: &str, literal: bool) -> String {
    let mut word = String::with_capacity(body.len() + 2);
    if literal {
        word.push(QUOTE_LITERAL);
        word.push_str(body);
        word.push(QUOTE_LITERAL);
        return word;
    }
    let bytes = body.as_bytes();
    let mut index = 0usize;
    word.push(QUOTE_DOUBLE);
    while index < bytes.len() {
        match bytes[index] {
            b'\\' if matches!(bytes.get(index + 1), Some(b'$' | b'`' | b'\\')) => {
                word.push(QUOTE_ESCAPE);
                word.push(bytes[index + 1] as char);
                index += 2;
            }
            b'\\' if bytes.get(index + 1) == Some(&b'\n') => index += 2,
            b'$' | b'`' if substitution_end(bytes, index).is_some() => {
                let end = substitution_end(bytes, index).unwrap();
                word.push_str(&body[index..end]);
                index = end;
            }
            _ => {
                let character = body[index..].chars().next().unwrap_or(' ');
                word.push(character);
                index += character.len_utf8();
            }
        }
    }
    word.push(QUOTE_DOUBLE);
    word
}

// ---------------------------------------------------------------------------
// Dollar-single-quote escape parser (§2.2.4)
// ---------------------------------------------------------------------------

fn parse_dollar_single_escape(bytes: &[u8], index: usize) -> (Option<char>, usize) {
    if index >= bytes.len() { return (Some('\\'), 0); }
    match bytes[index] {
        b'\'' => (Some('\''), 1),
        b'"'  => (Some('"'),  1),
        b'\\' => (Some('\\'), 1),
        b'a'  => (Some('\x07'), 1),
        b'b'  => (Some('\x08'), 1),
        b'e'  => (Some('\x1B'), 1),
        b'f'  => (Some('\x0C'), 1),
        b'n'  => (Some('\n'),   1),
        b'r'  => (Some('\r'),   1),
        b't'  => (Some('\t'),   1),
        b'v'  => (Some('\x0B'), 1),
        b'x' => {
            let mut value: u8 = 0;
            let mut consumed = 1usize;
            let mut digits = 0usize;
            while digits < 2 && index + consumed < bytes.len() {
                let b = bytes[index + consumed];
                if let Some(v) = hex_digit(b) {
                    value = value.wrapping_mul(16).wrapping_add(v);
                    consumed += 1; digits += 1;
                } else { break; }
            }
            if digits == 0 { (Some('x'), 1) }
            else if value == 0 { (None, consumed) }
            else { (Some(value as char), consumed) }
        }
        c if c >= b'0' && c <= b'7' => {
            let mut value: u32 = 0;
            let mut consumed = 0usize;
            while consumed < 3 && index + consumed < bytes.len() {
                let d = bytes[index + consumed];
                if d >= b'0' && d <= b'7' { value = value * 8 + (d - b'0') as u32; consumed += 1; }
                else { break; }
            }
            if value == 0 { (None, consumed) }
            else if value > 0xFF { (None, consumed) }
            else { (Some(value as u8 as char), consumed) }
        }
        _c => (Some('\\'), 0),
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

#[inline]
fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _           => None,
    }
}

#[inline]
fn push_byte_as_char(word: &mut Option<String>, byte: u8) {
    if let Some(w) = word { w.push(byte as char); }
}

fn parse_u32(s: &str) -> Option<u32> {
    let mut result: u32 = 0;
    for c in s.chars() {
        let d = c.to_digit(10)?;
        result = result.checked_mul(10)?.checked_add(d)?;
    }
    Some(result)
}
