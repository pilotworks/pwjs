//! The general form of the operators. The interpreter handles the most common
//! operand types itself.

use std::cmp::Ordering;

use pwjs_bytecode::Op;
use pwjs_gc::Gc;

use crate::bigints::{Numeric, compare_with_number, string_to_bigint};
use crate::cells::{JsBigInt, JsString, Symbol};
use crate::convert::{Hint, f64_to_int32, is_html_dda, to_boolean};
use crate::error::{ErrorKind, Throw};
use crate::object::Object;
use crate::value::Value;
use crate::vm::Vm;

/// The longest string allowed, the same as in V8.
pub(crate) const MAX_STRING_LENGTH: usize = (1 << 29) - 24;

/// <https://tc39.es/ecma262/#sec-isstrictlyequal>
pub(crate) fn strict_equals(a: Value, b: Value) -> bool {
    if let (Some(a), Some(b)) = (a.as_f64(), b.as_f64()) {
        return a == b;
    }
    if a == b {
        return true;
    }
    match (a.downcast::<JsString>(), b.downcast::<JsString>()) {
        (Some(a), Some(b)) => a.units() == b.units(),
        _ => match (a.downcast::<JsBigInt>(), b.downcast::<JsBigInt>()) {
            (Some(a), Some(b)) => a.0 == b.0,
            _ => false,
        },
    }
}

/// <https://tc39.es/ecma262/#sec-samevalue>
pub(crate) fn same_value(a: Value, b: Value) -> bool {
    // Every number has one encoding, which settles NaN and the zeros.
    a == b || (!a.is_number() && strict_equals(a, b))
}

pub(crate) fn is_nullish(value: Value) -> bool {
    value.is_undefined() || value.is_null()
}

fn is_object(value: Value) -> bool {
    value.downcast::<Object>().is_some()
}

impl Vm {
    /// Applies any of the binary operators.
    #[cold]
    pub(crate) fn binary(&mut self, op: Op, a: Value, b: Value) -> Result<Value, Throw> {
        match op {
            Op::Add => return self.add(a, b),
            Op::StrictEq => return Ok(Value::from_bool(strict_equals(a, b))),
            Op::StrictNotEq => return Ok(Value::from_bool(!strict_equals(a, b))),
            Op::Eq => return self.loosely_equals(a, b).map(Value::from_bool),
            Op::NotEq => return Ok(Value::from_bool(!self.loosely_equals(a, b)?)),
            // NaN compares to nothing, so `a <= b` is not `!(b < a)`.
            Op::Lt => return self.compare(a, b, Ordering::is_lt),
            Op::LtEq => return self.compare(a, b, Ordering::is_le),
            Op::Gt => return self.compare(a, b, Ordering::is_gt),
            Op::GtEq => return self.compare(a, b, Ordering::is_ge),
            Op::Instanceof => return self.instance_of(a, b).map(Value::from_bool),
            Op::In => {
                let Some(object) = b.downcast::<Object>() else {
                    let message = "right side of `in` is not an object";
                    return Err(self.throw(ErrorKind::TypeError, message));
                };
                let key = self.to_property_key(a)?;
                if key.is_private() {
                    // `#name in object`
                    let found = self.own_property(object, key).is_some();
                    return Ok(Value::from_bool(found));
                }
                return self.has_property(object, key).map(Value::from_bool);
            }
            _ => {}
        }
        match (self.to_numeric(a)?, self.to_numeric(b)?) {
            (Numeric::Number(a), Numeric::Number(b)) => Ok(number_binary(op, a, b)),
            (Numeric::BigInt(a), Numeric::BigInt(b)) => self.bigint_binary(op, &a.0, &b.0),
            _ => Err(self.throw_mixed()),
        }
    }

    #[cold]
    fn throw_mixed(&mut self) -> Throw {
        let message = "cannot mix BigInts and other types, convert them first";
        self.throw(ErrorKind::TypeError, message)
    }

    /// Applies any of the unary operators.
    #[cold]
    pub(crate) fn unary(&mut self, op: Op, value: Value) -> Result<Value, Throw> {
        if op == Op::Not {
            return Ok(Value::from_bool(!to_boolean(value)));
        }
        if op == Op::ToNumber {
            return self.to_number(value).map(Value::from_f64);
        }
        let n = match self.to_numeric(value)? {
            Numeric::Number(n) => n,
            Numeric::BigInt(bigint) if op == Op::ToNumeric => return Ok(Value::from_cell(bigint)),
            Numeric::BigInt(bigint) => return self.bigint_unary(op, &bigint.0),
        };
        Ok(Value::from_f64(match op {
            Op::Negate => -n,
            Op::Increment => n + 1.0,
            Op::Decrement => n - 1.0,
            Op::ToNumeric => n,
            Op::BitNot => return Ok(Value::from_i32(!f64_to_int32(n))),
            _ => unreachable!("{op:?} is not a unary operator"),
        }))
    }

    pub(crate) fn check_string_length(&mut self, length: usize) -> Result<(), Throw> {
        if length > MAX_STRING_LENGTH {
            return Err(self.throw(ErrorKind::RangeError, "string is too long"));
        }
        // Short ones do not matter before the next collection.
        if length > 1 << 16 {
            return self.check_memory(length * size_of::<u16>());
        }
        Ok(())
    }

