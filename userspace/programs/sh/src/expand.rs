// sh/expand.rs — POSIX §2.6 Word Expansions
//
// Spec: https://pubs.opengroup.org/onlinepubs/9799919799.2024edition/utilities/sh.html
//
// Order of expansion (§2.6):
//   1. Tilde expansion          (§2.6.1)   — implemented
//   2. Parameter expansion      (§2.6.2)   — implemented
//   3. Command substitution     (§2.6.3)   — implemented ($() and `...`)
//   4. Arithmetic expansion     (§2.6.4)   — implemented ($((...)))
//   5. Field splitting          (§2.6.5)   — implemented
//   6. Pathname expansion       (§2.6.6)   — implemented (directories read through crate::list_directory)
//   7. Quote removal            (§2.6.7)   — implemented
//
// Public entry point:
//   expand_word(word, state) -> Vec<String>
//     Applies steps 1-7 and returns the resulting fields.
//     Usually one field; multiple fields result from $@ or IFS field splitting.
//
// Design notes:
//   The expander works on a "marked string" internally: a sequence of
//   `Piece` values that track whether each segment came from a quoted context
//   (which prevents field splitting and pathname expansion on that segment).
//   This avoids re-scanning the string for quote marks after expansion.

extern crate alloc;

use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::ShellState;
use crate::vars::{expand_special, is_valid_name, format_u32, parse_integer};

// ---------------------------------------------------------------------------
// Piece — internal expansion unit
// ---------------------------------------------------------------------------

/// A piece of an expanded word, tagged with quoting status.
///
/// Quoted pieces are not subject to field splitting or pathname expansion.
#[derive(Debug)]
struct Piece {
    text:   String,
    quoted: bool,
    /// Ends the current field: separates the parameters of a quoted `$@`.
    field_break: bool,
}

