//! Type conversion: <https://tc39.es/ecma262/#sec-type-conversion>

use std::fmt::Write;

use pwjs_gc::Gc;
use pwjs_syntax::{is_line_terminator, is_whitespace, parse_power_of_two_radix};

use crate::cells::{JsBigInt, JsString, Symbol};
use crate::error::{ErrorKind, Throw};
use crate::jit::Intrinsic;
use crate::object::{Object, ObjectKind, is_callable};
use crate::property::PropertyKey;
use crate::value::Value;
use crate::vm::Vm;

/// <https://tc39.es/ecma262/#sec-toboolean>
pub(crate) fn to_boolean(value: Value) -> bool {
    if let Some(b) = value.as_bool() {
        b
    } else if let Some(int) = value.as_i32() {
        int != 0
    } else if let Some(n) = value.as_f64() {
        n != 0.0 && !n.is_nan()
    } else if let Some(string) = value.downcast::<JsString>() {
        !string.is_empty()
    } else if let Some(bigint) = value.downcast::<JsBigInt>() {
        bigint.0 != num_bigint::BigInt::ZERO
    } else {
        value.is_cell() && !is_html_dda(value)
    }
}

/// Whether this is an object like `document.all` in browsers, which is like `undefined` in some
/// ways.
/// <https://tc39.es/ecma262/#sec-IsHTMLDDA-internal-slot>
pub(crate) fn is_html_dda(value: Value) -> bool {
    value.downcast::<Object>().is_some_and(|object| {
        matches!(&object.kind, ObjectKind::Native(native)
            if native.intrinsic.get() == Some(Intrinsic::HtmlDda))
    })
}

/// <https://tc39.es/ecma262/#sec-toint32>
pub(crate) fn f64_to_int32(n: f64) -> i32 {
    if n.abs() < 9_223_372_036_854_775_808.0 {
        return n as i64 as i32;
    }
    // Exact, like every remainder. NaN and infinities give NaN, which is cast
    // to 0.
    (n % 4_294_967_296.0) as i64 as i32
}

/// <https://tc39.es/ecma262/#sec-stringtonumber>
pub(crate) fn string_to_number(units: &[u16]) -> f64 {
    // A lone surrogate becomes a character that is not valid in a number.
    let text = String::from_utf16_lossy(units);
    let text = text.trim_matches(|c| is_whitespace(c) || is_line_terminator(c));
    if text.is_empty() {
        return 0.0;
    }
    let radix = match text.as_bytes() {
        [b'0', b'x' | b'X', ..] => Some(16),
        [b'0', b'o' | b'O', ..] => Some(8),
        [b'0', b'b' | b'B', ..] => Some(2),
        _ => None,
    };
    if let Some(radix) = radix {
        let digits = &text[2..];
        let valid = !digits.is_empty() && digits.chars().all(|c| c.is_digit(radix));
        return if valid {
            parse_power_of_two_radix(digits, radix)
        } else {
            f64::NAN
        };
    }
    match text {
        "Infinity" | "+Infinity" => return f64::INFINITY,
        "-Infinity" => return f64::NEG_INFINITY,
        _ => {}
    }
    // Rust also accepts words such as `inf` and `nan`.
    let numeric = |b: u8| matches!(b, b'0'..=b'9' | b'.' | b'e' | b'E' | b'+' | b'-');
    if text.bytes().all(numeric) {
        text.parse().unwrap_or(f64::NAN)
    } else {
        f64::NAN
    }
}

/// <https://tc39.es/ecma262/#sec-numeric-types-number-tostring>, for base 10.
pub fn number_to_string(n: f64) -> String {
    if n.is_nan() {
        return "NaN".into();
    }
    if n == 0.0 {
        return "0".into();
    }
    // These are exact, and need no search for the shortest digits.
    if n.trunc() == n && n.abs() < 9e15 {
        return (n as i64).to_string();
    }
    if n.is_infinite() {
        return if n > 0.0 { "Infinity" } else { "-Infinity" }.into();
    }
    // Rust prints the shortest digits that identify the number, as the spec
    // asks for, but arranges them differently.
    let mut scientific = format!("{:e}", n.abs());
    // If two numbers with that many digits are equally close, the even one counts. That takes
    // more digits than most numbers have.
    let mantissa = scientific.split('e').next().unwrap_or_default();
    if mantissa.len() > 16 && mantissa.ends_with(['1', '3', '5', '7', '9']) {
        let exact = format!("{:.*e}", mantissa.len() - 2, n.abs());
        if exact.parse() == Ok(n.abs()) {
            scientific = exact;
        }
    }
    let (mantissa, exponent) = scientific.split_once('e').expect("has an exponent");
    let digits = mantissa.replace('.', "");
    let exponent: i32 = exponent.parse().expect("the exponent is an integer");
    // The position of the decimal point, counted from the first digit.
    let point = exponent + 1;
    let count = digits.len() as i32;

    let mut out = String::new();
    if n < 0.0 {
        out.push('-');
    }
    let result = if (count..=21).contains(&point) {
        let zeros = (point - count) as usize;
        write!(out, "{digits}{:0<zeros$}", "")
    } else if (1..=21).contains(&point) {
        let (integer, fraction) = digits.split_at(point as usize);
        write!(out, "{integer}.{fraction}")
    } else if (-5..=0).contains(&point) {
        let zeros = -point as usize;
        write!(out, "0.{:0<zeros$}{digits}", "")
    } else {
        let (first, rest) = digits.split_at(1);
        let dot = if rest.is_empty() { "" } else { "." };
        write!(out, "{first}{dot}{rest}e{exponent:+}")
    };
    result.expect("writing to a string cannot fail");
    out
}

