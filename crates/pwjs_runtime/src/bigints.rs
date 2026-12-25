//! `BigInt`: <https://tc39.es/ecma262/#sec-bigint-objects>

use std::cmp::Ordering;

use num_bigint::{BigInt, Sign};
use pwjs_bytecode::Op;
use pwjs_gc::Gc;
use pwjs_syntax::{is_line_terminator, is_whitespace};

use crate::builtins::{Builtin, Result, arg};
use crate::cells::JsBigInt;
use crate::convert::Hint;
use crate::error::ErrorKind;
use crate::object::{Object, ObjectKind};
use crate::value::Value;
use crate::vm::{Proto, Vm};

/// The most bits a BigInt can have, the same as in V8.
const MAX_BITS: u64 = 1 << 30;

/// The result of `ToNumeric`.
pub(crate) enum Numeric {
    Number(f64),
    BigInt(Gc<JsBigInt>),
}

impl Vm {
    pub(crate) fn install_bigint(&mut self) {
        let prototype = self.proto(Proto::BigInt);
        let methods: [(&str, u32, Builtin); 3] = [
            ("toLocaleString", 0, to_locale_string),
            ("toString", 0, to_string),
            ("valueOf", 0, value_of),
        ];
        self.define_methods(prototype, &methods);
        let class = self.define_class("BigInt", 1, Box::new(constructor), prototype);
        let methods: [(&str, u32, Builtin); 2] =
            [("asIntN", 2, as_int_n), ("asUintN", 2, as_uint_n)];
        self.define_methods(class, &methods);
        self.define_tag(prototype, "BigInt");
    }

    pub(crate) fn new_bigint(&mut self, value: BigInt) -> Result {
        if value.bits() > MAX_BITS {
            return Err(self.throw(ErrorKind::RangeError, "the BigInt is too big"));
        }
        Ok(Value::from_cell(self.alloc(JsBigInt(value))))
    }

    /// <https://tc39.es/ecma262/#sec-tonumeric>
    pub(crate) fn to_numeric(&mut self, value: Value) -> Result<Numeric> {
        let value = self.to_primitive(value, Hint::Number)?;
        match value.downcast() {
            Some(bigint) => Ok(Numeric::BigInt(bigint)),
            None => self.to_number(value).map(Numeric::Number),
        }
    }

    /// <https://tc39.es/ecma262/#sec-tobigint>
    pub(crate) fn to_bigint(&mut self, value: Value) -> Result<Gc<JsBigInt>> {
        let value = self.to_primitive(value, Hint::Number)?;
        if let Some(bigint) = value.downcast() {
            return Ok(bigint);
        }
        if let Some(b) = value.as_bool() {
            return Ok(self.alloc(JsBigInt(u8::from(b).into())));
        }
        if let Some(string) = value.downcast::<crate::cells::JsString>() {
            let Some(bigint) = string_to_bigint(string.units()) else {
                let message = "the string is not a BigInt";
                return Err(self.throw(ErrorKind::SyntaxError, message));
            };
            return Ok(self.alloc(JsBigInt(bigint)));
        }
        let message = format!(
            "cannot convert {} to a BigInt",
            crate::interpreter::describe(value)
        );
        Err(self.throw(ErrorKind::TypeError, message))
    }

    /// Applies an operator to two BigInts.
    pub(crate) fn bigint_binary(&mut self, op: Op, a: &BigInt, b: &BigInt) -> Result {
        let zero = BigInt::ZERO;
        let result = match op {
            Op::Add => a + b,
            Op::Sub => a - b,
            Op::Mul => {
                if a.bits() + b.bits() > MAX_BITS + 1 {
                    return Err(self.throw(ErrorKind::RangeError, "the BigInt is too big"));
                }
                a * b
            }
            Op::Div | Op::Rem if *b == zero => {
                return Err(self.throw(ErrorKind::RangeError, "division by zero"));
            }
            Op::Div => a / b,
            Op::Rem => a % b,
            Op::Exp => {
                if b.sign() == Sign::Minus {
                    let message = "the exponent of a BigInt cannot be negative";
                    return Err(self.throw(ErrorKind::RangeError, message));
                }
                if a.bits() <= 1 {
                    // 0, 1 or -1, for which only the parity matters.
                    if *b == zero {
                        BigInt::from(1)
                    } else if a.sign() == Sign::Minus && !b.bit(0) {
                        -a
                    } else {
                        a.clone()
                    }
                } else {
                    let exponent = u32::try_from(b).ok();
                    let exponent = exponent.filter(|e| (a.bits() - 1) * u64::from(*e) <= MAX_BITS);
                    let Some(exponent) = exponent else {
                        return Err(self.throw(ErrorKind::RangeError, "the BigInt is too big"));
                    };
                    a.pow(exponent)
                }
            }
            Op::Shl => return self.bigint_shift(a, b.clone()),
            Op::Shr => return self.bigint_shift(a, -b),
            Op::BitAnd => a & b,
            Op::BitOr => a | b,
            Op::BitXor => a ^ b,
            Op::UShr => {
                let message = "BigInts have no `>>>`, as they have no fixed size";
                return Err(self.throw(ErrorKind::TypeError, message));
            }
            _ => unreachable!("{op:?} is not arithmetic"),
        };
        self.new_bigint(result)
    }

