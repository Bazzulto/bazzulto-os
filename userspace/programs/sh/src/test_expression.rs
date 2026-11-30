// sh/test_expression.rs — operand evaluation for the `test` / `[` built-in
//
// Spec: POSIX.1-2024 `test` utility. File operators are answered by the
// caller so that this module has no system dependency.

extern crate alloc;

use alloc::string::String;

/// Answers a file operator (`e f d r w x s L p`) for a path.
pub type FileTest<'a> = &'a dyn Fn(u8, &str) -> bool;

const FILE_OPERATORS: &[&str] = &["-e", "-f", "-d", "-r", "-w", "-x", "-s", "-L", "-h", "-p"];
const BINARY_OPERATORS: &[&str] = &["=", "!=", "<", ">", "-eq", "-ne", "-lt", "-le", "-gt", "-ge"];

/// Evaluate the operands of `test` (without the command name or the `]`).
pub fn evaluate(operands: &[String], file_test: FileTest) -> Result<bool, &'static str> {
    if operands.is_empty() { return Ok(false); }
    let mut position = 0usize;
    let result = or_expression(operands, &mut position, file_test)?;
    if position < operands.len() { return Err("too many arguments"); }
    Ok(result)
}

fn or_expression(operands: &[String], position: &mut usize, file_test: FileTest) -> Result<bool, &'static str> {
    let mut result = and_expression(operands, position, file_test)?;
    while operands.get(*position).map(String::as_str) == Some("-o") {
        *position += 1;
        result |= and_expression(operands, position, file_test)?;
    }
    Ok(result)
}

fn and_expression(operands: &[String], position: &mut usize, file_test: FileTest) -> Result<bool, &'static str> {
    let mut result = negation(operands, position, file_test)?;
    while operands.get(*position).map(String::as_str) == Some("-a") {
        *position += 1;
        result &= negation(operands, position, file_test)?;
    }
    Ok(result)
}

fn negation(operands: &[String], position: &mut usize, file_test: FileTest) -> Result<bool, &'static str> {
    // A lone `!` is a non-empty string, not a negation.
    if operands[*position..].len() > 1 && operands[*position] == "!" && !is_binary_at(operands, *position) {
        *position += 1;
        return Ok(!negation(operands, position, file_test)?);
    }
    primary(operands, position, file_test)
}

fn is_binary_at(operands: &[String], position: usize) -> bool {
    position + 2 < operands.len() && BINARY_OPERATORS.contains(&operands[position + 1].as_str())
}

fn primary(operands: &[String], position: &mut usize, file_test: FileTest) -> Result<bool, &'static str> {
    let first = match operands.get(*position) {
        Some(operand) => operand.as_str(),
        None => return Err("argument expected"),
    };

    if is_binary_at(operands, *position) {
        let operator = operands[*position + 1].as_str();
        let second = operands[*position + 2].as_str();
        *position += 3;
        return match operator {
            "="  => Ok(first == second),
            "!=" => Ok(first != second),
            "<"  => Ok(first < second),
            ">"  => Ok(first > second),
            _ => {
                let (left, right) = match (first.trim().parse::<i64>(), second.trim().parse::<i64>()) {
                    (Ok(left), Ok(right)) => (left, right),
                    _ => return Err("integer expression expected"),
                };
                Ok(match operator {
                    "-eq" => left == right,
                    "-ne" => left != right,
                    "-lt" => left < right,
                    "-le" => left <= right,
                    "-gt" => left > right,
                    _     => left >= right,
                })
            }
        };
    }

    if let Some(operand) = operands.get(*position + 1) {
        let unary = match first {
            "-z" => Some(operand.is_empty()),
            "-n" => Some(!operand.is_empty()),
            _ if FILE_OPERATORS.contains(&first) => {
                let letter = if first == "-h" { b'L' } else { first.as_bytes()[1] };
                Some(file_test(letter, operand))
            }
            _ => None,
        };
        if let Some(result) = unary {
            *position += 2;
            return Ok(result);
        }
    }

    *position += 1;
    Ok(!first.is_empty())
}