impl Piece {
    fn literal(s: &str) -> Self { Piece { text: s.to_string(), quoted: false, field_break: false } }
    fn quoted(s: &str)  -> Self { Piece { text: s.to_string(), quoted: true, field_break: false } }
    // The space is what joins the parameters where no splitting happens.
    fn field_break() -> Self { Piece { text: " ".to_string(), quoted: true, field_break: true } }
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Expand a single word through all §2.6 stages.
///
/// Returns a `Vec<String>` of fields (usually one).
/// An empty `Vec` is possible if the word expands to nothing and field
/// splitting produces no fields.
pub fn expand_word(word: &str, state: &mut ShellState) -> Vec<String> {
    // §2.5.2: "$@" with no positional parameters produces no field.
    // ponytail: only the whole-word form; "x$@y" with no parameters still
    // gives "xy", which is also what POSIX asks for.
    if word == "\u{2}$@\u{2}" && state.positional_params.is_empty() {
        return Vec::new();
    }
    // Stage 1-4: produce a list of Pieces.
    let pieces = expand_to_pieces(word, state, false);

    // Stage 5: field splitting on unquoted pieces.
    let fields = field_split(escape_for_pathname_expansion(pieces), state);

    // Stage 6 and 7: pathname expansion, then removal of the pattern escapes
    // that stand for the original quoting.
    let mut expanded: Vec<String> = Vec::new();
    for field in fields {
        if has_pattern_characters(&field) {
            let matches = pathname_expand(&field);
            if !matches.is_empty() {
                expanded.extend(matches);
                continue;
            }
        }
        expanded.push(remove_pattern_escapes(&field));
    }
    expanded
}

/// Like `expand_word`, but the result is always a single string (no field
/// splitting). Used for filenames in redirects and for assignment values.
pub fn expand_word_nosplit(word: &str, state: &mut ShellState) -> String {
    let pieces = expand_to_pieces(word, state, false);
    pieces.into_iter().map(|p| p.text).collect::<String>()
}

// ---------------------------------------------------------------------------
// Stage 1–4: expand to pieces
// ---------------------------------------------------------------------------

/// Process a word string through tilde, parameter, command-substitution
/// (stub), and arithmetic (stub) expansions, producing a list of Pieces.
///
/// `inside_double_quote`: when true, field splitting rules differ for $@ / $*.
fn expand_to_pieces(word: &str, state: &mut ShellState, inside_double_quote: bool) -> Vec<Piece> {
    let bytes = word.as_bytes();
    let len = bytes.len();
    let mut pieces: Vec<Piece> = Vec::new();

    // Buffer for the current unquoted literal segment.
    let mut literal_buf = String::new();

    // Helper: flush the current literal buffer as an unquoted piece.
    // Inside a QUOTE_DOUBLE region everything is exempt from field splitting.
    let mut in_double_quote = inside_double_quote;

    macro_rules! flush_literal {
        () => {
            if !literal_buf.is_empty() {
                pieces.push(Piece { text: literal_buf.clone(), quoted: in_double_quote, field_break: false });
                literal_buf.clear();
            }
        };
    }

    // §2.6.1 Tilde expansion: only at the start of a word, or after an
    // unquoted '=' or ':' in an assignment context.
    let word = if word.starts_with('~') {
        let expanded = expand_tilde(word, state);
        if expanded != word {
            // Tilde was expanded: the result is a quoted piece (§2.6.1:
            // "treated as if quoted to prevent field splitting / pathname
            // expansion").
            pieces.push(Piece::quoted(&expanded));
            return pieces; // tilde expansion replaces the whole word
        }
        word
    } else {
        word
    };

    let bytes = word.as_bytes();
    let len = bytes.len();
    let mut index = 0usize;

    while index < len {
        let byte = bytes[index];

        match byte {
            // -----------------------------------------------------------------
            // $ — parameter expansion, command substitution, arithmetic
            // -----------------------------------------------------------------
            // Quote markers left by the lexer (see lexer.rs "Quote markers").
            0x01 => {
                let end = bytes[index + 1..].iter().position(|&b| b == 0x01)
                    .map_or(len, |offset| index + 1 + offset);
                flush_literal!();
                pieces.push(Piece::quoted(&word[index + 1..end]));
                index = end + 1;
            }
            0x02 => {
                flush_literal!();
                in_double_quote = !in_double_quote;
                // `""` still produces an (empty) field.
                pieces.push(Piece::quoted(""));
                index += 1;
            }
            0x03 => {
                let end = index + 1 + word[index + 1..].chars().next().map_or(0, char::len_utf8);
                flush_literal!();
                pieces.push(Piece::quoted(&word[index + 1..end]));
                index = end;
            }

            // §2.5.2: inside double quotes `$@` gives one field per parameter.
            b'$' if in_double_quote && bytes.get(index + 1) == Some(&b'@') => {
                flush_literal!();
                for (position, parameter) in state.positional_params.iter().enumerate() {
                    if position > 0 { pieces.push(Piece::field_break()); }
                    pieces.push(Piece::quoted(parameter));
                }
                index += 2;
            }

            // ${...} may give several pieces: the word of `${x:-word}`
            // keeps its own quoting (§2.6.2).
            b'$' if bytes.get(index + 1) == Some(&b'{') => {
                let (braced_pieces, consumed) = expand_braced(bytes, index, state, in_double_quote);
                flush_literal!();
                for mut piece in braced_pieces {
                    piece.quoted |= in_double_quote;
                    pieces.push(piece);
                }
                index += consumed;
            }

            b'$' => {
                let (piece, consumed) = expand_dollar(bytes, index, state, in_double_quote);
                flush_literal!();
                if let Some(mut p) = piece {
                    p.quoted |= in_double_quote;
                    pieces.push(p);
                }
                index += consumed;
            }

            // -----------------------------------------------------------------
            // ` — command substitution (§2.6.3)
            // -----------------------------------------------------------------
            b'`' => {
                // Find the matching closing backtick.
                let mut j = index + 1;
                while j < bytes.len() && bytes[j] != b'`' {
                    if bytes[j] == b'\\' { j += 1; } // skip backslash-escaped char
                    j += 1;
                }
                let cmd_text = core::str::from_utf8(&bytes[index+1..j]).unwrap_or("");
                flush_literal!();
                let sub_fn = state.command_sub_fn;
                let result = sub_fn(cmd_text, state);
                pieces.push(Piece { text: result, quoted: in_double_quote, field_break: false });
                index = if j < bytes.len() { j + 1 } else { j }; // skip closing `
            }

            // -----------------------------------------------------------------
            // Regular character — accumulate into literal buffer.
            // -----------------------------------------------------------------
            _ => {
                let character = word[index..].chars().next().unwrap_or(byte as char);
                literal_buf.push(character);
                index += character.len_utf8();
            }
        }
    }

    flush_literal!();
    pieces
}

// ---------------------------------------------------------------------------
// §2.6.1 Tilde expansion
// ---------------------------------------------------------------------------

/// Expand a tilde-prefix at the start of `word`.
///
/// Rules:
///   `~`        → value of $HOME (unspecified if HOME unset; we return "~")
///   `~/path`   → $HOME/path
///   `~user`    → unspecified (no passwd database); return unchanged.
///   `~user/p`  → unspecified; return unchanged.
pub(crate) fn expand_tilde(word: &str, state: &ShellState) -> String {
    debug_assert!(word.starts_with('~'));

    // Find the end of the tilde-prefix (first unquoted slash or end of word).
    let after_tilde = &word[1..];
    let slash_pos = after_tilde.find('/');

    let login_name = match slash_pos {
        Some(p) => &after_tilde[..p],
        None    => after_tilde,
    };

    let suffix = match slash_pos {
        Some(p) => &after_tilde[p..], // includes the leading slash
        None    => "",
    };

    if login_name.is_empty() {
        // `~` or `~/path` — use $HOME.
        let home = state.vars.get("HOME").unwrap_or("");
        if home.is_empty() {
            return word.to_string(); // HOME unset or empty — unspecified
        }
        // §2.6.1: if suffix starts with '/' and home ends with '/', omit
        // the trailing slash from home.
        let home = home.trim_end_matches('/');
        let mut result = String::from(home);
        result.push_str(suffix);
        return result;
    }

    // `~user` — no user database; return unchanged.
    word.to_string()
}

// ---------------------------------------------------------------------------
// §2.6.2 Parameter expansion — $... and ${...}
// ---------------------------------------------------------------------------

/// Process a `$` at `bytes[start]`.
///
/// Returns `(Option<Piece>, bytes_consumed)`.
/// `bytes_consumed` includes the `$` itself.
fn expand_dollar(
    bytes: &[u8],
    start: usize,
    state: &mut ShellState,
    _inside_double_quote: bool,
) -> (Option<Piece>, usize) {
    let len = bytes.len();
    let next = if start + 1 < len { bytes[start + 1] } else { 0 };

    match next {
        // ${...} — braced parameter expansion (here only from arithmetic,
        // `$((${x} + 1))`; words go through `expand_to_pieces`).
        b'{' => {
            let (pieces, consumed) = expand_braced(bytes, start, state, false);
            (Some(Piece::literal(&pieces_text(&pieces))), consumed)
        }

        // $((...)) — arithmetic expansion (§2.6.4).
        // $(...) — command substitution (§2.6.3).
        b'(' => {
            // Check for $((...)) — double paren = arithmetic.
            if bytes.get(start + 2) == Some(&b'(') {
                // Skip past the outer '(' to find the content of ((...))
                // skip_paren_group starting at `start+1` includes the outer `(`
                // and returns the inner bytes; then we need to strip one more layer.
                let (outer_inner, outer_consumed) = skip_paren_group(bytes, start + 1);
                // outer_inner is the bytes of `(...expr...)` without the outer parens.
                // We need the inner expression (strip leading '(' and trailing ')').
                let arith_expr = if outer_inner.len() >= 2 {
                    core::str::from_utf8(&outer_inner[1..outer_inner.len()-1]).unwrap_or("")
                } else {
                    ""
                };
                let result = arithmetic_expand(arith_expr, state);
                let result_str = format_i64(result);
                (Some(Piece::quoted(&result_str)), 1 + outer_consumed)
            } else {
                // $(...) — command substitution.
                let (inner_bytes, consumed) = skip_paren_group(bytes, start + 1);
                let cmd_text = core::str::from_utf8(inner_bytes).unwrap_or("");
                // Copy the fn pointer to avoid double-borrow of state.
                let sub_fn = state.command_sub_fn;
                let result = sub_fn(cmd_text, state);
                (Some(Piece::literal(&result)), 1 + consumed)
            }
        }

        // $@ $* $# $? $- $$ $! $0
        b'@' | b'*' | b'#' | b'?' | b'-' | b'$' | b'!' | b'0' => {
            let ch = next as char;
            let value = expand_special(ch, state);
            // $@ and $* may produce multiple fields — handled by field_split
            // via the quoted=false tag.
            (Some(Piece::literal(&value)), 2)
        }

        // $1–$9 — single-digit positional parameter.
        b'1'..=b'9' => {
            let n = (next - b'0') as usize;
            let value = state.positional_params.get(n - 1)
                .cloned()
                .unwrap_or_default();
            (Some(Piece::literal(&value)), 2)
        }

        // $NAME — unbraced variable name.
        c if c == b'_' || c.is_ascii_alphabetic() => {
            // Consume the longest valid name.
            let name_start = start + 1;
            let mut name_end = name_start;
            while name_end < len
                && (bytes[name_end] == b'_' || bytes[name_end].is_ascii_alphanumeric())
            {
                name_end += 1;
            }
            let name = core::str::from_utf8(&bytes[name_start..name_end]).unwrap_or("");
            let value = get_param_value(name, state);
            (Some(Piece::literal(&value)), name_end - start)
        }

        // $ followed by space, tab, newline, or end — literal '$' (§2.6).
        b' ' | b'\t' | b'\n' | 0 => {
            (Some(Piece::literal("$")), 1)
        }

        // Unspecified by POSIX — treat as literal '$'.
        _ => (Some(Piece::literal("$")), 1),
    }
}

// ---------------------------------------------------------------------------
// §2.6.2 Braced parameter expansion: ${...}
// ---------------------------------------------------------------------------

/// `${...}` at `bytes[start]`: its pieces and the bytes it takes. The value
/// of a parameter is an unquoted piece, so outside double quotes it is
/// field-split and globbed like `$x` (§2.6.5); the caller marks it quoted
/// inside double quotes.
fn expand_braced(bytes: &[u8], start: usize, state: &mut ShellState, in_double_quote: bool) -> (Vec<Piece>, usize) {
    // bytes[start] = '$', bytes[start+1] = '{'
    let inner_start = start + 2; // first char after '{'

    let close = match find_close_brace(bytes, inner_start) {
        Some(pos) => pos,
        None => {
            // Unterminated ${: return literal '${'
            return (alloc::vec![Piece::literal("${")], 2);
        }
    };

    let inner = core::str::from_utf8(&bytes[inner_start..close]).unwrap_or("");
    let consumed = close + 1 - start; // includes '$', '{', inner, '}'

    // §2.6.2: ${#parameter} — string length.
    if inner.starts_with('#') {
        let param = &inner[1..];
        if param.is_empty() {
            // ${#} — number of positional params (same as $#).
            let n = format_u32(state.positional_params.len() as u32);
            return (alloc::vec![Piece::quoted(&n)], consumed);
        }
        let value = get_param_value(param, state);
        let length = format_u32(value.chars().count() as u32);
        return (alloc::vec![Piece::quoted(&length)], consumed);
    }

    // Detect operator: :-, :=, :?, :+, -, =, ?, +, %, %%, #, ##
    // Find the operator position within inner.
    if let Some((param, op, word)) = parse_param_op(inner) {
        return (expand_param_op(param, op, word, state, in_double_quote), consumed);
    }

    // Simple ${parameter} — substitute value.
    let value = get_param_value(inner, state);
    (alloc::vec![Piece::literal(&value)], consumed)
}

/// The text of `pieces` joined, for a place that takes one string: an
/// assignment, a message, an arithmetic operand.
fn pieces_text(pieces: &[Piece]) -> String {
    pieces.iter().map(|piece| piece.text.as_str()).collect()
}

// ---------------------------------------------------------------------------
// §2.6.2 Parameter operator parsing and evaluation
// ---------------------------------------------------------------------------

/// Parse `inner` (the content of `${...}`) into `(param, op, word)`.
///
/// Operators: `:-` `:=` `:?` `:+` `-` `=` `?` `+` `%` `%%` `#` `##`
fn parse_param_op(inner: &str) -> Option<(&str, &str, &str)> {
    // Scan for operator characters: : - = ? + % #
    let bytes = inner.as_bytes();
    let mut i = 0usize;

    // The parameter name is the longest valid name or special parameter char.
    // Special single-char params: @ * # ? - $ ! 0-9
    if !bytes.is_empty() && is_special_param_char(bytes[0]) {
        i = 1;
    } else {
        while i < bytes.len()
            && (bytes[i] == b'_' || bytes[i].is_ascii_alphanumeric())
        {
            i += 1;
        }
    }

    if i >= bytes.len() {
        return None; // no operator
    }

    let param = &inner[..i];
    let rest  = &inner[i..];

    // Two-char operators first.
    if rest.starts_with(":-") { return Some((param, ":-", &rest[2..])); }
    if rest.starts_with(":=") { return Some((param, ":=", &rest[2..])); }
    if rest.starts_with(":?") { return Some((param, ":?", &rest[2..])); }
    if rest.starts_with(":+") { return Some((param, ":+", &rest[2..])); }
    if rest.starts_with("%%") { return Some((param, "%%", &rest[2..])); }
    if rest.starts_with("##") { return Some((param, "##", &rest[2..])); }

    // Single-char operators.
    if rest.starts_with('-') { return Some((param, "-",  &rest[1..])); }
    if rest.starts_with('=') { return Some((param, "=",  &rest[1..])); }
    if rest.starts_with('?') { return Some((param, "?",  &rest[1..])); }
    if rest.starts_with('+') { return Some((param, "+",  &rest[1..])); }
    if rest.starts_with('%') { return Some((param, "%",  &rest[1..])); }
    if rest.starts_with('#') { return Some((param, "#",  &rest[1..])); }

    None
}

/// Evaluate a `${param op word}` expression (§2.6.2).
///
/// `word` is not expanded here — POSIX requires it to be expanded only when
/// needed ("word shall be subjected to tilde expansion, parameter expansion,
/// command substitution, arithmetic expansion, and quote removal").
/// For v1.0 we expand word as a simple literal (no recursive expansion yet).
/// Full recursive expansion will be added when §2.6.3/§2.6.4 arrive.
/// §2.6.2: "word shall be subjected to tilde expansion, parameter expansion,
/// command substitution, and arithmetic expansion", and only when it is
/// used: `${x:-$(cmd)}` runs `cmd` only if `x` is unset or null. The word's
/// quoting survives in its pieces, so `${x:-"a  b"}` is one field and
/// `${x:-a b}` two. A pattern word (`%`, `#`) becomes a pattern whose quoted
/// characters match literally.
fn expand_param_op(
    param: &str,
    op: &str,
    word: &str,
    state: &mut ShellState,
    in_double_quote: bool,
) -> Vec<Piece> {
    // Get parameter value and set/null status.
    let (is_set, is_null, value) = {
        let v = get_param_value_opt(param, state);
        match v {
            None    => (false, true,  String::new()),
            Some(s) if s.is_empty() => (true, true, s),
            Some(s) => (true, false, s),
        }
    };
    // The `:` forms also treat a null value as unset.
    let missing = !is_set || (is_null && op.starts_with(':'));
    let value_piece = |value: String| alloc::vec![Piece::literal(&value)];

    match op {
        // ${param:-word} / ${param-word}: the word if missing, else the value.
        ":-" | "-" => if missing { expand_to_pieces(word, state, in_double_quote) } else { value_piece(value) },

        // ${param:=word} / ${param=word}: if missing, assign the expanded word
        // and substitute the parameter's new value.
        ":=" | "=" => {
            if !missing { return value_piece(value); }
            let assigned = pieces_text(&expand_to_pieces(word, state, in_double_quote));
            if is_valid_name(param) {
                let _ = state.vars.set(param, &assigned);
            } else {
                crate::write_err("sh: ");
                crate::write_err(param);
                crate::write_err(": cannot assign in this way\n");
                crate::expansion_error(state);
            }
            value_piece(assigned)
        }

        // ${param:?word} / ${param?word}: if missing, write word (or a
        // default message) and fail: an expansion error.
        ":?" | "?" => {
            if !missing { return value_piece(value); }
            let message = pieces_text(&expand_to_pieces(word, state, true));
            crate::write_err("sh: ");
            crate::write_err(param);
            crate::write_err(": ");
            crate::write_err(if !message.is_empty() {
                &message
            } else if op == ":?" {
                "parameter null or not set"
            } else {
                "parameter not set"
            });
            crate::write_err("\n");
            crate::expansion_error(state);
            Vec::new()
        }

        // ${param:+word} / ${param+word}: the word unless missing, else null.
        ":+" | "+" => if missing { Vec::new() } else { expand_to_pieces(word, state, in_double_quote) },

        // ${param%word} ${param%%word} ${param#word} ${param##word}: remove
        // the smallest / largest suffix / prefix that matches the pattern.
        "%" | "%%" | "#" | "##" => {
            let pattern = pieces_text(&escape_for_pathname_expansion(expand_to_pieces(word, state, false)));
            value_piece(match op {
                "%"  => remove_suffix(&value, &pattern, false),
                "%%" => remove_suffix(&value, &pattern, true),
                "#"  => remove_prefix(&value, &pattern, false),
                _    => remove_prefix(&value, &pattern, true),
            })
        }

        _ => value_piece(value),
    }
}

// ---------------------------------------------------------------------------
// §2.6.2 Helper: get parameter value
// ---------------------------------------------------------------------------

/// Get the current value of a named parameter or special parameter.
/// Returns empty string if unset (same as POSIX unset-without-:u behavior).
/// With `set -u` an unset variable is an expansion error (§2.8.1): a
/// non-interactive shell exits (running its EXIT trap), the interactive one
/// fails the command.
fn get_param_value(param: &str, state: &mut ShellState) -> String {
    let opt = get_param_value_opt(param, state);
    if opt.is_none() && state.option_nounset {
        crate::write_err("sh: ");
        crate::write_err(param);
        crate::write_err(": unbound variable\n");
        crate::expansion_error(state);
    }
    opt.unwrap_or_default()
}

/// Like `get_param_value` but returns None if unset (for :- := :? etc.).
fn get_param_value_opt(param: &str, state: &ShellState) -> Option<String> {
    // Positional parameters first, one digit or more: ${1%x}, ${10:-y}.
    // `expand_special` knows only `0` of the digits.
    if !param.is_empty() && param.chars().all(|c| c.is_ascii_digit()) {
        if let Ok(n) = param.parse::<usize>() {
            if n == 0 {
                // ${0} — unspecified per spec; we return shell name.
                return Some(state.shell_name.clone());
            }
            return state.positional_params.get(n - 1).cloned();
        }
    }

    // Single-character special parameters.
    if param.len() == 1 {
        let ch = param.chars().next().unwrap();
        if is_special_param_char(ch as u8) {
            return Some(expand_special(ch, state));
        }
    }

    // Named variable.
    state.vars.get(param).map(|s| s.to_string())
}

fn is_special_param_char(b: u8) -> bool {
    matches!(b, b'@' | b'*' | b'#' | b'?' | b'-' | b'$' | b'!' | b'0'..=b'9')
}

// ---------------------------------------------------------------------------
// §2.6.2 Pattern matching for % %% # ## (§2.14 Pattern Matching Notation)
// ---------------------------------------------------------------------------

/// Remove the smallest (`largest=false`) or largest (`largest=true`) suffix
/// of `value` that matches `pattern`.
///
/// Pattern matching notation (§2.14): `*` = any string, `?` = any char,
/// `[...]` = character class. We implement `*` and `?` only for now.
fn remove_suffix(value: &str, pattern: &str, largest: bool) -> String {
    let chars: Vec<char> = value.chars().collect();
    let n = chars.len();

    if largest {
        // Largest suffix: try from the beginning of the string.
        for start in 0..=n {
            let suffix: String = chars[start..].iter().collect();
            if glob_match(pattern, &suffix) {
                return chars[..start].iter().collect();
            }
        }
    } else {
        // Smallest suffix: try from the end of the string.
        for start in (0..=n).rev() {
            let suffix: String = chars[start..].iter().collect();
            if glob_match(pattern, &suffix) {
                return chars[..start].iter().collect();
            }
        }
    }
    value.to_string() // no match: return unchanged
}

/// Remove the smallest or largest prefix of `value` matching `pattern`.
fn remove_prefix(value: &str, pattern: &str, largest: bool) -> String {
    let chars: Vec<char> = value.chars().collect();
    let n = chars.len();

    if largest {
        // Largest prefix: try from the end.
        for end in (0..=n).rev() {
            let prefix: String = chars[..end].iter().collect();
            if glob_match(pattern, &prefix) {
                return chars[end..].iter().collect();
            }
        }
    } else {
        // Smallest prefix: try from the beginning.
        for end in 0..=n {
            let prefix: String = chars[..end].iter().collect();
            if glob_match(pattern, &prefix) {
                return chars[end..].iter().collect();
            }
        }
    }
    value.to_string()
}

/// Pattern match (§2.13): `*`, `?`, `[...]` and backslash escapes.
/// Returns true if `pattern` matches the entire string `s`.
fn glob_match(pattern: &str, s: &str) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = s.chars().collect();
    glob_match_inner(&pat, &text)
}