    /// <https://tc39.es/ecma262/#sec-applystringornumericbinaryoperator>
    pub(crate) fn add(&mut self, a: Value, b: Value) -> Result<Value, Throw> {
        let a = self.to_primitive(a, Hint::Default)?;
        let b = self.to_primitive(b, Hint::Default)?;
        if a.downcast::<JsString>().is_none() && b.downcast::<JsString>().is_none() {
            return match (self.to_numeric(a)?, self.to_numeric(b)?) {
                (Numeric::Number(a), Numeric::Number(b)) => Ok(Value::from_f64(a + b)),
                (Numeric::BigInt(a), Numeric::BigInt(b)) => self.bigint_binary(Op::Add, &a.0, &b.0),
                _ => Err(self.throw_mixed()),
            };
        }
        let (a, b) = (self.to_js_string(a)?, self.to_js_string(b)?);
        self.join_strings(a, b).map(Value::from_cell)
    }

    pub(crate) fn join_strings(
        &mut self,
        a: Gc<JsString>,
        b: Gc<JsString>,
    ) -> Result<Gc<JsString>, Throw> {
        if a.is_empty() || b.is_empty() {
            return Ok(if a.is_empty() { b } else { a });
        }
        self.check_string_length(a.len() + b.len())?;
        self.heap.add_bytes(JsString::take_flattened_bytes());
        Ok(self.alloc(JsString::join(a, b)))
    }

    /// <https://tc39.es/ecma262/#sec-islooselyequal>
    pub(crate) fn loosely_equals(&mut self, a: Value, b: Value) -> Result<bool, Throw> {
        if is_nullish(a) || is_nullish(b) {
            let is_like = |value| is_nullish(value) || is_html_dda(value);
            return Ok(is_like(a) && is_like(b));
        }
        let (a_string, b_string) = (a.downcast::<JsString>(), b.downcast::<JsString>());
        let same_type = (a_string.is_some() && b_string.is_some())
            || (is_object(a) && is_object(b))
            || (a.is_number() && b.is_number())
            || (a.as_bool().is_some() && b.as_bool().is_some())
            || (a.downcast::<JsBigInt>().is_some() && b.downcast::<JsBigInt>().is_some());
        if same_type {
            return Ok(strict_equals(a, b));
        }
        if is_object(a) || is_object(b) {
            let a = self.to_primitive(a, Hint::Default)?;
            let b = self.to_primitive(b, Hint::Default)?;
            return self.loosely_equals(a, b);
        }
        if a.downcast::<Symbol>().is_some() || b.downcast::<Symbol>().is_some() {
            return Ok(a == b);
        }
        for (bigint, other) in [(a, b), (b, a)] {
            let Some(bigint) = bigint.downcast::<JsBigInt>() else {
                continue;
            };
            return Ok(if let Some(string) = other.downcast::<JsString>() {
                string_to_bigint(string.units()).is_some_and(|other| other == bigint.0)
            } else {
                let other = self.to_number(other)?;
                compare_with_number(&bigint.0, other) == Some(Ordering::Equal)
            });
        }
        // Everything that is left compares as numbers.
        Ok(self.to_number(a)? == self.to_number(b)?)
    }

    fn compare(
        &mut self,
        a: Value,
        b: Value,
        accept: fn(Ordering) -> bool,
    ) -> Result<Value, Throw> {
        let a = self.to_primitive(a, Hint::Number)?;
        let b = self.to_primitive(b, Hint::Number)?;
        let ordering = match (a.downcast::<JsString>(), b.downcast::<JsString>()) {
            (Some(a), Some(b)) => Some(a.units().cmp(b.units())),
            (Some(a), None) if let Some(b) = b.downcast::<JsBigInt>() => {
                string_to_bigint(a.units()).map(|a| a.cmp(&b.0))
            }
            (None, Some(b)) if let Some(a) = a.downcast::<JsBigInt>() => {
                string_to_bigint(b.units()).map(|b| a.0.cmp(&b))
            }
            _ => match (self.to_numeric(a)?, self.to_numeric(b)?) {
                (Numeric::Number(a), Numeric::Number(b)) => a.partial_cmp(&b),
                (Numeric::BigInt(a), Numeric::BigInt(b)) => Some(a.0.cmp(&b.0)),
                (Numeric::BigInt(a), Numeric::Number(b)) => compare_with_number(&a.0, b),
                (Numeric::Number(a), Numeric::BigInt(b)) => {
                    compare_with_number(&b.0, a).map(Ordering::reverse)
                }
            },
        };
        Ok(Value::from_bool(ordering.is_some_and(accept)))
    }
}

/// Applies an arithmetic operator to two numbers.
fn number_binary(op: Op, a: f64, b: f64) -> Value {
    let (x, y) = (f64_to_int32(a), f64_to_int32(b));
    Value::from_i32(match op {
        Op::Shl => x.wrapping_shl(y as u32),
        Op::Shr => x.wrapping_shr(y as u32),
        Op::BitAnd => x & y,
        Op::BitOr => x | y,
        Op::BitXor => x ^ y,
        _ => {
            return Value::from_f64(match op {
                Op::UShr => f64::from((x as u32).wrapping_shr(y as u32)),
                Op::Sub => a - b,
                Op::Mul => a * b,
                Op::Div => a / b,
                Op::Rem => a % b,
                Op::Exp => exponentiate(a, b),
                _ => unreachable!("{op:?} is not a binary operator"),
            });
        }
    })
}

/// <https://tc39.es/ecma262/#sec-numeric-types-number-exponentiate>
pub(crate) fn exponentiate(base: f64, exponent: f64) -> f64 {
    // Where JS differs from IEEE 754.
    if exponent.is_nan() || (base.abs() == 1.0 && exponent.is_infinite()) {
        return f64::NAN;
    }
    base.powf(exponent)
}
