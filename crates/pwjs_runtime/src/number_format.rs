//! Turning numbers into text: <https://tc39.es/ecma262/#sec-properties-of-the-number-prototype-object>

use std::fmt::Write;

use crate::builtins::{Builtin, Result, arg, number_value_of};
use crate::convert::number_to_string;
use crate::error::ErrorKind;
use crate::value::Value;
use crate::vm::Vm;

pub(crate) const METHODS: [(&str, u32, Builtin); 5] = [
    ("toExponential", 1, to_exponential),
    ("toFixed", 1, to_fixed),
    ("toLocaleString", 0, to_locale_string),
    ("toPrecision", 1, to_precision),
    ("toString", 1, to_string),
];

/// Rounds a positive number to `count` significant digits, with ties away from zero.
/// Returns the digits and the exponent of the first one.
fn significant_digits(n: f64, count: usize) -> (String, i32) {
    // No f64 has more digits than this. Rust prints them all exactly, but rounds ties to
    // even.
    const EXACT: usize = 800;
    let text = format!("{n:.EXACT$e}");
    let (mantissa, exponent) = text.split_once('e').expect("has an exponent");
    let mut exponent: i32 = exponent.parse().expect("the exponent is an integer");
    let mut digits: Vec<u8> = mantissa.bytes().filter(|b| *b != b'.').collect();
    let rounds_up = digits[count] >= b'5';
    digits.truncate(count);
    if rounds_up && round_up(&mut digits) {
        digits.pop();
        exponent += 1;
    }
    let digits = String::from_utf8(digits).expect("these are digits");
    (digits, exponent)
}

/// Adds one to the last digit. Returns whether that made the number one digit longer.
fn round_up(digits: &mut Vec<u8>) -> bool {
    for digit in digits.iter_mut().rev() {
        if *digit != b'9' {
            *digit += 1;
            return false;
        }
        *digit = b'0';
    }
    digits.insert(0, b'1');
    true
}

/// Rounds a positive number to `count` digits after the point, with ties away from zero.
fn fixed(n: f64, count: usize) -> String {
    // A tie needs one more digit, and that digit has to be exact.
    let scaled = n * f64::powi(2.0, count as i32 + 1);
    let text = format!("{n:.*}", count + 1);
    if scaled.fract() != 0.0 || !text.ends_with('5') {
        return format!("{n:.count$}");
    }
    let mut digits: Vec<u8> = text.bytes().filter(|b| *b != b'.').collect();
    digits.pop();
    round_up(&mut digits);
    let mut text = String::from_utf8(digits).expect("these are digits");
    if count > 0 {
        text.insert(text.len() - count, '.');
    }
    text
}

fn digit_count(vm: &mut Vm, value: Value, range: std::ops::RangeInclusive<i32>) -> Result<usize> {
    let count = vm.to_integer(value)?;
    let (low, high) = (f64::from(*range.start()), f64::from(*range.end()));
    if !(low..=high).contains(&count) {
        let message = format!("the number of digits must be between {low} and {high}");
        return Err(vm.throw(ErrorKind::RangeError, message));
    }
    Ok(count as usize)
}

fn this_number(vm: &mut Vm, this: Value) -> Result<f64> {
    let value = number_value_of(vm, this, &[])?;
    Ok(value.as_f64().expect("just checked"))
}

/// <https://tc39.es/ecma262/#sec-number.prototype.tofixed>
fn to_fixed(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let n = this_number(vm, this)?;
    let count = digit_count(vm, arg(args, 0), 0..=100)?;
    if !n.is_finite() || n.abs() >= 1e21 {
        return Ok(vm.new_string_from(&number_to_string(n)));
    }
    // Not for -0, but for small numbers that round to zero.
    let sign = if n < 0.0 { "-" } else { "" };
    Ok(vm.new_string_from(&format!("{sign}{}", fixed(n.abs(), count))))
}

fn append_exponential(out: &mut String, digits: &str, exponent: i32) {
    let (first, rest) = digits.split_at(1);
    let dot = if rest.is_empty() { "" } else { "." };
    write!(out, "{first}{dot}{rest}e{exponent:+}").expect("writing to a string cannot fail");
}

/// <https://tc39.es/ecma262/#sec-number.prototype.toexponential>
fn to_exponential(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let n = this_number(vm, this)?;
    let requested = vm.to_integer(arg(args, 0))?;
    if !n.is_finite() {
        return Ok(vm.new_string_from(&number_to_string(n)));
    }
    let count = digit_count(vm, Value::from_f64(requested), 0..=100)?;
    let mut out = String::from(if n < 0.0 { "-" } else { "" });
    if arg(args, 0).is_undefined() {
        // As many digits as needed.
        let text = format!("{:e}", n.abs());
        let (mantissa, exponent) = text.split_once('e').expect("has an exponent");
        let exponent = exponent.parse().expect("the exponent is an integer");
        append_exponential(&mut out, &mantissa.replace('.', ""), exponent);
    } else {
        let (digits, exponent) = significant_digits(n.abs(), count + 1);
        append_exponential(&mut out, &digits, exponent);
    }
    Ok(vm.new_string_from(&out))
}