fn glob_match_inner(pat: &[char], text: &[char]) -> bool {
    match (pat.first(), text.first()) {
        (None, None)    => true,
        (None, Some(_)) => false,
        (Some(&'*'), _) => {
            // '*' matches zero or more characters.
            // Try matching the rest of the pattern at every position in text.
            for skip in 0..=text.len() {
                if glob_match_inner(&pat[1..], &text[skip..]) {
                    return true;
                }
            }
            false
        }
        (Some(&'?'), Some(_)) => glob_match_inner(&pat[1..], &text[1..]),
        // §2.13.1: a backslash makes the next pattern character literal.
        (Some(&'\\'), _) if pat.len() > 1 => {
            text.first() == Some(&pat[1]) && glob_match_inner(&pat[2..], &text[1..])
        }
        // Bracket expression `[...]` (§2.13.1).
        (Some(&'['), Some(&tc)) => {
            // Find the closing `]`, respecting `[!...]` negation and `[]...]` literal `]`.
            let mut j = 1usize;
            let negate = pat.get(j) == Some(&'!') || pat.get(j) == Some(&'^');
            if negate { j += 1; }
            // Allow `]` as first char in bracket expression.
            if pat.get(j) == Some(&']') { j += 1; }
            while j < pat.len() && pat[j] != ']' { j += 1; }
            let bracket_content = if j < pat.len() { &pat[1..j] } else { return false };
            let start = if negate { 1 } else { 0 };
            let chars = &bracket_content[start..];

            let mut matched_in_bracket = false;
            let mut k = 0usize;
            while k < chars.len() {
                if k + 2 < chars.len() && chars[k + 1] == '-' {
                    // Range: c1-c2
                    if tc >= chars[k] && tc <= chars[k + 2] {
                        matched_in_bracket = true;
                    }
                    k += 3;
                } else {
                    if tc == chars[k] { matched_in_bracket = true; }
                    k += 1;
                }
            }

            let char_matched = if negate { !matched_in_bracket } else { matched_in_bracket };
            if char_matched {
                // +2: skip `[` and `]`
                glob_match_inner(&pat[j + 1..], &text[1..])
            } else {
                false
            }
        }
        (Some(p), Some(t))    => p == t && glob_match_inner(&pat[1..], &text[1..]),
        (Some(_), None)       => false,
    }
}

