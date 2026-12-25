//! The number functions of the global object, and the static parts of `Number`.

use pwjs_syntax::{is_line_terminator, is_whitespace, parse_power_of_two_radix};

use crate::builtins::{Builtin, Result, arg};
use crate::property::Attributes;
use crate::value::Value;
use crate::vm::Vm;

/// 2^53 - 1
pub(crate) const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

impl Vm {
    /// `Number` must exist already.
    pub(crate) fn install_number_functions(&mut self) {
        let global = self.realm.global_object;
        let methods: [(&str, u32, Builtin); 5] = [
            ("eval", 1, crate::evals::eval),
            ("isFinite", 1, is_finite),
            ("isNaN", 1, is_nan),
            ("parseFloat", 1, parse_float),
            ("parseInt", 2, parse_int),
        ];
        self.define_methods(global, &methods);
        let key = self.key_from_str("eval");
        self.realm.eval_function = self.own_property(global, key).expect("just defined").value;

        let key = self.key_from_str("Number");
        let number = self.own_property(global, key).expect("Number exists").value;
        let number = number.downcast().expect("Number is an object");
        // The same functions, not copies.
        for name in ["parseFloat", "parseInt"] {
            let key = self.key_from_str(name);
            let function = self.own_property(global, key).expect("just defined");
            self.define(number, key, function.value, Attributes::HIDDEN);
        }
        let methods: [(&str, u32, Builtin); 4] = [
            ("isFinite", 1, |_, _, args| {
                let n = arg(args, 0).as_f64();
                Ok(Value::from_bool(n.is_some_and(f64::is_finite)))
            }),
            ("isInteger", 1, |_, _, args| {
                Ok(Value::from_bool(as_integer(arg(args, 0)).is_some()))
            }),
            ("isNaN", 1, |_, _, args| {
                let n = arg(args, 0).as_f64();
                Ok(Value::from_bool(n.is_some_and(f64::is_nan)))
            }),
            ("isSafeInteger", 1, |_, _, args| {
                let n = as_integer(arg(args, 0));
                let is_safe = n.is_some_and(|n| n.abs() <= MAX_SAFE_INTEGER);
                Ok(Value::from_bool(is_safe))
            }),
        ];
        self.define_methods(number, &methods);
        for (name, value) in [
            ("EPSILON", f64::EPSILON),
            ("MAX_SAFE_INTEGER", MAX_SAFE_INTEGER),
            ("MAX_VALUE", f64::MAX),
            ("MIN_SAFE_INTEGER", -MAX_SAFE_INTEGER),
            // The smallest number at all, not the smallest normal one.
            ("MIN_VALUE", f64::from_bits(1)),
            ("NEGATIVE_INFINITY", f64::NEG_INFINITY),
            ("NaN", f64::NAN),
            ("POSITIVE_INFINITY", f64::INFINITY),
        ] {
            let key = self.key_from_str(name);
            self.define(number, key, Value::from_f64(value), Attributes::NONE);
        }
    }
}

fn as_integer(value: Value) -> Option<f64> {
    let n = value.as_f64()?;
    (n.is_finite() && n.trunc() == n).then_some(n)
}

fn is_finite(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let n = vm.to_number(arg(args, 0))?;
    Ok(Value::from_bool(n.is_finite()))
}

fn is_nan(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let n = vm.to_number(arg(args, 0))?;
    Ok(Value::from_bool(n.is_nan()))
}

/// Converts an argument to a string without whitespace at the start.
fn trimmed(vm: &mut Vm, value: Value) -> Result<String> {
    let mut units = Vec::new();
    vm.append_string(value, &mut units)?;
    let text = String::from_utf16_lossy(&units);
    let text = text.trim_start_matches(|c| is_whitespace(c) || is_line_terminator(c));
    Ok(text.to_owned())
}

/// <https://tc39.es/ecma262/#sec-parsefloat-string>
fn parse_float(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let text = trimmed(vm, arg(args, 0))?;
    let bytes = text.as_bytes();
    let count_digits = |from: usize| {
        let digits = bytes[from..].iter().take_while(|b| b.is_ascii_digit());
        digits.count()
    };
    let start = usize::from(matches!(bytes.first(), Some(b'+' | b'-')));
    if text[start..].starts_with("Infinity") {
        let infinity = if bytes[0] == b'-' {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
        return Ok(Value::from_f64(infinity));
    }
    let integer = count_digits(start);
    let mut end = start + integer;
    let mut fraction = 0;
    if bytes.get(end) == Some(&b'.') {
        fraction = count_digits(end + 1);
        end += 1 + fraction;
    }
    if integer + fraction == 0 {
        return Ok(Value::from_f64(f64::NAN));
    }
    if matches!(bytes.get(end), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(bytes.get(end + 1), Some(b'+' | b'-')));
        let digits = count_digits((end + 1 + sign).min(bytes.len()));
        if digits > 0 {
            end += 1 + sign + digits;
        }
    }
    let number = text[..end].parse().expect("this is a valid number");
    Ok(Value::from_f64(number))
}

/// <https://tc39.es/ecma262/#sec-parseint-string-radix>
fn parse_int(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let text = trimmed(vm, arg(args, 0))?;
    let radix = vm.to_int32(arg(args, 1))?;
    let is_negative = text.starts_with('-');
    let mut digits = text.strip_prefix(['+', '-']).unwrap_or(&text);
    let mut radix = match radix {
        0 => None,
        2..=36 => Some(radix as u32),
        _ => return Ok(Value::from_f64(f64::NAN)),
    };
    if matches!(radix, None | Some(16))
        && let Some(rest) = digits.strip_prefix("0x").or(digits.strip_prefix("0X"))
    {
        digits = rest;
        radix = Some(16);
    }
    let radix = radix.unwrap_or(10);
    let end = digits.find(|c: char| !c.is_digit(radix));
    let digits = &digits[..end.unwrap_or(digits.len())];
    if digits.is_empty() {
        return Ok(Value::from_f64(f64::NAN));
    }
    let number = match radix {
        10 => digits.parse().expect("these are digits"),
        2 | 4 | 8 | 16 | 32 => parse_power_of_two_radix(digits, radix),
        // The spec allows an approximation here.
        _ => digits.chars().fold(0.0, |number, c| {
            let digit = c.to_digit(radix).expect("just checked");
            number * f64::from(radix) + f64::from(digit)
        }),
    };
    Ok(Value::from_f64(if is_negative { -number } else { number }))
}