/// <https://tc39.es/ecma262/#sec-number.prototype.toprecision>
fn to_precision(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let n = this_number(vm, this)?;
    if arg(args, 0).is_undefined() {
        return Ok(vm.new_string_from(&number_to_string(n)));
    }
    let requested = vm.to_integer(arg(args, 0))?;
    if !n.is_finite() {
        return Ok(vm.new_string_from(&number_to_string(n)));
    }
    let count = digit_count(vm, Value::from_f64(requested), 1..=100)?;
    let mut out = String::from(if n < 0.0 { "-" } else { "" });
    let (digits, exponent) = significant_digits(n.abs(), count);
    if exponent < -6 || exponent >= count as i32 {
        append_exponential(&mut out, &digits, exponent);
    } else if exponent < 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-exponent - 1) as usize));
        out.push_str(&digits);
    } else {
        let (integer, fraction) = digits.split_at(exponent as usize + 1);
        out.push_str(integer);
        if !fraction.is_empty() {
            out.push('.');
            out.push_str(fraction);
        }
    }
    Ok(vm.new_string_from(&out))
}

/// <https://tc39.es/ecma262/#sec-number.prototype.tostring>
fn to_string(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let n = this_number(vm, this)?;
    let radix = match arg(args, 0) {
        radix if radix.is_undefined() => 10.0,
        radix => vm.to_integer(radix)?,
    };
    if !(2.0..=36.0).contains(&radix) {
        let message = "a radix must be between 2 and 36";
        return Err(vm.throw(ErrorKind::RangeError, message));
    }
    let text = if radix == 10.0 {
        number_to_string(n)
    } else {
        to_radix(n, radix as u32)
    };
    Ok(vm.new_string_from(&text))
}

/// Works like the function of the same name in V8, as the spec leaves the number of
/// digits open.
fn to_radix(n: f64, radix: u32) -> String {
    if !n.is_finite() || n == 0.0 {
        return number_to_string(n);
    }
    let base = f64::from(radix);
    let digit = |value: f64| char::from_digit(value as u32, radix).expect("less than the radix");
    let mut integer = n.abs().floor();
    let mut fraction = n.abs() - integer;
    // Digits after the point, until they identify the number.
    let mut delta = (0.5 * (n.abs().next_up() - n.abs())).max(f64::from_bits(1));
    let mut digits: Vec<u32> = Vec::new();
    if fraction >= delta {
        loop {
            fraction *= base;
            delta *= base;
            let value = fraction as u32;
            digits.push(value);
            fraction -= f64::from(value);
            // Round to even.
            if (fraction > 0.5 || (fraction == 0.5 && value & 1 == 1)) && fraction + delta > 1.0 {
                loop {
                    let Some(last) = digits.pop() else {
                        integer += 1.0;
                        break;
                    };
                    if last + 1 < radix {
                        digits.push(last + 1);
                        break;
                    }
                }
                break;
            }
            if fraction < delta {
                break;
            }
        }
    }
    let mut reversed = Vec::new();
    // Beyond 2^53 the lower digits have no meaning.
    while integer >= 9_007_199_254_740_992.0 && exponent_of(integer / base) >= 0 {
        integer /= base;
        reversed.push('0');
    }
    loop {
        let remainder = integer % base;
        reversed.push(digit(remainder));
        integer = (integer - remainder) / base;
        if integer <= 0.0 {
            break;
        }
    }
    let mut out = String::from(if n < 0.0 { "-" } else { "" });
    out.extend(reversed.iter().rev());
    if !digits.is_empty() {
        out.push('.');
        out.extend(digits.iter().map(|value| digit(f64::from(*value))));
    }
    out
}

/// Returns the exponent for a mantissa that is an integer of 53 bits.
fn exponent_of(n: f64) -> i32 {
    (n.to_bits() >> 52 & 0x7FF) as i32 - 1075
}

/// Without `Intl` the format is up to the engine. This is the one for English.
pub(crate) fn to_locale_string(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let n = this_number(vm, this)?;
    if !n.is_finite() {
        let text = if n.is_nan() {
            "NaN"
        } else if n > 0.0 {
            "∞"
        } else {
            "-∞"
        };
        return Ok(vm.new_string_from(text));
    }
    let text = fixed(n.abs(), 3);
    let (integer, fraction) = text.split_once('.').expect("there are three digits");
    let fraction = fraction.trim_end_matches('0');
    let mut out = String::from(if n.is_sign_negative() { "-" } else { "" });
    for (i, digit) in integer.chars().enumerate() {
        if i > 0 && (integer.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    if !fraction.is_empty() {
        out.push('.');
        out.push_str(fraction);
    }
    Ok(vm.new_string_from(&out))
}