/// POSIX §2.13 Pattern matching: test whether `pattern` matches the full string `subject`.
///
/// Supports `*` (any sequence), `?` (any single char), `[...]` character classes
/// (including ranges, negation with `!` or `^`, and backslash escaping).
pub fn pattern_matches(pattern: &str, subject: &str) -> bool {
    glob_match(pattern, subject)
}

// ---------------------------------------------------------------------------
// §2.6.6 Pathname expansion
// ---------------------------------------------------------------------------
//
// Fields lose their Piece structure in field splitting, so quoting is carried
// into this stage as backslash escapes in front of pattern characters.

fn is_pattern_character(character: char) -> bool {
    matches!(character, '*' | '?' | '[' | ']' | '\\')
}

fn escape_for_pathname_expansion(pieces: Vec<Piece>) -> Vec<Piece> {
    pieces.into_iter().map(|piece| {
        let mut text = String::with_capacity(piece.text.len());
        for character in piece.text.chars() {
            let literal = if piece.quoted { is_pattern_character(character) } else { character == '\\' };
            if literal { text.push('\\'); }
            text.push(character);
        }
        Piece { text, ..piece }
    }).collect()
}

fn remove_pattern_escapes(field: &str) -> String {
    let mut result = String::with_capacity(field.len());
    let mut characters = field.chars();
    while let Some(character) = characters.next() {
        if character == '\\' {
            if let Some(escaped) = characters.next() { result.push(escaped); }
        } else {
            result.push(character);
        }
    }
    result
}

