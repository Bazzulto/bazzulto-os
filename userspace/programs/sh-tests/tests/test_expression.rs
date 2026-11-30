// sh-tests/tests/test_expression.rs — unit tests for sh/test_expression.rs

extern crate alloc;

#[path = "../../sh/src/test_expression.rs"]
mod test_expression;

/// Files of the fake tree: `file` is a non-empty regular file, `dir` a
/// directory, `empty` an empty file, `link` a symbolic link to `file`.
fn file_test(operator: u8, path: &str) -> bool {
    match (operator, path) {
        (b'e', "file" | "dir" | "empty" | "link") => true,
        (b'f', "file" | "empty" | "link") => true,
        (b'd', "dir") => true,
        (b's', "file" | "link") => true,
        (b'r', "file" | "dir") => true,
        (b'w', "file") => true,
        (b'x', "dir") => true,
        (b'L', "link") => true,
        _ => false,
    }
}

fn check(operands: &[&str]) -> Result<bool, &'static str> {
    let operands: Vec<String> = operands.iter().map(|operand| operand.to_string()).collect();
    test_expression::evaluate(&operands, &file_test)
}

#[test]
fn no_operand_and_single_operand() {
    assert_eq!(check(&[]), Ok(false));
    assert_eq!(check(&[""]), Ok(false));
    assert_eq!(check(&["text"]), Ok(true));
    assert_eq!(check(&["-n"]), Ok(true));
    assert_eq!(check(&["!"]), Ok(true));
}

#[test]
fn string_operators() {
    assert_eq!(check(&["-z", ""]), Ok(true));
    assert_eq!(check(&["-n", ""]), Ok(false));
    assert_eq!(check(&["a", "=", "a"]), Ok(true));
    assert_eq!(check(&["a", "!=", "a"]), Ok(false));
    assert_eq!(check(&["a", "<", "b"]), Ok(true));
    assert_eq!(check(&["a", ">", "b"]), Ok(false));
    assert_eq!(check(&["-n", "=", "-n"]), Ok(true));
}

#[test]
fn integer_operators() {
    assert_eq!(check(&["3", "-eq", "3"]), Ok(true));
    assert_eq!(check(&["3", "-ne", "3"]), Ok(false));
    assert_eq!(check(&["-2", "-lt", "1"]), Ok(true));
    assert_eq!(check(&["2", "-le", "2"]), Ok(true));
    assert_eq!(check(&["2", "-gt", "10"]), Ok(false));
    assert_eq!(check(&["10", "-ge", "010"]), Ok(true));
    assert_eq!(check(&["x", "-eq", "1"]), Err("integer expression expected"));
}

#[test]
fn file_operators() {
    assert_eq!(check(&["-e", "file"]), Ok(true));
    assert_eq!(check(&["-e", "missing"]), Ok(false));
    assert_eq!(check(&["-f", "dir"]), Ok(false));
    assert_eq!(check(&["-d", "dir"]), Ok(true));
    assert_eq!(check(&["-s", "empty"]), Ok(false));
    assert_eq!(check(&["-r", "file"]), Ok(true));
    assert_eq!(check(&["-w", "dir"]), Ok(false));
    assert_eq!(check(&["-x", "dir"]), Ok(true));
    assert_eq!(check(&["-L", "link"]), Ok(true));
    assert_eq!(check(&["-h", "file"]), Ok(false));
    assert_eq!(check(&["-p", "file"]), Ok(false));
}

#[test]
fn logical_operators() {
    assert_eq!(check(&["!", "-f", "dir"]), Ok(true));
    assert_eq!(check(&["!", "a", "=", "a"]), Ok(false));
    assert_eq!(check(&["-f", "file", "-a", "-d", "dir"]), Ok(true));
    assert_eq!(check(&["-f", "dir", "-o", "-d", "dir"]), Ok(true));
    assert_eq!(check(&["a", "=", "b", "-o", "c", "=", "c", "-a", "-z", "x"]), Ok(false));
    assert_eq!(check(&["a", "b"]), Err("too many arguments"));
}