/// Which kind of primitive value is preferred.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Hint {
    /// Like `Number`, unless the object has a `Symbol.toPrimitive` method.
    Default,
    Number,
    String,
}

impl Vm {
    /// Converts objects, and returns everything else as it is.
    /// <https://tc39.es/ecma262/#sec-toprimitive>
    pub(crate) fn to_primitive(&mut self, value: Value, hint: Hint) -> Result<Value, Throw> {
        debug_assert!(!value.is_empty(), "an uninitialized value leaked");
        let Some(object) = value.downcast::<Object>() else {
            return Ok(value);
        };
        if let Some(method) = self.get_method(value, self.symbols.to_primitive)? {
            let hint = hint.name(self);
            let result = self.call(method, value, &[hint])?;
            if result.downcast::<Object>().is_none() {
                return Ok(result);
            }
            let message = "`Symbol.toPrimitive` returned an object";
            return Err(self.throw(ErrorKind::TypeError, message));
        }
        self.ordinary_to_primitive(object, hint)
    }

    /// <https://tc39.es/ecma262/#sec-ordinarytoprimitive>
    pub(crate) fn ordinary_to_primitive(
        &mut self,
        object: Gc<Object>,
        hint: Hint,
    ) -> Result<Value, Throw> {
        let value = Value::from_cell(object);
        let mut methods = [self.names.value_of, self.names.to_string];
        if hint == Hint::String {
            methods.reverse();
        }
        for method in methods {
            let method = self.get(object, method)?;
            if is_callable(method) {
                let result = self.call(method, value, &[])?;
                if result.downcast::<Object>().is_none() {
                    return Ok(result);
                }
            }
        }
        let message = "cannot convert an object to a primitive value";
        Err(self.throw(ErrorKind::TypeError, message))
    }

    /// <https://tc39.es/ecma262/#sec-topropertykey>
    pub(crate) fn to_property_key(&mut self, value: Value) -> Result<PropertyKey, Throw> {
        if let Some(index) = value.as_i32().and_then(|int| u32::try_from(int).ok()) {
            return Ok(PropertyKey::Index(index));
        }
        let value = self.to_primitive(value, Hint::String)?;
        if let Some(string) = value.downcast::<JsString>() {
            return Ok(self.key_from_string(string));
        }
        if let Some(symbol) = value.downcast::<Symbol>() {
            return Ok(PropertyKey::Symbol(symbol));
        }
        let mut units = Vec::new();
        self.append_string(value, &mut units)?;
        Ok(self.key(&units))
    }

    /// <https://tc39.es/ecma262/#sec-tonumber>
    pub(crate) fn to_number(&mut self, value: Value) -> Result<f64, Throw> {
        if let Some(n) = value.as_f64() {
            Ok(n)
        } else if let Some(b) = value.as_bool() {
            Ok(f64::from(u8::from(b)))
        } else if value.is_undefined() {
            Ok(f64::NAN)
        } else if value.is_null() {
            Ok(0.0)
        } else if let Some(string) = value.downcast::<JsString>() {
            Ok(string_to_number(string.units()))
        } else if value.downcast::<Symbol>().is_some() {
            let message = "cannot convert a symbol to a number";
            Err(self.throw(ErrorKind::TypeError, message))
        } else if value.downcast::<JsBigInt>().is_some() {
            let message = "cannot convert a BigInt to a number, except with `Number`";
            Err(self.throw(ErrorKind::TypeError, message))
        } else {
            let primitive = self.to_primitive(value, Hint::Number)?;
            self.to_number(primitive)
        }
    }

    pub(crate) fn to_int32(&mut self, value: Value) -> Result<i32, Throw> {
        match value.as_i32() {
            Some(int) => Ok(int),
            None => self.to_number(value).map(f64_to_int32),
        }
    }