/// True if `field` has an unquoted `*`, `?` or a complete `[...]`.
fn has_pattern_characters(field: &str) -> bool {
    let mut open_bracket = false;
    let mut characters = field.chars();
    while let Some(character) = characters.next() {
        match character {
            '\\' => { characters.next(); }
            '*' | '?' => return true,
            '[' => open_bracket = true,
            ']' if open_bracket => return true,
            _ => {}
        }
    }
    false
}

/// Paths that match `pattern`, sorted; empty when nothing matches.
fn pathname_expand(pattern: &str) -> Vec<String> {
    let (mut candidates, relative_pattern) = match pattern.strip_prefix('/') {
        Some(rest) => (alloc::vec![String::from("/")], rest),
        None       => (alloc::vec![String::new()], pattern),
    };
    let components: Vec<&str> = relative_pattern.split('/').collect();
    let mut matched_a_pattern = false;

    for (index, component) in components.iter().enumerate() {
        let is_last = index + 1 == components.len();
        let mut next: Vec<String> = Vec::new();
        for base in &candidates {
            let directory = if base.is_empty() { "." } else { base.as_str() };
            if component.is_empty() {
                // A trailing slash only keeps directories.
                if !is_last || crate::list_directory(directory).is_some() {
                    next.push(base.clone());
                }
            } else if has_pattern_characters(component) {
                let mut names = crate::list_directory(directory).unwrap_or_default();
                names.sort();
                for name in names {
                    // §2.13.3: a leading period is matched only explicitly.
                    if name.starts_with('.') && !component.starts_with('.') { continue; }
                    if glob_match(component, &name) {
                        next.push(alloc::format!("{}{}", base, name));
                    }
                }
            } else {
                let name = remove_pattern_escapes(component);
                let exists = !matched_a_pattern || name == "." || name == ".."
                    || crate::list_directory(directory).map_or(false, |names| names.contains(&name));
                if exists {
                    next.push(alloc::format!("{}{}", base, name));
                }
            }
        }
        matched_a_pattern |= has_pattern_characters(component);
        if !is_last {
            for path in next.iter_mut() {
                if !path.ends_with('/') { path.push('/'); }
            }
        }
        candidates = next;
    }

    if !matched_a_pattern { return Vec::new(); }
    candidates.sort();
    candidates
}

