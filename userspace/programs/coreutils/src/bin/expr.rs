// POSIX — expr operand...
//
// Evaluate an expression given as separate arguments. Lowest to highest
// precedence: |  &  = > >= < <= !=  + -  * / %  :
// plus parentheses and the GNU functions length, substr, index and match.
// "string : regex" anchors the basic regular expression at the start and
// yields the first \( \) group, or the number of bytes matched.
// Exit status: 0 result neither null nor 0, 1 null or 0, 2 invalid
// expression, 3 other error (division by zero, bad regex).

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use alloc::string::{String, ToString};
use bazzulto_system::raw;
use coreutils::regex::Regex;
use coreutils::{args, write_stderr, write_stdout};

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let mut tokens = &arguments[1..];
    if tokens.first().map(String::as_str) == Some("--") {
        tokens = &tokens[1..];
    }
    if tokens.is_empty() {
        fail(2, "missing operand");
    }
    let mut parser = Parser { tokens, position: 0 };
    let result = parser.or();
    if parser.position < tokens.len() {
        fail(2, &format!("syntax error: unexpected argument '{}'", tokens[parser.position]));
    }
    write_stdout(&result);
    write_stdout("\n");
    raw::raw_exit(if result.is_empty() || as_integer(&result) == Some(0) { 1 } else { 0 })
}

fn fail(status: i32, message: &str) -> ! {
    write_stderr(&format!("expr: {}\n", message));
    raw::raw_exit(status)
}

fn as_integer(text: &str) -> Option<i64> {
    let digits = text.strip_prefix('-').unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

fn integer(text: &str) -> i64 {
    as_integer(text).unwrap_or_else(|| fail(2, "non-integer argument"))
}

fn is_false(text: &str) -> bool {
    text.is_empty() || as_integer(text) == Some(0)
}

struct Parser<'a> {
    tokens: &'a [String],
    position: usize,
}

impl<'a> Parser<'a> {
    /// The next token when it is one of `operators`, consumed.
    fn operator(&mut self, operators: &[&str]) -> Option<&'a str> {
        let token = self.tokens.get(self.position)?.as_str();
        // An operator needs a right operand; otherwise it is a plain string.
        if operators.contains(&token) && self.position + 1 < self.tokens.len() {
            self.position += 1;
            return Some(token);
        }
        None
    }

    fn or(&mut self) -> String {
        let mut left = self.and();
        while self.operator(&["|"]).is_some() {
            let right = self.and();
            if is_false(&left) {
                left = if is_false(&right) { String::from("0") } else { right };
            }
        }
        left
    }

    fn and(&mut self) -> String {
        let mut left = self.comparison();
        while self.operator(&["&"]).is_some() {
            let right = self.comparison();
            if is_false(&left) || is_false(&right) {
                left = String::from("0");
            }
        }
        left
    }

    fn comparison(&mut self) -> String {
        let mut left = self.additive();
        while let Some(operator) = self.operator(&["=", "!=", "<", "<=", ">", ">="]) {
            let right = self.additive();
            let ordering = match (as_integer(&left), as_integer(&right)) {
                (Some(first), Some(second)) => first.cmp(&second),
                _ => left.as_str().cmp(right.as_str()),
            };
            let holds = match operator {
                "=" => ordering.is_eq(),
                "!=" => ordering.is_ne(),
                "<" => ordering.is_lt(),
                "<=" => ordering.is_le(),
                ">" => ordering.is_gt(),
                _ => ordering.is_ge(),
            };
            left = String::from(if holds { "1" } else { "0" });
        }
        left
    }

    fn additive(&mut self) -> String {
        let mut left = self.multiplicative();
        while let Some(operator) = self.operator(&["+", "-"]) {
            let right = self.multiplicative();
            let (first, second) = (integer(&left), integer(&right));
            let value = if operator == "+" { first.checked_add(second) } else { first.checked_sub(second) };
            left = value.unwrap_or_else(|| fail(3, "result out of range")).to_string();
        }
        left
    }

    fn multiplicative(&mut self) -> String {
        let mut left = self.matching();
        while let Some(operator) = self.operator(&["*", "/", "%"]) {
            let right = self.matching();
            let (first, second) = (integer(&left), integer(&right));
            if operator != "*" && second == 0 {
                fail(3, "division by zero");
            }
            let value = match operator {
                "*" => first.checked_mul(second),
                "/" => first.checked_div(second),
                _ => first.checked_rem(second),
            };
            left = value.unwrap_or_else(|| fail(3, "result out of range")).to_string();
        }
        left
    }

    fn matching(&mut self) -> String {
        let mut left = self.primary();
        while self.operator(&[":"]).is_some() {
            let pattern = self.primary();
            left = match_regex(&left, &pattern);
        }
        left
    }

    fn primary(&mut self) -> String {
        let token = match self.tokens.get(self.position) {
            Some(token) => token.as_str(),
            None => fail(2, "syntax error: missing argument"),
        };
        self.position += 1;
        let remaining = self.tokens.len() - self.position;
        match token {
            "(" if remaining > 0 => {
                let value = self.or();
                if self.tokens.get(self.position).map(String::as_str) != Some(")") {
                    fail(2, "syntax error: expecting ')'");
                }
                self.position += 1;
                value
            }
            "length" if remaining >= 1 => self.primary().len().to_string(),
            "match" if remaining >= 2 => {
                let text = self.primary();
                let pattern = self.primary();
                match_regex(&text, &pattern)
            }
            "index" if remaining >= 2 => {
                let text = self.primary();
                let characters = self.primary();
                text.bytes().position(|byte| characters.as_bytes().contains(&byte)).map_or(0, |index| index + 1).to_string()
            }
            "substr" if remaining >= 3 => {
                let text = self.primary();
                let start = integer(&self.primary());
                let length = integer(&self.primary());
                if start < 1 || length < 1 {
                    return String::new();
                }
                let bytes = text.as_bytes();
                let begin = (start as usize - 1).min(bytes.len());
                let end = begin.saturating_add(length as usize).min(bytes.len());
                String::from_utf8_lossy(&bytes[begin..end]).into_owned()
            }
            _ => String::from(token),
        }
    }
}

fn match_regex(text: &str, pattern: &str) -> String {
    let anchored = if pattern.starts_with('^') { String::from(pattern) } else { format!("^{}", pattern) };
    let regex = Regex::compile(anchored.as_bytes(), false).unwrap_or_else(|message| fail(3, message));
    let has_group = pattern.contains("\\(");
    match regex.find_at(text.as_bytes(), 0) {
        Some(captures) if has_group => match captures[1] {
            Some((start, end)) => String::from_utf8_lossy(&text.as_bytes()[start..end]).into_owned(),
            None => String::new(),
        },
        Some(captures) => captures[0].map_or(0, |(start, end)| end - start).to_string(),
        None if has_group => String::new(),
        None => String::from("0"),
    }
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(3)
}