    /// <https://tc39.es/ecma262/#sec-tostring>
    pub(crate) fn to_string(&mut self, value: Value) -> Result<Value, Throw> {
        self.to_js_string(value).map(Value::from_cell)
    }

    pub(crate) fn to_js_string(&mut self, value: Value) -> Result<Gc<JsString>, Throw> {
        if let Some(string) = value.downcast() {
            return Ok(string);
        }
        let mut units = Vec::new();
        self.append_string(value, &mut units)?;
        Ok(self.alloc(JsString::new(units)))
    }

    /// Appends the result of <https://tc39.es/ecma262/#sec-tostring> to `out`.
    pub(crate) fn append_string(&mut self, value: Value, out: &mut Vec<u16>) -> Result<(), Throw> {
        if let Some(string) = value.downcast::<JsString>() {
            out.extend_from_slice(string.units());
        } else if value.downcast::<Symbol>().is_some() {
            let message = "cannot convert a symbol to a string";
            return Err(self.throw(ErrorKind::TypeError, message));
        } else if let Some(bigint) = value.downcast::<JsBigInt>() {
            out.extend(bigint.0.to_string().encode_utf16());
        } else if value.is_cell() {
            let primitive = self.to_primitive(value, Hint::String)?;
            return self.append_string(primitive, out);
        } else if let Some(n) = value.as_i32() {
            append_integer(n, out);
        } else if let Some(n) = value.as_f64() {
            out.extend(number_to_string(n).encode_utf16());
        } else {
            // Prints the remaining ones the way JS does.
            out.extend(format!("{value:?}").encode_utf16());
        }
        Ok(())
    }
}

/// Appends the digits without a string in between.
fn append_integer(n: i32, out: &mut Vec<u16>) {
    let mut digits = [0; 10];
    let mut start = digits.len();
    let mut rest = n.unsigned_abs();
    loop {
        start -= 1;
        digits[start] = u16::from(b'0') + (rest % 10) as u16;
        rest /= 10;
        if rest == 0 {
            break;
        }
    }
    if n < 0 {
        out.push(u16::from(b'-'));
    }
    out.extend_from_slice(&digits[start..]);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_to_strings() {
        for (n, expected) in [
            (0.0, "0"),
            (-0.0, "0"),
            (1.0, "1"),
            (-1.5, "-1.5"),
            (0.1 + 0.2, "0.30000000000000004"),
            (123456789012345680000.0, "123456789012345680000"),
            (1e21, "1e+21"),
            (1.5e300, "1.5e+300"),
            (0.000001, "0.000001"),
            (0.00000123, "0.00000123"),
            (1e-7, "1e-7"),
            (1.25e-7, "1.25e-7"),
            (5e-324, "5e-324"),
            (f64::MAX, "1.7976931348623157e+308"),
            (100.0, "100"),
            (f64::NAN, "NaN"),
            (f64::NEG_INFINITY, "-Infinity"),
        ] {
            assert_eq!(number_to_string(n), expected);
        }
    }

    #[test]
    fn strings_to_numbers() {
        let convert = |text: &str| string_to_number(&text.encode_utf16().collect::<Vec<_>>());
        for (text, expected) in [
            ("", 0.0),
            (" \n\u{FEFF}\u{2028} ", 0.0),
            (" 12 ", 12.0),
            ("1.", 1.0),
            (".5", 0.5),
            ("-1e3", -1000.0),
            ("+1E-2", 0.01),
            ("010", 10.0),
            ("0x1F", 31.0),
            ("0b101", 5.0),
            ("0O17", 15.0),
            ("Infinity", f64::INFINITY),
            ("-Infinity", f64::NEG_INFINITY),
            ("-0", -0.0),
        ] {
            assert_eq!(convert(text).to_bits(), expected.to_bits(), "{text:?}");
        }
        for text in [
            "a", "1 2", "1_0", "inf", "nan", "infinity", "-0x1", "0x", "0b2", ".", "e5", "1n", "+",
            "1e", "--1", "٣",
        ] {
            assert!(convert(text).is_nan(), "{text:?}");
        }
        assert!(string_to_number(&[0xD800]).is_nan());
    }

    #[test]
    fn numbers_to_int32() {
        for (n, expected) in [
            (0.0, 0),
            (-1.9, -1),
            (2147483648.0, i32::MIN),
            (4294967297.0, 1),
            (-4294967297.0, -1),
            (9223372036854775808.0, 0),
            // 2^64 + 2^12 and 2^84 have low bits that must survive or vanish.
            (18446744073709555712.0, 4096),
            (1e25, i32::MIN),
            (f64::NAN, 0),
            (f64::INFINITY, 0),
        ] {
            assert_eq!(f64_to_int32(n), expected, "{n}");
        }
    }
}