// ---------------------------------------------------------------------------
// §2.6.5 Field splitting
// ---------------------------------------------------------------------------

/// Split a list of pieces into fields using IFS (§2.6.5).
///
/// Quoted pieces are never split.
/// Unquoted pieces are split on IFS characters.
///
/// IFS whitespace (space, tab, newline): sequences of IFS whitespace at the
/// beginning or end of the unquoted result are discarded.
/// IFS non-whitespace: each occurrence delimits a field; adjacent
/// non-whitespace chars each produce a delimiter (no merging).
fn field_split(pieces: Vec<Piece>, state: &ShellState) -> Vec<String> {
    // Get IFS: default is <space><tab><newline> if unset (§2.5.3).
    let ifs = match state.vars.get("IFS") {
        Some(v) => v,
        None    => " \t\n",
    };
    // An empty IFS leaves no delimiter, so no field splitting occurs (§2.6.5).
    let ifs_chars: Vec<char> = ifs.chars().collect();

    // Separate IFS into whitespace and non-whitespace sets (§2.6.5).
    let ifs_ws: Vec<char>  = ifs_chars.iter().cloned()
        .filter(|c| *c == ' ' || *c == '\t' || *c == '\n')
        .collect();
    let ifs_nonws: Vec<char> = ifs_chars.iter().cloned()
        .filter(|c| *c != ' ' && *c != '\t' && *c != '\n')
        .collect();

    let mut fields: Vec<String> = Vec::new();
    let mut current_field = String::new();
    let mut in_field = false;
    let mut last_was_nonws_delim = false;

    for piece in pieces {
        if piece.field_break {
            fields.push(core::mem::take(&mut current_field));
            in_field = false;
            last_was_nonws_delim = false;
            continue;
        }
        if piece.quoted {
            // Quoted: append verbatim, starts/continues a field.
            current_field.push_str(&piece.text);
            in_field = true;
            last_was_nonws_delim = false;
            continue;
        }

        // Unquoted: scan character by character.
        for ch in piece.text.chars() {
            let is_ifs_ws    = ifs_ws.contains(&ch);
            let is_ifs_nonws = ifs_nonws.contains(&ch);

            if is_ifs_nonws {
                // Non-whitespace IFS: always a delimiter.
                // A leading IFS non-whitespace after IFS whitespace produces
                // an empty field (§2.6.5).
                fields.push(core::mem::take(&mut current_field));
                in_field = false;
                last_was_nonws_delim = true;
            } else if is_ifs_ws {
                // IFS whitespace: flushes the current field if in one.
                if in_field {
                    fields.push(core::mem::take(&mut current_field));
                    in_field = false;
                }
                last_was_nonws_delim = false;
            } else {
                // Regular character: part of a field.
                if last_was_nonws_delim {
                    // Start a new field after a non-ws IFS delimiter.
                    // (the previous push already created an empty field entry
                    // for the delimiter; now we start the next field)
                    last_was_nonws_delim = false;
                }
                current_field.push(ch);
                in_field = true;
            }
        }
    }

    // Flush the last field.
    if in_field || !current_field.is_empty() {
        fields.push(current_field);
    }

    // Remove empty fields produced by trailing IFS whitespace at start/end,
    // but keep fields produced by non-whitespace IFS delimiters.
    // (Already handled above — leading/trailing IFS whitespace is discarded
    // by not starting a field until a non-IFS char is seen.)

    // If no fields were produced, return a single empty string if the original
    // word was a non-null expansion, or empty vec otherwise.
    // The caller (expand_word) decides what to do with an empty result.
    fields
}