    /// Shifts to the left, or to the right if `count` is negative.
    fn bigint_shift(&mut self, a: &BigInt, count: BigInt) -> Result {
        if a.sign() == Sign::NoSign {
            return self.new_bigint(BigInt::ZERO);
        }
        let result = match i64::try_from(&count) {
            Ok(count) if count < 0 => {
                let count = count.unsigned_abs();
                if count > a.bits() {
                    BigInt::from(if a.sign() == Sign::Minus { -1 } else { 0 })
                } else {
                    a >> count
                }
            }
            Ok(count) if a.bits() + count.unsigned_abs() <= MAX_BITS => a << count,
            Err(_) if count.sign() == Sign::Minus => {
                BigInt::from(if a.sign() == Sign::Minus { -1 } else { 0 })
            }
            _ => return Err(self.throw(ErrorKind::RangeError, "the BigInt is too big")),
        };
        self.new_bigint(result)
    }

    pub(crate) fn bigint_unary(&mut self, op: Op, a: &BigInt) -> Result {
        let result = match op {
            Op::Negate => -a,
            Op::BitNot => -a - 1,
            Op::Increment => a + 1,
            Op::Decrement => a - 1,
            _ => unreachable!("{op:?} is not a unary operator for BigInts"),
        };
        self.new_bigint(result)
    }

    /// <https://tc39.es/ecma262/#sec-toindex>
    pub(crate) fn to_index(&mut self, value: Value) -> Result<u64> {
        let index = self.to_integer(value)?;
        if !(0.0..=9_007_199_254_740_991.0).contains(&index) {
            return Err(self.throw(ErrorKind::RangeError, "invalid index"));
        }
        Ok(index as u64)
    }
}

/// <https://tc39.es/ecma262/#sec-stringtobigint>
pub(crate) fn string_to_bigint(units: &[u16]) -> Option<BigInt> {
    let text = String::from_utf16(units).ok()?;
    let text = text.trim_matches(|c| is_whitespace(c) || is_line_terminator(c));
    if text.is_empty() {
        return Some(BigInt::ZERO);
    }
    let (digits, radix) = match text.as_bytes() {
        [b'0', b'x' | b'X', ..] => (&text[2..], 16),
        [b'0', b'o' | b'O', ..] => (&text[2..], 8),
        [b'0', b'b' | b'B', ..] => (&text[2..], 2),
        [b'+' | b'-', ..] => (&text[1..], 10),
        _ => (text, 10),
    };
    if digits.is_empty() || !digits.chars().all(|c| c.is_digit(radix)) {
        return None;
    }
    let magnitude = BigInt::parse_bytes(digits.as_bytes(), radix)?;
    Some(if text.starts_with('-') {
        -magnitude
    } else {
        magnitude
    })
}

/// Parses the text of a literal, without the `n`.
pub(crate) fn parse_literal(text: &str) -> BigInt {
    let units: Vec<u16> = text.encode_utf16().collect();
    string_to_bigint(&units).expect("the lexer checked the digits")
}

/// Converts a number without a fraction.
fn from_f64(n: f64) -> BigInt {
    let bits = n.abs().to_bits();
    let exponent = (bits >> 52) as i32 - 1075;
    let mantissa = BigInt::from((bits & ((1 << 52) - 1)) | 1 << 52);
    let magnitude = if n.abs() < 1.0 {
        BigInt::ZERO
    } else if exponent < 0 {
        mantissa >> -exponent
    } else {
        mantissa << exponent
    };
    if n < 0.0 { -magnitude } else { magnitude }
}

/// <https://tc39.es/ecma262/#sec-numeric-types-bigint-lessthan>, for a number on the right.
pub(crate) fn compare_with_number(a: &BigInt, b: f64) -> Option<Ordering> {
    if b.is_nan() {
        None
    } else if b.is_infinite() {
        Some(if b > 0.0 {
            Ordering::Less
        } else {
            Ordering::Greater
        })
    } else {
        let order = a.cmp(&from_f64(b.floor()));
        let has_fraction = b.fract() != 0.0;
        Some(if order == Ordering::Equal && has_fraction {
            Ordering::Less
        } else {
            order
        })
    }
}

