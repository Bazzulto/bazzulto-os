// find -name pattern matching. No system calls, so the host tests include it
// with #[path].

/// Shell pattern match: `*`, `?`, `[set]`, `[!set]` and backslash escapes.
pub fn glob_match(pattern: &[u8], text: &[u8]) -> bool {
    match pattern.first() {
        None => text.is_empty(),
        Some(b'*') => (0..=text.len()).any(|skipped| glob_match(&pattern[1..], &text[skipped..])),
        Some(b'?') => !text.is_empty() && glob_match(&pattern[1..], &text[1..]),
        Some(b'[') if !text.is_empty() && bracket_match(pattern, text[0]).is_some() => {
            let (matched, consumed) = bracket_match(pattern, text[0]).unwrap_or((false, 1));
            matched && glob_match(&pattern[consumed..], &text[1..])
        }
        Some(b'\\') if pattern.len() > 1 => text.first() == Some(&pattern[1]) && glob_match(&pattern[2..], &text[1..]),
        Some(literal) => text.first() == Some(literal) && glob_match(&pattern[1..], &text[1..]),
    }
}

/// Match `character` against the bracket expression at the start of
/// `pattern`. Returns the result and the expression length, or None when the
/// bracket is not closed (it is then an ordinary character).
fn bracket_match(pattern: &[u8], character: u8) -> Option<(bool, usize)> {
    let mut index = 1;
    let negated = pattern.get(index) == Some(&b'!');
    if negated {
        index += 1;
    }
    let first_member = index;
    let mut matched = false;
    loop {
        let low = *pattern.get(index)?;
        if low == b']' && index > first_member {
            return Some((matched != negated, index + 1));
        }
        match (pattern.get(index + 1), pattern.get(index + 2)) {
            (Some(b'-'), Some(&high)) if high != b']' => {
                matched |= (low..=high).contains(&character);
                index += 3;
            }
            _ => {
                matched |= low == character;
                index += 1;
            }
        }
    }
}