// ---------------------------------------------------------------------------
// §2.6.7 Quote removal (performed implicitly by the Piece structure)
// ---------------------------------------------------------------------------
// Quote removal is already implicit: the lexer strips the quote characters
// from the word string before it reaches the expander (§2.2 quoting means
// the delimiters are consumed). The `quoted` flag on a Piece indicates that
// the content should not be further processed (field split / pathname expand).
// No additional pass is needed here.

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Find the position of the closing `}` for a `${` expression, starting at
/// `start` (the first character after `{`). Returns the index of `}`.
/// A brace inside quotes does not count: the lexer has turned the quotes
/// into markers (lexer.rs "Quote markers"), so a `QUOTE_LITERAL` or
/// `QUOTE_DOUBLE` region is skipped whole and `QUOTE_ESCAPE` skips one
/// character, as in `${x:-'}'}` or `${x:-\}}`.
fn find_close_brace(bytes: &[u8], start: usize) -> Option<usize> {
    let mut depth = 1usize;
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'{' => { depth += 1; i += 1; }
            b'}' => {
                depth -= 1;
                if depth == 0 { return Some(i); }
                i += 1;
            }
            0x03 => { i += 2; }
            marker @ (0x01 | 0x02) => {
                i += 1;
                while i < bytes.len() && bytes[i] != marker { i += 1; }
                i += 1;
            }
            _ => { i += 1; }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// §2.6.4 Arithmetic expansion: $((...))
// ---------------------------------------------------------------------------

/// Value of `$((expr))`; an invalid expression is reported and fails the command.
fn arithmetic_expand(expr: &str, state: &mut ShellState) -> i64 {
    match arithmetic_evaluate(expr, state) {
        Ok(value) => value,
        Err(message) => {
            crate::write_err("sh: arithmetic: ");
            crate::write_err(message);
            crate::write_err("\n");
            crate::expansion_error(state);
            0
        }
    }
}

/// Evaluate an arithmetic expression (§2.6.4), shared by `$((expr))` and the
/// `((expr))` command. Integers are signed 64-bit with C operator precedence.
pub fn arithmetic_evaluate(expr: &str, state: &mut ShellState) -> Result<i64, &'static str> {
    let expanded = expand_arith_vars(expr.trim(), state);
    if expanded.trim().is_empty() { return Ok(0); }
    let mut arithmetic = Arithmetic {
        bytes: expanded.as_bytes(),
        position: 0,
        state,
        skipped: 0,
        error: None,
    };
    let value = arithmetic.assignment();
    if arithmetic.peek_operator().is_some() || arithmetic.position < arithmetic.bytes.len() {
        return Err("syntax error");
    }
    match arithmetic.error {
        Some(message) => Err(message),
        None => Ok(value),
    }
}

/// Expand `$name`, `${name}` and `$(...)` inside an arithmetic expression.
fn expand_arith_vars(expr: &str, state: &mut ShellState) -> String {
    let bytes = expr.as_bytes();
    let len = bytes.len();
    let mut out = String::new();
    let mut i = 0usize;
    while i < len {
        if bytes[i] == b'$' {
            let (piece, consumed) = expand_dollar(bytes, i, state, false);
            if let Some(p) = piece {
                out.push_str(&p.text);
            }
            i += consumed;
        } else {
            out.push(bytes[i] as char);
            i += 1;
        }
    }
    out
}

/// Longest first, so that `<<=` is not read as `<` or `<<`.
const ARITHMETIC_OPERATORS: &[&str] = &[
    "<<=", ">>=",
    "**", "++", "--", "<<", ">>", "<=", ">=", "==", "!=", "&&", "||",
    "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=",
    "+", "-", "*", "/", "%", "<", ">", "&", "|", "^", "!", "~", "?", ":", "=", "(", ")",
];

const ASSIGNMENT_OPERATORS: &[&str] = &[
    "=", "+=", "-=", "*=", "/=", "%=", "&=", "|=", "^=", "<<=", ">>=",
];

fn binary_precedence(operator: &str) -> Option<u8> {
    Some(match operator {
        "||" => 1,
        "&&" => 2,
        "|" => 3,
        "^" => 4,
        "&" => 5,
        "==" | "!=" => 6,
        "<" | "<=" | ">" | ">=" => 7,
        "<<" | ">>" => 8,
        "+" | "-" => 9,
        "*" | "/" | "%" => 10,
        "**" => 11,
        _ => return None,
    })
}

struct Arithmetic<'a> {
    bytes: &'a [u8],
    position: usize,
    state: &'a mut ShellState,
    /// Non-zero while parsing an operand that must not take effect, as in
    /// the right side of `0 && x++`.
    skipped: usize,
    error: Option<&'static str>,
}

impl<'a> Arithmetic<'a> {
    fn skip_whitespace(&mut self) {
        while self.position < self.bytes.len() && self.bytes[self.position].is_ascii_whitespace() {
            self.position += 1;
        }
    }

