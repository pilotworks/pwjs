//! The general form of the operators. The interpreter handles the most common
//! operand types itself.

use std::cmp::Ordering;

use pwjs_bytecode::Op;

use crate::cells::JsString;
use crate::convert::to_boolean;
use crate::error::{ErrorKind, Throw};
use crate::value::Value;
use crate::vm::Vm;

/// The longest string allowed, the same as in V8.
const MAX_STRING_LENGTH: usize = (1 << 29) - 24;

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
        _ => false,
    }
}

fn is_nullish(value: Value) -> bool {
    value.is_undefined() || value.is_null()
}

/// Whether `value` is an object. Functions are the only ones for now.
fn is_object(value: Value) -> bool {
    value.is_cell() && value.downcast::<JsString>().is_none()
}

impl Vm {
    /// Applies any of the binary operators.
    #[cold]
    pub(crate) fn binary(&mut self, op: Op, a: Value, b: Value) -> Result<Value, Throw> {
        let number = match op {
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
            Op::In | Op::Instanceof => {
                return Err(if is_object(b) {
                    self.throw(ErrorKind::Unsupported, "`in` and `instanceof`")
                } else if op == Op::In {
                    self.throw(ErrorKind::TypeError, "right side of `in` is not an object")
                } else {
                    let message = "right side of `instanceof` is not callable";
                    self.throw(ErrorKind::TypeError, message)
                });
            }
            Op::Shl => self.to_int32(a)?.wrapping_shl(self.to_int32(b)? as u32),
            Op::Shr => self.to_int32(a)?.wrapping_shr(self.to_int32(b)? as u32),
            Op::UShr => {
                let shifted = (self.to_int32(a)? as u32).wrapping_shr(self.to_int32(b)? as u32);
                return Ok(Value::from_f64(f64::from(shifted)));
            }
            Op::BitAnd => self.to_int32(a)? & self.to_int32(b)?,
            Op::BitOr => self.to_int32(a)? | self.to_int32(b)?,
            Op::BitXor => self.to_int32(a)? ^ self.to_int32(b)?,
            _ => {
                let (a, b) = (self.to_number(a)?, self.to_number(b)?);
                return Ok(Value::from_f64(match op {
                    Op::Sub => a - b,
                    Op::Mul => a * b,
                    Op::Div => a / b,
                    Op::Rem => a % b,
                    Op::Exp => exponentiate(a, b),
                    _ => unreachable!("{op:?} is not a binary operator"),
                }));
            }
        };
        Ok(Value::from_i32(number))
    }

    /// Applies any of the unary operators.
    #[cold]
    pub(crate) fn unary(&mut self, op: Op, value: Value) -> Result<Value, Throw> {
        if op == Op::Not {
            return Ok(Value::from_bool(!to_boolean(value)));
        }
        if op == Op::BitNot {
            return self.to_int32(value).map(|int| Value::from_i32(!int));
        }
        let n = self.to_number(value)?;
        Ok(Value::from_f64(match op {
            Op::Negate => -n,
            Op::Increment => n + 1.0,
            Op::Decrement => n - 1.0,
            Op::ToNumber | Op::ToNumeric => n,
            _ => unreachable!("{op:?} is not a unary operator"),
        }))
    }

    /// <https://tc39.es/ecma262/#sec-applystringornumericbinaryoperator>
    fn add(&mut self, a: Value, b: Value) -> Result<Value, Throw> {
        if is_object(a) || is_object(b) {
            return Err(self.throw_no_primitive());
        }
        if a.downcast::<JsString>().is_none() && b.downcast::<JsString>().is_none() {
            return Ok(Value::from_f64(self.to_number(a)? + self.to_number(b)?));
        }
        let mut units = Vec::new();
        self.append_string(a, &mut units)?;
        self.append_string(b, &mut units)?;
        if units.len() > MAX_STRING_LENGTH {
            return Err(self.throw(ErrorKind::RangeError, "string is too long"));
        }
        Ok(self.new_string(units))
    }

    /// <https://tc39.es/ecma262/#sec-islooselyequal>
    fn loosely_equals(&mut self, a: Value, b: Value) -> Result<bool, Throw> {
        if is_nullish(a) || is_nullish(b) {
            return Ok(is_nullish(a) && is_nullish(b));
        }
        let (a_string, b_string) = (a.downcast::<JsString>(), b.downcast::<JsString>());
        let same_type = (a_string.is_some() && b_string.is_some())
            || (is_object(a) && is_object(b))
            || (a.is_number() && b.is_number())
            || (a.as_bool().is_some() && b.as_bool().is_some());
        if same_type {
            return Ok(strict_equals(a, b));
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
        let ordering = match (a.downcast::<JsString>(), b.downcast::<JsString>()) {
            (Some(a), Some(b)) => Some(a.units().cmp(b.units())),
            _ => self.to_number(a)?.partial_cmp(&self.to_number(b)?),
        };
        Ok(Value::from_bool(ordering.is_some_and(accept)))
    }
}

/// <https://tc39.es/ecma262/#sec-numeric-types-number-exponentiate>
fn exponentiate(base: f64, exponent: f64) -> f64 {
    // Where JS differs from IEEE 754.
    if exponent.is_nan() || (base.abs() == 1.0 && exponent.is_infinite()) {
        return f64::NAN;
    }
    base.powf(exponent)
}