/// Rounds like <https://tc39.es/ecma262/#sec-number-constructor-number-value>.
pub(crate) fn to_f64(value: &BigInt) -> f64 {
    let bits = value.bits();
    if bits > 1024 {
        return if value.sign() == Sign::Minus {
            f64::NEG_INFINITY
        } else {
            f64::INFINITY
        };
    }
    let magnitude = value.magnitude();
    let result = if bits <= 64 {
        magnitude.iter_u64_digits().next().unwrap_or(0) as f64
    } else {
        // Keep 64 bits, where the lowest one tells whether anything is missing.
        let shift = bits - 64;
        let top = (magnitude >> shift).iter_u64_digits().next().unwrap_or(0);
        let is_exact = magnitude
            .trailing_zeros()
            .is_some_and(|zeros| zeros >= shift);
        (top | u64::from(!is_exact)) as f64 * f64::powi(2.0, shift as i32)
    };
    if value.sign() == Sign::Minus {
        -result
    } else {
        result
    }
}

/// <https://tc39.es/ecma262/#sec-bigint-constructor-number-value>
fn constructor(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    if this.is_empty() {
        return Err(vm.throw(ErrorKind::TypeError, "`BigInt` is not a constructor"));
    }
    let value = vm.to_primitive(arg(args, 0), Hint::Number)?;
    if let Some(n) = value.as_f64() {
        if !n.is_finite() || n.fract() != 0.0 {
            let message = "only integers can be converted to a BigInt";
            return Err(vm.throw(ErrorKind::RangeError, message));
        }
        return vm.new_bigint(from_f64(n));
    }
    vm.to_bigint(value).map(Value::from_cell)
}

fn modulus(vm: &mut Vm, args: &[Value]) -> Result<(u64, Gc<JsBigInt>)> {
    let bits = vm.to_index(arg(args, 0))?;
    let value = vm.to_bigint(arg(args, 1))?;
    Ok((bits, value))
}

/// Returns `value` modulo 2^`bits`, not negative.
pub(crate) fn wrap_unsigned(value: &BigInt, bits: u64) -> BigInt {
    if value.sign() != Sign::Minus && value.bits() <= bits {
        return value.clone();
    }
    let mask = (BigInt::from(1) << bits) - 1;
    value & mask
}

pub(crate) fn wrap_signed(value: &BigInt, bits: u64) -> BigInt {
    if bits == 0 {
        return BigInt::ZERO;
    }
    if value.bits() < bits {
        return value.clone();
    }
    let wrapped = wrap_unsigned(value, bits);
    if wrapped.bit(bits - 1) {
        wrapped - (BigInt::from(1) << bits)
    } else {
        wrapped
    }
}

/// <https://tc39.es/ecma262/#sec-bigint.asintn>
fn as_int_n(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let (bits, value) = modulus(vm, args)?;
    vm.new_bigint(wrap_signed(&value.0, bits))
}

/// <https://tc39.es/ecma262/#sec-bigint.asuintn>
fn as_uint_n(vm: &mut Vm, _: Value, args: &[Value]) -> Result {
    let (bits, value) = modulus(vm, args)?;
    if value.0.sign() == Sign::Minus && bits > MAX_BITS {
        return Err(vm.throw(ErrorKind::RangeError, "the BigInt is too big"));
    }
    vm.new_bigint(wrap_unsigned(&value.0, bits))
}

fn this_bigint(vm: &mut Vm, this: Value) -> Result<Gc<JsBigInt>> {
    let object = this.downcast::<Object>();
    let value = match object.as_ref().map(|object| &object.kind) {
        Some(ObjectKind::Primitive(value)) => *value,
        _ => this,
    };
    match value.downcast() {
        Some(bigint) => Ok(bigint),
        None => Err(vm.throw(ErrorKind::TypeError, "this method needs a BigInt")),
    }
}

fn value_of(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    this_bigint(vm, this).map(Value::from_cell)
}

fn to_string(vm: &mut Vm, this: Value, args: &[Value]) -> Result {
    let bigint = this_bigint(vm, this)?;
    let radix = match arg(args, 0) {
        radix if radix.is_undefined() => 10.0,
        radix => vm.to_integer(radix)?,
    };
    if !(2.0..=36.0).contains(&radix) {
        let message = "a radix must be between 2 and 36";
        return Err(vm.throw(ErrorKind::RangeError, message));
    }
    Ok(vm.new_string_from(&bigint.0.to_str_radix(radix as u32)))
}

fn to_locale_string(vm: &mut Vm, this: Value, _: &[Value]) -> Result {
    let text = this_bigint(vm, this)?.0.to_string();
    let digits = text.trim_start_matches('-');
    let mut out = String::from(if digits.len() < text.len() { "-" } else { "" });
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    Ok(vm.new_string_from(&out))
}
