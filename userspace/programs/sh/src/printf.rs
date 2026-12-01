// sh/printf.rs — formatting for the `printf` built-in
//
// Spec: POSIX.1-2024 `printf` utility. Conversions: %s %b %c %d %i %u %o %x
// %X %f %e %E %g %G %%, with the flags `-`, `0`, `+`, space and `#`, a width
// and a precision (either may be `*`).
//
// Escapes, in the format and in a `%b` argument: \\ \a \b \f \n \r \t \v,
// and \xHH (one or two hex digits; bash and coreutils, not POSIX). Octal:
// the format takes \NNN, one to three digits in all, so `\0101` is `\010`
// then `1`; a `%b` argument takes \0NNN, a zero and up to three more digits,
// as POSIX specifies, and also \NNN starting with 1-7 (bash, coreutils).
// `\c` in a `%b` argument ends all output. The same rules as
// /system/bin/printf (coreutils/src/bin/printf.rs).

extern crate alloc;

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::vars::parse_integer;

/// Format `arguments` with `format_text`. The format is reused while
/// arguments remain. Returns the output bytes and whether an argument was
/// invalid for its conversion.
pub fn format_output(format_text: &str, arguments: &[String]) -> (Vec<u8>, bool) {
    let mut output: Vec<u8> = Vec::new();
    let mut arguments = arguments.iter();
    let mut failed = false;
    loop {
        let remaining_before = arguments.len();
        let stopped = format_once(format_text.as_bytes(), &mut arguments, &mut output, &mut failed);
        if stopped || arguments.len() == 0 || arguments.len() == remaining_before { break; }
    }
    (output, failed)
}

/// One pass over the format. Returns true if `\c` in a `%b` argument ended
/// the output.
fn format_once(
    format_bytes: &[u8],
    arguments: &mut core::slice::Iter<String>,
    output: &mut Vec<u8>,
    failed: &mut bool,
) -> bool {
    let mut index = 0usize;
    while index < format_bytes.len() {
        match format_bytes[index] {
            b'\\' => {
                // `\c` is not an escape of the format, so this never stops.
                index += push_escape(&format_bytes[index + 1..], output, EscapeContext::Format).unwrap_or(0) + 1;
            }
            b'%' if format_bytes.get(index + 1) == Some(&b'%') => {
                output.push(b'%');
                index += 2;
            }
            b'%' => match push_conversion(&format_bytes[index..], arguments, output, failed) {
                Some(length) => index += length,
                None => return true,
            },
            byte => {
                output.push(byte);
                index += 1;
            }
        }
    }
    false
}

/// Where a backslash escape is read; the octal forms and `\c` differ.
#[derive(Clone, Copy, PartialEq)]
enum EscapeContext {
    /// The format operand.
    Format,
    /// The argument of a `%b` conversion.
    Argument,
}

/// Handle the escape after a backslash; returns the bytes consumed after it,
/// or None for `\c` in a `%b` argument (end all output). An unknown escape
/// writes the backslash and consumes nothing, so the next byte stays text.
fn push_escape(rest: &[u8], output: &mut Vec<u8>, context: EscapeContext) -> Option<usize> {
    let simple = match rest.first() {
        Some(b'\\') => b'\\',
        Some(b'a') => 0x07,
        Some(b'b') => 0x08,
        Some(b'f') => 0x0C,
        Some(b'n') => b'\n',
        Some(b'r') => b'\r',
        Some(b't') => b'\t',
        Some(b'v') => 0x0B,
        Some(b'c') if context == EscapeContext::Argument => return None,
        Some(b'x') if rest.get(1).is_some_and(u8::is_ascii_hexdigit) => {
            let digits = rest[1..].iter().take(2).take_while(|byte| byte.is_ascii_hexdigit()).count();
            let text = core::str::from_utf8(&rest[1..1 + digits]).unwrap_or("0");
            output.push(u8::from_str_radix(text, 16).unwrap_or(0));
            return Some(1 + digits);
        }
        Some(b'0'..=b'7') => {
            // A `%b` argument: `\0` plus up to three digits. Otherwise up to
            // three digits in all.
            let (skipped, maximum_digits) = if context == EscapeContext::Argument && rest[0] == b'0' { (1, 3) } else { (0, 3) };
            let digits = rest[skipped..].iter().take(maximum_digits).take_while(|byte| (b'0'..=b'7').contains(*byte)).count();
            let value = rest[skipped..skipped + digits].iter().fold(0u32, |value, digit| value * 8 + (digit - b'0') as u32);
            output.push(value as u8);
            return Some(skipped + digits);
        }
        _ => {
            output.push(b'\\');
            return Some(0);
        }
    };
    output.push(simple);
    Some(1)
}

