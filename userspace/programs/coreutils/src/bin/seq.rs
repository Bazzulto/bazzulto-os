// seq [-w] [-s separator] [first [increment]] last
//
// Print numbers from first (default 1) to last in steps of increment
// (default 1), separated by newlines or by the -s string. Decimal operands
// are printed with as many fraction digits as the most precise operand.
// -w pads with leading zeros to a common width.

#![no_std]
#![no_main]
extern crate alloc;
extern crate coreutils;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use bazzulto_system::raw;
use coreutils::{args, die, write_all, write_stderr};

const USAGE: &str = "usage: seq [-w] [-s separator] [first [increment]] last";

#[no_mangle]
pub extern "C" fn _start(argc: usize, argv: *const *const u8, envp: *const *const u8) -> ! {
    bazzulto_system::init_with_args_envp(argc, argv, envp);
    let arguments = args();
    let mut separator = String::from("\n");
    let mut equal_width = false;
    let mut operands: Vec<&str> = Vec::new();
    let mut index = 1;
    // Hand-parsed: a negative number such as "-3" is an operand, not an option.
    while index < arguments.len() {
        let argument = arguments[index].as_str();
        index += 1;
        let is_option = operands.is_empty() && argument.starts_with('-') && argument.len() > 1
            && !argument[1..].starts_with(|character: char| character.is_ascii_digit() || character == '.');
        if !is_option {
            operands.push(argument);
        } else if argument == "--" {
            operands.extend(arguments[index..].iter().map(String::as_str));
            break;
        } else if argument == "-w" {
            equal_width = true;
        } else if let Some(value) = argument.strip_prefix("-s") {
            if !value.is_empty() {
                separator = String::from(value);
            } else if index < arguments.len() {
                separator = arguments[index].clone();
                index += 1;
            } else {
                die(USAGE);
            }
        } else {
            write_stderr(&format!("seq: invalid option -- '{}'\n", &argument[1..]));
            die(USAGE);
        }
    }
    let (first, increment, last) = match operands.len() {
        1 => ("1", "1", operands[0]),
        2 => (operands[0], "1", operands[1]),
        3 => (operands[0], operands[1], operands[2]),
        _ => die(USAGE),
    };
    let scale = [first, increment, last].iter().map(|text| fraction_digits(text)).max().unwrap_or(0);
    let parse = |text: &str| {
        parse_scaled(text, scale).unwrap_or_else(|| die(&format!("seq: invalid floating point argument: '{}'", text)))
    };
    let (first, increment, last) = (parse(first), parse(increment), parse(last));
    if increment == 0 {
        die("seq: invalid Zero increment value: '0'");
    }
    let width = if equal_width { format_scaled(first, scale, 0).len().max(format_scaled(last, scale, 0).len()) } else { 0 };

    let mut output = String::new();
    let mut value = first;
    while (increment > 0 && value <= last) || (increment < 0 && value >= last) {
        if value != first {
            output.push_str(&separator);
        }
        output.push_str(&format_scaled(value, scale, width));
        value += increment;
        if output.len() > 65536 {
            flush(&mut output);
        }
    }
    if value != first {
        output.push('\n');
    }
    flush(&mut output);
    raw::raw_exit(0)
}

fn flush(output: &mut String) {
    if write_all(1, output.as_bytes()).is_err() {
        raw::raw_exit(1);
    }
    output.clear();
}

fn fraction_digits(text: &str) -> usize {
    text.find('.').map_or(0, |dot| text.len() - dot - 1)
}

/// `text` multiplied by 10^scale, when it is a decimal number with at most
/// `scale` fraction digits.
fn parse_scaled(text: &str, scale: usize) -> Option<i128> {
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
    if whole.is_empty() && fraction.is_empty() {
        return None;
    }
    let mut value: i128 = 0;
    for byte in whole.bytes().chain(fraction.bytes()).chain(core::iter::repeat(b'0').take(scale - fraction.len())) {
        if !byte.is_ascii_digit() {
            return None;
        }
        value = value.checked_mul(10)?.checked_add((byte - b'0') as i128)?;
    }
    Some(if negative { -value } else { value })
}

fn format_scaled(value: i128, scale: usize, width: usize) -> String {
    let magnitude = value.unsigned_abs();
    let power = 10u128.pow(scale as u32);
    let mut digits = format!("{}", magnitude / power);
    if scale > 0 {
        digits.push_str(&format!(".{:0width$}", magnitude % power, width = scale));
    }
    let sign = if value < 0 { "-" } else { "" };
    let padding = width.saturating_sub(sign.len() + digits.len());
    format!("{}{}{}", sign, "0".repeat(padding), digits)
}

#[panic_handler]
fn panic_handler(_info: &core::panic::PanicInfo) -> ! {
    raw::raw_exit(1)
}