    fn peek_operator(&mut self) -> Option<&'static str> {
        self.skip_whitespace();
        let rest = &self.bytes[self.position..];
        ARITHMETIC_OPERATORS.iter().copied().find(|operator| rest.starts_with(operator.as_bytes()))
    }

    fn take_operator(&mut self, operator: &str) -> bool {
        if self.peek_operator() == Some(operator) {
            self.position += operator.len();
            true
        } else {
            false
        }
    }

    fn fail(&mut self, message: &'static str) -> i64 {
        if self.error.is_none() { self.error = Some(message); }
        0
    }

    fn take_name(&mut self) -> Option<&'a str> {
        self.skip_whitespace();
        let start = self.position;
        let mut end = start;
        while end < self.bytes.len()
            && (self.bytes[end] == b'_' || self.bytes[end].is_ascii_alphabetic()
                || (end > start && self.bytes[end].is_ascii_digit()))
        {
            end += 1;
        }
        if end == start { return None; }
        self.position = end;
        core::str::from_utf8(&self.bytes[start..end]).ok()
    }

    fn variable(&self, name: &str) -> i64 {
        self.state.vars.get(name).and_then(parse_integer).unwrap_or(0)
    }

    fn store(&mut self, name: &str, value: i64) {
        if self.skipped == 0 && self.state.vars.set(name, &format_i64(value)).is_err() {
            self.fail("read-only variable");
        }
    }

    fn assignment(&mut self) -> i64 {
        let start = self.position;
        if let Some(name) = self.take_name() {
            if let Some(operator) = self.peek_operator().filter(|op| ASSIGNMENT_OPERATORS.contains(op)) {
                self.position += operator.len();
                let right = self.assignment();
                let value = if operator == "=" {
                    right
                } else {
                    let current = self.variable(name);
                    self.apply(&operator[..operator.len() - 1], current, right)
                };
                self.store(name, value);
                return value;
            }
        }
        self.position = start;
        self.ternary()
    }

    fn skipped_assignment(&mut self) -> i64 {
        self.skipped += 1;
        let value = self.assignment();
        self.skipped -= 1;
        value
    }

    fn ternary(&mut self) -> i64 {
        let condition = self.binary(1);
        if !self.take_operator("?") { return condition; }
        let when_true = if condition != 0 { self.assignment() } else { self.skipped_assignment() };
        if !self.take_operator(":") { return self.fail("expected ':'"); }
        let when_false = if condition != 0 { self.skipped_assignment() } else { self.assignment() };
        if condition != 0 { when_true } else { when_false }
    }

    fn binary(&mut self, minimum_precedence: u8) -> i64 {
        let mut left = self.unary();
        while let Some(operator) = self.peek_operator() {
            let precedence = match binary_precedence(operator) {
                Some(precedence) if precedence >= minimum_precedence => precedence,
                _ => break,
            };
            self.position += operator.len();
            let short_circuits = (operator == "&&" && left == 0) || (operator == "||" && left != 0);
            if short_circuits { self.skipped += 1; }
            // `**` is right-associative.
            let right = self.binary(if operator == "**" { precedence } else { precedence + 1 });
            if short_circuits { self.skipped -= 1; }
            left = match operator {
                "&&" => (left != 0 && right != 0) as i64,
                "||" => (left != 0 || right != 0) as i64,
                _ => self.apply(operator, left, right),
            };
        }
        left
    }

    fn apply(&mut self, operator: &str, left: i64, right: i64) -> i64 {
        match operator {
            "+" => left.wrapping_add(right),
            "-" => left.wrapping_sub(right),
            "*" => left.wrapping_mul(right),
            "/" | "%" if right == 0 => {
                if self.skipped == 0 { self.fail("division by zero") } else { 0 }
            }
            "/" => left.wrapping_div(right),
            "%" => left.wrapping_rem(right),
            "**" if right < 0 => self.fail("exponent less than 0"),
            "**" => left.wrapping_pow(right.min(u32::MAX as i64) as u32),
            "<<" => left.wrapping_shl(right as u32),
            ">>" => left.wrapping_shr(right as u32),
            "&" => left & right,
            "|" => left | right,
            "^" => left ^ right,
            "==" => (left == right) as i64,
            "!=" => (left != right) as i64,
            "<" => (left < right) as i64,
            "<=" => (left <= right) as i64,
            ">" => (left > right) as i64,
            ">=" => (left >= right) as i64,
            _ => self.fail("syntax error"),
        }
    }

    fn unary(&mut self) -> i64 {
        match self.peek_operator() {
            Some("!") => { self.position += 1; (self.unary() == 0) as i64 }
            Some("~") => { self.position += 1; !self.unary() }
            Some("-") => { self.position += 1; self.unary().wrapping_neg() }
            Some("+") => { self.position += 1; self.unary() }
            Some(operator @ ("++" | "--")) => {
                self.position += 2;
                let name = match self.take_name() {
                    Some(name) => name,
                    None => return self.fail("expected a variable"),
                };
                let value = self.variable(name).wrapping_add(if operator == "++" { 1 } else { -1 });
                self.store(name, value);
                value
            }
            _ => self.primary(),
        }
    }

    fn primary(&mut self) -> i64 {
        if self.take_operator("(") {
            let value = self.assignment();
            if !self.take_operator(")") { return self.fail("expected ')'"); }
            return value;
        }
        if let Some(name) = self.take_name() {
            let value = self.variable(name);
            match self.peek_operator() {
                Some(operator @ ("++" | "--")) => {
                    self.position += 2;
                    self.store(name, value.wrapping_add(if operator == "++" { 1 } else { -1 }));
                }
                _ => {}
            }
            return value;
        }
        let start = self.position;
        while self.position < self.bytes.len() && self.bytes[self.position].is_ascii_alphanumeric() {
            self.position += 1;
        }
        let literal = core::str::from_utf8(&self.bytes[start..self.position]).unwrap_or("");
        match parse_integer(literal) {
            Some(value) if !literal.is_empty() => value,
            _ => self.fail("syntax error"),
        }
    }
}

/// Format a signed 64-bit integer as a decimal string (no alloc::format! needed).
fn format_i64(n: i64) -> String {
    if n == 0 { return "0".into(); }
    let negative = n < 0;
    let mut abs = if negative { n.wrapping_neg() as u64 } else { n as u64 };
    let mut digits = [0u8; 20];
    let mut len = 0usize;
    while abs > 0 {
        digits[len] = b'0' + (abs % 10) as u8;
        abs /= 10;
        len += 1;
    }
    let mut result = String::new();
    if negative { result.push('-'); }
    for i in (0..len).rev() {
        result.push(digits[i] as char);
    }
    result
}

/// The parenthesized group that starts at `start` (the `(` position).
/// Returns `(text between the parentheses, bytes consumed including both)`.
fn skip_paren_group(bytes: &[u8], start: usize) -> (&[u8], usize) {
    let mut depth = 0usize;
    for index in start..bytes.len() {
        match bytes[index] {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 { return (&bytes[start + 1..index], index + 1 - start); }
            }
            _ => {}
        }
    }
    (&bytes[(start + 1).min(bytes.len())..], bytes.len() - start)
}