/// A `%b` argument with its escapes expanded, and whether `\c` ended it.
fn expand_argument_escapes(argument: &str) -> (Vec<u8>, bool) {
    let bytes = argument.as_bytes();
    let mut expanded: Vec<u8> = Vec::new();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] != b'\\' {
            expanded.push(bytes[index]);
            index += 1;
            continue;
        }
        match push_escape(&bytes[index + 1..], &mut expanded, EscapeContext::Argument) {
            Some(consumed) => index += 1 + consumed,
            None => return (expanded, true),
        }
    }
    (expanded, false)
}

struct Specification {
    left_align: bool,
    zero_pad: bool,
    plus_sign: bool,
    space_sign: bool,
    alternate: bool,
    width: usize,
    precision: Option<usize>,
}

/// Handle one `%...` conversion at the start of `text`; returns its length,
/// or None when `\c` in a `%b` argument ends all output.
fn push_conversion(
    text: &[u8],
    arguments: &mut core::slice::Iter<String>,
    output: &mut Vec<u8>,
    failed: &mut bool,
) -> Option<usize> {
    let mut specification = Specification {
        left_align: false, zero_pad: false, plus_sign: false, space_sign: false,
        alternate: false, width: 0, precision: None,
    };
    let mut index = 1usize;
    loop {
        match text.get(index) {
            Some(b'-') => specification.left_align = true,
            Some(b'0') => specification.zero_pad = true,
            Some(b'+') => specification.plus_sign = true,
            Some(b' ') => specification.space_sign = true,
            Some(b'#') => specification.alternate = true,
            _ => break,
        }
        index += 1;
    }
    let mut next_text = || arguments.next().map(String::as_str).unwrap_or("");

    if text.get(index) == Some(&b'*') {
        index += 1;
        let width = parse_integer(next_text()).unwrap_or(0);
        specification.left_align |= width < 0;
        specification.width = width.unsigned_abs() as usize;
    } else {
        specification.width = take_digits(text, &mut index);
    }
    if text.get(index) == Some(&b'.') {
        index += 1;
        specification.precision = Some(if text.get(index) == Some(&b'*') {
            index += 1;
            parse_integer(next_text()).unwrap_or(0).max(0) as usize
        } else {
            take_digits(text, &mut index)
        });
    }

    let conversion = match text.get(index) {
        Some(conversion) => *conversion,
        None => {
            output.extend_from_slice(text);
            *failed = true;
            return Some(text.len());
        }
    };
    index += 1;

    let argument = next_text();
    let integer = |failed: &mut bool| -> i64 {
        if argument.is_empty() { return 0; }
        // POSIX: a leading quote yields the character's code.
        if let Some(quoted) = argument.strip_prefix('\'').or_else(|| argument.strip_prefix('"')) {
            return quoted.chars().next().map_or(0, |character| character as i64);
        }
        parse_integer(argument).unwrap_or_else(|| { *failed = true; 0 })
    };

    // §printf %b: the argument with its escapes expanded, as bytes (`\xff`
    // is not UTF-8), padded and truncated like %s.
    if conversion == b'b' {
        let (mut expanded, stop) = expand_argument_escapes(argument);
        if let Some(precision) = specification.precision { expanded.truncate(precision); }
        let padding = specification.width.saturating_sub(expanded.len());
        if !specification.left_align { output.resize(output.len() + padding, b' '); }
        output.extend_from_slice(&expanded);
        if specification.left_align { output.resize(output.len() + padding, b' '); }
        return if stop { None } else { Some(index) };
    }

    let (sign, body): (&str, String) = match conversion {
        b's' => {
            let truncated = match specification.precision {
                Some(precision) => argument.chars().take(precision).collect(),
                None => argument.to_string(),
            };
            specification.zero_pad = false;
            ("", truncated)
        }
        b'c' => {
            specification.zero_pad = false;
            ("", argument.chars().take(1).collect())
        }
        b'd' | b'i' => {
            let value = integer(failed);
            let digits = with_minimum_digits(value.unsigned_abs().to_string(), specification.precision);
            (sign_of(value < 0, &specification), digits)
        }
        b'u' | b'o' | b'x' | b'X' => {
            let value = integer(failed) as u64;
            let digits = match conversion {
                b'u' => value.to_string(),
                b'o' => format!("{:o}", value),
                b'x' => format!("{:x}", value),
                _    => format!("{:X}", value),
            };
            let digits = with_minimum_digits(digits, specification.precision);
            let prefix = match conversion {
                b'o' if specification.alternate && !digits.starts_with('0') => "0",
                b'x' if specification.alternate && value != 0 => "0x",
                b'X' if specification.alternate && value != 0 => "0X",
                _ => "",
            };
            (prefix, digits)
        }
        b'f' | b'e' | b'E' | b'g' | b'G' => {
            let value = if argument.is_empty() {
                0.0
            } else {
                argument.trim().parse::<f64>().unwrap_or_else(|_| { *failed = true; 0.0 })
            };
            let precision = specification.precision.unwrap_or(6);
            let magnitude = if value < 0.0 { -value } else { value };
            let rendered = if !value.is_finite() {
                specification.zero_pad = false;
                if value.is_nan() { "nan".to_string() } else { "inf".to_string() }
            } else {
                match conversion {
                    b'f' => format!("{:.*}", precision, magnitude),
                    b'e' | b'E' => exponent_notation(magnitude, precision),
                    _ => shortest_notation(magnitude, precision, specification.alternate),
                }
            };
            let rendered = if conversion.is_ascii_uppercase() { rendered.to_uppercase() } else { rendered };
            (sign_of(value.is_sign_negative() && !value.is_nan(), &specification), rendered)
        }
        _ => {
            output.extend_from_slice(&text[..index]);
            *failed = true;
            return Some(index);
        }
    };

    let length = sign.chars().count() + body.chars().count();
    let padding = specification.width.saturating_sub(length);
    if specification.left_align {
        output.extend_from_slice(sign.as_bytes());
        output.extend_from_slice(body.as_bytes());
        output.resize(output.len() + padding, b' ');
    } else if specification.zero_pad && !(specification.precision.is_some() && is_integer_conversion(conversion)) {
        output.extend_from_slice(sign.as_bytes());
        output.resize(output.len() + padding, b'0');
        output.extend_from_slice(body.as_bytes());
    } else {
        output.resize(output.len() + padding, b' ');
        output.extend_from_slice(sign.as_bytes());
        output.extend_from_slice(body.as_bytes());
    }
    Some(index)
}

fn is_integer_conversion(conversion: u8) -> bool {
    matches!(conversion, b'd' | b'i' | b'u' | b'o' | b'x' | b'X')
}

fn take_digits(text: &[u8], index: &mut usize) -> usize {
    let mut value = 0usize;
    while let Some(digit @ b'0'..=b'9') = text.get(*index) {
        value = value.saturating_mul(10).saturating_add((*digit - b'0') as usize);
        *index += 1;
    }
    value
}

fn sign_of(negative: bool, specification: &Specification) -> &'static str {
    if negative { "-" } else if specification.plus_sign { "+" } else if specification.space_sign { " " } else { "" }
}

fn with_minimum_digits(digits: String, precision: Option<usize>) -> String {
    match precision {
        Some(precision) if digits.len() < precision => format!("{}{}", "0".repeat(precision - digits.len()), digits),
        _ => digits,
    }
}

/// C `%e`: Rust writes the exponent as `e0`, C as `e+00`.
fn exponent_notation(magnitude: f64, precision: usize) -> String {
    let text = format!("{:.*e}", precision, magnitude);
    let (mantissa, exponent) = text.split_once('e').unwrap_or((text.as_str(), "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    format!("{}e{}{:02}", mantissa, if exponent < 0 { '-' } else { '+' }, exponent.unsigned_abs())
}

/// C `%g`: `%e` or `%f` depending on the exponent, without trailing zeros.
fn shortest_notation(magnitude: f64, precision: usize, keep_trailing_zeros: bool) -> String {
    let precision = precision.max(1);
    let scientific = exponent_notation(magnitude, precision - 1);
    let exponent: i32 = scientific.split_once('e').and_then(|(_, exponent)| exponent.parse().ok()).unwrap_or(0);
    if exponent < -4 || exponent >= precision as i32 {
        let (mantissa, exponent_text) = scientific.split_once('e').unwrap_or((scientific.as_str(), "+00"));
        let mantissa = if keep_trailing_zeros { mantissa } else { strip_trailing_zeros(mantissa) };
        format!("{}e{}", mantissa, exponent_text)
    } else {
        let fixed = format!("{:.*}", (precision as i32 - 1 - exponent) as usize, magnitude);
        if keep_trailing_zeros { fixed } else { strip_trailing_zeros(&fixed).to_string() }
    }
}

fn strip_trailing_zeros(number: &str) -> &str {
    if number.contains('.') { number.trim_end_matches('0').trim_end_matches('.') } else { number }
}
